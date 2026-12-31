//! System containers (LXC) and stacks of application containers (Compose files).
//!
//! Like in [`crate::vm`], strings end up in configuration files and on command lines, so only
//! small allowlists are accepted. The content of a Compose file is checked by the backend.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::history::Traffic;
use crate::vm::{
    MAX_DISK_GIB, MAX_MEMORY_MIB, ensure, validate_image_name, validate_interface_name,
    validate_mac, validate_pool_name, validate_static_network,
};
use crate::{BoxedStream, WorkloadStatus};
use crate::{CoreError, CoreResult, StaticNetwork, Workload, WorkloadKind};

const MAX_CONTAINER_NICS: usize = 8;
const MAX_CONTAINER_USB: usize = 4;
const MAX_COMPOSE_BYTES: usize = 256 * 1024;
const MAX_STACK_ENTRIES: usize = 200;
/// Less cannot even start a shell.
const MIN_MEMORY_MIB: u64 = 16;
const MAX_TERMINAL_CELLS: u16 = 1000;

/// Disk that holds everything a container or a stack stores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootDisk {
    pub size_gib: u32,
    pub pool: String,
    /// Encrypts the disk with LUKS.
    #[serde(default)]
    pub encrypted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerNic {
    /// `net0`, `net1`, ... The container sees `eth0`, `eth1`, ...
    pub id: String,
    /// Lowercase, colon separated.
    pub mac: String,
    pub bridge: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vlan: Option<u16>,
    /// `None` leaves the address to a DHCP client in the container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<StaticNetwork>,
}

/// Unprivileged system container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerConfig {
    /// Archive in the library that the root file system was created from.
    pub template: String,
    pub disk: RootDisk,
    #[serde(default)]
    pub nics: Vec<ContainerNic>,
    /// Lets the container run containers of its own.
    #[serde(default)]
    pub nesting: bool,
    /// Provides `/dev/net/tun`, which VPN software such as Tailscale needs.
    #[serde(default)]
    pub tun: bool,
    /// USB devices of the host, such as a radio stick, that the container uses by itself. They
    /// are looked for when it starts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usb_devices: Vec<crate::UsbPassthrough>,
}

/// Account for pulling private images.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryLogin {
    pub registry: String,
    pub username: String,
    /// Vault entry of kind `registry_password`.
    pub password_secret_id: Uuid,
}

/// Application containers described by a Compose file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackConfig {
    pub compose: String,
    /// Values for `${NAME}` in the Compose file.
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    /// Vault entries of kind `stack_secret` for the external secrets of the Compose file.
    #[serde(default)]
    pub secrets: BTreeMap<String, Uuid>,
    #[serde(default)]
    pub registry_logins: Vec<RegistryLogin>,
    /// Image archives in the library to load before anything is pulled.
    #[serde(default)]
    pub image_archives: Vec<String>,
    pub disk: RootDisk,
}

/// Plain text of the vault entries a [`StackConfig`] names. Deliberately neither `Debug` nor
/// `Serialize`, so it cannot end up in logs or the state store.
#[derive(Clone, Default)]
pub struct StackSecrets {
    pub secrets: BTreeMap<String, Zeroizing<String>>,
    /// Passwords by vault entry.
    pub registry_passwords: BTreeMap<Uuid, Zeroizing<String>>,
    /// Looks for newer versions of images that are there already.
    pub refresh_images: bool,
    /// Paths of the shared folders the stack uses, by name.
    pub folders: BTreeMap<String, PathBuf>,
}

/// State of one service of a stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceStatus {
    pub name: String,
    pub image: String,
    /// `stopped`, `waiting` for other services, `running`, `restarting`, or `exited`.
    pub state: String,
    /// `starting`, `healthy`, or `unhealthy` for services with a health check.
    pub health: Option<String>,
    pub exit_code: Option<i32>,
    pub restarts: u32,
    /// Why the service could not be started.
    pub error: Option<String>,
    /// Published ports as `[address:]host:container/protocol`.
    pub ports: Vec<String>,
}

/// A service of a stack whose image has a newer version under the same name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageUpdate {
    pub service: String,
    pub image: String,
}

/// What a container or stack is using.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ContainerUsage {
    pub cpu_usec: u64,
    pub memory_bytes: u64,
    pub processes: u64,
    /// In total since the start.
    #[serde(default)]
    pub traffic: Traffic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRequest {
    /// Service of a stack. Not used for system containers.
    pub service: Option<String>,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalInput {
    Data(Vec<u8>),
    Resize { cols: u16, rows: u16 },
}

/// Shell in a container, or another conversation in bytes with a workload, such as its screen. It
/// ends when either side is dropped, and `output` ends with the shell.
#[derive(Debug)]
pub struct TerminalSession {
    pub input: mpsc::Sender<TerminalInput>,
    pub output: mpsc::Receiver<Vec<u8>>,
}

impl TerminalSession {
    const READ_SIZE: usize = 64 * 1024;
    /// Chunks waiting for a slow reader, after which the other side has to wait as well.
    const QUEUE: usize = 16;

    /// Talks over `stream`, which has no size that could change. `held` is dropped at the end.
    pub fn over(stream: BoxedStream, held: impl Send + 'static) -> Self {
        let (input, mut typed) = mpsc::channel(Self::QUEUE);
        let (shown, output) = mpsc::channel(Self::QUEUE);
        let (mut reader, mut writer) = tokio::io::split(stream);
        tokio::spawn(async move {
            let _held = held;
            let read = async {
                let mut buffer = vec![0; Self::READ_SIZE];
                while let Ok(count @ 1..) = reader.read(&mut buffer).await {
                    let data = buffer.get(..count).unwrap_or_default().to_vec();
                    if shown.send(data).await.is_err() {
                        break;
                    }
                }
            };
            let write = async {
                while let Some(input) = typed.recv().await {
                    if let TerminalInput::Data(data) = input
                        && writer.write_all(&data).await.is_err()
                    {
                        break;
                    }
                }
            };
            // Without a reader nothing would notice that the client is gone while all is quiet.
            tokio::select! {
                () = read => {}
                () = write => {}
                () = shown.closed() => {}
            }
        });
        Self { input, output }
    }
}

/// The workload that the disks of a new container or stack are copied from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneSource {
    pub vmid: u32,
    pub workload_id: Uuid,
    /// Without one, the workload must not run.
    pub snapshot: Option<String>,
}

/// Id of the only disk of a container or stack.
pub const ROOT_DISK: &str = "rootfs";

/// Changes to a stored workload that take effect together with the quota check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkloadChange {
    Vm(crate::VmConfig),
    Stack(StackConfig),
    Limits {
        vcpus: u16,
        memory: crate::MemorySpec,
    },
    CpuControl(crate::CpuControl),
    /// A disk has grown.
    DiskSize {
        disk: String,
        size_gib: u32,
    },
    TailscaleDns(String),
    NetworkPolicy(crate::NetworkPolicy),
    Labels(crate::Labels),
    /// USB devices of the host for a system container.
    UsbDevices(Vec<crate::UsbPassthrough>),
    /// The workload is about to move.
    MigrationBegun(crate::Migration),
    /// It stays where it is.
    MigrationCalledOff,
    /// It belongs to the other host from now on. The copies on pools that are not shared do not
    /// share blocks with anything any more.
    Moved {
        copied_disks: Vec<String>,
    },
    /// Its host has failed, and another one that sees its disks takes over.
    TakenOver {
        node: String,
    },
}

impl Workload {
    /// Size of a disk in GiB. The only one of a container or stack is [`ROOT_DISK`].
    pub fn disk_size_mut(&mut self, disk: &str) -> Option<&mut u32> {
        if let Some(vm) = &mut self.vm {
            let mut disks = vm.disks.iter_mut();
            return disks
                .find(|known| known.id == disk)
                .map(|disk| &mut disk.size_gib);
        }
        let container = self.container.as_mut().map(|config| &mut config.disk);
        let stack = self.stack.as_mut().map(|config| &mut config.disk);
        let root = container.or(stack).filter(|_| disk == ROOT_DISK);
        root.map(|disk| &mut disk.size_gib)
    }

    /// Id of the disk if there is no doubt which one is meant.
    pub fn sole_disk(&self) -> Option<&str> {
        match self.vm.as_ref().map(|vm| vm.disks.as_slice()) {
            Some([disk]) => Some(&disk.id),
            Some(_) => None,
            None => Some(ROOT_DISK),
        }
    }

    /// While a workload moves, it cannot change in any other way.
    pub(crate) fn ensure_accepts(&self, change: &WorkloadChange) -> CoreResult<()> {
        let is_accepted = match change {
            WorkloadChange::TakenOver { .. } => true,
            WorkloadChange::MigrationBegun(_) => {
                self.migration.is_none()
                    && matches!(
                        self.status,
                        WorkloadStatus::Running | WorkloadStatus::Stopped
                    )
            }
            WorkloadChange::MigrationCalledOff | WorkloadChange::Moved { .. } => {
                self.migration.is_some()
            }
            _ => self.migration.is_none(),
        };
        if is_accepted {
            return Ok(());
        }
        Err(CoreError::Conflict(match &self.migration {
            Some(migration) => format!(
                "workload {} is moving to node '{}'",
                self.vmid, migration.to
            ),
            None => format!(
                "workload {} cannot move while it is {:?}",
                self.vmid, self.status
            ),
        }))
    }

    pub(crate) fn apply(&mut self, change: WorkloadChange) {
        match change {
            WorkloadChange::Vm(vm) => self.vm = Some(vm),
            WorkloadChange::Stack(stack) => self.stack = Some(stack),
            WorkloadChange::Limits { vcpus, memory } => {
                self.vcpus = vcpus;
                self.memory = memory;
            }
            WorkloadChange::CpuControl(control) => self.cpu_control = control,
            WorkloadChange::DiskSize { disk, size_gib } => {
                if let Some(size) = self.disk_size_mut(&disk) {
                    *size = size_gib;
                }
            }
            WorkloadChange::NetworkPolicy(policy) => self.network_policy = policy,
            WorkloadChange::Labels(labels) => self.labels = labels,
            WorkloadChange::UsbDevices(devices) => {
                if let Some(container) = &mut self.container {
                    container.usb_devices = devices;
                }
            }
            WorkloadChange::TailscaleDns(name) => self.tailscale_dns = Some(name),
            WorkloadChange::MigrationBegun(migration) => {
                self.status = WorkloadStatus::Migrating;
                self.migration = Some(migration);
            }
            WorkloadChange::MigrationCalledOff => {
                if let Some(migration) = self.migration.take() {
                    self.status = migration.was;
                }
            }
            WorkloadChange::Moved { copied_disks } => {
                if let Some(migration) = self.migration.take() {
                    self.status = migration.was;
                    self.node = migration.to;
                }
                let disks = self.vm.iter_mut().flat_map(|vm| &mut vm.disks);
                for disk in disks.filter(|disk| copied_disks.contains(&disk.id)) {
                    let pool = disk.pool.clone();
                    disk.moved_to(&pool);
                }
            }
            WorkloadChange::TakenOver { node } => {
                self.migration = None;
                // An isolated workload stays isolated wherever it is.
                if self.status != WorkloadStatus::Isolated {
                    self.status = WorkloadStatus::Stopped;
                }
                self.node = node;
            }
        }
    }

    /// The disk of a container or stack.
    pub fn root_disk(&self) -> Option<&RootDisk> {
        let container = self.container.as_ref().map(|container| &container.disk);
        container.or_else(|| self.stack.as_ref().map(|stack| &stack.disk))
    }
}

pub fn validate_terminal_size(cols: u16, rows: u16) -> CoreResult<()> {
    ensure(
        (1..=MAX_TERMINAL_CELLS).contains(&cols) && (1..=MAX_TERMINAL_CELLS).contains(&rows),
        format!("terminal sizes must be between 1 and {MAX_TERMINAL_CELLS}"),
    )
}

/// Validates the container or stack settings of `workload`, which must already have valid basic
/// fields.
pub fn validate_container(workload: &Workload) -> CoreResult<()> {
    ensure(
        workload.container.is_none() || workload.kind == WorkloadKind::LxcCt,
        "container settings are only valid for lxc_ct workloads",
    )?;
    ensure(
        workload.stack.is_none() || workload.kind == WorkloadKind::OciCompose,
        "stack settings are only valid for oci_compose workloads",
    )?;
    if workload.kind == WorkloadKind::KvmVm {
        return Ok(());
    }
    ensure(
        !workload.shielded_vtpm,
        "only kvm_vm workloads can be shielded",
    )?;
    ensure(
        (MIN_MEMORY_MIB..=MAX_MEMORY_MIB).contains(&workload.memory.to_mib()),
        format!("containers need between {MIN_MEMORY_MIB} and {MAX_MEMORY_MIB} MiB of memory"),
    )?;
    if let Some(container) = &workload.container {
        validate_config(container)?;
    }
    if let Some(stack) = &workload.stack {
        validate_stack(stack)?;
    }
    Ok(())
}

fn validate_disk(disk: &RootDisk) -> CoreResult<()> {
    ensure(
        (1..=MAX_DISK_GIB).contains(&disk.size_gib),
        format!("disk size must be between 1 and {MAX_DISK_GIB} GiB"),
    )?;
    validate_pool_name(&disk.pool)
}

fn validate_config(container: &ContainerConfig) -> CoreResult<()> {
    validate_image_name(&container.template)?;
    validate_disk(&container.disk)?;
    ensure(
        container.nics.len() <= MAX_CONTAINER_NICS,
        format!("a container can have at most {MAX_CONTAINER_NICS} network cards"),
    )?;
    let mut macs = HashSet::new();
    for (index, nic) in container.nics.iter().enumerate() {
        ensure(
            nic.id == format!("net{index}"),
            "network cards must be numbered net0, net1, ...",
        )?;
        validate_mac(&nic.mac)?;
        ensure(
            macs.insert(&nic.mac),
            "MAC addresses must be unique within a container",
        )?;
        validate_interface_name(&nic.bridge)?;
        ensure(
            nic.vlan.is_none_or(|vlan| (1..=4094).contains(&vlan)),
            "vlan must be between 1 and 4094",
        )?;
        if let Some(address) = &nic.address {
            validate_static_network(address)?;
        }
    }
    ensure(
        container.usb_devices.len() <= MAX_CONTAINER_USB,
        format!("a container can have at most {MAX_CONTAINER_USB} USB devices"),
    )?;
    let mut devices = HashSet::new();
    for (index, usb) in container.usb_devices.iter().enumerate() {
        ensure(
            usb.id == format!("usb{index}"),
            "USB devices must be numbered usb0, usb1, ...",
        )?;
        ensure(
            devices.insert((usb.vendor_id, usb.product_id)),
            "a USB device can only be given once",
        )?;
    }
    let gateways = container
        .nics
        .iter()
        .filter_map(|nic| nic.address.as_ref()?.gateway);
    ensure(
        gateways.count() <= 1,
        "only one network card can have a gateway",
    )
}

fn validate_stack(stack: &StackConfig) -> CoreResult<()> {
    ensure(
        (1..=MAX_COMPOSE_BYTES).contains(&stack.compose.len()),
        format!("the Compose file must have between 1 and {MAX_COMPOSE_BYTES} bytes"),
    )?;
    ensure(
        [
            stack.variables.len(),
            stack.secrets.len(),
            stack.registry_logins.len(),
            stack.image_archives.len(),
        ]
        .iter()
        .all(|count| *count <= MAX_STACK_ENTRIES),
        format!("a stack can have at most {MAX_STACK_ENTRIES} entries of each kind"),
    )?;
    for (name, value) in &stack.variables {
        validate_variable_name(name)?;
        ensure(
            value.len() <= MAX_COMPOSE_BYTES && !value.contains('\0'),
            format!("the value of {name} is too long or contains a zero byte"),
        )?;
    }
    for name in stack.secrets.keys() {
        validate_secret_name(name)?;
    }
    for archive in &stack.image_archives {
        validate_image_name(archive)?;
    }
    for login in &stack.registry_logins {
        validate_registry(&login.registry)?;
        ensure(
            (1..=255).contains(&login.username.len())
                && !login.username.contains(':')
                && !login.username.chars().any(char::is_control),
            "registry user names must have 1 to 255 characters without ':'",
        )?;
    }
    validate_disk(&stack.disk)
}

/// Name of an environment variable.
pub fn validate_variable_name(name: &str) -> CoreResult<()> {
    ensure(
        (1..=128).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && name.bytes().next().is_some_and(|b| !b.is_ascii_digit()),
        "variable names must be 1 to 128 letters, digits, or '_', not starting with a digit",
    )
}

/// Name of a secret, which becomes a file in `/run/secrets`.
pub fn validate_secret_name(name: &str) -> CoreResult<()> {
    ensure(
        (1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            && name
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric()),
        "secret names must be 1 to 64 letters, digits, '.', '_' or '-'",
    )
}

/// `host` or `host:port` of an image registry, in lowercase.
pub fn validate_registry(registry: &str) -> CoreResult<()> {
    let (host, port) = match registry.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (registry, None),
    };
    let host_is_valid = host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    let port_is_valid = port.is_none_or(|port| {
        port.parse::<u16>().is_ok_and(|port| port > 0) && !port.starts_with('+')
    });
    if host_is_valid && port_is_valid {
        return Ok(());
    }
    Err(CoreError::Validation(
        "registries must look like registry.example.com or registry.example.com:5000".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemorySpec, MemoryUnit, WorkloadStatus};

    fn container() -> CoreResult<Workload> {
        Ok(Workload {
            id: Uuid::new_v4(),
            vmid: 200,
            project_id: "p".to_owned(),
            name: "web".to_owned(),
            kind: WorkloadKind::LxcCt,
            status: WorkloadStatus::Stopped,
            node: "n".to_owned(),
            vcpus: 1,
            memory: MemorySpec::new(256, MemoryUnit::Mb)?,
            ip_address: None,
            tailscale_dns: None,
            shielded_vtpm: false,
            vm: None,
            container: Some(ContainerConfig {
                template: "alpine.tar.xz".to_owned(),
                disk: RootDisk {
                    size_gib: 4,
                    pool: "local".to_owned(),
                    encrypted: true,
                },
                nics: vec![ContainerNic {
                    id: "net0".to_owned(),
                    mac: "02:00:00:00:00:01".to_owned(),
                    bridge: "vmbr0".to_owned(),
                    vlan: Some(20),
                    address: None,
                }],
                nesting: false,
                tun: false,
                usb_devices: Vec::new(),
            }),
            stack: None,
            network_policy: Default::default(),
            cpu_control: Default::default(),
            migration: None,
            labels: Default::default(),
            revision: 0,
        })
    }

    fn stack() -> StackConfig {
        StackConfig {
            compose: "services: {}".to_owned(),
            variables: BTreeMap::new(),
            secrets: BTreeMap::new(),
            registry_logins: Vec::new(),
            image_archives: Vec::new(),
            disk: RootDisk {
                size_gib: 10,
                pool: "local".to_owned(),
                encrypted: false,
            },
        }
    }

    #[test]
    fn containers_count_against_quota_and_vlans() -> CoreResult<()> {
        let workload = container()?;
        validate_container(&workload)?;
        assert_eq!(workload.resource_usage().storage_gib, 4);
        assert_eq!(workload.resource_usage().memory_mib, 256);
        let vlans: Vec<_> = workload.network_ports().map(|port| port.vlan).collect();
        assert_eq!(vlans, [Some(20)]);
        assert!(workload.encrypts_disks());
        Ok(())
    }

    #[test]
    fn settings_must_fit_the_kind_of_workload() -> CoreResult<()> {
        let valid = container()?;
        let mut wrong_kind = valid.clone();
        wrong_kind.kind = WorkloadKind::KvmVm;
        assert!(validate_container(&wrong_kind).is_err());
        let mut shielded = valid.clone();
        shielded.shielded_vtpm = true;
        assert!(validate_container(&shielded).is_err());
        let mut both = valid.clone();
        both.stack = Some(stack());
        assert!(validate_container(&both).is_err());

        let mut as_stack = valid;
        as_stack.kind = WorkloadKind::OciCompose;
        as_stack.container = None;
        as_stack.stack = Some(stack());
        validate_container(&as_stack)?;
        assert_eq!(as_stack.resource_usage().storage_gib, 10);
        Ok(())
    }

    #[test]
    fn unsafe_container_settings_are_refused() -> CoreResult<()> {
        type Change = fn(&mut ContainerConfig);
        let changes: [Change; 7] = [
            |c| c.template = "../etc/shadow".to_owned(),
            |c| c.disk.size_gib = 0,
            |c| c.disk.pool = "a\nb".to_owned(),
            |c| {
                c.nics
                    .iter_mut()
                    .for_each(|n| n.bridge = "br0\nx".to_owned())
            },
            |c| c.nics.iter_mut().for_each(|n| n.vlan = Some(4095)),
            |c| c.nics.iter_mut().for_each(|n| n.id = "net5".to_owned()),
            |c| c.nics.iter_mut().for_each(|n| n.mac = "x".to_owned()),
        ];
        for (index, change) in changes.iter().enumerate() {
            let mut workload = container()?;
            workload.container.iter_mut().for_each(change);
            assert!(validate_container(&workload).is_err(), "change {index}");
        }
        Ok(())
    }

    #[test]
    fn names_in_stacks_are_restricted() {
        for good in ["ghcr.io", "localhost:5000", "registry-1.docker.io"] {
            assert!(validate_registry(good).is_ok(), "{good}");
        }
        for bad in ["", "Docker.io", "a/b", "a:0", "a:x", "-a.io", "a..b", "u@h"] {
            assert!(validate_registry(bad).is_err(), "{bad}");
        }
        assert!(validate_variable_name("DB_HOST").is_ok());
        assert!(validate_variable_name("1A").is_err());
        assert!(validate_variable_name("A=B").is_err());
        assert!(validate_secret_name("db.password").is_ok());
        assert!(validate_secret_name("../x").is_err());
    }
}
