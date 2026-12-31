//! `HypervisorBackend` running every workload as its own QEMU process.
//!
//! VMs outlive the daemon: a restarted daemon finds them through their pid files and sockets, and
//! recognizes them by the workload UUID on their command line. When run as a systemd service, the
//! unit therefore needs `KillMode=process`.
//!
//! As the trait implies, callers must not run two mutating operations on one `vmid` at a time.

mod export;
mod growth;
mod migration;
mod recovery;
mod snapshot;

use std::collections::{BTreeMap, HashMap};
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::future::join_all;
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tracing::{debug, info, warn};
use uuid::Uuid;
use whiter_core::json::object;
use whiter_core::vm::PCI_SLOTS;
use whiter_core::{
    BoxedDisk, BoxedStream, ContainerUsage, CoreError, CoreResult, CpuControl, DiskBus,
    DiskMoveProgress, DiskMoveStart, DiskSource, DiskSpec, ExportMarks, Firmware, FolderDevice,
    GuestInterface, GuestProvisioning, HostFile, HostPciDevice, HypervisorBackend,
    HypervisorCapabilities, ImportedImage, MachineLayout, MigrationOffer, NicNetwork, NicSpec,
    PciPassthrough, PoolBenchmark, Progress, RescueBootSpec, SharedLink, StackConfig, StopMode,
    StoragePoolStatus, TakenSnapshot, TerminalRequest, TerminalSession, VmConfig, VmDevice,
    Workload, WorkloadKeys, WorkloadKind, WorkloadStatus, validate_iso_name, validate_pool_name,
    validate_workload,
};
use whiter_storage::arrival::state_traces;
use whiter_storage::process::{
    create_private_dir, find_process, io_error, remove_file, run, tail, terminate, wait_for_exit,
    write_private,
};
use whiter_storage::{CopySource, Exporter, Pool, PoolSpec, VolumeState, image, path_text};
use zeroize::Zeroizing;

use crate::command::{self, LaunchPlan, NicBackend, VIRTIO_MEM_ID, VmPaths, node_name, pci_port};
use crate::cpu::CpuGroup;
use crate::pci::PciBus;
use crate::qmp::{QmpClient, QmpError};
use crate::{agent, provision};
use whiter_net::{AllowedBridges, bridge as network};

const START_TIMEOUT: Duration = Duration::from_secs(30);
const KILL_TIMEOUT: Duration = Duration::from_secs(10);
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the file server of a shared folder may take until it waits for QEMU.
const FOLDER_TIMEOUT: Duration = Duration::from_secs(10);
/// Placeholders for removed cards use a little memory while a VM arrives.
const MAX_NATS: usize = 64;
/// How long a guest may take to release a device.
const UNPLUG_TIMEOUT: Duration = Duration::from_secs(15);
const JOB_TIMEOUT: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Unix socket paths are limited to 107 bytes; this leaves room for the longest file name.
const MAX_VM_DIR_LEN: usize = 90;
const JOB_PREFIX: &str = "move.";

/// Host paths and programs used by [`KvmBackend`].
#[derive(Debug, Clone)]
pub struct KvmConfig {
    /// Holds one private directory per VM.
    pub vm_dir: PathBuf,
    /// Images that new disks can be copied from.
    pub image_dir: PathBuf,
    pub iso_dir: PathBuf,
    /// Disk images of other hypervisors.
    pub import_dir: PathBuf,
    pub pools: BTreeMap<String, PoolSpec>,
    /// Host bridges that VMs may be connected to.
    pub bridges: Arc<AllowedBridges>,
    /// Directory with the `OVMF_*_4M*.fd` firmware images.
    pub firmware_dir: PathBuf,
    pub qemu: PathBuf,
    pub qemu_img: PathBuf,
    /// Receives the disks of stopped VMs from other hosts.
    pub qemu_nbd: PathBuf,
    pub swtpm: PathBuf,
    /// Offers shared folders of the host to guests.
    pub virtiofsd: PathBuf,
}

struct Vm {
    paths: VmPaths,
    spec: Mutex<Workload>,
    /// QEMU and the guest agent serve one connection at a time; others would wait unanswered.
    qmp_gate: tokio::sync::Mutex<()>,
    agent_gate: tokio::sync::Mutex<()>,
    serial_gate: Arc<tokio::sync::Mutex<()>>,
    /// Changes with every freeze and thaw, so a delayed thaw knows whether it is still needed.
    freeze_epoch: AtomicU64,
    /// Whether the VM ran when its disks were last held for an export.
    export_is_live: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // No critical section leaves the data half-updated, so poisoning carries no meaning.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Exclusive QMP connection to a running VM.
struct QmpSession<'a> {
    client: QmpClient<UnixStream>,
    _gate: tokio::sync::MutexGuard<'a, ()>,
}

struct MoveJob {
    id: String,
    target_pool: String,
    status: String,
    error: Option<String>,
    done_bytes: u64,
    total_bytes: u64,
}

impl QmpSession<'_> {
    async fn command(&mut self, name: &str, arguments: Value) -> Result<Value, QmpError> {
        self.client.execute(name, Some(arguments)).await
    }

    async fn query(&mut self, name: &str) -> Result<Value, QmpError> {
        self.client.execute(name, None).await
    }

    async fn is_executing(&mut self) -> Result<bool, QmpError> {
        let status = self.query("query-status").await?;
        Ok(status.get("running").and_then(Value::as_bool) == Some(true))
    }

    /// Devices by the hot-plug port they are connected to. Unlike `query-pci` this does not
    /// depend on the guest, whose firmware first has to number the ports.
    async fn occupied_ports(&mut self) -> CoreResult<BTreeMap<String, String>> {
        let mut occupied = BTreeMap::new();
        for port in (0..PCI_SLOTS).map(pci_port) {
            let bus = format!("/machine/peripheral/{port}/{port}");
            let path = object([("path", Value::from(bus.as_str()))]);
            let entries = self.command("qom-list", path).await?;
            let mut names = entries
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| entry.get("name")?.as_str());
            let Some(child) = names.find(|name| name.starts_with("child[")) else {
                continue;
            };
            let property = object([
                ("path", Value::from(bus.as_str())),
                ("property", Value::from(child)),
            ]);
            let device = self.command("qom-get", property).await?;
            let device = device.as_str().and_then(|path| path.rsplit('/').next());
            occupied.insert(port, device.unwrap_or_default().to_owned());
        }
        Ok(occupied)
    }

    /// First hot-plug port without a device.
    async fn free_port(&mut self) -> CoreResult<String> {
        let occupied = self.occupied_ports().await?;
        (0..PCI_SLOTS)
            .map(pci_port)
            .find(|port| !occupied.contains_key(port))
            .ok_or_else(|| CoreError::Conflict("the VM has no free PCI slot".to_owned()))
    }

    /// Unplugs a device and waits until the guest has let go of it. A device that is already gone
    /// counts as success, so an unplug that timed out can be repeated.
    async fn unplug(&mut self, device_id: &str) -> CoreResult<()> {
        let id = object([("id", Value::from(device_id))]);
        match self.command("device_del", id).await {
            Err(QmpError::Rejected { description, .. }) if description.contains("not found") => {
                return Ok(());
            }
            // Repeating the request while the guest is still busy with the first one.
            Err(QmpError::Rejected { description, .. }) if description.contains("unplug") => {}
            other => {
                other?;
            }
        }
        let deleted = self
            .client
            .wait_event("DEVICE_DELETED", UNPLUG_TIMEOUT, |data| {
                data.get("device").and_then(Value::as_str) == Some(device_id)
            })
            .await;
        match deleted {
            Err(QmpError::Timeout) => Err(CoreError::Conflict(format!(
                "the guest has not released {device_id} yet, try again"
            ))),
            other => Ok(other.map(|_| ())?),
        }
    }

    /// Node currently backing a disk. During a move this can be an internal filter node.
    async fn attached_node(&mut self, disk_id: &str) -> CoreResult<Option<String>> {
        let blocks = self.query("query-block").await?;
        Ok(blocks
            .as_array()
            .into_iter()
            .flatten()
            .find(|block| block.get("qdev").and_then(Value::as_str) == Some(disk_id))
            .and_then(|block| block.pointer("/inserted/node-name")?.as_str())
            .map(str::to_owned))
    }

    /// The mirror job of a disk. Its id names the destination, so it survives daemon restarts.
    async fn move_job(&mut self, disk_id: &str) -> CoreResult<Option<MoveJob>> {
        let jobs = self.query("query-jobs").await?;
        let prefix = format!("{JOB_PREFIX}{disk_id}.");
        Ok(jobs.as_array().into_iter().flatten().find_map(|job| {
            let id = job.get("id")?.as_str()?;
            let number = |key: &str| job.get(key).and_then(Value::as_u64).unwrap_or(0);
            Some(MoveJob {
                id: id.to_owned(),
                target_pool: id.strip_prefix(&prefix)?.to_owned(),
                status: job.get("status")?.as_str()?.to_owned(),
                error: job.get("error").and_then(Value::as_str).map(str::to_owned),
                done_bytes: number("current-progress"),
                total_bytes: number("total-progress"),
            })
        }))
    }

    /// Waits for a job to end, removes it, and returns its error, if any.
    async fn conclude_move(&mut self, disk_id: &str) -> CoreResult<Option<String>> {
        let deadline = Instant::now() + JOB_TIMEOUT;
        loop {
            let Some(job) = self.move_job(disk_id).await? else {
                return Err(CoreError::Hypervisor(format!(
                    "the move of {disk_id} disappeared"
                )));
            };
            if job.status == "concluded" {
                let id = object([("id", Value::from(job.id))]);
                self.command("job-dismiss", id).await?;
                return Ok(job.error);
            }
            if Instant::now() >= deadline {
                return Err(CoreError::Hypervisor(format!(
                    "the move of {disk_id} did not end"
                )));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Cancels a running move, if there is one, without touching any image.
    async fn abort_move(&mut self, disk_id: &str) -> CoreResult<()> {
        let Some(job) = self.move_job(disk_id).await? else {
            return Ok(());
        };
        if job.status != "concluded" {
            let arguments = object([
                ("device", Value::from(job.id)),
                ("force", Value::from(true)),
            ]);
            match self.command("block-job-cancel", arguments).await {
                // It may have ended by itself in the meantime.
                Ok(_) | Err(QmpError::Rejected { .. }) => {}
                Err(err) => return Err(err.into()),
            }
        }
        self.conclude_move(disk_id).await.map(|_| ())
    }

    async fn remove_node(&mut self, node: &str) -> Result<(), QmpError> {
        let arguments = object([("node-name", Value::from(node))]);
        match self.command("blockdev-del", arguments).await {
            Err(QmpError::Rejected { description, .. }) if description.contains("find") => Ok(()),
            other => other.map(|_| ()),
        }
    }
}

impl Vm {
    fn new(vm_dir: &Path, spec: &Workload) -> Self {
        Self {
            paths: paths_of(vm_dir, spec.vmid, spec.id),
            spec: Mutex::new(spec.clone()),
            qmp_gate: tokio::sync::Mutex::new(()),
            agent_gate: tokio::sync::Mutex::new(()),
            serial_gate: Arc::default(),
            freeze_epoch: AtomicU64::new(0),
            export_is_live: AtomicBool::new(false),
        }
    }

    fn spec(&self) -> Workload {
        lock(&self.spec).clone()
    }

    fn update(&self, change: impl FnOnce(&mut VmConfig)) {
        change(lock(&self.spec).vm.get_or_insert_default());
    }

    fn uuid(&self) -> String {
        lock(&self.spec).id.to_string()
    }

    fn is_running(&self) -> bool {
        find_process(&self.paths.pid_file(), &self.uuid()).is_some()
    }

    fn is_isolated(&self) -> bool {
        self.paths.isolation_marker().exists()
    }

    fn ensure_not_isolated(&self) -> CoreResult<()> {
        if self.is_isolated() {
            return Err(CoreError::Conflict("the workload is isolated".to_owned()));
        }
        Ok(())
    }

    fn ensure_not_template(&self) -> CoreResult<()> {
        if self.spec().vm_config().template {
            return Err(CoreError::Conflict(
                "the workload is a template, which can only be cloned".to_owned(),
            ));
        }
        Ok(())
    }

    fn ensure_stopped(&self) -> CoreResult<()> {
        self.ensure_not_isolated()?;
        if self.is_running() {
            return Err(CoreError::Conflict(
                "the workload has to be stopped".to_owned(),
            ));
        }
        Ok(())
    }

    fn ensure_running(&self) -> CoreResult<()> {
        if self.is_running() {
            return Ok(());
        }
        Err(CoreError::Conflict(
            "the workload is not running".to_owned(),
        ))
    }

    async fn qmp(&self) -> CoreResult<QmpSession<'_>> {
        self.qmp_within(STATUS_TIMEOUT).await
    }

    async fn qmp_within(&self, timeout: Duration) -> CoreResult<QmpSession<'_>> {
        let gate = self.qmp_gate.lock().await;
        let connect = async {
            let stream = UnixStream::connect(self.paths.qmp_socket()).await?;
            QmpClient::handshake(stream).await
        };
        let client = tokio::time::timeout(timeout, connect)
            .await
            .map_err(|_| QmpError::Timeout)??;
        Ok(QmpSession {
            client,
            _gate: gate,
        })
    }

    async fn agent(&self, command: &str, timeout: Duration) -> CoreResult<Value> {
        self.ensure_running()?;
        let _gate = self.agent_gate.lock().await;
        agent::execute(&self.paths.agent_socket(), command, timeout).await
    }

    async fn thaw(&self) -> CoreResult<u32> {
        let thawed = agent::count(&self.agent("guest-fsfreeze-thaw", agent::FREEZE).await?)?;
        self.freeze_epoch.fetch_add(1, Ordering::SeqCst);
        Ok(thawed)
    }

    fn taps(&self) -> Vec<String> {
        let spec = lock(&self.spec);
        let nics = spec.vm.iter().flat_map(|vm| &vm.nics);
        nics.filter(|nic| matches!(nic.network, NicNetwork::Bridge { .. }))
            .map(|nic| network::port_name(spec.vmid, &nic.id))
            .collect()
    }

    /// See [`MachineLayout::nats`].
    fn known_nats(&self) -> CoreResult<Vec<String>> {
        let path = self.paths.nats();
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(text.lines().map(str::to_owned).collect()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(nats_of(&self.spec().vm_config())),
            Err(err) => Err(io_error("read", &path)(err)),
        }
    }

    fn note_nats(&self, nats: &[String]) -> CoreResult<()> {
        let text: String = nats.iter().map(|id| format!("{id}\n")).collect();
        write_private(&self.paths.nats(), text.as_bytes())
    }

    /// Follows how QEMU numbers the cards: a new one comes after the last one it has.
    fn change_nats(&self, added: Option<&str>, removed: Option<&str>) -> CoreResult<()> {
        let mut nats = self.known_nats()?;
        for id in &mut nats {
            if Some(id.as_str()) == removed {
                id.clear();
            }
        }
        while nats.last().is_some_and(String::is_empty) {
            nats.pop();
        }
        nats.extend(added.map(str::to_owned));
        self.note_nats(&nats)
    }

    /// Removes what a finished QEMU process leaves behind on the host.
    async fn clean_up_runtime(&self) -> CoreResult<()> {
        let state = self.paths.tpm_state();
        let argument = tpm_state_argument(&state)?;
        // Ends by itself with the VM, unless QEMU never connected to it.
        terminate(&self.paths.tpm_pid(), &argument, KILL_TIMEOUT).await?;
        for folder in self.spec().vm_config().folders {
            // Ends by itself with the VM, unless QEMU never connected to it.
            let socket = self.paths.folder_socket(&folder.id);
            let pid = self.paths.folder_pid(&folder.id);
            terminate(&pid, path_text(&socket)?, KILL_TIMEOUT).await?;
            remove_file(&socket)?;
            remove_file(&pid)?;
        }
        for tap in self.taps() {
            network::remove_port(&tap).await?;
        }
        for path in [
            self.paths.qmp_socket(),
            self.paths.agent_socket(),
            self.paths.serial_socket(),
            self.paths.vnc_socket(),
            self.paths.tpm_socket(),
            self.paths.tpm_pid(),
            self.paths.pid_file(),
            self.paths.incoming_memory(),
            self.paths.incoming_disks(),
            self.paths.export_socket(),
            self.paths.nats(),
            self.paths.pause_marker(),
        ] {
            remove_file(&path)?;
        }
        for disk in self.spec().vm_config().disks {
            Exporter::new(&self.paths.dir, &disk.id).end().await?;
            remove_file(&self.paths.scratch(&disk.id))?;
        }
        let spec = self.spec();
        for pci in &spec.vm_config().pci_devices {
            if let Some(slice) = pci.slice_id(spec.id)
                && let Err(err) = PciBus::default().remove_slice(&pci.address, slice)
            {
                warn!(vmid = spec.vmid, error = %err, "a slice of a shared device stays behind");
            }
        }
        CpuGroup::new(spec.vmid).remove();
        Ok(())
    }

    async fn power_off(&self) -> CoreResult<()> {
        // `quit` flushes disk caches, which SIGKILL would skip.
        if let Ok(mut qmp) = self.qmp().await {
            let _ = qmp.query("quit").await;
        }
        let (pid_file, uuid) = (self.paths.pid_file(), self.uuid());
        if !wait_for_exit(&pid_file, &uuid, KILL_TIMEOUT).await {
            warn!(%uuid, "QEMU did not quit, killing it");
            terminate(&pid_file, &uuid, KILL_TIMEOUT).await?;
        }
        self.clean_up_runtime().await
    }

    async fn power_down(&self, timeout: Duration) -> CoreResult<()> {
        {
            let mut qmp = self.qmp().await?;
            if !qmp.is_executing().await? {
                return Err(CoreError::Conflict(
                    "the workload is paused and cannot shut down, use force".to_owned(),
                ));
            }
            qmp.query("system_powerdown").await?;
        }
        if !wait_for_exit(&self.paths.pid_file(), &self.uuid(), timeout).await {
            return Err(CoreError::Conflict(format!(
                "the guest did not shut down within {} seconds, use force",
                timeout.as_secs()
            )));
        }
        self.clean_up_runtime().await
    }
}

/// Puts the QEMU process into the cgroup of its VM. A VM without settings of its own also starts
/// on a host where that fails.
fn place(spec: &Workload, pid: Option<u32>) -> CoreResult<()> {
    let Some(pid) = pid else {
        return Ok(());
    };
    match CpuGroup::new(spec.vmid).adopt(pid, &spec.cpu_control) {
        Err(err) if spec.cpu_control.is_default() => {
            warn!(vmid = spec.vmid, error = %err, "the VM has no cgroup of its own");
            Ok(())
        }
        other => other,
    }
}

fn paths_of(vm_dir: &Path, vmid: u32, id: Uuid) -> VmPaths {
    VmPaths {
        dir: vm_dir.join(format!("{vmid}-{id}")),
    }
}

fn tpm_state_argument(state: &Path) -> CoreResult<String> {
    Ok(format!("dir={},mode=0600", path_text(state)?))
}

async fn connect_console(socket: &Path, held: impl Send + 'static) -> CoreResult<TerminalSession> {
    let stream = UnixStream::connect(socket).await;
    let stream = stream.map_err(io_error("connect to", socket))?;
    Ok(TerminalSession::over(Box::pin(stream), held))
}

/// Runs workloads on Linux KVM through QEMU.
pub struct KvmBackend {
    config: KvmConfig,
    pools: BTreeMap<String, Pool>,
    keys: Arc<dyn WorkloadKeys>,
    pci: PciBus,
    vms: Mutex<HashMap<u32, Arc<Vm>>>,
    supports_vtpm: bool,
    supports_media: bool,
}

/// Distributions can leave both out of QEMU.
async fn supports_media(qemu: &Path) -> bool {
    let knows = async |list: &str, names: &[&str]| {
        let known = run(qemu, &[list, "help"], None).await.unwrap_or_default();
        names.iter().all(|name| known.contains(name))
    };
    knows("-chardev", &["qemu-vdagent"]).await
        && knows("-device", &["\"ich9-intel-hda\"", "\"hda-output\""]).await
}

impl KvmBackend {
    /// Checks that KVM and QEMU are usable and creates missing directories.
    pub async fn new(config: KvmConfig, keys: Arc<dyn WorkloadKeys>) -> CoreResult<Self> {
        std::fs::File::options()
            .read(true)
            .write(true)
            .open("/dev/kvm")
            .map_err(io_error("open", Path::new("/dev/kvm")))?;
        let version = run(&config.qemu, &["--version"], None).await?;
        run(&config.qemu_img, &["--version"], None).await?;
        let supports_vtpm = run(&config.swtpm, &["--version"], None).await.is_ok();
        if !supports_vtpm {
            warn!("swtpm is not available, shielded workloads cannot be used");
        }
        let supports_media = supports_media(&config.qemu).await;
        if !supports_media {
            warn!("this QEMU has no sound or no clipboard for screens, VMs start without them");
        }
        if config.pools.is_empty() {
            return Err(CoreError::Validation(
                "at least one storage pool is required".to_owned(),
            ));
        }
        let pool_dirs = config.pools.values().filter_map(|pool| match pool {
            PoolSpec::Directory(path) | PoolSpec::SharedDirectory(path) => Some(path),
            _ => None,
        });
        let library = [&config.image_dir, &config.iso_dir, &config.import_dir];
        for dir in library.into_iter().chain([&config.vm_dir]).chain(pool_dirs) {
            // swtpm has no way to escape a comma in its options.
            if !dir.is_absolute() || path_text(dir)?.contains(',') {
                return Err(CoreError::Validation(format!(
                    "{} must be an absolute path without commas",
                    dir.display()
                )));
            }
            create_private_dir(dir)?;
        }
        let longest_vm_dir = config.vm_dir.join(format!("999999999-{}", Uuid::nil()));
        if longest_vm_dir.as_os_str().len() > MAX_VM_DIR_LEN {
            return Err(CoreError::Validation(format!(
                "{} is too long for the sockets inside it",
                config.vm_dir.display()
            )));
        }
        let mut pools = BTreeMap::new();
        for (name, spec) in &config.pools {
            validate_pool_name(name)?;
            let pool = Pool::open(name, spec, &config.qemu_img).await?;
            pools.insert(name.clone(), pool);
        }
        info!(
            qemu = version.lines().next().unwrap_or_default(),
            supports_vtpm, "KVM hypervisor ready"
        );
        Ok(Self {
            config,
            pools,
            keys,
            pci: PciBus::default(),
            vms: Mutex::new(HashMap::new()),
            supports_vtpm,
            supports_media,
        })
    }

    fn find(&self, vmid: u32) -> Option<Arc<Vm>> {
        lock(&self.vms).get(&vmid).cloned()
    }

    fn vm(&self, vmid: u32, workload_id: Uuid) -> CoreResult<Arc<Vm>> {
        let vm = self.find(vmid).ok_or_else(|| {
            CoreError::NotFound(format!("workload {vmid} is not defined on the hypervisor"))
        })?;
        ensure_same_workload(vmid, &vm, workload_id)?;
        Ok(vm)
    }

    fn pool(&self, name: &str) -> CoreResult<&Pool> {
        self.pools
            .get(name)
            .ok_or_else(|| CoreError::Validation(format!("storage pool '{name}' does not exist")))
    }

    /// Node of a disk with the content it has in `pool`.
    fn disk_node(&self, spec: &Workload, disk: &DiskSpec, pool: &str) -> CoreResult<Value> {
        let volume = self.pool(pool)?.volume(&volume_name(spec, &disk.id));
        let node = node_name(&disk.id, pool);
        volume.blockdev(&node, disk.size_gib, spec.encrypts_disks())
    }

    fn iso(&self, name: &str) -> CoreResult<PathBuf> {
        validate_iso_name(name)?;
        image::resolve(&self.config.iso_dir, name).map_err(as_validation)
    }

    /// Checks the parts of a definition that depend on this host.
    fn check_host_support(&self, workload: &Workload) -> CoreResult<()> {
        if workload.shielded_vtpm && !self.supports_vtpm {
            return Err(CoreError::Validation(
                "shielded workloads need swtpm, which is not installed on this host".to_owned(),
            ));
        }
        for device in workload.vm_config().devices() {
            self.check_device(&device)?;
        }
        Ok(())
    }

    fn check_device(&self, device: &VmDevice) -> CoreResult<()> {
        match device {
            VmDevice::Disk(disk) => self.pool(&disk.pool).map(|_| ()),
            VmDevice::Nic(NicSpec {
                network: NicNetwork::Bridge { bridge, .. },
                ..
            }) if !self.config.bridges.contains(bridge) => Err(CoreError::Validation(format!(
                "bridge '{bridge}' is not available to workloads"
            ))),
            VmDevice::Pci(pci) => {
                let device = self.pci.device(&pci.address)?;
                match &pci.vgpu {
                    Some(kind) if !device.vgpu_kinds.iter().any(|found| found.id == *kind) => {
                        Err(CoreError::Validation(format!(
                            "{} cannot be shared as {kind}",
                            pci.address
                        )))
                    }
                    _ => Ok(()),
                }
            }
            VmDevice::Folder(_) if !self.config.virtiofsd.is_file() => Err(CoreError::Validation(
                "shared folders need virtiofsd, which is not installed on this host".to_owned(),
            )),
            VmDevice::Nic(_) | VmDevice::Usb(_) | VmDevice::Folder(_) => Ok(()),
        }
    }

    /// Loads or creates the key, which costs an Argon2 run.
    async fn key(&self, workload_id: Uuid, create: bool) -> CoreResult<Zeroizing<String>> {
        let keys = Arc::clone(&self.keys);
        tokio::task::spawn_blocking(move || {
            if create {
                keys.create_workload_key(workload_id)
            } else {
                keys.workload_key(workload_id)
            }
        })
        .await
        .map_err(|err| CoreError::Hypervisor(format!("key task failed: {err}")))?
    }

    /// Key for the disks of an existing workload, if they are encrypted.
    async fn disk_key(&self, spec: &Workload) -> CoreResult<Option<Zeroizing<String>>> {
        if !spec.encrypts_disks() {
            return Ok(None);
        }
        self.key(spec.id, false).await.map(Some)
    }

    async fn create_disk(
        &self,
        workload: &Workload,
        disk: &DiskSpec,
        key: Option<&str>,
    ) -> CoreResult<()> {
        let pool = self.pool(&disk.pool)?;
        let name = volume_name(workload, &disk.id);
        let source = match &disk.source {
            None => None,
            Some(DiskSource::Image { name }) => {
                let dir = &self.config.image_dir;
                let path = image::resolve(dir, name).map_err(as_validation)?;
                let library_image = ImportedImage {
                    file: name.clone(),
                    format: image::inspect(&path, None)?.format,
                    range: None,
                };
                Some(image::node(dir, &library_image)?)
            }
            Some(DiskSource::Import(imported)) => {
                Some(image::node(&self.config.import_dir, imported).map_err(as_validation)?)
            }
            Some(DiskSource::Clone {
                vmid,
                workload_id,
                disk_id,
                linked,
                snapshot,
                ..
            }) => {
                let base = self.clone_source(*vmid, *workload_id, snapshot.is_none())?;
                let base_disk = find_disk(&base, disk_id).ok_or_else(|| {
                    CoreError::NotFound(format!("workload {vmid} has no disk {disk_id}"))
                })?;
                if *linked {
                    let possible = base.vm_config().template
                        && base_disk.pool == disk.pool
                        && base_disk.size_gib == disk.size_gib
                        && key.is_none();
                    if !possible {
                        return Err(CoreError::Validation(
                            "linked clones need an unencrypted disk with the size and storage \
                             pool of the template"
                                .to_owned(),
                        ));
                    }
                    let base = volume_name(&base, disk_id);
                    return pool.create_linked(&base, &name).await;
                }
                let source = CopySource {
                    pool: self.pool(&base_disk.pool)?,
                    name: &volume_name(&base, disk_id),
                    snapshot: snapshot.as_deref(),
                };
                return pool.create_copy(&name, disk.size_gib, source, key).await;
            }
        };
        pool.create(&name, disk.size_gib, source.as_ref(), key)
            .await
    }

    /// A workload whose disks can be copied. Their snapshots also can while it runs.
    fn clone_source(&self, vmid: u32, workload_id: Uuid, is_stopped: bool) -> CoreResult<Workload> {
        let vm = self.vm(vmid, workload_id)?;
        if is_stopped {
            vm.ensure_stopped()?;
        }
        let spec = vm.spec();
        if spec.encrypts_disks() {
            return Err(CoreError::Conflict(
                "workloads with encrypted disks cannot be cloned".to_owned(),
            ));
        }
        Ok(spec)
    }

    /// Clones of a guest boot like the original, whose firmware remembers the boot loader.
    fn copy_firmware_variables(&self, vm: &Vm, spec: &Workload) -> CoreResult<()> {
        let sources = spec.vm_config().disks.into_iter().map(|disk| disk.source);
        let Some(DiskSource::Clone {
            vmid, workload_id, ..
        }) = sources.flatten().next()
        else {
            return Ok(());
        };
        let source = self.vm(vmid, workload_id)?;
        let variables = source.paths.firmware_vars();
        if source.spec().firmware() != spec.firmware() || !variables.exists() {
            return Ok(());
        }
        let content = std::fs::read(&variables).map_err(io_error("read", &variables))?;
        write_private(&vm.paths.firmware_vars(), &content)
    }

    /// Fails if other workloads share blocks with the disks of this one.
    fn ensure_no_linked_clones(&self, workload_id: Uuid) -> CoreResult<()> {
        let mut clones: Vec<u32> = lock(&self.vms)
            .values()
            .map(|vm| vm.spec())
            .filter(|spec| {
                let mut disks = spec.vm.iter().flat_map(|vm| &vm.disks);
                disks.any(|disk| disk.is_linked_to(workload_id, None))
            })
            .map(|spec| spec.vmid)
            .collect();
        if clones.is_empty() {
            return Ok(());
        }
        clones.sort_unstable();
        Err(CoreError::Conflict(format!(
            "linked clones still depend on this template: {clones:?}"
        )))
    }

    /// Firmware image to run and template for the VM's variables.
    fn firmware(&self, workload: &Workload) -> CoreResult<Option<(PathBuf, PathBuf)>> {
        let suffix = match workload.firmware() {
            Firmware::Bios => return Ok(None),
            Firmware::Uefi => "",
            // Variables with the Microsoft keys enrolled.
            Firmware::UefiSecureBoot => ".ms",
        };
        let file = |kind: &str| {
            let path = self
                .config
                .firmware_dir
                .join(format!("OVMF_{kind}_4M{suffix}.fd"));
            if path.is_file() {
                Ok(path)
            } else {
                Err(CoreError::Validation(format!(
                    "firmware {} is not installed",
                    path.display()
                )))
            }
        };
        Ok(Some((file("CODE")?, file("VARS")?)))
    }

    async fn prepare_nic(&self, vmid: u32, nic: &NicSpec) -> CoreResult<NicBackend> {
        match &nic.network {
            NicNetwork::User | NicNetwork::Isolated => Ok(NicBackend::User),
            NicNetwork::Bridge { bridge, vlan } => {
                let interface = network::port_name(vmid, &nic.id);
                network::create_tap(&interface, bridge, *vlan).await?;
                Ok(NicBackend::Tap {
                    interface,
                    mtu: network::unusual_mtu(bridge),
                    vhost: Path::new("/dev/vhost-net").exists(),
                })
            }
        }
    }

    async fn launch(&self, vm: &Vm, rescue_iso: Option<PathBuf>) -> CoreResult<()> {
        vm.ensure_not_isolated()?;
        vm.ensure_not_template()?;
        if vm.is_running() {
            return Err(CoreError::Conflict(
                "the workload is already running".to_owned(),
            ));
        }
        vm.clean_up_runtime().await?;
        self.settle_disks(vm).await?;
        let result = self.try_launch(vm, rescue_iso, None).await;
        if result.is_err() {
            // The first error is the interesting one.
            if let Err(err) = vm.clean_up_runtime().await {
                warn!(error = %err, "failed to clean up after a failed start");
            }
        }
        result
    }

    /// `incoming` is the hardware of the other host if the guest arrives from there.
    async fn try_launch(
        &self,
        vm: &Vm,
        rescue_iso: Option<PathBuf>,
        incoming: Option<&MachineLayout>,
    ) -> CoreResult<()> {
        let spec = vm.spec();
        let hardware = spec.vm_config();
        self.check_host_support(&spec)?;
        let mut plan = LaunchPlan {
            rescue_iso,
            key_on_stdin: spec.encrypts_disks(),
            has_media: incoming.map_or(self.supports_media, |layout| layout.has_media),
            incoming: incoming.cloned(),
            ..LaunchPlan::default()
        };
        if let Some((code, template)) = self.firmware(&spec)? {
            if !vm.paths.firmware_vars().exists() {
                let variables = std::fs::read(&template).map_err(io_error("read", &template))?;
                write_private(&vm.paths.firmware_vars(), &variables)?;
            }
            plan.firmware_code = Some(code);
        }
        for disk in &hardware.disks {
            let state = self
                .pool(&disk.pool)?
                .state(&volume_name(&spec, &disk.id))
                .await?;
            let is_usable = match incoming {
                // Still to be filled.
                Some(_) => state != VolumeState::Missing,
                None => state == VolumeState::Complete,
            };
            if !is_usable {
                return Err(CoreError::Conflict(format!(
                    "{} is missing from storage pool '{}'",
                    disk.id, disk.pool
                )));
            }
            let node = self.disk_node(&spec, disk, &disk.pool)?;
            plan.disks.push((disk.clone(), node));
        }
        plan.install_iso = hardware
            .install_iso
            .as_deref()
            .map(|name| self.iso(name))
            .transpose()?;
        plan.driver_iso = hardware
            .driver_iso
            .as_deref()
            .map(|name| self.iso(name))
            .transpose()?;
        plan.seed_image = Some(vm.paths.seed_image()).filter(|path| path.is_file());
        let whole = hardware.pci_devices.iter().filter(|pci| pci.vgpu.is_none());
        let addresses: Vec<&str> = whole.map(|pci| pci.address.as_str()).collect();
        for address in &addresses {
            self.pci.prepare(address, &addresses)?;
        }
        for pci in &hardware.pci_devices {
            self.prepare_slice(spec.id, pci)?;
        }
        let key = if spec.encrypts_disks() || spec.shielded_vtpm {
            Some(self.key(spec.id, false).await?)
        } else {
            None
        };
        for nic in &hardware.nics {
            let backend = self.prepare_nic(spec.vmid, nic).await?;
            plan.nics.push((nic.clone(), Some(backend)));
        }
        let nats = nats_of(&hardware);
        plan.nats = match incoming {
            Some(layout) => checked_nats(&layout.nats, nats)?,
            None => nats,
        };
        vm.note_nats(&plan.nats)?;
        if let Some(key) = key.as_ref().filter(|_| spec.shielded_vtpm) {
            self.start_tpm(vm, key).await?;
        }
        for folder in &hardware.folders {
            self.start_folder(vm, folder).await?;
        }
        let args = command::qemu_arguments(&spec, &plan, &vm.paths)?;
        let key = key.as_ref().filter(|_| plan.key_on_stdin);
        let mut child = self
            .spawn_qemu(vm, &args, key.map(|key| key.as_str()))
            .await?;
        if let Err(err) = wait_until_ready(vm, &mut child).await {
            let _ = child.kill().await;
            return Err(err);
        }
        if let Err(err) = place(&spec, child.id()) {
            let _ = child.kill().await;
            return Err(err);
        }
        // Reaps the process when it ends, so that it does not linger as a zombie.
        tokio::spawn(async move { child.wait().await });
        Ok(())
    }

    /// Starts the TPM emulator, whose state is encrypted with the workload key.
    async fn start_tpm(&self, vm: &Vm, key: &str) -> CoreResult<()> {
        let state = vm.paths.tpm_state();
        create_private_dir(&state)?;
        let state = tpm_state_argument(&state)?;
        let (socket, pid) = (vm.paths.tpm_socket(), vm.paths.tpm_pid());
        let control = format!("type=unixio,path={},mode=0600", path_text(&socket)?);
        let pid = format!("file={}", path_text(&pid)?);
        let args = [
            "socket",
            "--tpm2",
            "--tpmstate",
            &state,
            "--ctrl",
            &control,
            "--key",
            "fd=0,mode=aes-256-cbc,format=hex",
            "--pid",
            &pid,
            "--terminate",
            "--daemon",
        ];
        run(&self.config.swtpm, &args, Some(key)).await.map(|_| ())
    }

    /// Starts the file server of a shared folder, which QEMU connects to when it starts.
    async fn start_folder(&self, vm: &Vm, folder: &FolderDevice) -> CoreResult<()> {
        if !folder.path.is_dir() {
            return Err(CoreError::Conflict(format!(
                "the shared folder {} is not there: {}",
                folder.share,
                folder.path.display()
            )));
        }
        let args = command::folder_server_arguments(folder, &vm.paths)?;
        let (socket, log_path) = (
            vm.paths.folder_socket(&folder.id),
            vm.paths.folder_log(&folder.id),
        );
        write_private(&log_path, b"")?;
        let log = std::fs::File::options()
            .append(true)
            .open(&log_path)
            .map_err(io_error("open", &log_path))?;
        let log_copy = log.try_clone().map_err(io_error("open", &log_path))?;
        let program = self.config.virtiofsd.display();
        let mut child = Command::new(&self.config.virtiofsd)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(log_copy)
            // Like QEMU, it outlives the daemon.
            .process_group(0)
            .spawn()
            .map_err(|err| CoreError::Hypervisor(format!("failed to start {program}: {err}")))?;
        if let Some(pid) = child.id() {
            write_private(&vm.paths.folder_pid(&folder.id), pid.to_string().as_bytes())?;
        }
        let deadline = Instant::now() + FOLDER_TIMEOUT;
        let failure = loop {
            let exited = child.try_wait().map_err(|err| {
                CoreError::Hypervisor(format!("failed to watch {program}: {err}"))
            })?;
            if let Some(status) = exited {
                break format!("ended at once ({status})");
            }
            if socket.exists() {
                // Reaps the process when it ends, so that it does not linger as a zombie.
                tokio::spawn(async move { child.wait().await });
                return Ok(());
            }
            if Instant::now() >= deadline {
                let _ = child.kill().await;
                break "did not become ready in time".to_owned();
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        let log = std::fs::read(&log_path).unwrap_or_default();
        Err(CoreError::Unavailable(format!(
            "the file server of the shared folder {} {failure}: {}",
            folder.share,
            tail(&String::from_utf8_lossy(&log))
        )))
    }

    async fn spawn_qemu(&self, vm: &Vm, args: &[String], key: Option<&str>) -> CoreResult<Child> {
        let log_path = vm.paths.log_file();
        write_private(&log_path, b"")?;
        let log = std::fs::File::options()
            .append(true)
            .open(&log_path)
            .map_err(io_error("open", &log_path))?;
        let log_copy = log.try_clone().map_err(io_error("open", &log_path))?;
        let program = self.config.qemu.display();
        let mut child = Command::new(&self.config.qemu)
            .args(args)
            .stdin(if key.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(log)
            .stderr(log_copy)
            // Its own group, so that a Ctrl-C meant for the daemon does not reach the VMs.
            .process_group(0)
            .spawn()
            .map_err(|err| CoreError::Hypervisor(format!("failed to start {program}: {err}")))?;
        if let (Some(key), Some(mut stdin)) = (key, child.stdin.take()) {
            // If QEMU has already given up, its log explains why better than this error would.
            let _ = stdin.write_all(key.as_bytes()).await;
        }
        Ok(child)
    }

    /// Finds out which volume of a disk is the real one after an interrupted move, deletes the
    /// others, and corrects the pool in the definition.
    ///
    /// The pool in the definition can be outdated, so it only decides between volumes that are
    /// both complete. If none is complete nothing is deleted, because one may be the only copy.
    async fn settle_disk(&self, vm: &Vm, disk_id: &str) -> CoreResult<()> {
        let spec = vm.spec();
        let Some(disk) = find_disk(&spec, disk_id) else {
            return Ok(());
        };
        let name = volume_name(&spec, disk_id);
        let mut others = Vec::new();
        let mut complete = Vec::new();
        for (pool_name, pool) in &self.pools {
            match pool.state(&name).await {
                Ok(VolumeState::Missing) => continue,
                Ok(VolumeState::Incomplete) => {}
                Ok(VolumeState::Complete) => complete.push(pool_name),
                Err(err) if *pool_name == disk.pool => return Err(err),
                // Whatever is there can be removed another time.
                Err(err) => {
                    warn!(pool = %pool_name, error = %err, "storage pool is not available");
                    continue;
                }
            }
            others.push((pool_name, pool));
        }
        let actual = if vm.is_running() {
            let mut qmp = vm.qmp().await?;
            qmp.abort_move(disk_id).await?;
            let node = qmp.attached_node(disk_id).await?.unwrap_or_default();
            // Without a doubt about what QEMU is using, or not at all.
            let mut pools = self.pools.keys();
            let Some(pool) = pools.find(|pool| node_name(disk_id, pool) == node) else {
                warn!(disk_id, node, "cannot tell which volume is in use");
                return Ok(());
            };
            for other in self.pools.keys().filter(|other| *other != pool) {
                qmp.remove_node(&node_name(disk_id, other)).await?;
            }
            pool
        } else {
            let preferred = complete.iter().find(|pool| ***pool == disk.pool);
            match preferred.or(complete.first()) {
                Some(pool) => *pool,
                None => return Ok(()),
            }
        };
        if !complete.contains(&actual) {
            self.pool(actual)?.set_complete(&name, true).await?;
        }
        for (_, other) in others.iter().filter(|(other, _)| *other != actual) {
            other.delete(&name).await?;
        }
        if *actual != disk.pool {
            info!(disk_id, pool = %actual, "adopting the actual location of a disk");
            set_disk_pool(vm, disk_id, actual);
        }
        Ok(())
    }

    async fn settle_disks(&self, vm: &Vm) -> CoreResult<()> {
        for disk in vm.spec().vm_config().disks {
            self.settle_disk(vm, &disk.id).await?;
        }
        Ok(())
    }

    /// Takes over a VM from an earlier daemon, which may have died at any point.
    async fn recover(&self, vm: &Arc<Vm>) -> CoreResult<()> {
        self.end_pause(vm).await?;
        self.interrupt_export(vm).await;
        // An interrupted migration still uses the disks. It is called off next.
        if vm.spec().migration.is_none() || !vm.is_running() {
            self.settle_disks(vm).await?;
        }
        if vm.is_running() {
            // Nobody else would lift a freeze begun by the previous daemon.
            let vm = Arc::clone(vm);
            tokio::spawn(async move {
                let status = vm.agent("guest-fsfreeze-status", agent::FAST).await;
                if status.is_ok_and(|status| status == "frozen") {
                    warn!("thawing a guest left frozen by the previous daemon");
                    let _ = vm.thaw().await;
                }
            });
        }
        Ok(())
    }

    /// Makes the reader of an export fail, because the disks are needed for something else.
    async fn interrupt_export(&self, vm: &Vm) {
        if let Err(err) = self.stop_export(vm).await {
            debug!(error = %err, "an interrupted export was not complete");
        }
    }

    async fn attach_live(&self, vm: &Vm, spec: &Workload, device: &VmDevice) -> CoreResult<()> {
        let mut qmp = vm.qmp().await?;
        match device {
            VmDevice::Disk(disk) => {
                let node = node_name(&disk.id, &disk.pool);
                let blockdev = self.disk_node(spec, disk, &disk.pool)?;
                qmp.command("blockdev-add", blockdev).await?;
                if let Err(err) = qmp.command("device_add", command::disk_device(disk)).await {
                    let _ = qmp.remove_node(&node).await;
                    return Err(err.into());
                }
            }
            VmDevice::Nic(nic) => {
                let port = qmp.free_port().await?;
                let backend = self.prepare_nic(spec.vmid, nic).await?;
                let result = async {
                    qmp.command("netdev_add", command::nic_backend(nic, &backend))
                        .await?;
                    qmp.command("device_add", command::nic_device(nic, &backend, &port))
                        .await
                }
                .await;
                if let Err(err) = result {
                    self.release_nic(&mut qmp, spec.vmid, nic).await?;
                    return Err(err.into());
                }
                if nic.network.is_internal() {
                    vm.change_nats(Some(&nic.id), None)?;
                }
            }
            VmDevice::Pci(pci) => {
                let port = qmp.free_port().await?;
                let hardware = spec.vm_config();
                if pci.vgpu.is_some() {
                    self.prepare_slice(spec.id, pci)?;
                } else {
                    let whole = hardware.pci_devices.iter().filter(|pci| pci.vgpu.is_none());
                    let assigned = whole.map(|pci| pci.address.as_str());
                    let assigned: Vec<&str> = assigned.chain([pci.address.as_str()]).collect();
                    self.pci.prepare(&pci.address, &assigned)?;
                }
                qmp.command("device_add", command::pci_device(pci, &port, spec.id))
                    .await?;
            }
            VmDevice::Usb(usb) => {
                qmp.command("device_add", command::usb_device(usb)).await?;
            }
            // Refused before, see `ensure_hot_pluggable`.
            VmDevice::Folder(_) => {}
        }
        Ok(())
    }

    /// Removes the host side of a network card.
    async fn release_nic(
        &self,
        qmp: &mut QmpSession<'_>,
        vmid: u32,
        nic: &NicSpec,
    ) -> CoreResult<()> {
        let id = object([("id", Value::from(command::host_net_id(nic)))]);
        match qmp.command("netdev_del", id).await {
            Err(QmpError::Rejected { description, .. }) if description.contains("not found") => {}
            other => {
                other?;
            }
        }
        network::remove_port(&network::port_name(vmid, &nic.id)).await
    }

    async fn detach_live(&self, vm: &Vm, spec: &Workload, device: &VmDevice) -> CoreResult<()> {
        let mut qmp = vm.qmp().await?;
        if let VmDevice::Disk(disk) = device
            && qmp.move_job(&disk.id).await?.is_some()
        {
            return Err(CoreError::Conflict(format!(
                "{} is being moved to another storage pool",
                disk.id
            )));
        }
        qmp.unplug(device.id()).await?;
        match device {
            VmDevice::Disk(disk) => {
                qmp.remove_node(&node_name(&disk.id, &disk.pool)).await?;
            }
            VmDevice::Nic(nic) => {
                self.release_nic(&mut qmp, spec.vmid, nic).await?;
                vm.change_nats(None, Some(&nic.id))?;
            }
            VmDevice::Pci(pci) => {
                // The guest may still be letting go of it. What stays is removed with the VM.
                if let Some(slice) = pci.slice_id(spec.id)
                    && let Err(err) = self.pci.remove_slice(&pci.address, slice)
                {
                    debug!(error = %err, "a slice of a shared device is still in use");
                }
            }
            VmDevice::Usb(_) | VmDevice::Folder(_) => {}
        }
        Ok(())
    }

    /// Makes the slice of a shared device that the VM gets.
    fn prepare_slice(&self, workload: Uuid, pci: &PciPassthrough) -> CoreResult<()> {
        match (&pci.vgpu, pci.slice_id(workload)) {
            (Some(kind), Some(slice)) => self.pci.create_slice(&pci.address, kind, slice),
            _ => Ok(()),
        }
    }

    async fn mirror_disk(
        &self,
        vm: &Vm,
        spec: &Workload,
        disk: &DiskSpec,
        target_pool: &str,
    ) -> CoreResult<()> {
        let pool = self.pool(target_pool)?;
        let name = volume_name(spec, &disk.id);
        let key = self.disk_key(spec).await?;
        let key = key.as_ref().map(|key| key.as_str());
        pool.create_target(&name, disk.size_gib, key).await?;

        let node = node_name(&disk.id, target_pool);
        let result = async {
            let mut qmp = vm.qmp().await?;
            let blockdev = self.disk_node(spec, disk, target_pool)?;
            qmp.command("blockdev-add", blockdev).await?;
            let mirror = object([
                (
                    "job-id",
                    Value::from(format!("{JOB_PREFIX}{}.{target_pool}", disk.id)),
                ),
                ("device", Value::from(node_name(&disk.id, &disk.pool))),
                ("target", Value::from(node.as_str())),
                ("sync", Value::from("full")),
                // Keeps the outcome until it has been read.
                ("auto-dismiss", Value::from(false)),
            ]);
            if let Err(err) = qmp.command("blockdev-mirror", mirror).await {
                let _ = qmp.remove_node(&node).await;
                return Err(err.into());
            }
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = pool.delete(&name).await;
        }
        result
    }
}

fn nats_of(hardware: &VmConfig) -> Vec<String> {
    let nats = hardware.nics.iter();
    let nats = nats.filter(|nic| nic.network.is_internal());
    nats.map(|nic| nic.id.clone()).collect()
}

/// The list comes from another host.
fn checked_nats(listed: &[String], expected: Vec<String>) -> CoreResult<Vec<String>> {
    if listed.is_empty() {
        return Ok(expected);
    }
    let mut known: Vec<&String> = listed.iter().filter(|id| !id.is_empty()).collect();
    known.sort();
    let mut present: Vec<&String> = expected.iter().collect();
    present.sort();
    if known == present && listed.len() <= MAX_NATS {
        return Ok(listed.to_vec());
    }
    Err(CoreError::Conflict(
        "the network cards of the VM have been changed too often, restart it first".to_owned(),
    ))
}

fn ensure_same_workload(vmid: u32, vm: &Vm, workload_id: Uuid) -> CoreResult<()> {
    if lock(&vm.spec).id == workload_id {
        return Ok(());
    }
    Err(CoreError::Conflict(format!(
        "vmid {vmid} belongs to a different workload"
    )))
}

fn find_disk(workload: &Workload, disk_id: &str) -> Option<DiskSpec> {
    let disks = workload.vm.iter().flat_map(|vm| &vm.disks);
    disks.into_iter().find(|disk| disk.id == disk_id).cloned()
}

/// The same in every pool.
fn volume_name(workload: &Workload, disk_id: &str) -> String {
    format!("{}-{}-{disk_id}", workload.vmid, workload.id)
}

/// Something named by the caller is missing, rather than the workload itself.
fn as_validation(err: CoreError) -> CoreError {
    match err {
        CoreError::NotFound(reason) => CoreError::Validation(reason),
        other => other,
    }
}

fn ensure_hot_pluggable(device: &VmDevice) -> CoreResult<()> {
    if matches!(device, VmDevice::Disk(disk) if disk.bus == DiskBus::Sata) {
        return Err(CoreError::Conflict(
            "SATA disks can only be attached or detached while the workload is stopped".to_owned(),
        ));
    }
    if matches!(device, VmDevice::Folder(_)) {
        // The memory of the guest has to be of another kind from its start on.
        return Err(CoreError::Conflict(
            "shared folders can only be given or taken away while the workload is stopped"
                .to_owned(),
        ));
    }
    Ok(())
}

fn set_disk_pool(vm: &Vm, disk_id: &str, pool: &str) {
    vm.update(|hardware| {
        for disk in hardware.disks.iter_mut().filter(|disk| disk.id == disk_id) {
            disk.moved_to(pool);
        }
    });
}

/// QEMU answers its first command only after it has set up the whole machine.
async fn wait_until_ready(vm: &Vm, child: &mut Child) -> CoreResult<()> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        let exited = child
            .try_wait()
            .map_err(|err| CoreError::Hypervisor(format!("failed to watch QEMU: {err}")))?;
        if let Some(status) = exited {
            let log = std::fs::read(vm.paths.log_file()).unwrap_or_default();
            return Err(CoreError::Hypervisor(format!(
                "QEMU failed to start ({status}): {}",
                tail(&String::from_utf8_lossy(&log))
            )));
        }
        if let Ok(mut qmp) = vm.qmp().await
            && qmp.query("query-status").await.is_ok()
            && vm.is_running()
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(CoreError::Hypervisor(
                "QEMU did not become ready in time".to_owned(),
            ));
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

fn workload_status(status: &Value) -> WorkloadStatus {
    match status.get("status").and_then(Value::as_str) {
        Some("running") => WorkloadStatus::Running,
        Some("internal-error" | "guest-panicked") => WorkloadStatus::Error,
        Some("shutdown") => WorkloadStatus::Stopping,
        // QEMU also pauses a VM whose storage fails or is full, so that it can continue later.
        Some("paused" | "io-error" | "suspended" | "watchdog" | "debug") => WorkloadStatus::Paused,
        _ => WorkloadStatus::Unknown,
    }
}

#[async_trait]
impl HypervisorBackend for KvmBackend {
    fn backend_name(&self) -> &'static str {
        "kvm-qemu"
    }

    fn capabilities(&self) -> HypervisorCapabilities {
        HypervisorCapabilities {
            runs_vms: true,
            runs_containers: false,
            supports_live_migration: true,
            supports_hotplug: true,
            supports_vtpm: self.supports_vtpm,
            supports_isolation: true,
        }
    }

    async fn define_workload(&self, spec: &Workload) -> CoreResult<()> {
        validate_workload(spec)?;
        if spec.kind != WorkloadKind::KvmVm {
            return Err(CoreError::Unsupported(
                "this hypervisor only runs kvm_vm workloads".to_owned(),
            ));
        }
        let vm = {
            let mut vms = lock(&self.vms);
            if let Some(existing) = vms.get(&spec.vmid) {
                return ensure_same_workload(spec.vmid, existing, spec.id);
            }
            let vm = Arc::new(Vm::new(&self.config.vm_dir, spec));
            create_private_dir(&vm.paths.dir)?;
            vms.insert(spec.vmid, Arc::clone(&vm));
            vm
        };
        self.recover(&vm).await
    }

    async fn start_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        self.launch(&*self.vm(vmid, workload_id)?, None).await
    }

    async fn set_cpu_control(
        &self,
        vmid: u32,
        workload_id: Uuid,
        control: &CpuControl,
    ) -> CoreResult<()> {
        let vm = self.vm(vmid, workload_id)?;
        let pid = find_process(&vm.paths.pid_file(), &vm.uuid());
        if let Some(pid) = pid.and_then(|pid| u32::try_from(pid).ok()) {
            CpuGroup::new(vmid).adopt(pid, control)?;
        }
        lock(&vm.spec).cpu_control = control.clone();
        Ok(())
    }

    async fn stop_workload(
        &self,
        vmid: u32,
        workload_id: Uuid,
        mode: StopMode,
        timeout_secs: u64,
    ) -> CoreResult<()> {
        let vm = self.vm(vmid, workload_id)?;
        if vm.is_running() {
            match mode {
                StopMode::Graceful => vm.power_down(Duration::from_secs(timeout_secs)).await?,
                StopMode::Force => vm.power_off().await?,
            }
        } else if vm.is_isolated() {
            vm.clean_up_runtime().await?;
        } else {
            return Err(CoreError::Conflict(format!(
                "workload {vmid} is not running"
            )));
        }
        remove_file(&vm.paths.isolation_marker())
    }

    async fn delete_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let Some(vm) = self.find(vmid) else {
            return Ok(());
        };
        ensure_same_workload(vmid, &vm, workload_id)?;
        if vm.is_running() {
            return Err(CoreError::Conflict(format!(
                "workload {vmid} is still running"
            )));
        }
        self.ensure_no_linked_clones(workload_id)?;
        vm.clean_up_runtime().await?;
        let prefix = volume_name(&vm.spec(), "");
        for pool in self.pools.values() {
            for name in pool.list(&prefix).await? {
                pool.delete(&name).await?;
            }
        }
        match std::fs::remove_dir_all(&vm.paths.dir) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                return Err(io_error("remove", &vm.paths.dir)(err));
            }
            _ => {}
        }
        lock(&self.vms).remove(&vmid);
        Ok(())
    }

    /// Disconnects the network on both sides and keeps the guest running for investigation.
    /// Passed-through devices could still reach the outside, so with those the guest is paused.
    async fn isolate_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let vm = self.vm(vmid, workload_id)?;
        if vm.is_running() {
            for tap in vm.taps() {
                network::set_down(&tap).await?;
            }
            let hardware = vm.spec().vm_config();
            let mut qmp = vm.qmp().await?;
            for nic in &hardware.nics {
                let link = object([
                    ("name", Value::from(nic.id.as_str())),
                    ("up", Value::from(false)),
                ]);
                qmp.command("set_link", link).await?;
            }
            if hardware.devices().any(|device| device.is_host_device()) {
                qmp.query("stop").await?;
            }
        }
        // Written last: the workload only counts as isolated once it really is.
        write_private(&vm.paths.isolation_marker(), b"")
    }

    async fn unisolate_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let vm = self.vm(vmid, workload_id)?;
        if !vm.is_isolated() {
            return Err(CoreError::Conflict(format!(
                "workload {vmid} is not isolated"
            )));
        }
        if vm.is_running() {
            vm.power_off().await?;
        }
        remove_file(&vm.paths.isolation_marker())
    }

    async fn runtime_state(&self, vmid: u32) -> CoreResult<Option<WorkloadStatus>> {
        let Some(vm) = self.find(vmid) else {
            return Ok(None);
        };
        if vm.is_isolated() {
            return Ok(Some(WorkloadStatus::Isolated));
        }
        if !vm.is_running() {
            return Ok(Some(WorkloadStatus::Stopped));
        }
        let status = async { Ok::<_, CoreError>(vm.qmp().await?.query("query-status").await?) };
        Ok(Some(match status.await {
            Ok(status) => workload_status(&status),
            // It may have ended while being asked.
            Err(_) if !vm.is_running() => WorkloadStatus::Stopped,
            Err(err) => {
                warn!(vmid, error = %err, "QEMU does not answer");
                WorkloadStatus::Unknown
            }
        }))
    }

    async fn list_running(&self) -> CoreResult<Vec<u32>> {
        let mut vmids: Vec<u32> = lock(&self.vms).keys().copied().collect();
        vmids.sort_unstable();
        let mut running = Vec::new();
        for vmid in vmids {
            if self.runtime_state(vmid).await? == Some(WorkloadStatus::Running) {
                running.push(vmid);
            }
        }
        Ok(running)
    }

    async fn provision_workload(
        &self,
        vmid: u32,
        workload_id: Uuid,
        provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        let vm = self.vm(vmid, workload_id)?;
        let spec = vm.spec();
        // Report everything that would only fail at the first start before creating anything.
        self.check_host_support(&spec)?;
        self.firmware(&spec)?;
        let hardware = spec.vm_config();
        for iso in [&hardware.install_iso, &hardware.driver_iso]
            .into_iter()
            .flatten()
        {
            self.iso(iso)?;
        }
        let key = if spec.encrypts_disks() || spec.shielded_vtpm {
            Some(self.key(workload_id, true).await?)
        } else {
            None
        };
        let disk_key = key.as_ref().filter(|_| spec.encrypts_disks());
        for disk in &hardware.disks {
            self.create_disk(&spec, disk, disk_key.map(|key| key.as_str()))
                .await?;
        }
        if let Some(provisioning) = provisioning {
            let image = provision::seed_image(&spec, provisioning)?;
            write_private(&vm.paths.seed_image(), &image)?;
        }
        self.copy_firmware_variables(&vm, &spec)
    }

    /// A running guest keeps access until it is stopped.
    async fn discard_provisioning(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        remove_file(&self.vm(vmid, workload_id)?.paths.seed_image())
    }

    async fn attach_device(
        &self,
        vmid: u32,
        workload_id: Uuid,
        device: &VmDevice,
    ) -> CoreResult<()> {
        let vm = self.vm(vmid, workload_id)?;
        vm.ensure_not_isolated()?;
        vm.ensure_not_template()?;
        self.check_device(device)?;
        let spec = vm.spec();
        let mut changed = spec.clone();
        changed
            .vm
            .get_or_insert_default()
            .add_device(device.clone());
        validate_workload(&changed)?;

        let is_running = vm.is_running();
        if is_running {
            ensure_hot_pluggable(device)?;
        }
        if let VmDevice::Disk(disk) = device {
            let key = self.disk_key(&spec).await?;
            let key = key.as_ref().map(|key| key.as_str());
            self.create_disk(&spec, disk, key).await?;
        }
        if is_running && let Err(err) = self.attach_live(&vm, &spec, device).await {
            if let VmDevice::Disk(disk) = device {
                let name = volume_name(&spec, &disk.id);
                let _ = self.pool(&disk.pool)?.delete(&name).await;
            }
            return Err(match err {
                CoreError::Hypervisor(reason) => {
                    warn!(vmid, device = device.id(), %reason, "failed to attach device");
                    CoreError::Conflict(format!("{} could not be attached", device.id()))
                }
                other => other,
            });
        }
        vm.update(|hardware| hardware.add_device(device.clone()));
        Ok(())
    }

    async fn detach_device(&self, vmid: u32, workload_id: Uuid, device_id: &str) -> CoreResult<()> {
        let vm = self.vm(vmid, workload_id)?;
        vm.ensure_not_template()?;
        let spec = vm.spec();
        let device = spec.vm_config().device(device_id).ok_or_else(|| {
            CoreError::NotFound(format!("workload {vmid} has no device {device_id}"))
        })?;
        if matches!(device, VmDevice::Disk(_)) {
            self.ensure_settled(&spec)?;
        }
        if vm.is_running() {
            ensure_hot_pluggable(&device)?;
            if matches!(device, VmDevice::Disk(_)) {
                self.interrupt_export(&vm).await;
            }
            self.detach_live(&vm, &spec, &device).await?;
        }
        if let VmDevice::Disk(disk) = &device {
            let name = volume_name(&spec, &disk.id);
            self.pool(&disk.pool)?.delete(&name).await?;
            // An interrupted move can have left a second volume.
            for (other, pool) in self.pools.iter().filter(|(other, _)| **other != disk.pool) {
                if let Err(err) = pool.delete(&name).await {
                    warn!(pool = %other, error = %err, "failed to look for leftovers of a disk");
                }
            }
        }
        vm.update(|hardware| hardware.remove_device(device_id));
        Ok(())
    }

    async fn update_device(
        &self,
        vmid: u32,
        workload_id: Uuid,
        device: &VmDevice,
    ) -> CoreResult<()> {
        let vm = self.vm(vmid, workload_id)?;
        vm.ensure_not_template()?;
        vm.ensure_stopped()?;
        self.check_device(device)?;
        let mut changed = vm.spec();
        let unchanged_parts = match (changed.vm_config().device(device.id()), device) {
            (None, _) => {
                return Err(CoreError::NotFound(format!(
                    "workload {vmid} has no device {}",
                    device.id()
                )));
            }
            (Some(VmDevice::Disk(old)), VmDevice::Disk(new)) => {
                DiskSpec {
                    bus: new.bus,
                    ..old
                } == *new
            }
            (Some(VmDevice::Nic(_)), VmDevice::Nic(_)) => true,
            _ => false,
        };
        if !unchanged_parts {
            return Err(CoreError::Validation(format!(
                "only the controller of a disk and the settings of a network card can change, \
                 not {}",
                device.id()
            )));
        }
        changed.vm.get_or_insert_default().replace_device(device);
        validate_workload(&changed)?;
        vm.update(|hardware| hardware.replace_device(device));
        Ok(())
    }

    async fn grow_disk(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
        size_gib: u32,
    ) -> CoreResult<()> {
        self.enlarge(vmid, workload_id, disk_id, size_gib).await
    }

    /// Repeating an interrupted conversion completes it.
    async fn convert_to_template(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let vm = self.vm(vmid, workload_id)?;
        vm.ensure_stopped()?;
        let spec = vm.spec();
        let hardware = spec.vm_config();
        if spec.encrypts_disks() || spec.shielded_vtpm {
            return Err(CoreError::Conflict(
                "workloads with encrypted disks or a vTPM cannot become templates".to_owned(),
            ));
        }
        if hardware.disks.is_empty() || hardware.devices().any(|device| device.is_host_device()) {
            return Err(CoreError::Conflict(
                "templates need a disk and cannot have passed-through devices".to_owned(),
            ));
        }
        if !hardware.folders.is_empty() {
            return Err(CoreError::Conflict(
                "templates cannot have shared folders of their host".to_owned(),
            ));
        }
        self.ensure_settled(&spec)?;
        self.settle_disks(&vm).await?;
        for disk in &vm.spec().vm_config().disks {
            let name = volume_name(&spec, &disk.id);
            self.pool(&disk.pool)?.seal(&name).await?;
        }
        // It holds the secrets of this one workload.
        remove_file(&vm.paths.seed_image())?;
        vm.update(|hardware| hardware.template = true);
        Ok(())
    }

    async fn take_snapshot(
        &self,
        vmid: u32,
        workload_id: Uuid,
        name: &str,
    ) -> CoreResult<TakenSnapshot> {
        self.snapshot(vmid, workload_id, name).await
    }

    async fn restore_snapshot(
        &self,
        vmid: u32,
        workload_id: Uuid,
        name: &str,
        disks: &[String],
        _stack: Option<&StackConfig>,
    ) -> CoreResult<()> {
        self.go_back(vmid, workload_id, name, disks).await
    }

    async fn delete_snapshot(&self, vmid: u32, workload_id: Uuid, name: &str) -> CoreResult<()> {
        self.drop_snapshot(vmid, workload_id, name).await
    }

    async fn workload_usage(&self, vmid: u32, workload_id: Uuid) -> CoreResult<ContainerUsage> {
        self.usage(vmid, workload_id)
    }

    async fn host_files(&self, vmid: u32, workload_id: Uuid) -> CoreResult<Vec<HostFile>> {
        self.collect_host_files(vmid, workload_id)
    }

    async fn adopt_workload(&self, spec: &Workload, files: &[HostFile]) -> CoreResult<()> {
        self.adopt(spec, files).await
    }

    async fn offer_migration(&self, vmid: u32, workload_id: Uuid) -> CoreResult<MigrationOffer> {
        self.offer(vmid, workload_id).await
    }

    async fn begin_export(&self, vmid: u32, workload_id: Uuid) -> CoreResult<MigrationOffer> {
        self.start_export(vmid, workload_id, &ExportMarks::default())
            .await
    }

    async fn export_marks(&self, vmid: u32, workload_id: Uuid) -> CoreResult<Vec<Uuid>> {
        self.known_marks(vmid, workload_id).await
    }

    async fn begin_marked_export(
        &self,
        vmid: u32,
        workload_id: Uuid,
        marks: &ExportMarks,
    ) -> CoreResult<MigrationOffer> {
        self.start_export(vmid, workload_id, marks).await
    }

    async fn export_changes(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
    ) -> CoreResult<Option<Vec<Range<u64>>>> {
        self.read_changes(vmid, workload_id, disk_id).await
    }

    async fn drop_export_marks(
        &self,
        vmid: u32,
        workload_id: Uuid,
        marks: &[Uuid],
    ) -> CoreResult<()> {
        self.forget_marks(vmid, workload_id, marks).await
    }

    async fn open_export(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
    ) -> CoreResult<BoxedDisk> {
        self.read_export(vmid, workload_id, disk_id).await
    }

    async fn end_export(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        self.stop_export(&*self.vm(vmid, workload_id)?).await
    }

    async fn open_restore(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
    ) -> CoreResult<BoxedDisk> {
        self.fill_restored(vmid, workload_id, disk_id).await
    }

    async fn settle_restore(
        &self,
        vmid: u32,
        workload_id: Uuid,
        progress: &Progress,
    ) -> CoreResult<()> {
        self.settle_recovery(vmid, workload_id, progress).await
    }

    async fn disk_reads(&self, vmid: u32, workload_id: Uuid) -> CoreResult<u64> {
        self.count_reads(vmid, workload_id).await
    }

    async fn accept_migration(&self, offer: &MigrationOffer) -> CoreResult<()> {
        self.accept(offer).await
    }

    async fn open_migration_channel(
        &self,
        vmid: u32,
        workload_id: Uuid,
        channel: &str,
    ) -> CoreResult<BoxedStream> {
        self.open_channel(vmid, workload_id, channel).await
    }

    async fn send_migration(
        &self,
        offer: &MigrationOffer,
        link: SharedLink,
        progress: Arc<Progress>,
    ) -> CoreResult<()> {
        self.send(offer, link, progress).await
    }

    async fn resume_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        self.resume(vmid, workload_id).await
    }

    async fn finish_migration(&self, spec: &Workload) -> CoreResult<()> {
        self.finish(spec).await
    }

    async fn release_workload(&self, spec: &Workload) -> CoreResult<()> {
        self.release(spec).await
    }

    async fn traces(&self) -> CoreResult<Vec<(u32, Uuid)>> {
        state_traces(&self.config.vm_dir)
    }

    async fn storage_pools(&self) -> CoreResult<Vec<StoragePoolStatus>> {
        Ok(join_all(self.pools.values().map(Pool::status)).await)
    }

    async fn measure_pool(&self, pool: &str) -> CoreResult<PoolBenchmark> {
        self.pool(pool)?.measure().await
    }

    async fn resize_memory(&self, vmid: u32, workload_id: Uuid, target_mib: u64) -> CoreResult<()> {
        let vm = self.vm(vmid, workload_id)?;
        vm.ensure_not_template()?;
        let mut spec = vm.spec();
        let memory = spec
            .vm
            .as_mut()
            .and_then(|hardware| hardware.dynamic_memory.as_mut())
            .ok_or_else(|| CoreError::Conflict(format!("workload {vmid} has no dynamic memory")))?;
        memory.target_mib = target_mib;
        let memory = *memory;
        validate_workload(&spec)?;
        if vm.is_running() {
            let requested = command::requested_memory(spec.memory.to_mib(), memory);
            let property = object([
                (
                    "path",
                    Value::from(format!("/machine/peripheral/{VIRTIO_MEM_ID}")),
                ),
                ("property", Value::from("requested-size")),
                ("value", Value::from(requested)),
            ]);
            vm.qmp().await?.command("qom-set", property).await?;
        }
        vm.update(|hardware| hardware.dynamic_memory = Some(memory));
        Ok(())
    }

    async fn start_rescue(&self, workload_id: Uuid, spec: &RescueBootSpec) -> CoreResult<()> {
        let vm = self.vm(spec.vmid, workload_id)?;
        let iso = self.iso(&spec.rescue_iso_id)?;
        self.launch(&vm, Some(iso)).await
    }

    async fn begin_disk_move(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
        target_pool: &str,
    ) -> CoreResult<DiskMoveStart> {
        let vm = self.vm(vmid, workload_id)?;
        vm.ensure_not_template()?;
        self.ensure_settled(&vm.spec())?;
        if !vm.is_running() {
            // An interrupted move can have left something in the destination.
            self.settle_disk(&vm, disk_id).await?;
        }
        let spec = vm.spec();
        let disk = find_disk(&spec, disk_id)
            .ok_or_else(|| CoreError::NotFound(format!("workload {vmid} has no disk {disk_id}")))?;
        let target = self.pool(target_pool)?;
        if disk.pool == target_pool {
            return Err(CoreError::Conflict(format!(
                "{disk_id} is already in storage pool '{target_pool}'"
            )));
        }
        if vm.is_running() {
            if vm.qmp().await?.move_job(disk_id).await?.is_some() {
                return Err(CoreError::Conflict(format!(
                    "{disk_id} is already being moved"
                )));
            }
            self.interrupt_export(&vm).await;
            self.mirror_disk(&vm, &spec, &disk, target_pool).await?;
            return Ok(DiskMoveStart::Mirroring);
        }
        let name = volume_name(&spec, disk_id);
        let source = self.disk_node(&spec, &disk, &disk.pool)?;
        let key = self.disk_key(&spec).await?;
        let key = key.as_ref().map(|key| key.as_str());
        target
            .create(&name, disk.size_gib, Some(&source), key)
            .await?;
        set_disk_pool(&vm, disk_id, target_pool);
        self.pool(&disk.pool)?.delete(&name).await?;
        Ok(DiskMoveStart::Completed)
    }

    async fn disk_move_progress(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
    ) -> CoreResult<DiskMoveProgress> {
        let vm = self.vm(vmid, workload_id)?;
        let not_moving = || CoreError::NotFound(format!("{disk_id} is not being moved"));
        if !vm.is_running() {
            return Err(not_moving());
        }
        let job = vm.qmp().await?.move_job(disk_id).await?;
        let job = job.ok_or_else(not_moving)?;
        if job.status == "concluded" {
            return Err(CoreError::Hypervisor(format!(
                "moving {disk_id} failed: {}",
                job.error.as_deref().unwrap_or("cancelled")
            )));
        }
        Ok(DiskMoveProgress {
            done_bytes: job.done_bytes,
            total_bytes: job.total_bytes,
            ready: job.status == "ready",
        })
    }

    async fn finish_disk_move(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
    ) -> CoreResult<()> {
        let vm = self.vm(vmid, workload_id)?;
        let spec = vm.spec();
        let disk = find_disk(&spec, disk_id)
            .ok_or_else(|| CoreError::NotFound(format!("workload {vmid} has no disk {disk_id}")))?;
        vm.ensure_running()?;
        let mut qmp = vm.qmp().await?;
        let job = qmp
            .move_job(disk_id)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("{disk_id} is not being moved")))?;
        qmp.command("job-complete", object([("id", Value::from(job.id))]))
            .await?;
        if let Some(error) = qmp.conclude_move(disk_id).await? {
            return Err(CoreError::Hypervisor(format!(
                "moving {disk_id} failed: {error}"
            )));
        }
        // From here on the guest writes to the destination only, and the source is outdated. The
        // states change first, so that a crash cannot bring the old content back.
        let name = volume_name(&spec, disk_id);
        let source = self.pool(&disk.pool)?;
        source.set_complete(&name, false).await?;
        self.pool(&job.target_pool)?
            .set_complete(&name, true)
            .await?;
        set_disk_pool(&vm, disk_id, &job.target_pool);
        qmp.remove_node(&node_name(disk_id, &disk.pool)).await?;
        source.delete(&name).await?;
        Ok(())
    }

    async fn cancel_disk_move(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
    ) -> CoreResult<()> {
        self.settle_disk(&*self.vm(vmid, workload_id)?, disk_id)
            .await
    }

    async fn open_terminal(
        &self,
        vmid: u32,
        workload_id: Uuid,
        request: &TerminalRequest,
    ) -> CoreResult<TerminalSession> {
        let vm = self.vm(vmid, workload_id)?;
        if request.service.is_some() {
            return Err(CoreError::Validation(
                "virtual machines have no services".to_owned(),
            ));
        }
        vm.ensure_running()?;
        let gate = Arc::clone(&vm.serial_gate).try_lock_owned();
        let gate = gate.map_err(|_| {
            CoreError::Conflict("someone else is using the serial console".to_owned())
        })?;
        connect_console(&vm.paths.serial_socket(), gate).await
    }

    async fn open_display(&self, vmid: u32, workload_id: Uuid) -> CoreResult<TerminalSession> {
        let vm = self.vm(vmid, workload_id)?;
        vm.ensure_running()?;
        connect_console(&vm.paths.vnc_socket(), ()).await
    }

    async fn freeze_guest(&self, vmid: u32, workload_id: Uuid, max_secs: u64) -> CoreResult<u32> {
        let vm = self.vm(vmid, workload_id)?;
        vm.ensure_running()?;
        let epoch = vm.freeze_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        // Armed before freezing, because a freeze whose reply got lost must end as well.
        let frozen = Arc::clone(&vm);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(max_secs)).await;
            if frozen.freeze_epoch.load(Ordering::SeqCst) == epoch && frozen.is_running() {
                warn!(vmid, "guest was frozen for too long, thawing it");
                if let Err(err) = frozen.thaw().await {
                    warn!(vmid, error = %err, "failed to thaw guest");
                }
            }
        });
        let result = vm.agent("guest-fsfreeze-freeze", agent::FREEZE).await;
        match result.and_then(|reply| agent::count(&reply)) {
            Ok(count) => Ok(count),
            Err(err) => {
                let _ = vm.thaw().await;
                Err(err)
            }
        }
    }

    async fn thaw_guest(&self, vmid: u32, workload_id: Uuid) -> CoreResult<u32> {
        self.vm(vmid, workload_id)?.thaw().await
    }

    async fn guest_interfaces(
        &self,
        vmid: u32,
        workload_id: Uuid,
    ) -> CoreResult<Vec<GuestInterface>> {
        let vm = self.vm(vmid, workload_id)?;
        let reply = vm
            .agent("guest-network-get-interfaces", agent::FAST)
            .await?;
        agent::interfaces(&reply)
    }

    async fn host_pci_devices(&self) -> CoreResult<Vec<HostPciDevice>> {
        self.pci.list()
    }

    async fn set_sriov_vfs(&self, address: &str, count: u16) -> CoreResult<()> {
        self.pci.set_virtual_functions(address, count)
    }
}
