//! Core domain types shared across the WhiteR VE hypervisor, desktop GUI, CLI, MCP, and FFI.

#![forbid(unsafe_code)]

mod addresses;
pub mod alerts;
pub mod auth;
pub mod cluster;
pub mod container;
mod cpu;
mod forecast;
pub mod history;
pub mod hypervisor;
pub mod json;
mod labels;
pub mod migration;
pub mod network;
mod network_stub;
pub mod notice;
mod router;
pub mod share;
pub mod snapshot;
pub mod store;
pub mod ups;
pub mod validate;
pub mod vault;
pub mod vm;
pub mod web;

pub use addresses::{AddressService, Dhcp, LOCAL_DOMAIN, NetworkHost, NetworkLeases};
pub use alerts::{AlertEvent, NodeMetricsSample, evaluate_alert_rules, validate_alert_rule};
pub use auth::{
    JitApproval, JitApprovalStatus, UserAccount, UserPublicView, UserRole, generate_totp_code,
    hash_password_argon2id, normalize_username, validate_totp_secret_base32,
    verify_password_argon2id, verify_totp_code, verify_totp_code_with_counter,
};
pub use cluster::{NodeStatus, NodeView, SelfFencing, WorkloadUsage};
pub use container::{
    CloneSource, ContainerConfig, ContainerNic, ContainerUsage, ImageUpdate, ROOT_DISK,
    RegistryLogin, RootDisk, ServiceStatus, StackConfig, StackSecrets, TerminalInput,
    TerminalRequest, TerminalSession, WorkloadChange, validate_registry, validate_secret_name,
    validate_terminal_size, validate_variable_name,
};
pub use cpu::{CPU_PERIOD, CpuControl};
pub use forecast::StorageForecast;
pub use history::{
    HOST_SERIES, History, HistoryPoint, HistoryRange, HistoryView, Traffic, condense, pool_series,
};
pub use hypervisor::{LocalHostOsAdapter, StubHypervisorBackend};
pub use labels::Labels;
pub use migration::{
    BlockAccess, BoxedDisk, BoxedStream, DataStream, ExportMarks, HostFile, MachineLayout,
    Migration, MigrationDisk, MigrationLink, MigrationOffer, Progress, SharedLink,
    validate_migration_name,
};
pub use network::{
    Firewall, FirewallProtocol, FirewallRule, FlowDirection, FlowEvent, FlowLog, FlowVerdict,
    IpPrefix, MirrorTarget, Network, NetworkBackend, NetworkPolicy, NetworkPort, PortRange,
    ProxyRoute, Segment, TailnetServe, TailnetService, TailnetSettings, TailnetStatus,
    TrafficControl, Tunnel, TunnelPeer, TunnelPeerStatus, generate_tunnel_keys,
    is_workload_address, validate_auth_key,
};
pub use network_stub::{StubNetworkBackend, StubNetworkState};
pub use notice::{Notice, NoticeFeed, NoticeKind, Severity};
pub use router::{RoutingBackend, UnavailableBackend};
pub use share::{
    Share, ShareAccount, share_key, validate_folder, validate_share_name, validate_share_password,
};
pub use snapshot::{
    Snapshot, SnapshotContent, SnapshotState, TakenSnapshot, WorkloadSnapshots,
    validate_snapshot_description, validate_snapshot_name,
};
pub use store::{
    Change, ChangeSet, NetworkStore, Record, RecordStore, Records, RedbStateStore, Replicator,
    StateDump, StateStore, WorkloadKeys,
};
pub use ups::{UpsSettings, UpsSource, UpsStatus};
pub use validate::{
    validate_ip_address, validate_node_name, validate_project_id, validate_tailscale_dns,
    validate_vmid, validate_workload, validate_workload_name,
};
pub use vault::{EncryptedBlob, EncryptedSecretRecord, VaultArgon2Params, VaultCipher};
pub use vm::{
    ByteRange, CpuModel, DiskBus, DiskMoveProgress, DiskMoveStart, DiskSource, DiskSpec,
    DynamicMemory, Firmware, FolderDevice, GuestInterface, GuestOs, GuestProvisioning,
    HostPciDevice, ImageFormat, ImportedImage, NicModel, NicNetwork, NicSpec, PciPassthrough,
    PoolBenchmark, StaticNetwork, StorageKind, StoragePoolStatus, TailscaleJoin, UsbPassthrough,
    VgpuKind, VmConfig, VmDevice, WindowsSetup, generate_mac, validate_image_name,
    validate_import_path, validate_interface_name, validate_iso_name, validate_pool_name,
    validate_vgpu_kind,
};
pub use web::{WebAccess, WebSettings};

use std::ops::Range;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// Domain-level error type (panic-free typed errors in production crates).
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("validation failed: {0}")]
    Validation(String),
    #[error("quota exceeded for project {project_id}: {resource}")]
    QuotaExceeded {
        project_id: String,
        resource: String,
    },
    #[error("unauthorized action: {0}")]
    Unauthorized(String),
    #[error("forbidden action: {0}")]
    Forbidden(String),
    #[error("JIT approval required for destructive action: {0}")]
    JitApprovalRequired(String),
    #[error("resource not found: {0}")]
    NotFound(String),
    #[error("resource conflict: {0}")]
    Conflict(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("cryptographic error: {0}")]
    Crypto(String),
    #[error("hypervisor backend error: {0}")]
    Hypervisor(String),
    /// The majority of the cluster or another host cannot be reached.
    #[error("cluster unavailable: {0}")]
    Unavailable(String),
    #[error("not supported: {0}")]
    Unsupported(String),
}

pub type CoreResult<T> = Result<T, CoreError>;

/// Workload runtime engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadKind {
    KvmVm,
    LxcCt,
    OciCompose,
}

/// Lifecycle state of a VM, LXC container, or OCI Compose stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadStatus {
    Running,
    Stopped,
    Paused,
    Migrating,
    Isolated,
    Starting,
    Stopping,
    Error,
    Unknown,
}

impl WorkloadStatus {
    /// Returns whether the lifecycle state machine permits moving from `self` to `next`.
    ///
    /// `Isolated` only leads to `Stopped` (via stop or an explicit unisolate), so no sequence of
    /// transitions can return a quarantined workload to `Running` without passing `Stopped`.
    /// Self-transitions are rejected.
    pub fn can_transition_to(self, next: Self) -> bool {
        use WorkloadStatus::{
            Error, Isolated, Migrating, Paused, Running, Starting, Stopped, Stopping, Unknown,
        };
        match self {
            Stopped => matches!(next, Starting | Running | Isolated | Error | Unknown),
            Starting => matches!(
                next,
                Running | Stopping | Stopped | Isolated | Error | Unknown
            ),
            Running => matches!(
                next,
                Stopping | Stopped | Paused | Isolated | Error | Unknown
            ),
            // `Running` covers a graceful shutdown that timed out with the guest still alive.
            Stopping => matches!(next, Stopped | Running | Isolated | Error | Unknown),
            Paused => matches!(
                next,
                Running | Stopping | Stopped | Isolated | Error | Unknown
            ),
            // Only the beginning and end of a migration lead there and back, see
            // `WorkloadChange`.
            Migrating => false,
            Isolated => matches!(next, Stopped),
            Error => matches!(next, Starting | Stopping | Stopped | Isolated | Unknown),
            // Leaving `Unknown` means the real state was observed or a stop was requested.
            Unknown => matches!(
                next,
                Running | Stopping | Stopped | Paused | Isolated | Error
            ),
        }
    }
}

/// Memory size unit selector (GB or MB for lightweight LXC containers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum MemoryUnit {
    Mb,
    Gb,
}

/// Strongly-typed memory allocation with safe conversion to MiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySpec {
    pub value: u64,
    pub unit: MemoryUnit,
}

impl MemorySpec {
    pub fn new(value: u64, unit: MemoryUnit) -> CoreResult<Self> {
        if value == 0 {
            return Err(CoreError::Validation(
                "memory allocation must be greater than zero".to_owned(),
            ));
        }
        Ok(Self { value, unit })
    }

    pub fn to_mib(self) -> u64 {
        match self.unit {
            MemoryUnit::Mb => self.value,
            MemoryUnit::Gb => self.value.saturating_mul(1024),
        }
    }
}

/// Multi-tenancy project quota enforced across compute, storage, and VLANs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectQuota {
    pub project_id: String,
    pub display_name: String,
    pub max_vcpus: u32,
    pub max_memory_mib: u64,
    pub max_storage_gib: u64,
    pub allowed_vlans: Vec<u16>,
}

/// Core workload entity (VM, LXC CT, or Docker/OCI Compose stack).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workload {
    pub id: Uuid,
    pub vmid: u32,
    pub project_id: String,
    pub name: String,
    pub kind: WorkloadKind,
    pub status: WorkloadStatus,
    pub node: String,
    pub vcpus: u16,
    /// Limit, weight, and cores, where the virtual processors alone do not say enough.
    #[serde(default, skip_serializing_if = "CpuControl::is_default")]
    pub cpu_control: CpuControl,
    pub memory: MemorySpec,
    pub ip_address: Option<String>,
    pub tailscale_dns: Option<String>,
    pub shielded_vtpm: bool,
    /// Virtual hardware, only present for `KvmVm` workloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm: Option<VmConfig>,
    /// Only present for `LxcCt` workloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<ContainerConfig>,
    /// Only present for `OciCompose` workloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<StackConfig>,
    /// Firewall, speed limits, and mirroring.
    #[serde(default, skip_serializing_if = "NetworkPolicy::is_empty")]
    pub network_policy: NetworkPolicy,
    /// Set while the workload is on its way to another host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration: Option<Migration>,
    /// Tags and notes of the people who use it.
    #[serde(default, skip_serializing_if = "Labels::is_empty")]
    pub labels: Labels,
    /// Optimistic concurrency token: `1` on creation, incremented by every stored update.
    #[serde(default)]
    pub revision: u64,
}

/// Cluster node state including Maintenance Mode and ZFS A/B boot slot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClusterNode {
    pub name: String,
    pub cpu_usage_pct: f32,
    pub memory_used_mib: u64,
    pub memory_total_mib: u64,
    pub maintenance_mode: bool,
    pub active_zfs_boot_env: String,
    pub smart_health_pct: u8,
    /// Reads and writes of all disks per second.
    #[serde(default)]
    pub disk_iops: f32,
}

/// Live UI theme mode shared between Desktop (iced) and Android (Compose).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    DarkPureBlack,
    LightPureWhite,
    System,
}

/// Seven live accent palettes including Platinum (default) and Silver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccentColor {
    Platinum,
    Silver,
    IceBlue,
    Emerald,
    Violet,
    Amber,
    Crimson,
}

impl AccentColor {
    pub fn hex_dark(self) -> &'static str {
        match self {
            Self::Platinum => "#FFFFFF",
            Self::Silver => "#C0C0C0",
            Self::IceBlue => "#38BDF8",
            Self::Emerald => "#10B981",
            Self::Violet => "#A78BFA",
            Self::Amber => "#F59E0B",
            Self::Crimson => "#F43F5E",
        }
    }
}

/// MCP authorization scope for Claude and Antigravity integrations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpScope {
    ReadOnly,
    Operator,
}

// Day-2 complementary capabilities

/// Scheduled power or maintenance action (e.g., auto-stop dev VMs after business hours).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchedulePolicy {
    pub id: Uuid,
    pub project_id: String,
    pub cron_expr: String,
    pub action: String,
    pub target_vmids: Vec<u32>,
    pub enabled: bool,
}

/// Real-time IPMI / CPU RAPL power and electricity cost snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowerCostReport {
    pub node_name: String,
    pub watts_current: f32,
    pub kwh_month_estimate: f32,
    pub unit_price_currency: String,
    pub estimated_monthly_cost: f32,
}

/// How a backend should bring a workload down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopMode {
    Graceful,
    Force,
}

/// Optional features a hypervisor backend can report to upper layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HypervisorCapabilities {
    pub runs_vms: bool,
    /// System containers and stacks.
    pub runs_containers: bool,
    pub supports_live_migration: bool,
    pub supports_hotplug: bool,
    pub supports_vtpm: bool,
    pub supports_isolation: bool,
}

/// Pluggable hypervisor boundary: starts on Linux KVM/QEMU and enables future migration
/// to a custom pure-Rust kernel / Rust VMM without changing upper API or client layers.
///
/// Mutating calls carry the workload `Uuid` next to the reusable `vmid`, so a backend can refuse
/// to act on a different workload that has since been created under the same `vmid`.
#[async_trait]
pub trait HypervisorBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn capabilities(&self) -> HypervisorCapabilities;

    /// Registers a workload; required before any lifecycle call for its `vmid`.
    async fn define_workload(&self, spec: &Workload) -> CoreResult<()>;
    async fn start_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()>;
    async fn stop_workload(
        &self,
        vmid: u32,
        workload_id: Uuid,
        mode: StopMode,
        timeout_secs: u64,
    ) -> CoreResult<()>;
    /// Removes a workload definition. Deleting an unknown `vmid` succeeds so cleanup can be retried.
    async fn delete_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()>;
    async fn isolate_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()>;
    /// Lifts isolation. The workload ends up `Stopped` and must be started explicitly.
    async fn unisolate_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()>;
    async fn runtime_state(&self, vmid: u32) -> CoreResult<Option<WorkloadStatus>>;
    async fn list_running(&self) -> CoreResult<Vec<u32>>;

    // Virtual machine operations. Backends without them keep the `Unsupported` defaults.

    /// Creates the disks of a newly defined workload and its first-boot configuration. A failure
    /// may leave parts behind, which `delete_workload` removes.
    async fn provision_workload(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        match provisioning {
            Some(_) => Err(unsupported("guest provisioning")),
            None => Ok(()),
        }
    }
    /// Destroys the first-boot configuration, which contains secrets the guest no longer needs.
    async fn discard_provisioning(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<()> {
        Err(unsupported("guest provisioning"))
    }
    /// Adds a device to the definition and, if the workload is running, to the live guest.
    async fn attach_device(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _device: &VmDevice,
    ) -> CoreResult<()> {
        Err(unsupported("attaching devices"))
    }
    /// Reverses [`HypervisorBackend::attach_device`]. Detaching a disk destroys its content.
    async fn detach_device(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _device_id: &str,
    ) -> CoreResult<()> {
        Err(unsupported("detaching devices"))
    }
    /// Changes settings of a device, such as its bus, while the workload is stopped.
    async fn update_device(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _device: &VmDevice,
    ) -> CoreResult<()> {
        Err(unsupported("changing devices"))
    }
    /// Makes a disk at least `size_gib` large, which can be repeated. The guest of a running VM
    /// sees the new size immediately. Containers and stacks have to be stopped, and use the space
    /// from their next start on.
    async fn grow_disk(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _disk_id: &str,
        _size_gib: u32,
    ) -> CoreResult<()> {
        Err(unsupported("growing disks"))
    }
    /// Turns a stopped workload into a golden image that clones can share blocks with.
    async fn convert_to_template(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<()> {
        Err(unsupported("templates"))
    }
    async fn storage_pools(&self) -> CoreResult<Vec<StoragePoolStatus>> {
        Err(unsupported("storage pools"))
    }
    /// Keeps the current content of all disks in their pools. A failure leaves nothing behind
    /// that [`HypervisorBackend::delete_snapshot`] does not remove.
    async fn take_snapshot(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _name: &str,
    ) -> CoreResult<TakenSnapshot> {
        Err(unsupported("snapshots"))
    }
    /// Gives `disks` of a stopped workload the content they had. Only a [`CoreError::Hypervisor`]
    /// can mean that some of them have changed already, and then it has to be repeated. `stack`
    /// holds the settings the services in the snapshot were deployed with.
    async fn restore_snapshot(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _name: &str,
        _disks: &[String],
        _stack: Option<&StackConfig>,
    ) -> CoreResult<()> {
        Err(unsupported("snapshots"))
    }
    /// Deletes what there is of a snapshot. Succeeds if there is nothing.
    async fn delete_snapshot(&self, _vmid: u32, _workload_id: Uuid, _name: &str) -> CoreResult<()> {
        Err(unsupported("snapshots"))
    }
    /// Changes the target size of a workload with dynamic memory.
    async fn resize_memory(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _target_mib: u64,
    ) -> CoreResult<()> {
        Err(unsupported("resizing memory"))
    }
    /// Starts a stopped workload from a rescue medium once. The next start is a normal one.
    async fn start_rescue(&self, _workload_id: Uuid, _spec: &RescueBootSpec) -> CoreResult<()> {
        Err(unsupported("rescue boot"))
    }
    /// Starts moving a disk to another storage pool while the workload keeps running.
    async fn begin_disk_move(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _disk_id: &str,
        _target_pool: &str,
    ) -> CoreResult<DiskMoveStart> {
        Err(unsupported("moving disks"))
    }
    async fn disk_move_progress(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _disk_id: &str,
    ) -> CoreResult<DiskMoveProgress> {
        Err(unsupported("moving disks"))
    }
    /// Switches the workload over to the destination and deletes the source.
    async fn finish_disk_move(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _disk_id: &str,
    ) -> CoreResult<()> {
        Err(unsupported("moving disks"))
    }
    /// Abandons a move and deletes the incomplete copy. Succeeds if there is nothing to abandon.
    async fn cancel_disk_move(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _disk_id: &str,
    ) -> CoreResult<()> {
        Err(unsupported("moving disks"))
    }
    /// Flushes and freezes guest file systems and returns how many. The backend thaws them after
    /// `max_secs` at the latest.
    async fn freeze_guest(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _max_secs: u64,
    ) -> CoreResult<u32> {
        Err(unsupported("guest agent"))
    }
    async fn thaw_guest(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<u32> {
        Err(unsupported("guest agent"))
    }
    async fn guest_interfaces(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
    ) -> CoreResult<Vec<GuestInterface>> {
        Err(unsupported("guest agent"))
    }
    // Container operations.

    /// Takes the place of [`HypervisorBackend::provision_workload`] for a container or stack that
    /// begins with the content of another one. It gets an identity of its own.
    async fn clone_workload(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _source: &CloneSource,
        _provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        Err(unsupported("copying containers"))
    }

    /// Loads and pulls the images of a stopped or running stack and replaces its services. Fails
    /// before changing anything if the Compose file is not acceptable.
    async fn deploy_stack(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _stack: &StackConfig,
        _secrets: &StackSecrets,
    ) -> CoreResult<()> {
        Err(unsupported("Compose stacks"))
    }
    /// Makes a [`HypervisorBackend::deploy_stack`] in progress fail soon if it has not replaced
    /// anything yet, because something more urgent has to happen. Safe to call at any time.
    async fn interrupt_deployment(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<()> {
        Ok(())
    }
    async fn service_status(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
    ) -> CoreResult<Vec<ServiceStatus>> {
        Err(unsupported("Compose stacks"))
    }
    /// Last lines a container or service has written. The content is controlled by the guest.
    async fn logs(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _service: Option<&str>,
        _lines: u32,
    ) -> CoreResult<String> {
        Err(unsupported("reading logs"))
    }
    /// Starts a shell with administrator rights inside a running container, or connects to the
    /// serial console of a VM.
    async fn open_terminal(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _request: &TerminalRequest,
    ) -> CoreResult<TerminalSession> {
        Err(unsupported("terminals"))
    }
    /// Connects to the screen, keyboard, and mouse of a running VM. The bytes are those of the
    /// remote framebuffer protocol (RFC 6143) without authentication.
    async fn open_display(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<TerminalSession> {
        Err(unsupported("screens"))
    }
    /// Changes CPU and memory limits, immediately if the workload is running.
    async fn set_limits(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _vcpus: u16,
        _memory_mib: u64,
    ) -> CoreResult<()> {
        Err(unsupported("changing limits"))
    }
    /// Changes the share of processor time, immediately if the workload is running.
    async fn set_cpu_control(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _control: &CpuControl,
    ) -> CoreResult<()> {
        Err(unsupported("processor limits"))
    }
    /// Tells a stopped system container which USB devices of the host it gets at its next start.
    async fn set_usb_devices(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _devices: &[UsbPassthrough],
    ) -> CoreResult<()> {
        Err(unsupported("USB devices of the host"))
    }
    async fn workload_usage(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<ContainerUsage> {
        Err(unsupported("container usage"))
    }
    /// MagicDNS name of a container that has joined a tailnet.
    async fn tailscale_name(&self, _vmid: u32) -> CoreResult<Option<String>> {
        Ok(None)
    }

    // Moving to other hosts.

    /// Files the host keeps for a workload besides its disks. Possible at any time.
    async fn host_files(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<Vec<HostFile>> {
        Ok(Vec::new())
    }
    /// Takes over a stopped workload whose disks are already here, because both hosts see them.
    async fn adopt_workload(&self, spec: &Workload, _files: &[HostFile]) -> CoreResult<()> {
        self.define_workload(spec).await
    }
    /// Describes a workload for the host that shall take it over. Fails if it cannot move. It
    /// keeps running if it does.
    async fn offer_migration(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<MigrationOffer> {
        Err(unsupported("moving workloads to other hosts"))
    }
    /// Gets ready to receive a workload. What this creates counts as incomplete until
    /// [`HypervisorBackend::finish_migration`].
    async fn accept_migration(&self, _offer: &MigrationOffer) -> CoreResult<()> {
        Err(unsupported("moving workloads to other hosts"))
    }
    /// Answers a connection of the sender.
    async fn open_migration_channel(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _channel: &str,
    ) -> CoreResult<BoxedStream> {
        Err(unsupported("moving workloads to other hosts"))
    }
    /// Sends everything. Afterwards the workload does not run any more, and the other host has a
    /// complete copy that does not run yet. If this fails or is dropped,
    /// [`HypervisorBackend::resume_workload`] has to follow.
    async fn send_migration(
        &self,
        _offer: &MigrationOffer,
        _link: SharedLink,
        _progress: Arc<Progress>,
    ) -> CoreResult<()> {
        Err(unsupported("moving workloads to other hosts"))
    }
    /// Lets the workload continue here after a migration that was called off.
    async fn resume_workload(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<()> {
        Ok(())
    }
    /// Starts to run a workload that has arrived, if it ran before. Can be repeated.
    async fn finish_migration(&self, _spec: &Workload) -> CoreResult<()> {
        Ok(())
    }
    /// Stops and removes what this host still has of a workload that belongs to another one. The
    /// content of shared pools is left alone. Can be repeated.
    async fn release_workload(&self, _spec: &Workload) -> CoreResult<()> {
        Ok(())
    }
    /// Workloads this host has something of, whether it knows them or not.
    async fn traces(&self) -> CoreResult<Vec<(u32, Uuid)>> {
        Ok(Vec::new())
    }

    /// Asks registries whether the images of a running stack have newer versions. Finds none if
    /// this host must not contact registries.
    async fn newer_images(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _stack: &StackConfig,
        _secrets: &StackSecrets,
    ) -> CoreResult<Vec<ImageUpdate>> {
        Ok(Vec::new())
    }

    // Copies outside of the cluster.

    /// Holds on to the content that all disks have at this moment, so that it can be read while
    /// the workload goes on. Replaces an earlier export. The result describes a workload that
    /// does not run.
    async fn begin_export(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<MigrationOffer> {
        Err(unsupported("copying workloads to other sites"))
    }
    /// Moments since when the backend knows which parts of the disks have changed, the latest one
    /// first. They are forgotten whenever the workload stops or moves.
    async fn export_marks(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<Vec<Uuid>> {
        Ok(Vec::new())
    }
    /// Like [`HypervisorBackend::begin_export`]. A backend that cannot remember changes ignores
    /// `marks`.
    async fn begin_marked_export(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _marks: &ExportMarks,
    ) -> CoreResult<MigrationOffer> {
        self.begin_export(vmid, workload_id).await
    }
    /// The parts of a disk of the export that may have changed since [`ExportMarks::since`], or
    /// `None` if that is not known.
    async fn export_changes(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _disk_id: &str,
    ) -> CoreResult<Option<Vec<Range<u64>>>> {
        Ok(None)
    }
    /// Forgets moments that nobody will ask for any more.
    async fn drop_export_marks(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _marks: &[Uuid],
    ) -> CoreResult<()> {
        Ok(())
    }
    /// Opens a disk of the export for reading.
    async fn open_export(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _disk_id: &str,
    ) -> CoreResult<BoxedDisk> {
        Err(unsupported("copying workloads to other sites"))
    }
    /// Fails if the content was not held on to until now, so that what was read is worthless. Can
    /// be repeated.
    async fn end_export(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<()> {
        Ok(())
    }
    /// Opens a disk of a workload that was announced with
    /// [`HypervisorBackend::accept_migration`], to fill it.
    async fn open_restore(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _disk_id: &str,
    ) -> CoreResult<BoxedDisk> {
        Err(unsupported("restoring workloads"))
    }
    /// Copies what a VM still reads from [`MigrationOffer::backing`] to its own disks, whether it
    /// runs or not. Can be repeated and goes on where it was interrupted. It must not be started
    /// or stopped while its disks are copied, unless it is running.
    async fn settle_restore(
        &self,
        _vmid: u32,
        _workload_id: Uuid,
        _progress: &Progress,
    ) -> CoreResult<()> {
        Err(unsupported("instant recovery"))
    }
    /// Bytes a running VM has read from its disks since it was started.
    async fn disk_reads(&self, _vmid: u32, _workload_id: Uuid) -> CoreResult<u64> {
        Err(unsupported("instant recovery"))
    }

    /// Measures how fast a storage pool is, which slows everything else in it down for a while.
    async fn measure_pool(&self, _pool: &str) -> CoreResult<PoolBenchmark> {
        Err(unsupported("benchmarks"))
    }

    // Host devices.

    async fn host_pci_devices(&self) -> CoreResult<Vec<HostPciDevice>> {
        Err(unsupported("PCI passthrough"))
    }
    /// Sets the number of SR-IOV virtual functions of a physical device.
    async fn set_sriov_vfs(&self, _address: &str, _count: u16) -> CoreResult<()> {
        Err(unsupported("SR-IOV"))
    }
}

fn unsupported(feature: &str) -> CoreError {
    CoreError::Unsupported(format!("{feature} is not available on this hypervisor"))
}

/// Pluggable host OS boundary isolating host introspection from upper daemon/API layers
/// so a future pure-Rust OS/kernel adapter can replace Linux host adapters cleanly.
pub trait HostOsAdapter: Send + Sync {
    fn adapter_name(&self) -> &'static str;
    fn hostname(&self) -> CoreResult<String>;
    fn sample_local_node(&self) -> CoreResult<ClusterNode>;
    fn cpus(&self) -> u16 {
        std::thread::available_parallelism()
            .map_or(1, |cpus| u16::try_from(cpus.get()).unwrap_or(u16::MAX))
    }
    /// Same for all hosts between which guests with the CPU of the host can move.
    fn cpu_signature(&self) -> String {
        String::new()
    }
    /// Current power draw.
    fn watts(&self) -> Option<f32> {
        None
    }
    /// What all disks and network cards have moved since the host started.
    fn traffic(&self) -> Option<Traffic> {
        None
    }
}

/// Category of encrypted credential stored in the `redb` Secrets Vault (Argon2id + AES-256-GCM).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretKind {
    SshKey,
    TailscaleAuthKey,
    S3Credential,
    WebhookToken,
    /// Password of the administrator account created inside a guest.
    GuestPassword,
    /// Password of an account on another hypervisor, to import workloads from it.
    HypervisorPassword,
    /// Password or token of an account at an image registry.
    RegistryPassword,
    /// Secret for the services of a stack.
    StackSecret,
}

impl SecretKind {
    /// Stable identifier, identical to the serialized form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SshKey => "ssh_key",
            Self::TailscaleAuthKey => "tailscale_auth_key",
            Self::S3Credential => "s3_credential",
            Self::WebhookToken => "webhook_token",
            Self::GuestPassword => "guest_password",
            Self::HypervisorPassword => "hypervisor_password",
            Self::RegistryPassword => "registry_password",
            Self::StackSecret => "stack_secret",
        }
    }
}

/// Metadata for an encrypted vault item (plaintext is never serialized into logs or list responses).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretEntry {
    pub id: Uuid,
    pub project_id: String,
    pub name: String,
    pub kind: SecretKind,
    pub created_utc: String,
}

/// Threshold metric evaluated by the built-in alert engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertMetric {
    CpuPct,
    ZfsCapacityPct,
    NvmeTempC,
}

/// User-defined alert rule dispatching to Android push and Webhooks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlertRule {
    pub id: Uuid,
    pub project_id: String,
    pub metric: AlertMetric,
    pub threshold: f32,
    pub duration_secs: u32,
    pub enabled: bool,
}

/// One-click rescue boot from an ISO of the library. Every VM already has a serial console.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescueBootSpec {
    pub vmid: u32,
    pub rescue_iso_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_spec_converts_gb_and_mb() -> CoreResult<()> {
        let mb = MemorySpec::new(512, MemoryUnit::Mb)?;
        assert_eq!(mb.to_mib(), 512);

        let gb = MemorySpec::new(4, MemoryUnit::Gb)?;
        assert_eq!(gb.to_mib(), 4096);

        assert!(MemorySpec::new(0, MemoryUnit::Mb).is_err());
        Ok(())
    }

    const ALL_STATUSES: [WorkloadStatus; 9] = [
        WorkloadStatus::Running,
        WorkloadStatus::Stopped,
        WorkloadStatus::Paused,
        WorkloadStatus::Migrating,
        WorkloadStatus::Isolated,
        WorkloadStatus::Starting,
        WorkloadStatus::Stopping,
        WorkloadStatus::Error,
        WorkloadStatus::Unknown,
    ];

    #[test]
    fn isolated_workload_cannot_reach_running_without_stopped() {
        assert!(!WorkloadStatus::Isolated.can_transition_to(WorkloadStatus::Running));
        assert!(WorkloadStatus::Isolated.can_transition_to(WorkloadStatus::Stopped));

        // Walk every path out of `Isolated` that avoids `Stopped`.
        let mut reachable = vec![WorkloadStatus::Isolated];
        let mut cursor = 0;
        while let Some(current) = reachable.get(cursor).copied() {
            for next in ALL_STATUSES {
                if next != WorkloadStatus::Stopped
                    && current.can_transition_to(next)
                    && !reachable.contains(&next)
                {
                    reachable.push(next);
                }
            }
            cursor += 1;
        }
        assert!(!reachable.contains(&WorkloadStatus::Running));
    }

    #[test]
    fn status_transitions_reject_self_loops_and_allow_normal_lifecycle() {
        for status in ALL_STATUSES {
            assert!(!status.can_transition_to(status));
        }
        for (from, to) in [
            (WorkloadStatus::Stopped, WorkloadStatus::Starting),
            (WorkloadStatus::Starting, WorkloadStatus::Running),
            (WorkloadStatus::Running, WorkloadStatus::Stopping),
            (WorkloadStatus::Stopping, WorkloadStatus::Stopped),
            (WorkloadStatus::Running, WorkloadStatus::Isolated),
        ] {
            assert!(from.can_transition_to(to), "{from:?} -> {to:?}");
        }
    }

    #[test]
    fn secret_kind_identifier_matches_serialized_form() -> Result<(), serde_json::Error> {
        for kind in [
            SecretKind::SshKey,
            SecretKind::TailscaleAuthKey,
            SecretKind::S3Credential,
            SecretKind::WebhookToken,
            SecretKind::GuestPassword,
        ] {
            assert_eq!(
                serde_json::to_string(&kind)?,
                format!("\"{}\"", kind.as_str())
            );
        }
        Ok(())
    }
}
