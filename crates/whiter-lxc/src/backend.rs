//! `HypervisorBackend` for system containers.
//!
//! Containers outlive the daemon: each one is supervised by its own `lxc-start` process, which a
//! restarted daemon finds through the LXC tools. When run as a systemd service, the unit
//! therefore needs `KillMode=process`.
//!
//! As the trait implies, callers must not run two mutating operations on one `vmid` at a time.

use std::collections::HashMap;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;
use whiter_container::cgroup::{self, Cgroup, Limits};
use whiter_container::disk::{Disks, RuntimeDir, create_passage, remove_dir, unpack};
use whiter_container::user_ids::{self, RANGE, Slot, UserIds};
use whiter_container::{log_tail, terminal};
use whiter_core::{
    BoxedDisk, BoxedStream, CloneSource, ContainerConfig, ContainerUsage, CoreError, CoreResult,
    CpuControl, GuestInterface, GuestProvisioning, HostFile, HypervisorBackend,
    HypervisorCapabilities, MemorySpec, MemoryUnit, MigrationOffer, PoolBenchmark, Progress,
    SharedLink, StackConfig, StopMode, StoragePoolStatus, TakenSnapshot, TerminalRequest,
    TerminalSession, UsbPassthrough, Workload, WorkloadKind, WorkloadStatus,
    validate_tailscale_dns, validate_workload,
};
use whiter_net::{AllowedBridges, bridge};
use whiter_storage::arrival::{adopt_state, begin_arrival, read_host_files, state_traces};
use whiter_storage::process::{
    create_private_dir, io_error, remove_file, run, tail, write_private,
};
use whiter_storage::{image, path_text};
use zeroize::Zeroizing;

use crate::config::{Host, lxc_config, validate_path};
use crate::guest::{self, GuestFile, NetworkStyle};
use crate::tailscale;
use crate::usb::{self, DeviceNode};

/// Device nodes cannot be created by containers, which get their own `/dev`. Host keys in a
/// template are known to everybody who has it.
const NOT_UNPACKED: [&str; 2] = ["dev/*", "etc/ssh/ssh_host_*"];
const LXC_DIR: &str = "lxc";
const TUN: &str = "/dev/net/tun";
const JOIN_ATTEMPTS: u32 = 10;
const JOIN_INTERVAL: Duration = Duration::from_secs(30);

/// The range of user ids is chosen by each host.
const FILES: [&str; 4] = [
    "first-boot.json",
    "network-style",
    "ready",
    "tailscale-name",
];

/// Host paths used by [`LxcBackend`].
#[derive(Debug, Clone)]
pub struct LxcConfig {
    /// Holds one private directory per container.
    pub state_dir: PathBuf,
    /// Holds the mounted disks. It has to be on a file system that is empty after a restart, and
    /// everybody must be able to pass through its parents.
    pub runtime_dir: PathBuf,
    /// Archives with root file systems.
    pub template_dir: PathBuf,
    /// Host bridges that containers may be connected to.
    pub bridges: Arc<AllowedBridges>,
}

/// What is left to do inside a container after its first start. Contains secrets.
#[derive(Serialize, Deserialize, Default)]
struct FirstBoot {
    password: Option<Zeroizing<String>>,
    tailscale: Option<tailscale::Join>,
}

struct Container {
    /// Also the name of the container for LXC.
    name: String,
    state: PathBuf,
    runtime: RuntimeDir,
    cgroup: Cgroup,
    spec: Mutex<Workload>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // No critical section leaves the data half-updated, so poisoning carries no meaning.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Container {
    fn spec(&self) -> Workload {
        lock(&self.spec).clone()
    }

    fn config(&self) -> CoreResult<ContainerConfig> {
        settings(&self.spec())
    }

    /// Where the nodes of its USB devices are made.
    fn device_nodes(&self) -> PathBuf {
        Path::new(usb::NODES).join(&self.name)
    }

    /// Exists once the root file system is complete.
    fn ready_marker(&self) -> PathBuf {
        self.state.join("ready")
    }

    fn isolation_marker(&self) -> PathBuf {
        self.state.join("isolated")
    }

    fn first_boot_file(&self) -> PathBuf {
        self.state.join("first-boot.json")
    }

    fn network_style_file(&self) -> PathBuf {
        self.state.join("network-style")
    }

    fn tailscale_name_file(&self) -> PathBuf {
        self.state.join("tailscale-name")
    }

    fn console_log(&self) -> PathBuf {
        self.state.join("console.log")
    }

    /// Where LXC keeps track of the container. It insists that the container can get there.
    fn lxc_path(&self) -> PathBuf {
        self.runtime.path().join(LXC_DIR)
    }

    fn is_isolated(&self) -> bool {
        self.isolation_marker().exists()
    }

    fn ensure_not_isolated(&self) -> CoreResult<()> {
        if self.is_isolated() {
            return Err(CoreError::Conflict("the workload is isolated".to_owned()));
        }
        Ok(())
    }

    fn ports(&self) -> Vec<String> {
        let spec = lock(&self.spec);
        let nics = spec.container.iter().flat_map(|config| &config.nics);
        nics.map(|nic| bridge::port_name(spec.vmid, &nic.id))
            .collect()
    }

    async fn lxc(&self, program: &str, args: &[&str]) -> CoreResult<String> {
        let path = self.lxc_path();
        let target = ["-n", &self.name, "-P", path_text(&path)?];
        run(Path::new(program), &[&target[..], args].concat(), None).await
    }

    async fn status(&self) -> CoreResult<WorkloadStatus> {
        // LXC does not know containers that are not running, because it never sees their
        // configuration.
        let state = match self.lxc("lxc-info", &["-s", "-H"]).await {
            Err(CoreError::Hypervisor(reason)) if reason.contains("doesn't exist") => {
                return Ok(WorkloadStatus::Stopped);
            }
            other => other?,
        };
        Ok(match state.trim() {
            "RUNNING" => WorkloadStatus::Running,
            "STARTING" => WorkloadStatus::Starting,
            "STOPPING" | "ABORTING" => WorkloadStatus::Stopping,
            "FROZEN" | "FREEZING" | "THAWED" => WorkloadStatus::Paused,
            _ => WorkloadStatus::Stopped,
        })
    }

    async fn is_running(&self) -> CoreResult<bool> {
        Ok(self.status().await? != WorkloadStatus::Stopped)
    }

    async fn ensure_running(&self) -> CoreResult<()> {
        if self.is_running().await? {
            return Ok(());
        }
        Err(CoreError::Conflict(
            "the workload is not running".to_owned(),
        ))
    }

    /// Process id of the container's init on the host.
    async fn init_pid(&self) -> CoreResult<i32> {
        let output = self.lxc("lxc-info", &["-p", "-H"]).await?;
        output
            .trim()
            .parse()
            .ok()
            .filter(|pid| *pid > 1)
            .ok_or_else(|| CoreError::Conflict("the workload is not running".to_owned()))
    }

    /// Arguments of `lxc-attach` up to the command.
    fn attach_arguments(&self) -> CoreResult<Vec<String>> {
        let path = self.lxc_path();
        let fixed = [
            "--clear-env",
            "-v",
            "HOME=/root",
            "-v",
            "TERM=xterm-256color",
            "--",
        ];
        let target = ["-n", &self.name, "-P", path_text(&path)?];
        Ok(target
            .iter()
            .chain(&fixed)
            .map(|arg| (*arg).to_owned())
            .collect())
    }

    fn first_boot(&self) -> CoreResult<Option<FirstBoot>> {
        let path = self.first_boot_file();
        let content = match std::fs::read(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            other => Zeroizing::new(other.map_err(io_error("read", &path))?),
        };
        serde_json::from_slice(&content)
            .map(Some)
            .map_err(|_| CoreError::Hypervisor(format!("{} is damaged", path.display())))
    }

    fn store_first_boot(&self, tasks: &FirstBoot) -> CoreResult<()> {
        let path = self.first_boot_file();
        if tasks.password.is_none() && tasks.tailscale.is_none() {
            return remove_file(&path);
        }
        let content = serde_json::to_vec(tasks)
            .map(Zeroizing::new)
            .map_err(|err| CoreError::Hypervisor(format!("failed to encode settings: {err}")))?;
        write_private(&path, &content)
    }

    /// Finishes the setup of a container that has just started.
    async fn run_first_boot(self: &Arc<Self>) -> CoreResult<()> {
        let Some(mut tasks) = self.first_boot()? else {
            return Ok(());
        };
        if let Some(password) = tasks.password.take() {
            let attach = self.attach_arguments()?;
            let mut args: Vec<&str> = attach.iter().map(String::as_str).collect();
            args.push("chpasswd");
            let entry = Zeroizing::new(format!("root:{}\n", *password));
            run(Path::new("lxc-attach"), &args, Some(&entry)).await?;
            self.store_first_boot(&tasks)?;
        }
        if let Some(join) = tasks.tailscale {
            let container = Arc::clone(self);
            // Waits for the network and possibly an installation.
            tokio::spawn(async move { container.join_tailnet(join).await });
        }
        Ok(())
    }

    async fn join_tailnet(&self, join: tailscale::Join) {
        for _ in 0..JOIN_ATTEMPTS {
            // The configuration can be discarded, and the container stopped, in the meantime.
            if !self.first_boot_file().exists() || self.ensure_running().await.is_err() {
                return;
            }
            match self.try_join(&join).await {
                Ok(name) => {
                    info!(container = %self.name, name, "container joined the tailnet");
                    return;
                }
                Err(err) => {
                    warn!(container = %self.name, error = %err, "container could not join the tailnet");
                }
            }
            tokio::time::sleep(JOIN_INTERVAL).await;
        }
    }

    async fn try_join(&self, join: &tailscale::Join) -> CoreResult<String> {
        let attach = self.attach_arguments()?;
        let attach: Vec<&str> = attach.iter().map(String::as_str).collect();
        let name = tailscale::join(&attach, &self.spec().name, join).await?;
        write_private(&self.tailscale_name_file(), name.as_bytes())?;
        remove_file(&self.first_boot_file())?;
        Ok(name)
    }

    /// Asks the container to shut down.
    async fn shut_down(&self, timeout_secs: u64) -> CoreResult<()> {
        let pid = self.init_pid().await?;
        let program = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default();
        let timeout = timeout_secs.to_string();
        let stopped = if program.ends_with("busybox") {
            // LXC would send SIGPWR, which the init of BusyBox does not understand.
            let _ = kill(Pid::from_raw(pid), Signal::SIGUSR2);
            self.lxc("lxc-wait", &["-s", "STOPPED", "-t", &timeout])
                .await
        } else {
            self.lxc("lxc-stop", &["--nokill", "-t", &timeout]).await
        };
        if stopped.is_err() && self.is_running().await? {
            return Err(CoreError::Conflict(format!(
                "the container did not shut down within {timeout_secs} seconds, use force"
            )));
        }
        Ok(())
    }

    async fn power_off(&self) -> CoreResult<()> {
        let stopped = self.lxc("lxc-stop", &["-k"]).await;
        if stopped.is_err() && self.is_running().await? {
            return stopped.map(|_| ());
        }
        Ok(())
    }
}

fn settings(workload: &Workload) -> CoreResult<ContainerConfig> {
    workload
        .container
        .clone()
        .ok_or_else(|| CoreError::Validation("lxc_ct workloads need container settings".to_owned()))
}

/// Runs system containers through LXC.
pub struct LxcBackend {
    config: LxcConfig,
    disks: Arc<Disks>,
    user_ids: Arc<UserIds>,
    containers: Mutex<HashMap<u32, Arc<Container>>>,
}

fn new_container(config: &LxcConfig, spec: &Workload) -> Container {
    let name = format!("{}-{}", spec.vmid, spec.id);
    Container {
        state: config.state_dir.join(&name),
        runtime: RuntimeDir::new(config.runtime_dir.join(&name)),
        cgroup: Cgroup::new(spec.vmid),
        spec: Mutex::new(spec.clone()),
        name,
    }
}

impl LxcBackend {
    /// Checks that LXC is usable and creates missing directories.
    pub async fn new(
        config: LxcConfig,
        disks: Arc<Disks>,
        user_ids: Arc<UserIds>,
    ) -> CoreResult<Self> {
        let version = run(Path::new("lxc-start"), &["--version"], None).await?;
        cgroup::check_host()?;
        user_ids::check_host()?;
        for dir in [&config.state_dir, &config.runtime_dir] {
            validate_path(dir)?;
        }
        create_private_dir(&config.state_dir)?;
        create_passage(&config.runtime_dir)?;
        info!(version = version.trim(), "LXC ready");
        Ok(Self {
            config,
            disks,
            user_ids,
            containers: Mutex::default(),
        })
    }

    fn find(&self, vmid: u32) -> Option<Arc<Container>> {
        lock(&self.containers).get(&vmid).cloned()
    }

    fn container(&self, vmid: u32, workload_id: Uuid) -> CoreResult<Arc<Container>> {
        let container = self.find(vmid).ok_or_else(|| {
            CoreError::NotFound(format!("workload {vmid} is not defined on the hypervisor"))
        })?;
        ensure_same_workload(vmid, &container, workload_id)?;
        Ok(container)
    }

    /// Checks the parts of a definition that depend on this host.
    fn check_host_support(&self, container: &ContainerConfig) -> CoreResult<()> {
        self.disks.pool(&container.disk.pool)?;
        for nic in &container.nics {
            if !self.config.bridges.contains(&nic.bridge) {
                return Err(CoreError::Validation(format!(
                    "bridge '{}' is not available to workloads",
                    nic.bridge
                )));
            }
        }
        if container.tun && !Path::new(TUN).exists() {
            return Err(CoreError::Validation(format!(
                "{TUN} does not exist on this host, load the tun module"
            )));
        }
        Ok(())
    }

    fn template(&self, name: &str) -> CoreResult<(std::fs::File, Option<&'static str>)> {
        let path = image::resolve(&self.config.template_dir, name).map_err(|err| match err {
            CoreError::NotFound(reason) => CoreError::Validation(reason),
            other => other,
        })?;
        let mut file = std::fs::File::open(&path).map_err(io_error("open", &path))?;
        let mut magic = Vec::new();
        file.by_ref()
            .take(8)
            .read_to_end(&mut magic)
            .and_then(|_| file.rewind())
            .map_err(io_error("read", &path))?;
        Ok((file, guest::decompression(&magic)))
    }

    /// Creates the root file system and gives the container its identity.
    async fn build(
        &self,
        container: &Container,
        provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        let spec = container.spec();
        let config = settings(&spec)?;
        let (template, decompress) = self.template(&config.template)?;
        let slot = self.user_ids.assign(&container.state, spec.vmid)?;
        self.disks
            .create(&spec, &container.runtime, Some(slot))
            .await?;
        let root_fs = container.runtime.mount_point();
        unpack(template, decompress, &NOT_UNPACKED, &root_fs, slot).await?;
        if std::fs::symlink_metadata(root_fs.join("sbin/init")).is_err() {
            return Err(CoreError::Validation(format!(
                "'{}' is not the root file system of a system container, it has no /sbin/init",
                config.template
            )));
        }

        let style = NetworkStyle::detect(&root_fs);
        let mut files = guest::identity_files(&spec.name);
        files.extend(guest::network_files(style, &config));
        if root_fs.join("etc/machine-id").exists() {
            // systemd generates a new one if the file is empty.
            files.push(GuestFile::new("etc/machine-id", 0o444, ""));
        }
        if root_fs.join("etc/cloud").is_dir() {
            files.push(GuestFile::new("etc/cloud/cloud-init.disabled", 0o644, ""));
        }
        if root_fs.join("etc/ssh").is_dir() {
            files.extend(new_ssh_host_key(&container.state, "ed25519").await?);
        }
        files.extend(authorized_keys(provisioning));
        write_private(&container.network_style_file(), style.as_str().as_bytes())?;
        self.add_files(container, &files, slot).await?;
        self.disks.unmount(&container.runtime).await
    }

    /// Creates the root file system as a copy, without what only the original may have.
    async fn build_copy(
        &self,
        container: &Container,
        source: &CloneSource,
        provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        let original = self.container(source.vmid, source.workload_id)?;
        if source.snapshot.is_none() {
            if original.is_running().await? {
                return Err(CoreError::Conflict(format!(
                    "workload {} has to be stopped, or cloned from a snapshot",
                    source.vmid
                )));
            }
            self.release_disk(&original).await?;
        }
        let spec = container.spec();
        let slot = self.user_ids.assign(&container.state, spec.vmid)?;
        let (runtime, snapshot) = (&container.runtime, source.snapshot.as_deref());
        self.disks
            .create_copy(&spec, runtime, Some(slot), &original.spec(), snapshot)
            .await?;
        let root_fs = runtime.mount_point();
        let style = NetworkStyle::detect(&root_fs);
        let mut files = guest::identity_files(&spec.name);
        files.extend(guest::network_files(style, &settings(&spec)?));
        for (file, mode) in [("etc/machine-id", 0o444), (guest::TAILSCALE_STATE, 0o600)] {
            if std::fs::symlink_metadata(root_fs.join(file)).is_ok() {
                // Both are made anew if the file is empty.
                files.push(GuestFile::new(file, mode, ""));
            }
        }
        for kind in guest::SSH_KEY_KINDS {
            if std::fs::symlink_metadata(root_fs.join(guest::ssh_host_key(kind))).is_ok() {
                files.extend(new_ssh_host_key(&container.state, kind).await?);
            }
        }
        files.extend(authorized_keys(provisioning));
        write_private(&container.network_style_file(), style.as_str().as_bytes())?;
        self.add_files(container, &files, slot).await?;
        self.disks.unmount(runtime).await
    }

    /// Checks a new container, has `build` create its root file system, and finishes it.
    async fn set_up(
        &self,
        container: &Container,
        provisioning: Option<&GuestProvisioning>,
        build: impl Future<Output = CoreResult<()>>,
    ) -> CoreResult<()> {
        let config = container.config()?;
        self.check_host_support(&config)?;
        for nic in &config.nics {
            bridge::ensure_bridge(&nic.bridge, nic.vlan)?;
        }
        if let Some(provisioning) = provisioning {
            check_provisioning(provisioning, &config)?;
        }
        if container.ready_marker().exists() {
            return Err(CoreError::Conflict(format!(
                "workload {} already has a root file system",
                container.spec().vmid
            )));
        }
        build.await?;
        if let Some(provisioning) = provisioning {
            container.store_first_boot(&FirstBoot {
                password: provisioning.admin_password.clone(),
                tailscale: provisioning.tailscale.as_ref().map(|join| tailscale::Join {
                    auth_key: join.auth_key.clone(),
                    login_server: join.login_server.clone(),
                }),
            })?;
        }
        write_private(&container.ready_marker(), b"")
    }

    async fn add_files(
        &self,
        container: &Container,
        files: &[GuestFile],
        slot: Slot,
    ) -> CoreResult<()> {
        // `tar` reads from a file, which has to be deleted because of the keys in it.
        let path = container.state.join("files.tar");
        write_private(&path, &guest::archive(files)?)?;
        let result = match std::fs::File::open(&path).map_err(io_error("open", &path)) {
            Ok(file) => unpack(file, None, &[], &container.runtime.mount_point(), slot).await,
            Err(err) => Err(err),
        };
        remove_file(&path)?;
        result
    }

    fn render_config(
        &self,
        container: &Container,
        slot: Slot,
        devices: &[DeviceNode],
    ) -> CoreResult<String> {
        let spec = container.spec();
        let style = std::fs::read_to_string(container.network_style_file()).unwrap_or_default();
        let host = Host {
            root_fs: &container.runtime.mount_point(),
            console_log: &container.console_log(),
            isolation_marker: &container.isolation_marker(),
            cgroup: container.cgroup.name(),
            first_id: slot.first_id(),
            id_count: RANGE,
            port_name: bridge::port_name,
            mtu: bridge::unusual_mtu,
            sets_addresses: style == NetworkStyle::Host.as_str(),
            devices,
        };
        lxc_config(&spec, &settings(&spec)?, &host)
    }

    async fn launch(&self, container: &Container) -> CoreResult<()> {
        let spec = container.spec();
        let config = settings(&spec)?;
        self.check_host_support(&config)?;
        for nic in &config.nics {
            bridge::ensure_bridge(&nic.bridge, nic.vlan)?;
        }
        let slot = self.user_ids.assign(&container.state, spec.vmid)?;
        self.disks
            .mount(&spec, &container.runtime, Some(slot))
            .await?;
        container.cgroup.create(limits(&spec))?;
        // They are looked for now, because a device that was plugged in again has new numbers.
        let devices = usb::prepare(
            &container.device_nodes(),
            &config.usb_devices,
            slot.first_id(),
        )?;
        let config_file = container.state.join("config");
        write_private(
            &config_file,
            self.render_config(container, slot, &devices)?.as_bytes(),
        )?;
        let log = container.state.join("lxc.log");
        remove_file(&log)?;
        container.runtime.create_passage(LXC_DIR)?;
        let args = [
            "--rcfile",
            path_text(&config_file)?,
            "--daemon",
            "--logfile",
            path_text(&log)?,
            "--logpriority",
            "ERROR",
        ];
        if let Err(err) = container.lxc("lxc-start", &args).await {
            let details = std::fs::read_to_string(&log).unwrap_or_default();
            if details.is_empty() {
                return Err(err);
            }
            return Err(CoreError::Hypervisor(format!(
                "the container failed to start: {}",
                tail(&details)
            )));
        }
        Ok(())
    }

    /// Makes sure that nothing uses the disk of a stopped container.
    async fn release_disk(&self, container: &Container) -> CoreResult<()> {
        self.clean_up_runtime(container).await?;
        self.disks.end_export(&container.state).await
    }

    /// Removes what a stopped container leaves behind on the host.
    async fn clean_up_runtime(&self, container: &Container) -> CoreResult<()> {
        for port in container.ports() {
            bridge::remove_port(&port).await?;
        }
        container.cgroup.remove().await?;
        usb::clear(&container.device_nodes())?;
        self.disks.unmount(&container.runtime).await
    }
}

fn ensure_same_workload(vmid: u32, container: &Container, workload_id: Uuid) -> CoreResult<()> {
    if lock(&container.spec).id == workload_id {
        return Ok(());
    }
    Err(CoreError::Conflict(format!(
        "vmid {vmid} belongs to a different workload"
    )))
}

fn limits(workload: &Workload) -> Limits {
    Limits {
        vcpus: workload.vcpus,
        memory_mib: workload.memory.to_mib(),
        cpu: workload.cpu_control.clone(),
    }
}

/// Every container needs its own key. Those in templates are known to everybody.
async fn new_ssh_host_key(state: &Path, kind: &str) -> CoreResult<Vec<GuestFile>> {
    let name = guest::ssh_host_key(kind);
    let path = state.join("ssh-host-key");
    let public = state.join("ssh-host-key.pub");
    remove_file(&path)?;
    let args = [
        "-q",
        "-t",
        kind,
        "-N",
        "",
        "-C",
        "",
        "-f",
        path_text(&path)?,
    ];
    run(Path::new("ssh-keygen"), &args, None).await?;
    let private_key = std::fs::read(&path).map_err(io_error("read", &path))?;
    let public_key = std::fs::read(&public).map_err(io_error("read", &public))?;
    remove_file(&path)?;
    remove_file(&public)?;
    Ok(vec![
        GuestFile::new(name.clone(), 0o600, private_key),
        GuestFile::new(format!("{name}.pub"), 0o644, public_key),
    ])
}

fn authorized_keys(provisioning: Option<&GuestProvisioning>) -> Option<GuestFile> {
    let keys = &provisioning?.ssh_authorized_keys;
    let text = keys.join("\n") + "\n";
    (!keys.is_empty()).then(|| GuestFile::new("root/.ssh/authorized_keys", 0o600, text))
}

/// Checks provisioning settings before anything is created.
fn check_provisioning(
    provisioning: &GuestProvisioning,
    config: &ContainerConfig,
) -> CoreResult<()> {
    // Nobody is locked out without a password or key, because there is a terminal.
    provisioning.validate_values()?;
    let problem = if provisioning.admin_user != "root" {
        "containers are set up for the user root, admin_user must be 'root'"
    } else if provisioning.network.is_some() {
        "addresses of containers are part of their network cards"
    } else if provisioning.tailscale.is_some() && !config.tun {
        "joining a tailnet needs the tun device"
    } else if provisioning.tailscale.is_some() && config.nics.is_empty() {
        "joining a tailnet needs a network card"
    } else {
        return Ok(());
    };
    Err(CoreError::Validation(problem.to_owned()))
}

/// Interfaces from `ip -json address`.
fn parse_interfaces(json: &str) -> Option<Vec<GuestInterface>> {
    use serde_json::Value;

    let interfaces: Value = serde_json::from_str(json).ok()?;
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    interfaces
        .as_array()?
        .iter()
        .map(|interface| {
            let addresses = interface.get("addr_info").and_then(Value::as_array);
            Some(GuestInterface {
                name: text(interface, "ifname")?,
                mac: text(interface, "address"),
                addresses: addresses
                    .into_iter()
                    .flatten()
                    .filter_map(|address| {
                        let prefix = address.get("prefixlen")?.as_u64()?;
                        Some(format!("{}/{prefix}", text(address, "local")?))
                    })
                    .collect(),
            })
        })
        .collect()
}

#[async_trait]
impl HypervisorBackend for LxcBackend {
    fn backend_name(&self) -> &'static str {
        "lxc"
    }

    fn capabilities(&self) -> HypervisorCapabilities {
        HypervisorCapabilities {
            runs_vms: false,
            runs_containers: true,
            supports_live_migration: false,
            supports_hotplug: false,
            supports_vtpm: false,
            supports_isolation: true,
        }
    }

    async fn define_workload(&self, spec: &Workload) -> CoreResult<()> {
        validate_workload(spec)?;
        if spec.kind != WorkloadKind::LxcCt {
            return Err(CoreError::Unsupported(
                "this backend only runs lxc_ct workloads".to_owned(),
            ));
        }
        settings(spec)?;
        if let Some(existing) = self.find(spec.vmid) {
            ensure_same_workload(spec.vmid, &existing, spec.id)?;
            // Containers can shut down by themselves.
            if existing.runtime.is_mounted()? && !existing.is_running().await? {
                self.clean_up_runtime(&existing).await?;
            }
            return Ok(());
        }
        let container = Arc::new(new_container(&self.config, spec));
        create_private_dir(&container.state)?;
        lock(&self.containers).insert(spec.vmid, Arc::clone(&container));
        self.disks.thaw(&container.runtime).await?;
        if container.is_running().await? {
            // Whatever the previous daemon was still doing.
            container.run_first_boot().await?;
        }
        Ok(())
    }

    async fn provision_workload(
        &self,
        vmid: u32,
        workload_id: Uuid,
        provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        let build = self.build(&container, provisioning);
        self.set_up(&container, provisioning, build).await
    }

    async fn clone_workload(
        &self,
        vmid: u32,
        workload_id: Uuid,
        source: &CloneSource,
        provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        let build = self.build_copy(&container, source, provisioning);
        self.set_up(&container, provisioning, build).await
    }

    async fn grow_disk(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
        size_gib: u32,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        container.ensure_not_isolated()?;
        if container.is_running().await? {
            return Err(CoreError::Conflict(
                "the workload has to be stopped".to_owned(),
            ));
        }
        self.release_disk(&container).await?;
        let mut spec = container.spec();
        let size = spec
            .disk_size_mut(disk_id)
            .ok_or_else(|| CoreError::NotFound(format!("workload {vmid} has no disk {disk_id}")))?;
        *size = size_gib.max(*size);
        self.disks.grow(&spec, &container.runtime).await?;
        *lock(&container.spec) = spec;
        Ok(())
    }

    async fn discard_provisioning(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        remove_file(&self.container(vmid, workload_id)?.first_boot_file())
    }

    async fn start_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        container.ensure_not_isolated()?;
        if !container.ready_marker().exists() {
            return Err(CoreError::Conflict(
                "the root file system was never completed, create the container again".to_owned(),
            ));
        }
        if container.is_running().await? {
            return Err(CoreError::Conflict(
                "the workload is already running".to_owned(),
            ));
        }
        self.clean_up_runtime(&container).await?;
        let result = async {
            self.launch(&container).await?;
            container.run_first_boot().await
        }
        .await;
        if result.is_err() {
            // The first error is the interesting one.
            let cleaned = async {
                container.power_off().await?;
                self.clean_up_runtime(&container).await
            };
            if let Err(err) = cleaned.await {
                warn!(error = %err, "failed to clean up after a failed start");
            }
        }
        result
    }

    async fn stop_workload(
        &self,
        vmid: u32,
        workload_id: Uuid,
        mode: StopMode,
        timeout_secs: u64,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if container.is_running().await? {
            match mode {
                StopMode::Graceful => container.shut_down(timeout_secs).await?,
                StopMode::Force => container.power_off().await?,
            }
        } else if !container.is_isolated() {
            return Err(CoreError::Conflict(format!(
                "workload {vmid} is not running"
            )));
        }
        self.clean_up_runtime(&container).await?;
        remove_file(&container.isolation_marker())
    }

    async fn delete_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let Some(container) = self.find(vmid) else {
            return Ok(());
        };
        ensure_same_workload(vmid, &container, workload_id)?;
        if container.is_running().await? {
            return Err(CoreError::Conflict(format!(
                "workload {vmid} is still running"
            )));
        }
        self.clean_up_runtime(&container).await?;
        self.disks
            .delete(vmid, workload_id, &container.runtime)
            .await?;
        remove_dir(&container.state)?;
        lock(&self.containers).remove(&vmid);
        Ok(())
    }

    /// Cuts the network on the host side and keeps the container running for investigation.
    async fn isolate_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        let marker = container.isolation_marker();
        // Written first, because a container that reboots itself would get new network cards.
        write_private(&marker, b"")?;
        for port in container.ports() {
            if let Err(err) = bridge::set_down(&port).await {
                // It only counts as isolated once it really is.
                remove_file(&marker)?;
                return Err(err);
            }
        }
        Ok(())
    }

    async fn unisolate_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if !container.is_isolated() {
            return Err(CoreError::Conflict(format!(
                "workload {vmid} is not isolated"
            )));
        }
        if container.is_running().await? {
            container.power_off().await?;
        }
        self.clean_up_runtime(&container).await?;
        remove_file(&container.isolation_marker())
    }

    async fn runtime_state(&self, vmid: u32) -> CoreResult<Option<WorkloadStatus>> {
        let Some(container) = self.find(vmid) else {
            return Ok(None);
        };
        if container.is_isolated() {
            return Ok(Some(WorkloadStatus::Isolated));
        }
        container.status().await.map(Some)
    }

    async fn list_running(&self) -> CoreResult<Vec<u32>> {
        let mut vmids: Vec<u32> = lock(&self.containers).keys().copied().collect();
        vmids.sort_unstable();
        let mut running = Vec::new();
        for vmid in vmids {
            if self.runtime_state(vmid).await? == Some(WorkloadStatus::Running) {
                running.push(vmid);
            }
        }
        Ok(running)
    }

    /// Read from the host, so unlike with virtual machines the container cannot lie about it.
    async fn guest_interfaces(
        &self,
        vmid: u32,
        workload_id: Uuid,
    ) -> CoreResult<Vec<GuestInterface>> {
        let container = self.container(vmid, workload_id)?;
        let namespace = format!("--net=/proc/{}/ns/net", container.init_pid().await?);
        let args = [&namespace, "ip", "-json", "address"];
        let output = run(Path::new("nsenter"), &args, None).await?;
        parse_interfaces(&output)
            .ok_or_else(|| CoreError::Hypervisor("unexpected output of ip".to_owned()))
    }

    async fn logs(
        &self,
        vmid: u32,
        workload_id: Uuid,
        service: Option<&str>,
        lines: u32,
    ) -> CoreResult<String> {
        if service.is_some() {
            return Err(CoreError::Validation(
                "system containers have no services".to_owned(),
            ));
        }
        log_tail(&self.container(vmid, workload_id)?.console_log(), lines)
    }

    async fn open_terminal(
        &self,
        vmid: u32,
        workload_id: Uuid,
        request: &TerminalRequest,
    ) -> CoreResult<TerminalSession> {
        let container = self.container(vmid, workload_id)?;
        if request.service.is_some() {
            return Err(CoreError::Validation(
                "system containers have no services".to_owned(),
            ));
        }
        container.ensure_running().await?;
        let attach = container.attach_arguments()?;
        let mut args: Vec<&str> = attach.iter().map(String::as_str).collect();
        args.extend(terminal::SHELL);
        terminal::spawn(Path::new("lxc-attach"), &args, request.cols, request.rows)
    }

    async fn set_limits(
        &self,
        vmid: u32,
        workload_id: Uuid,
        vcpus: u16,
        memory_mib: u64,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if container.is_running().await? {
            let cpu = lock(&container.spec).cpu_control.clone();
            container.cgroup.set(Limits {
                vcpus,
                memory_mib,
                cpu,
            })?;
        }
        let mut spec = lock(&container.spec);
        spec.vcpus = vcpus;
        spec.memory = MemorySpec::new(memory_mib, MemoryUnit::Mb)?;
        Ok(())
    }

    async fn set_usb_devices(
        &self,
        vmid: u32,
        workload_id: Uuid,
        devices: &[UsbPassthrough],
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if container.is_running().await? {
            return Err(CoreError::Conflict(
                "the container has to be stopped to get or lose USB devices".to_owned(),
            ));
        }
        let mut changed = container.spec();
        if let Some(settings) = &mut changed.container {
            settings.usb_devices = devices.to_vec();
        }
        validate_workload(&changed)?;
        *lock(&container.spec) = changed;
        Ok(())
    }

    async fn set_cpu_control(
        &self,
        vmid: u32,
        workload_id: Uuid,
        control: &CpuControl,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if container.is_running().await? {
            let mut wanted = limits(&lock(&container.spec));
            wanted.cpu = control.clone();
            container.cgroup.set(wanted)?;
        }
        lock(&container.spec).cpu_control = control.clone();
        Ok(())
    }

    async fn take_snapshot(
        &self,
        vmid: u32,
        workload_id: Uuid,
        name: &str,
    ) -> CoreResult<TakenSnapshot> {
        let container = self.container(vmid, workload_id)?;
        container.ensure_not_isolated()?;
        if !container.is_running().await? {
            self.release_disk(&container).await?;
        }
        self.disks
            .take_snapshot(&container.spec(), &container.runtime, name)
            .await
    }

    async fn restore_snapshot(
        &self,
        vmid: u32,
        workload_id: Uuid,
        name: &str,
        _disks: &[String],
        _stack: Option<&StackConfig>,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        container.ensure_not_isolated()?;
        if container.is_running().await? {
            return Err(CoreError::Conflict(
                "the workload has to be stopped".to_owned(),
            ));
        }
        self.release_disk(&container).await?;
        self.disks
            .restore_snapshot(&container.spec(), &container.runtime, name)
            .await
    }

    async fn delete_snapshot(&self, vmid: u32, workload_id: Uuid, name: &str) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if !container.is_running().await? {
            self.release_disk(&container).await?;
        }
        self.disks
            .delete_snapshot(&container.spec(), &container.runtime, name)
            .await
    }

    async fn workload_usage(&self, vmid: u32, workload_id: Uuid) -> CoreResult<ContainerUsage> {
        let container = self.container(vmid, workload_id)?;
        let mut usage = container.cgroup.usage()?;
        usage.traffic = whiter_net::traffic_of(vmid);
        if let Some((read, written)) = container.runtime.traffic() {
            usage.traffic.disk_read = read;
            usage.traffic.disk_written = written;
        }
        Ok(usage)
    }

    async fn host_files(&self, vmid: u32, workload_id: Uuid) -> CoreResult<Vec<HostFile>> {
        read_host_files(&self.container(vmid, workload_id)?.state, &FILES)
    }

    async fn adopt_workload(&self, spec: &Workload, files: &[HostFile]) -> CoreResult<()> {
        adopt_state(&new_container(&self.config, spec).state, files, &FILES)?;
        self.define_workload(spec).await
    }

    async fn offer_migration(&self, vmid: u32, workload_id: Uuid) -> CoreResult<MigrationOffer> {
        let container = self.container(vmid, workload_id)?;
        container.ensure_not_isolated()?;
        if container.is_running().await? {
            return Err(CoreError::Conflict(
                "containers have to be stopped to move".to_owned(),
            ));
        }
        if !container.ready_marker().exists() {
            return Err(CoreError::Conflict(
                "the root file system was never completed".to_owned(),
            ));
        }
        let mut workload = container.spec();
        if let Some(settings) = &mut workload.container {
            // They belong to this host and are not part of the content.
            settings.usb_devices.clear();
        }
        Ok(MigrationOffer {
            machine: None,
            disks: self.disks.offer(&workload)?,
            restored: false,
            backing: None,
            files: read_host_files(&container.state, &FILES)?,
            workload,
        })
    }

    async fn accept_migration(&self, offer: &MigrationOffer) -> CoreResult<()> {
        let spec = &offer.workload;
        validate_workload(spec)?;
        if self.find(spec.vmid).is_some() {
            return Err(CoreError::Conflict(format!(
                "workload {} is already on this host",
                spec.vmid
            )));
        }
        self.check_host_support(&settings(spec)?)?;
        begin_arrival(&new_container(&self.config, spec).state, offer, &FILES)?;
        self.disks.expect(offer).await
    }

    async fn open_migration_channel(
        &self,
        vmid: u32,
        workload_id: Uuid,
        channel: &str,
    ) -> CoreResult<BoxedStream> {
        let state = self.config.state_dir.join(format!("{vmid}-{workload_id}"));
        self.disks.open_channel(&state, channel).await
    }

    async fn send_migration(
        &self,
        offer: &MigrationOffer,
        link: SharedLink,
        progress: Arc<Progress>,
    ) -> CoreResult<()> {
        let container = self.container(offer.workload.vmid, offer.workload.id)?;
        // Its file system has to be complete on the disk.
        self.clean_up_runtime(&container).await?;
        self.disks
            .send(offer, &container.state, &link, &progress)
            .await
    }

    async fn finish_migration(&self, spec: &Workload) -> CoreResult<()> {
        let container = new_container(&self.config, spec);
        self.disks.finish(&container.state).await
    }

    async fn release_workload(&self, spec: &Workload) -> CoreResult<()> {
        let container = match self.find(spec.vmid) {
            Some(container) => {
                ensure_same_workload(spec.vmid, &container, spec.id)?;
                container
            }
            None => Arc::new(new_container(&self.config, spec)),
        };
        if container.is_running().await? {
            container.power_off().await?;
        }
        self.clean_up_runtime(&container).await?;
        self.disks
            .release(spec.vmid, spec.id, &container.state, &container.runtime)
            .await?;
        remove_dir(&container.state)?;
        lock(&self.containers).remove(&spec.vmid);
        Ok(())
    }

    async fn begin_export(&self, vmid: u32, workload_id: Uuid) -> CoreResult<MigrationOffer> {
        let offer = self.offer_migration(vmid, workload_id).await?;
        let container = self.container(vmid, workload_id)?;
        // Its file system has to be complete on the disk.
        self.release_disk(&container).await?;
        Ok(offer)
    }

    async fn open_export(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
    ) -> CoreResult<BoxedDisk> {
        let container = self.container(vmid, workload_id)?;
        self.disks
            .open_export(&container.spec(), &container.state, disk_id)
            .await
    }

    async fn end_export(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        self.disks.end_export(&container.state).await
    }

    async fn open_restore(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
    ) -> CoreResult<BoxedDisk> {
        let state = self.config.state_dir.join(format!("{vmid}-{workload_id}"));
        self.disks.open_restore(&state, disk_id).await
    }

    async fn traces(&self) -> CoreResult<Vec<(u32, Uuid)>> {
        state_traces(&self.config.state_dir)
    }

    async fn storage_pools(&self) -> CoreResult<Vec<StoragePoolStatus>> {
        Ok(self.disks.status().await)
    }

    async fn measure_pool(&self, pool: &str) -> CoreResult<PoolBenchmark> {
        self.disks.pool(pool)?.measure().await
    }

    async fn tailscale_name(&self, vmid: u32) -> CoreResult<Option<String>> {
        let Some(container) = self.find(vmid) else {
            return Ok(None);
        };
        let name = std::fs::read_to_string(container.tailscale_name_file()).ok();
        Ok(name.filter(|name| validate_tailscale_dns(name).is_ok()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interfaces_are_read_from_ip() {
        let json = r#"[
            {"ifname": "lo", "address": "00:00:00:00:00:00",
             "addr_info": [{"local": "127.0.0.1", "prefixlen": 8}]},
            {"ifname": "eth0", "addr_info": []}]"#;
        let interfaces = parse_interfaces(json).unwrap_or_default();
        assert_eq!(interfaces.len(), 2);
        let first = interfaces.first();
        assert_eq!(
            first.map(|i| i.addresses.clone()),
            Some(vec!["127.0.0.1/8".to_owned()])
        );
        assert!(parse_interfaces("{}").is_none());
    }
}
