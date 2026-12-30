//! `HypervisorBackend` for Compose stacks.
//!
//! Containers outlive the daemon: each one is supervised by its own `conmon` process in the
//! cgroup of the stack. Restarts and health checks continue as soon as the daemon is back.
//!
//! As the trait implies, callers must not run two mutating operations on one `vmid` at a time.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::{info, warn};
use uuid::Uuid;
use whiter_container::cgroup::{self, Cgroup, Limits};
use whiter_container::disk::{Disks, RuntimeDir, create_passage, remove_dir};
use whiter_container::user_ids::{self, RANGE, Slot, UserIds};
use whiter_container::{log_tail, terminal};
use whiter_core::{
    BoxedDisk, BoxedStream, CloneSource, ContainerUsage, CoreError, CoreResult, CpuControl,
    GuestProvisioning, HostFile, HypervisorBackend, HypervisorCapabilities, ImageUpdate,
    MemorySpec, MemoryUnit, MigrationOffer, Progress, RegistryLogin, ServiceStatus, SharedLink,
    StackConfig, StackSecrets, StopMode, TakenSnapshot, TerminalRequest, TerminalSession, Workload,
    WorkloadKind, WorkloadStatus, validate_registry, validate_workload,
};
use whiter_net::bridge;
use whiter_storage::arrival::{
    adopt_state, begin_arrival, read_host_files, state_traces, write_host_files,
};
use whiter_storage::process::{create_private_dir, io_error, remove_file, run, write_private};
use whiter_storage::{image, path_text};

use crate::compose::{FIRST_FREE_PORT, HealthCheck, Port, PullPolicy, Service, Stack};
use crate::firewall;
use crate::podman::{ImageInfo, Podman};
use crate::podman_args::{
    BridgeNetwork, CURRENT, DIGEST_LABEL, NEXT, Placement, create_arguments, digest, env_file,
    secret_name,
};
use crate::registry::{Account, RegistryClient};
use crate::supervisor::{EXEC, Environment, Health, HealthTest, Phase, Supervisor};

/// Prefix length of the address range for networks of stacks, which has room for all slots.
const RANGE_PREFIX: u32 = 12;
/// Directory of a volume of Podman with its content.
const DATA: &str = "_data";
/// Podman allows 50 for its own directory below.
const MAX_RUNTIME_DIR: usize = 33;
const APPARMOR_RULES: &str = include_str!("apparmor.profile");

/// Podman remembers the range of user ids, the networks, and the paths of the containers, so all
/// of them stay the same on another host.
const FILES: [&str; 4] = [PLACE, "deployment.json", "networks/", "slot"];
/// Names the directories the containers were created for.
const PLACE: &str = "place";
/// What has to match the content of the disk, so that snapshots of it contain a copy.
const DEPLOYED: [&str; 2] = ["deployment.json", "networks/"];

/// Host settings used by [`OciBackend`].
#[derive(Debug, Clone)]
pub struct OciConfig {
    /// Holds one private directory per stack.
    pub state_dir: PathBuf,
    /// Holds the mounted disks. It has to be on a file system that is empty after a restart, and
    /// everybody must be able to pass through its parents.
    pub runtime_dir: PathBuf,
    /// Archives with images.
    pub archive_dir: PathBuf,
    /// Registries that images may be pulled from.
    pub registries: Vec<String>,
    /// Never contact a registry. Images have to come from archives.
    pub air_gapped: bool,
    /// First address of a `/12` for the networks of stacks, which nothing else may use.
    pub network_range: Ipv4Addr,
    /// Ports of the host that stacks cannot publish.
    pub reserved_ports: Vec<u16>,
    /// Ports below 1024 that stacks can publish anyway.
    pub service_ports: Vec<u16>,
}

/// What the containers of a stack were created from.
#[derive(Serialize, Deserialize, Clone)]
struct Deployment {
    config: StackConfig,
    networks: Vec<BridgeNetwork>,
    /// Health checks defined by the images, by service.
    health: BTreeMap<String, crate::compose::HealthOptions>,
}

struct Current {
    deployment: Deployment,
    stack: Stack,
}

fn mounts_dir(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("mounts")
}

struct Container {
    vmid: u32,
    state: PathBuf,
    runtime: RuntimeDir,
    cgroup: Cgroup,
    environment: Arc<Environment>,
    spec: Mutex<Workload>,
    current: Mutex<Option<Arc<Current>>>,
    /// Ports of a deployment that is still in progress.
    planned_ports: Mutex<Vec<Port>>,
    /// Notified when a deployment should give up.
    interrupted: watch::Sender<()>,
    supervisor: tokio::sync::Mutex<Option<Supervisor>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // No critical section leaves the data half-updated, so poisoning carries no meaning.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn conflict<T>(reason: impl Into<String>) -> CoreResult<T> {
    Err(CoreError::Conflict(reason.into()))
}

impl Container {
    fn new(config: &OciConfig, spec: &Workload) -> Self {
        let name = format!("{}-{}", spec.vmid, spec.id);
        let state = config.state_dir.join(&name);
        let runtime = RuntimeDir::new(config.runtime_dir.join(&name));
        let podman = Podman {
            storage: runtime.mount_point().join("storage"),
            // Podman insists on a short path.
            runtime: config.runtime_dir.join(format!("p{}", spec.vmid)),
            networks: state.join("networks"),
            mounts: mounts_dir(&config.runtime_dir),
        };
        Self {
            vmid: spec.vmid,
            cgroup: Cgroup::new(spec.vmid),
            environment: Arc::new(Environment {
                podman,
                started: runtime.path().join("started"),
                isolation_marker: state.join("isolated"),
                start_gate: tokio::sync::Mutex::default(),
            }),
            state,
            runtime,
            spec: Mutex::new(spec.clone()),
            current: Mutex::default(),
            planned_ports: Mutex::default(),
            interrupted: watch::Sender::default(),
            supervisor: tokio::sync::Mutex::default(),
        }
    }

    fn podman(&self) -> &Podman {
        &self.environment.podman
    }

    fn spec(&self) -> Workload {
        lock(&self.spec).clone()
    }

    fn deployment_file(&self) -> PathBuf {
        self.state.join("deployment.json")
    }

    /// Exists while the stack is supposed to run.
    fn up_marker(&self) -> PathBuf {
        self.runtime.path().join("up")
    }

    /// Contains passwords, and exists only while images are being pulled.
    fn login_file(&self) -> PathBuf {
        self.runtime.path().join("logins.json")
    }

    fn log_file(&self, service: &str) -> PathBuf {
        self.state.join("logs").join(format!("{service}.log"))
    }

    fn is_up(&self) -> bool {
        self.up_marker().exists()
    }

    fn is_isolated(&self) -> bool {
        self.environment.isolation_marker.exists()
    }

    fn current(&self) -> CoreResult<Arc<Current>> {
        lock(&self.current).clone().ok_or_else(|| {
            CoreError::Conflict("no services have been deployed to this stack yet".to_owned())
        })
    }

    /// Where the disk of a clone keeps the volumes of the original until it has its own.
    fn inherited_volumes(&self) -> PathBuf {
        self.runtime.mount_point().join("inherited")
    }

    /// Where the disk has its copy of the files in [`DEPLOYED`].
    fn deployed_copy(&self) -> PathBuf {
        self.runtime.mount_point().join("whiter")
    }

    /// Replaces the files in [`DEPLOYED`] with those on the mounted disk.
    fn take_deployment_back(&self) -> CoreResult<()> {
        let files = read_host_files(&self.deployed_copy(), &DEPLOYED)?;
        remove_file(&self.deployment_file())?;
        remove_dir(&self.podman().networks)?;
        write_host_files(&self.state, &files, &DEPLOYED)?;
        lock(&self.current).take();
        self.load_deployment()
    }

    fn load_deployment(&self) -> CoreResult<()> {
        let path = self.deployment_file();
        let content = match std::fs::read(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            other => other.map_err(io_error("read", &path))?,
        };
        let deployment: Deployment = serde_json::from_slice(&content)
            .map_err(|_| CoreError::Hypervisor(format!("{} is damaged", path.display())))?;
        let config = &deployment.config;
        let stack = Stack::parse(&config.compose, &config.variables)?;
        *lock(&self.current) = Some(Arc::new(Current { deployment, stack }));
        Ok(())
    }

    fn store_deployment(&self, current: Current) -> CoreResult<()> {
        let content = serde_json::to_vec(&current.deployment)
            .map_err(|err| CoreError::Hypervisor(format!("failed to encode settings: {err}")))?;
        write_private(&self.deployment_file(), &content)?;
        *lock(&self.current) = Some(Arc::new(current));
        Ok(())
    }

    fn ports(&self) -> Vec<Port> {
        let mut ports = lock(&self.planned_ports).clone();
        if let Some(current) = &*lock(&self.current) {
            ports.extend(current.stack.ports());
        }
        ports
    }

    /// Starts to look after the services, and starts those that do not run.
    async fn supervise(&self) -> CoreResult<()> {
        let current = self.current()?;
        let services = current.stack.services.iter().map(|service| {
            let image = current.deployment.health.get(&service.name);
            let health = match &service.health {
                HealthCheck::Image => HealthTest::new(None, image),
                HealthCheck::Disabled => None,
                HealthCheck::Custom(options) => HealthTest::new(Some(options), image),
            };
            (service.clone(), health)
        });
        let mut supervisor = self.supervisor.lock().await;
        *supervisor = Some(Supervisor::start(&self.environment, services.collect())?);
        Ok(())
    }

    async fn stop_supervision(&self) {
        if let Some(supervisor) = self.supervisor.lock().await.take() {
            supervisor.stop().await;
        }
    }

    /// Stops containers, those that depend on others first.
    async fn stop_services(&self, services: &[Service], timeout_secs: u64) -> CoreResult<()> {
        let mut left: Vec<&Service> = services.iter().collect();
        while !left.is_empty() {
            let needed: BTreeSet<&String> = left
                .iter()
                .flat_map(|service| service.depends_on.keys())
                .collect();
            let (later, now): (Vec<&Service>, Vec<&Service>) = left
                .into_iter()
                .partition(|service| needed.contains(&service.name));
            let mut stopping = JoinSet::new();
            for service in now {
                let podman = self.podman().clone();
                let grace = service.stop_grace.as_secs().min(timeout_secs);
                let container = format!("{CURRENT}{}", service.name);
                stopping.spawn(async move {
                    let time = format!("--time={grace}");
                    podman.run(&["stop", "--ignore", &time, &container]).await
                });
            }
            for result in stopping.join_all().await {
                result?;
            }
            left = later;
        }
        Ok(())
    }

    /// Removes what a stopped stack leaves behind on the host.
    async fn clean_up_runtime(&self, disks: &Disks) -> CoreResult<()> {
        self.stop_supervision().await;
        if self.runtime.is_mounted()? {
            // Also tears down the network, which killing everything would not.
            let stopped = async {
                self.podman().prepare()?;
                self.podman().run(&["stop", "--all", "--time=0"]).await
            };
            if let Err(err) = stopped.await {
                warn!(vmid = self.vmid, error = %err, "podman failed to stop all containers");
            }
        }
        self.cgroup.kill()?;
        self.cgroup.remove().await?;
        for index in 0..crate::compose::MAX_NETWORKS {
            bridge::remove_port(&BridgeNetwork::interface(self.vmid, index)).await?;
        }
        remove_file(&self.up_marker())?;
        remove_dir(&self.environment.started)?;
        disks.unmount(&self.runtime).await?;
        // Makes Podman check all containers the next time, like after a restart of the host.
        remove_dir(&self.podman().runtime)
    }
}

fn settings(workload: &Workload) -> CoreResult<StackConfig> {
    workload.stack.clone().ok_or_else(|| {
        CoreError::Validation("oci_compose workloads need stack settings".to_owned())
    })
}

fn limits(workload: &Workload) -> Limits {
    Limits {
        vcpus: workload.vcpus,
        memory_mib: workload.memory.to_mib(),
        cpu: workload.cpu_control.clone(),
    }
}

/// Runs Compose stacks through Podman.
pub struct OciBackend {
    config: OciConfig,
    disks: Arc<Disks>,
    user_ids: Arc<UserIds>,
    containers: Mutex<HashMap<u32, Arc<Container>>>,
    /// Held while ports are compared with those of other stacks.
    port_gate: Mutex<()>,
    has_apparmor: bool,
}

/// Image of a service with everything that is known about it.
struct Prepared {
    images: BTreeMap<String, ImageInfo>,
    networks: Vec<BridgeNetwork>,
    secrets: BTreeMap<String, String>,
    folders: BTreeMap<String, PathBuf>,
}

impl OciBackend {
    /// Checks that Podman is usable and creates missing directories.
    pub async fn new(
        config: OciConfig,
        disks: Arc<Disks>,
        user_ids: Arc<UserIds>,
    ) -> CoreResult<Self> {
        let version = run(Path::new("podman"), &["--version"], None).await?;
        for program in ["crun", "conmon"] {
            run(Path::new(program), &["--version"], None).await?;
        }
        cgroup::check_host()?;
        user_ids::check_host()?;
        for dir in [&config.state_dir, &config.runtime_dir] {
            check_path(dir)?;
        }
        if path_text(&config.runtime_dir)?.len() > MAX_RUNTIME_DIR {
            return Err(CoreError::Validation(format!(
                "{} must not have more than {MAX_RUNTIME_DIR} characters",
                config.runtime_dir.display()
            )));
        }
        config
            .registries
            .iter()
            .try_for_each(|registry| validate_registry(registry))?;
        let range = u32::from(config.network_range);
        if range.trailing_zeros() < u32::BITS - RANGE_PREFIX || !config.network_range.is_private() {
            return Err(CoreError::Validation(format!(
                "{} is not the first address of a private /{RANGE_PREFIX} network",
                config.network_range
            )));
        }
        create_private_dir(&config.state_dir)?;
        create_passage(&config.runtime_dir)?;
        create_passage(&mounts_dir(&config.runtime_dir))?;
        firewall::load().await?;
        let has_apparmor = load_apparmor_profile().await?;
        info!(version = version.trim(), has_apparmor, "Podman ready");
        Ok(Self {
            config,
            disks,
            user_ids,
            containers: Mutex::default(),
            port_gate: Mutex::default(),
            has_apparmor,
        })
    }

    fn find(&self, vmid: u32) -> Option<Arc<Container>> {
        lock(&self.containers).get(&vmid).cloned()
    }

    fn container(&self, vmid: u32, workload_id: Uuid) -> CoreResult<Arc<Container>> {
        let container = self.find(vmid).ok_or_else(|| {
            CoreError::NotFound(format!("workload {vmid} is not defined on the hypervisor"))
        })?;
        ensure_same_workload(&container, workload_id)?;
        Ok(container)
    }

    /// Checks the parts of a Compose file that depend on this host.
    fn check_host_support(&self, stack: &Stack, config: &StackConfig) -> CoreResult<()> {
        let is_allowed = |registry: &str| self.config.registries.iter().any(|r| r == registry);
        for service in &stack.services {
            let registry = service.image.registry();
            if !is_allowed(registry) {
                return Err(CoreError::Validation(format!(
                    "service {}: images from {registry} are not allowed on this host",
                    service.name
                )));
            }
        }
        for login in &config.registry_logins {
            if !is_allowed(&login.registry) {
                return Err(CoreError::Validation(format!(
                    "the registry {} is not allowed on this host",
                    login.registry
                )));
            }
        }
        for port in stack.ports() {
            if self.config.reserved_ports.contains(&port.host) {
                return Err(CoreError::Validation(format!(
                    "port {} belongs to the host",
                    port.host
                )));
            }
            if port.host < FIRST_FREE_PORT && !self.config.service_ports.contains(&port.host) {
                return Err(CoreError::Validation(format!(
                    "port {} is not allowed for stacks on this host, use {FIRST_FREE_PORT} or more",
                    port.host
                )));
            }
            if let Some(address) = port.host_ip
                && UdpSocket::bind((address, 0)).is_err()
            {
                return Err(CoreError::Validation(format!(
                    "{address} is not an address of this host"
                )));
            }
        }
        self.disks.pool(&config.disk.pool).map(|_| ())
    }

    /// Makes sure that no other stack publishes the same ports.
    fn reserve_ports(&self, container: &Container, stack: &Stack) -> CoreResult<()> {
        let _gate = lock(&self.port_gate);
        let others: Vec<Arc<Container>> = lock(&self.containers).values().cloned().collect();
        for other in others.iter().filter(|other| other.vmid != container.vmid) {
            for port in other.ports() {
                if let Some(taken) = stack.ports().find(|own| own.conflicts_with(&port)) {
                    // Without saying whose, because it may belong to another project.
                    return conflict(format!("port {taken} is used by another stack"));
                }
            }
        }
        *lock(&container.planned_ports) = stack.ports().copied().collect();
        Ok(())
    }

    /// Makes everything available that the containers will be created from. Nothing that exists
    /// is changed.
    async fn prepare(
        &self,
        container: &Container,
        stack: &Stack,
        config: &StackConfig,
        secrets: &StackSecrets,
    ) -> CoreResult<Prepared> {
        let podman = container.podman();
        for archive in &config.image_archives {
            podman
                .load(&image::resolve(&self.config.archive_dir, archive)?)
                .await?;
        }
        let logins = container.login_file();
        write_private(
            &logins,
            login_file(&config.registry_logins, secrets)?.as_bytes(),
        )?;
        let images = self
            .pull_images(podman, stack, &logins, secrets.refresh_images)
            .await?;

        let mut names = BTreeMap::new();
        let known = podman.names("secret").await?;
        for name in &stack.secrets {
            let content = secrets
                .secrets
                .get(name)
                .ok_or_else(|| CoreError::Validation(format!("the secret {name} has no value")))?;
            let stored = secret_name(name, content);
            if !known.contains(&stored) {
                podman.create_secret(&stored, content).await?;
            }
            names.insert(name.clone(), stored);
        }
        let slot = self.user_ids.assign(&container.state, container.vmid)?;
        Ok(Prepared {
            images,
            networks: BridgeNetwork::plan(
                container.vmid,
                slot.index(),
                self.config.network_range,
                &stack.networks,
            ),
            secrets: names,
            folders: secrets.folders.clone(),
        })
    }

    async fn pull_images(
        &self,
        podman: &Podman,
        stack: &Stack,
        logins: &Path,
        refresh: bool,
    ) -> CoreResult<BTreeMap<String, ImageInfo>> {
        let mut pulled = BTreeSet::new();
        let mut images = BTreeMap::new();
        for service in &stack.services {
            let reference = service.image.to_string();
            let known = podman.image(&reference).await?;
            let is_wanted = match service.pull {
                PullPolicy::Never => false,
                PullPolicy::Missing if !refresh => known.is_none(),
                PullPolicy::Always | PullPolicy::Missing => !pulled.contains(&reference),
            };
            let is_wanted = is_wanted && !self.config.air_gapped;
            let found = if is_wanted {
                info!(image = reference, "pulling image");
                podman.pull(&reference, logins).await?;
                pulled.insert(reference.clone());
                podman.image(&reference).await?
            } else {
                known
            };
            let found = found.ok_or_else(|| {
                CoreError::Validation(format!(
                    "service {}: the image {reference} is in none of the archives and may not be \
                     pulled",
                    service.name
                ))
            })?;
            images.insert(service.name.clone(), found);
        }
        Ok(images)
    }

    /// Creates the containers that are new or different, and returns the services they belong
    /// to. They do not replace anything yet.
    async fn create_containers(
        &self,
        container: &Container,
        stack: &Stack,
        prepared: &Prepared,
        slot: Slot,
    ) -> CoreResult<BTreeSet<String>> {
        let podman = container.podman();
        let existing = podman.containers(DIGEST_LABEL).await?;
        for name in existing.keys().filter(|name| name.starts_with(NEXT)) {
            podman.run(&["rm", "--force", name]).await?;
        }
        for volume in &stack.volumes {
            let volume = format!("v-{volume}");
            podman
                .run(&["volume", "create", "--ignore", &volume])
                .await?;
        }
        create_private_dir(&container.state.join("logs"))?;
        let environment = container.runtime.path().join("environment");
        let mut created = BTreeSet::new();
        for service in &stack.services {
            let image = prepared.images.get(&service.name).ok_or_else(|| {
                CoreError::NotFound(format!("the image of {} is missing", service.name))
            })?;
            let args = create_arguments(
                service,
                &Placement {
                    vmid: container.vmid,
                    first_id: slot.first_id(),
                    id_count: RANGE,
                    cgroup: container.cgroup.name(),
                    log_file: path_text(&container.log_file(&service.name))?,
                    env_file: path_text(&environment)?,
                    image_id: &image.id,
                    image_volumes: &image.volumes,
                    secrets: &prepared.secrets,
                    networks: &prepared.networks,
                    folders: &prepared.folders,
                    has_apparmor: self.has_apparmor,
                },
            )?;
            let present = existing.get(&format!("{CURRENT}{}", service.name));
            if present.map(String::as_str) == digest(&args) {
                continue;
            }
            write_private(&environment, env_file(service).as_bytes())?;
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let result = podman.run(&args).await;
            remove_file(&environment)?;
            if let Err(err) = result {
                self.discard_containers(podman).await;
                return Err(CoreError::Hypervisor(format!(
                    "service {}: {err}",
                    service.name
                )));
            }
            created.insert(service.name.clone());
        }
        Ok(created)
    }

    async fn discard_containers(&self, podman: &Podman) {
        let discarded = async {
            for name in podman.containers(DIGEST_LABEL).await?.keys() {
                if name.starts_with(NEXT) {
                    podman.run(&["rm", "--force", name]).await?;
                }
            }
            CoreResult::Ok(())
        };
        if let Err(err) = discarded.await {
            warn!(error = %err, "failed to remove containers that are not needed");
        }
    }

    /// Networks can only be changed without the containers in them.
    async fn update_networks(
        &self,
        container: &Container,
        networks: &[BridgeNetwork],
    ) -> CoreResult<()> {
        let podman = container.podman();
        let before = lock(&container.current)
            .as_ref()
            .map(|current| current.deployment.networks.clone())
            .unwrap_or_default();
        let existing = podman.names("network").await?;
        let is_current =
            |network: &BridgeNetwork| before.contains(network) && existing.contains(&network.name);
        let is_outdated = |name: &String| {
            // The network that Podman always has cannot be removed.
            name != "podman" && !networks.iter().any(|n| n.name == *name && is_current(n))
        };
        let outdated: Vec<&String> = existing.iter().filter(|name| is_outdated(name)).collect();
        if !outdated.is_empty() {
            container.stop_supervision().await;
            podman.run(&["rm", "--all", "--force", "--time=10"]).await?;
            remove_dir(&container.environment.started)?;
            for name in outdated {
                podman.run(&["network", "rm", name]).await?;
            }
        }
        for network in networks.iter().filter(|network| !is_current(network)) {
            let interface = format!("--interface-name={}", network.interface);
            let subnet = format!("--subnet={}", network.subnet);
            let mut args = vec!["network", "create", &interface, &subnet];
            if network.internal {
                args.push("--internal");
            }
            args.push(&network.name);
            podman.run(&args).await?;
        }
        Ok(())
    }

    /// Replaces the containers of changed services and removes those of deleted ones.
    async fn switch_over(
        &self,
        container: &Container,
        stack: &Stack,
        changed: &BTreeSet<String>,
        interrupted: &mut watch::Receiver<()>,
    ) -> CoreResult<()> {
        let podman = container.podman();
        container.stop_supervision().await;
        let existing = podman.containers(DIGEST_LABEL).await?;
        let is_kept = |name: &str| {
            !changed.contains(name) && stack.services.iter().any(|service| service.name == name)
        };
        let old: BTreeSet<&str> = existing
            .keys()
            .filter_map(|name| name.strip_prefix(CURRENT))
            .filter(|name| !is_kept(name))
            .collect();
        if let Ok(current) = container.current() {
            let services: Vec<Service> = current
                .stack
                .services
                .iter()
                .filter(|service| old.contains(&*service.name))
                .cloned()
                .collect();
            let is_stopped = tokio::select! {
                stopped = container.stop_services(&services, u64::MAX) => stopped.map(|()| true)?,
                _ = interrupted.changed() => false,
            };
            if !is_stopped {
                container.stop_services(&services, 0).await?;
            }
        }
        for name in old {
            let name = format!("{CURRENT}{name}");
            podman.run(&["rm", "--force", &name]).await?;
        }
        for name in changed {
            let (next, current) = (format!("{NEXT}{name}"), format!("{CURRENT}{name}"));
            podman.run(&["rename", &next, &current]).await?;
            remove_file(&container.environment.started.join(name))?;
        }
        Ok(())
    }

    /// Frees space that nothing needs any more. Volumes are kept, because their content cannot
    /// be restored.
    async fn prune(&self, container: &Container, secrets: &BTreeMap<String, String>) {
        let podman = container.podman();
        let pruned = async {
            podman.run(&["image", "prune", "--all", "--force"]).await?;
            for name in podman.names("secret").await? {
                if !secrets.values().any(|used| *used == name) {
                    podman.run(&["secret", "rm", &name]).await?;
                }
            }
            CoreResult::Ok(())
        };
        if let Err(err) = pruned.await {
            warn!(vmid = container.vmid, error = %err, "failed to remove old images");
        }
    }

    async fn deploy(
        &self,
        container: &Container,
        config: &StackConfig,
        secrets: &StackSecrets,
        stack: Stack,
    ) -> CoreResult<()> {
        let mut interrupted = container.interrupted.subscribe();
        // This is what takes long, and it can be given up at any time.
        let prepared = tokio::select! {
            prepared = self.prepare(container, &stack, config, secrets) => prepared,
            _ = interrupted.changed() => {
                conflict("another operation has interrupted the deployment")
            }
        };
        remove_file(&container.login_file())?;
        container.podman().clear_downloads()?;
        let prepared = prepared?;
        let slot = self.user_ids.assign(&container.state, container.vmid)?;
        self.update_networks(container, &prepared.networks).await?;
        let changed = self
            .create_containers(container, &stack, &prepared, slot)
            .await?;
        inherit_volumes(container)?;
        self.switch_over(container, &stack, &changed, &mut interrupted)
            .await?;
        let health = prepared.images.into_iter();
        let deployment = Deployment {
            config: config.clone(),
            networks: prepared.networks,
            health: health
                .filter_map(|(name, image)| Some((name, image.health?)))
                .collect(),
        };
        container.store_deployment(Current { deployment, stack })?;
        self.prune(container, &prepared.secrets).await;
        Ok(())
    }

    fn place(&self) -> CoreResult<String> {
        let (state, runtime) = (&self.config.state_dir, &self.config.runtime_dir);
        Ok(format!("{}\n{}\n", path_text(state)?, path_text(runtime)?))
    }

    /// Files of the stack for another host.
    fn files(&self, container: &Container) -> CoreResult<Vec<HostFile>> {
        write_private(&container.state.join(PLACE), self.place()?.as_bytes())?;
        read_host_files(&container.state, &FILES)
    }

    fn check_place(&self, files: &[HostFile]) -> CoreResult<()> {
        let own = self.place()?;
        let place = files.iter().find(|file| file.name == PLACE);
        if place.is_none_or(|place| place.content == own.as_bytes()) {
            return Ok(());
        }
        conflict("stacks only move between hosts that keep them in the same directories")
    }

    /// Checks whether this host can run a stack that comes from another one.
    fn check_arrival(&self, container: &Container) -> CoreResult<()> {
        self.user_ids.keep(&container.state)?;
        container.load_deployment()?;
        let Ok(current) = container.current() else {
            return Ok(());
        };
        self.check_host_support(&current.stack, &current.deployment.config)?;
        self.reserve_ports(container, &current.stack)
    }

    async fn mount(&self, container: &Container) -> CoreResult<()> {
        let spec = container.spec();
        // Podman translates the user ids itself.
        self.disks.mount(&spec, &container.runtime, None).await?;
        firewall::admit(spec.vmid).await?;
        container.podman().prepare()
    }

    async fn launch(&self, container: &Container) -> CoreResult<()> {
        self.mount(container).await?;
        container.cgroup.create(limits(&container.spec()))?;
        // Logs stay behind when a stack moves to another host.
        create_private_dir(&container.state.join("logs"))?;
        write_private(&container.up_marker(), b"")?;
        container.supervise().await
    }

    /// Continues what a previous daemon was doing.
    async fn resume(&self, container: &Container) -> CoreResult<()> {
        container.load_deployment()?;
        self.disks.thaw(&container.runtime).await?;
        if container.is_up() && container.runtime.is_mounted()? {
            firewall::admit(container.spec().vmid).await?;
            return container.supervise().await;
        }
        if container.runtime.is_mounted()? {
            self.clean_up(container).await?;
        }
        Ok(())
    }

    /// Makes sure that nothing uses the disk of a stopped stack.
    async fn release_disk(&self, container: &Container) -> CoreResult<()> {
        self.clean_up(container).await?;
        self.disks.end_export(&container.state).await
    }

    async fn clean_up(&self, container: &Container) -> CoreResult<()> {
        container.clean_up_runtime(&self.disks).await?;
        firewall::forget(container.spec().vmid).await
    }
}

/// Gives the new volumes of a clone, which nothing uses yet, the content of the original ones.
/// Those that no service has any more are dropped.
fn inherit_volumes(container: &Container) -> CoreResult<()> {
    let inherited = container.inherited_volumes();
    if !inherited.exists() {
        return Ok(());
    }
    let volumes = container.podman().volumes();
    for entry in std::fs::read_dir(&inherited).map_err(io_error("list", &inherited))? {
        let volume = entry.map_err(io_error("list", &inherited))?;
        let (from, to) = (volume.path().join(DATA), volumes.join(volume.file_name()));
        if from.is_dir() && to.is_dir() {
            let to = to.join(DATA);
            remove_dir(&to)?;
            std::fs::rename(&from, &to).map_err(io_error("move", &from))?;
        }
    }
    remove_dir(&inherited)
}

/// Reduces the mounted disk of a clone to its volumes. Everything else that Podman stores
/// belongs to the original: paths, networks, and user ids.
fn keep_only_volumes(container: &Container, from: Slot, to: Slot) -> CoreResult<()> {
    let root = container.runtime.mount_point();
    let (volumes, inherited) = (container.podman().volumes(), container.inherited_volumes());
    remove_dir(&inherited)?;
    if volumes.is_dir() {
        std::fs::rename(&volumes, &inherited).map_err(io_error("move", &volumes))?;
        user_ids::hand_over(&inherited, from, to)?;
    }
    for entry in std::fs::read_dir(&root).map_err(io_error("list", &root))? {
        let path = entry.map_err(io_error("list", &root))?.path();
        if path != inherited && path.is_dir() && !path.ends_with("lost+found") {
            remove_dir(&path)?;
        }
    }
    Ok(())
}

/// Returns whether the host uses AppArmor. If it does, containers never run without the profile.
async fn load_apparmor_profile() -> CoreResult<bool> {
    let enabled = std::fs::read_to_string("/sys/module/apparmor/parameters/enabled");
    if !enabled.is_ok_and(|value| value.trim() == "Y") {
        return Ok(false);
    }
    let parser = Path::new("apparmor_parser");
    let args = ["--replace", "--skip-cache"];
    run(parser, &args, Some(APPARMOR_RULES)).await?;
    Ok(true)
}

fn ensure_same_workload(container: &Container, workload_id: Uuid) -> CoreResult<()> {
    if lock(&container.spec).id == workload_id {
        return Ok(());
    }
    conflict(format!(
        "vmid {} belongs to a different workload",
        container.vmid
    ))
}

/// Paths end up in configuration files and in options with separators.
fn check_path(path: &Path) -> CoreResult<()> {
    let is_plain = path.is_absolute()
        && path_text(path)?
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-'));
    if is_plain {
        return Ok(());
    }
    Err(CoreError::Validation(format!(
        "{} must be an absolute path of letters, digits, '.', '_' and '-'",
        path.display()
    )))
}

/// Accounts in the format of `docker login`.
fn login_file(logins: &[RegistryLogin], secrets: &StackSecrets) -> CoreResult<String> {
    use base64::Engine;

    #[derive(Serialize, Default)]
    struct LoginFile {
        auths: BTreeMap<String, Account>,
    }
    #[derive(Serialize)]
    struct Account {
        auth: String,
    }

    let mut file = LoginFile::default();
    for login in logins {
        let password = secrets
            .registry_passwords
            .get(&login.password_secret_id)
            .ok_or_else(|| {
                CoreError::Validation(format!("the password for {} is missing", login.registry))
            })?;
        let account = format!("{}:{}", login.username, **password);
        let auth = base64::engine::general_purpose::STANDARD.encode(account);
        file.auths.insert(login.registry.clone(), Account { auth });
    }
    serde_json::to_string(&file)
        .map_err(|err| CoreError::Hypervisor(format!("failed to encode accounts: {err}")))
}

/// Removes the stream name that Podman puts into every line: `<time> stdout F <text>`.
fn plain_log(log: &str) -> String {
    let lines = log.lines().map(|line| {
        let mut parts = line.splitn(4, ' ');
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(time), Some("stdout" | "stderr"), Some("F" | "P"), text) => {
                format!("{time} {}", text.unwrap_or_default())
            }
            _ => line.to_owned(),
        }
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn service_status(service: &Service, supervisor: Option<&Supervisor>) -> ServiceStatus {
    let state = supervisor.and_then(|supervisor| supervisor.state(&service.name));
    let phase = state.as_ref().map(|state| state.phase);
    let is_running = phase == Some(Phase::Running);
    let health = state.as_ref().and_then(|state| state.health);
    ServiceStatus {
        name: service.name.clone(),
        image: service.image.to_string(),
        state: match phase {
            None => "stopped",
            Some(Phase::Waiting) => "waiting",
            Some(Phase::Running) => "running",
            Some(Phase::Restarting) => "restarting",
            Some(Phase::Exited) => "exited",
        }
        .to_owned(),
        health: health.filter(|_| is_running).map(|health| {
            match health {
                Health::Starting => "starting",
                Health::Healthy => "healthy",
                Health::Unhealthy => "unhealthy",
            }
            .to_owned()
        }),
        exit_code: state.as_ref().and_then(|state| state.exit_code),
        restarts: state.as_ref().map_or(0, |state| state.restarts),
        error: state.and_then(|state| state.error),
        ports: service.ports.iter().map(ToString::to_string).collect(),
    }
}

fn find_service<'a>(stack: &'a Stack, name: Option<&str>) -> CoreResult<&'a Service> {
    match (name, stack.services.as_slice()) {
        (None, [only]) => Ok(only),
        (None, _) => Err(CoreError::Validation(
            "choose one of the services".to_owned(),
        )),
        (Some(name), services) => services
            .iter()
            .find(|service| service.name == name)
            .ok_or_else(|| CoreError::NotFound(format!("the stack has no service {name}"))),
    }
}

#[async_trait]
impl HypervisorBackend for OciBackend {
    fn backend_name(&self) -> &'static str {
        "podman"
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
        if spec.kind != WorkloadKind::OciCompose {
            return Err(CoreError::Unsupported(
                "this backend only runs oci_compose workloads".to_owned(),
            ));
        }
        settings(spec)?;
        if let Some(existing) = self.find(spec.vmid) {
            return ensure_same_workload(&existing, spec.id);
        }
        let container = Arc::new(Container::new(&self.config, spec));
        create_private_dir(&container.state)?;
        self.resume(&container).await?;
        lock(&self.containers).insert(spec.vmid, container);
        Ok(())
    }

    /// Creates the empty disk. The services follow with [`HypervisorBackend::deploy_stack`].
    async fn provision_workload(
        &self,
        vmid: u32,
        workload_id: Uuid,
        provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if provisioning.is_some() {
            return Err(CoreError::Validation(
                "stacks are described completely by their Compose file".to_owned(),
            ));
        }
        let spec = container.spec();
        let config = settings(&spec)?;
        let stack = Stack::parse(&config.compose, &config.variables)?;
        self.check_host_support(&stack, &config)?;
        self.disks.create(&spec, &container.runtime, None).await?;
        self.disks.unmount(&container.runtime).await
    }

    /// Copies the disk and keeps the volumes on it. The services follow with
    /// [`HypervisorBackend::deploy_stack`].
    async fn clone_workload(
        &self,
        vmid: u32,
        workload_id: Uuid,
        source: &CloneSource,
        provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        let original = self.container(source.vmid, source.workload_id)?;
        if provisioning.is_some() {
            return Err(CoreError::Validation(
                "stacks are described completely by their Compose file".to_owned(),
            ));
        }
        let spec = container.spec();
        let config = settings(&spec)?;
        let stack = Stack::parse(&config.compose, &config.variables)?;
        self.check_host_support(&stack, &config)?;
        // Found out now rather than after everything has been copied.
        self.reserve_ports(&container, &stack)?;
        let copied = async {
            if source.snapshot.is_none() {
                if original.is_up() || original.is_isolated() {
                    return conflict(format!(
                        "workload {} has to be stopped, or cloned from a snapshot",
                        source.vmid
                    ));
                }
                self.release_disk(&original).await?;
            }
            let from = Slot::read(&original.state)?.ok_or_else(|| {
                CoreError::Conflict("no services have been deployed to this stack yet".to_owned())
            })?;
            let to = self.user_ids.assign(&container.state, vmid)?;
            let (runtime, snapshot) = (&container.runtime, source.snapshot.as_deref());
            self.disks
                .create_copy(&spec, runtime, None, &original.spec(), snapshot)
                .await?;
            let reduced = tokio::task::spawn_blocking({
                let container = Arc::clone(&container);
                move || keep_only_volumes(&container, from, to)
            });
            reduced
                .await
                .map_err(|err| CoreError::Hypervisor(format!("a task failed: {err}")))??;
            self.disks.unmount(runtime).await
        }
        .await;
        lock(&container.planned_ports).clear();
        copied
    }

    async fn grow_disk(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
        size_gib: u32,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if container.is_isolated() {
            return conflict("the workload is isolated");
        }
        if container.is_up() {
            return conflict("the workload has to be stopped");
        }
        self.release_disk(&container).await?;
        let mut spec = container.spec();
        let Some(size) = spec.disk_size_mut(disk_id) else {
            return Err(CoreError::NotFound(format!(
                "workload {vmid} has no disk {disk_id}"
            )));
        };
        *size = size_gib.max(*size);
        self.disks.grow(&spec, &container.runtime).await?;
        *lock(&container.spec) = spec;
        Ok(())
    }

    async fn deploy_stack(
        &self,
        vmid: u32,
        workload_id: Uuid,
        config: &StackConfig,
        secrets: &StackSecrets,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if container.is_isolated() {
            return conflict("the workload is isolated");
        }
        let stack = Stack::parse(&config.compose, &config.variables)?;
        self.check_host_support(&stack, config)?;
        self.reserve_ports(&container, &stack)?;
        let was_up = container.is_up();
        let result = async {
            if !was_up {
                self.clean_up(&container).await?;
                self.mount(&container).await?;
            }
            self.deploy(&container, config, secrets, stack).await
        }
        .await;
        lock(&container.planned_ports).clear();
        let resumed = if !was_up {
            self.clean_up(&container).await
        } else if container.supervisor.lock().await.is_none() {
            container.supervise().await
        } else {
            Ok(())
        };
        // The first error is the interesting one.
        result.and(resumed)
    }

    async fn interrupt_deployment(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        self.container(vmid, workload_id)?
            .interrupted
            .send_replace(());
        Ok(())
    }

    async fn start_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if container.is_isolated() {
            return conflict("the workload is isolated");
        }
        if container.is_up() {
            return conflict("the workload is already running");
        }
        container.current()?;
        self.clean_up(&container).await?;
        let result = self.launch(&container).await;
        if result.is_err()
            && let Err(err) = self.clean_up(&container).await
        {
            warn!(error = %err, "failed to clean up after a failed start");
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
        if !container.is_up() && !container.is_isolated() {
            return conflict(format!("workload {vmid} is not running"));
        }
        if container.is_up() && mode == StopMode::Graceful {
            container.stop_supervision().await;
            let current = container.current()?;
            container
                .stop_services(&current.stack.services, timeout_secs)
                .await?;
        }
        self.clean_up(&container).await?;
        remove_file(&container.environment.isolation_marker)
    }

    async fn delete_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let Some(container) = self.find(vmid) else {
            return Ok(());
        };
        ensure_same_workload(&container, workload_id)?;
        if container.is_up() {
            return conflict(format!("workload {vmid} is still running"));
        }
        self.clean_up(&container).await?;
        self.disks
            .delete(vmid, workload_id, &container.runtime)
            .await?;
        remove_dir(&container.state)?;
        lock(&self.containers).remove(&vmid);
        Ok(())
    }

    /// Disconnects the bridges of the stack. Its containers keep running for investigation, but
    /// none is started again.
    async fn isolate_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        let marker = &container.environment.isolation_marker;
        write_private(marker, b"")?;
        let set_down = async || -> CoreResult<()> {
            for index in 0..crate::compose::MAX_NETWORKS {
                bridge::set_down(&BridgeNetwork::interface(vmid, index)).await?;
            }
            Ok(())
        };
        let result = async {
            set_down().await?;
            // A service that was just being started may have connected a bridge again.
            let _gate = container.environment.start_gate.lock().await;
            set_down().await
        };
        if let Err(err) = result.await {
            // It only counts as isolated once it really is.
            remove_file(marker)?;
            return Err(err);
        }
        Ok(())
    }

    async fn unisolate_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if !container.is_isolated() {
            return conflict(format!("workload {vmid} is not isolated"));
        }
        self.clean_up(&container).await?;
        remove_file(&container.environment.isolation_marker)
    }

    async fn runtime_state(&self, vmid: u32) -> CoreResult<Option<WorkloadStatus>> {
        let Some(container) = self.find(vmid) else {
            return Ok(None);
        };
        Ok(Some(if container.is_isolated() {
            WorkloadStatus::Isolated
        } else if container.is_up() {
            WorkloadStatus::Running
        } else {
            WorkloadStatus::Stopped
        }))
    }

    async fn list_running(&self) -> CoreResult<Vec<u32>> {
        let containers = lock(&self.containers);
        let mut vmids: Vec<u32> = containers
            .values()
            .filter(|container| container.is_up() && !container.is_isolated())
            .map(|container| container.vmid)
            .collect();
        vmids.sort_unstable();
        Ok(vmids)
    }

    async fn newer_images(
        &self,
        vmid: u32,
        workload_id: Uuid,
        config: &StackConfig,
        secrets: &StackSecrets,
    ) -> CoreResult<Vec<ImageUpdate>> {
        let container = self.container(vmid, workload_id)?;
        // The images are on the disk of the stack.
        if self.config.air_gapped || !container.is_up() {
            return Ok(Vec::new());
        }
        let current = container.current()?;
        let registries = RegistryClient::new()?;
        let mut newest = BTreeMap::new();
        let mut updates = Vec::new();
        for service in &current.stack.services {
            let registry = service.image.registry();
            let is_allowed = self.config.registries.iter().any(|known| known == registry);
            if service.pull == PullPolicy::Never || service.image.tag().is_none() || !is_allowed {
                continue;
            }
            let reference = service.image.to_string();
            if !newest.contains_key(&reference) {
                let mut logins = config.registry_logins.iter();
                let account = logins
                    .find(|login| login.registry == registry)
                    .and_then(|login| {
                        let password = secrets.registry_passwords.get(&login.password_secret_id)?;
                        Some(Account {
                            username: &login.username,
                            password,
                        })
                    });
                let digest = registries.digest(&service.image, account).await?;
                newest.insert(reference.clone(), digest);
            }
            let Some(Some(digest)) = newest.get(&reference) else {
                continue;
            };
            let known = container.podman().image(&reference).await?;
            let origins = known.map(|image| image.origins).unwrap_or_default();
            // Images from archives were never in a registry as far as anybody knows.
            let is_newer = !origins.is_empty()
                && !origins
                    .iter()
                    .any(|origin| origin.ends_with(&format!("@{digest}")));
            if is_newer {
                updates.push(ImageUpdate {
                    service: service.name.clone(),
                    image: reference,
                });
            }
        }
        Ok(updates)
    }

    async fn service_status(&self, vmid: u32, workload_id: Uuid) -> CoreResult<Vec<ServiceStatus>> {
        let container = self.container(vmid, workload_id)?;
        let Ok(current) = container.current() else {
            return Ok(Vec::new());
        };
        let supervisor = container.supervisor.lock().await;
        let services = current.stack.services.iter();
        Ok(services
            .map(|service| service_status(service, supervisor.as_ref()))
            .collect())
    }

    async fn logs(
        &self,
        vmid: u32,
        workload_id: Uuid,
        service: Option<&str>,
        lines: u32,
    ) -> CoreResult<String> {
        let container = self.container(vmid, workload_id)?;
        let current = container.current()?;
        let service = find_service(&current.stack, service)?;
        let log = log_tail(&container.log_file(&service.name), lines)?;
        Ok(plain_log(&log))
    }

    async fn open_terminal(
        &self,
        vmid: u32,
        workload_id: Uuid,
        request: &TerminalRequest,
    ) -> CoreResult<TerminalSession> {
        let container = self.container(vmid, workload_id)?;
        let current = container.current()?;
        let service = find_service(&current.stack, request.service.as_deref())?;
        let supervisor = container.supervisor.lock().await;
        let state = supervisor
            .as_ref()
            .and_then(|supervisor| supervisor.state(&service.name))
            .filter(|state| state.phase == Phase::Running);
        let id = state.and_then(|state| state.container_id).ok_or_else(|| {
            CoreError::Conflict(format!("the service {} is not running", service.name))
        })?;
        let mut args = EXEC.to_vec();
        // Any variable given here would replace all those of the service.
        args.extend(["--tty", "--user=0:0", &id]);
        args.extend(terminal::SHELL);
        terminal::spawn(Path::new("crun"), &args, request.cols, request.rows)
    }

    async fn set_limits(
        &self,
        vmid: u32,
        workload_id: Uuid,
        vcpus: u16,
        memory_mib: u64,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if container.cgroup.exists() {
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

    async fn set_cpu_control(
        &self,
        vmid: u32,
        workload_id: Uuid,
        control: &CpuControl,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if container.cgroup.exists() {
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
        if container.is_isolated() {
            return conflict("the workload is isolated");
        }
        let spec = container.spec();
        let is_up = container.is_up();
        if !is_up {
            self.release_disk(&container).await?;
            self.disks.mount(&spec, &container.runtime, None).await?;
        }
        let copied = async {
            let files = read_host_files(&container.state, &DEPLOYED)?;
            let copy = container.deployed_copy();
            remove_dir(&copy)?;
            adopt_state(&copy, &files, &DEPLOYED)
        }
        .await;
        if !is_up {
            self.disks.unmount(&container.runtime).await?;
        }
        copied?;
        self.disks
            .take_snapshot(&spec, &container.runtime, name)
            .await
    }

    async fn restore_snapshot(
        &self,
        vmid: u32,
        workload_id: Uuid,
        name: &str,
        _disks: &[String],
        stack: Option<&StackConfig>,
    ) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if container.is_isolated() {
            return conflict("the workload is isolated");
        }
        if container.is_up() {
            return conflict("the workload has to be stopped");
        }
        let result = async {
            if let Some(config) = stack {
                // Another stack may have taken its ports in the meantime.
                let stack = Stack::parse(&config.compose, &config.variables)?;
                self.check_host_support(&stack, config)?;
                self.reserve_ports(&container, &stack)?;
            }
            self.release_disk(&container).await?;
            let spec = container.spec();
            self.disks
                .restore_snapshot(&spec, &container.runtime, name)
                .await?;
            let taken_back = async {
                self.disks.mount(&spec, &container.runtime, None).await?;
                let taken_back = container.take_deployment_back();
                self.disks.unmount(&container.runtime).await?;
                taken_back
            };
            taken_back.await.map_err(|err| {
                CoreError::Hypervisor(format!("the services were not restored: {err}"))
            })
        }
        .await;
        lock(&container.planned_ports).clear();
        result
    }

    async fn delete_snapshot(&self, vmid: u32, workload_id: Uuid, name: &str) -> CoreResult<()> {
        let container = self.container(vmid, workload_id)?;
        if !container.is_up() {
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
        self.files(&*self.container(vmid, workload_id)?)
    }

    async fn adopt_workload(&self, spec: &Workload, files: &[HostFile]) -> CoreResult<()> {
        self.check_place(files)?;
        let state = Container::new(&self.config, spec).state;
        adopt_state(&state, files, &FILES)?;
        self.user_ids.keep(&state)?;
        self.define_workload(spec).await
    }

    async fn offer_migration(&self, vmid: u32, workload_id: Uuid) -> CoreResult<MigrationOffer> {
        let container = self.container(vmid, workload_id)?;
        if container.is_isolated() {
            return conflict("the workload is isolated");
        }
        if container.is_up() {
            return conflict("stacks have to be stopped to move");
        }
        let workload = container.spec();
        Ok(MigrationOffer {
            machine: None,
            disks: self.disks.offer(&workload)?,
            restored: false,
            backing: None,
            files: self.files(&container)?,
            workload,
        })
    }

    async fn accept_migration(&self, offer: &MigrationOffer) -> CoreResult<()> {
        let spec = &offer.workload;
        validate_workload(spec)?;
        if self.find(spec.vmid).is_some() {
            return conflict(format!("workload {} is already on this host", spec.vmid));
        }
        self.disks.pool(&settings(spec)?.disk.pool)?;
        self.check_place(&offer.files)?;
        let container = Container::new(&self.config, spec);
        begin_arrival(&container.state, offer, &FILES)?;
        self.check_arrival(&container)?;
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
        self.disks
            .send(offer, &container.state, &link, &progress)
            .await
    }

    async fn finish_migration(&self, spec: &Workload) -> CoreResult<()> {
        let container = Container::new(&self.config, spec);
        self.disks.finish(&container.state).await
    }

    async fn release_workload(&self, spec: &Workload) -> CoreResult<()> {
        let container = match self.find(spec.vmid) {
            Some(container) => {
                ensure_same_workload(&container, spec.id)?;
                container
            }
            None => Arc::new(Container::new(&self.config, spec)),
        };
        self.clean_up(&container).await?;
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
        self.disks.end_export(&container.state).await?;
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
}

#[cfg(test)]
mod tests {
    use zeroize::Zeroizing;

    use super::*;

    #[test]
    fn logs_lose_only_what_podman_added() {
        let log = "2026-01-01T00:00:00Z stdout F hello world\n\
                   2026-01-01T00:00:01Z stderr F \n\
                   half a line";
        let plain = "2026-01-01T00:00:00Z hello world\n2026-01-01T00:00:01Z \nhalf a line";
        assert_eq!(plain_log(log), plain);
    }

    #[test]
    fn accounts_are_stored_like_docker_does() -> CoreResult<()> {
        let id = Uuid::new_v4();
        let login = RegistryLogin {
            registry: "ghcr.io".to_owned(),
            username: "me".to_owned(),
            password_secret_id: id,
        };
        let mut secrets = StackSecrets::default();
        assert!(login_file(std::slice::from_ref(&login), &secrets).is_err());
        let password = Zeroizing::new("pw".to_owned());
        secrets.registry_passwords.insert(id, password);
        assert_eq!(
            login_file(&[login], &secrets)?,
            r#"{"auths":{"ghcr.io":{"auth":"bWU6cHc="}}}"#
        );
        Ok(())
    }
}
