//! What the phone shows, without the parts that only matter elsewhere.

use whiter_client::{
    AppOffer, AppSetting, AppSettingKind, AppUpdates, BackupPoint, ClusterOverview, Details,
    Energy, HostHealth, InstalledApp, NetworkState, NodeOverview, Recovery, Repository, RouteState,
    ServerTask, StoredBackups, TaskState, TokenState, TunnelState, UserPublicView, UserRole, Words,
};
use whiter_core::{
    AlertMetric, AlertRule, ClusterNode, HistoryRange, HistoryView, JitApproval, NicNetwork,
    ROOT_DISK, Segment, Snapshot, SnapshotContent, SnapshotState, StorageForecast,
    StoragePoolStatus, TailnetStatus, Workload, WorkloadKind, WorkloadStatus,
};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Role {
    Admin,
    Operator,
    ReadOnly,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct User {
    pub username: String,
    pub role: Role,
    pub projects: Vec<String>,
    pub has_second_factor: bool,
    pub must_change_password: bool,
    pub disabled: bool,
}

impl From<UserPublicView> for User {
    fn from(user: UserPublicView) -> Self {
        Self {
            username: user.username,
            role: match user.role {
                UserRole::Admin => Role::Admin,
                UserRole::Operator => Role::Operator,
                UserRole::ReadOnly => Role::ReadOnly,
            },
            projects: user.allowed_projects,
            has_second_factor: user.mfa_enabled,
            must_change_password: user.must_change_password,
            disabled: user.disabled,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Host {
    pub name: String,
    pub online: bool,
    pub standby: bool,
    pub maintenance: bool,
    /// Runs nothing, and only counts for the majority of the cluster.
    pub witness: bool,
    pub cpu_pct: f32,
    pub memory_used: u64,
    pub memory_total: u64,
    pub disk_iops: f32,
    /// From 0 to 100, that of the worst disk.
    pub health_pct: u8,
    pub watts: Option<f32>,
}

impl From<ClusterNode> for Host {
    fn from(node: ClusterNode) -> Self {
        Self {
            name: node.name,
            online: true,
            standby: false,
            witness: false,
            maintenance: node.maintenance_mode,
            cpu_pct: node.cpu_usage_pct,
            memory_used: node.memory_used_mib * MIB,
            memory_total: node.memory_total_mib * MIB,
            disk_iops: node.disk_iops,
            health_pct: node.smart_health_pct,
            watts: None,
        }
    }
}

impl From<NodeOverview> for Host {
    fn from(overview: NodeOverview) -> Self {
        Self {
            online: overview.online,
            standby: overview.standby,
            witness: overview.witness,
            watts: overview.watts,
            ..overview.node.into()
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct ClusterState {
    pub name: String,
    pub hosts: Vec<Host>,
    /// What needs the attention of people.
    pub problems: Vec<String>,
}

impl From<ClusterOverview> for ClusterState {
    fn from(cluster: ClusterOverview) -> Self {
        Self {
            name: cluster.name,
            hosts: cluster.nodes.into_iter().map(Into::into).collect(),
            problems: cluster.problems,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Kind {
    Vm,
    Container,
    Stack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Status {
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

impl From<WorkloadStatus> for Status {
    fn from(status: WorkloadStatus) -> Self {
        match status {
            WorkloadStatus::Running => Self::Running,
            WorkloadStatus::Stopped => Self::Stopped,
            WorkloadStatus::Paused => Self::Paused,
            WorkloadStatus::Migrating => Self::Migrating,
            WorkloadStatus::Isolated => Self::Isolated,
            WorkloadStatus::Starting => Self::Starting,
            WorkloadStatus::Stopping => Self::Stopping,
            WorkloadStatus::Error => Self::Error,
            WorkloadStatus::Unknown => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DiskItem {
    pub id: String,
    pub size: u64,
    pub pool: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct WorkloadItem {
    pub id: String,
    pub vmid: u32,
    pub name: String,
    pub project: String,
    pub kind: Kind,
    pub status: Status,
    pub host: String,
    pub vcpus: u16,
    pub memory: u64,
    pub address: Option<String>,
    /// Name in the tailnet.
    pub tailnet_name: Option<String>,
    pub has_vtpm: bool,
    pub is_template: bool,
    pub disks: Vec<DiskItem>,
    /// Names of the networks that it is connected to, each one once.
    pub networks: Vec<String>,
    /// Without a network of its own, it may still use the one of the host.
    pub uses_host_network: bool,
    /// What a stack consists of.
    pub compose: Option<String>,
    /// To find it by.
    pub tags: Vec<String>,
    pub notes: String,
}

/// Names of the networks, and whether the one of the host is used.
fn networks_of(workload: &Workload) -> (Vec<String>, bool) {
    let mut networks: Vec<String> = Vec::new();
    // Applications publish their ports on the host.
    let mut uses_host = workload.stack.is_some();
    let containers = workload.container.iter().flat_map(|one| &one.nics);
    let mut bridges: Vec<&String> = containers.map(|nic| &nic.bridge).collect();
    for nic in workload.vm.iter().flat_map(|vm| &vm.nics) {
        match &nic.network {
            NicNetwork::Bridge { bridge, .. } => bridges.push(bridge),
            NicNetwork::User => uses_host = true,
            NicNetwork::Isolated => {}
        }
    }
    for bridge in bridges {
        if !networks.contains(bridge) {
            networks.push(bridge.clone());
        }
    }
    (networks, uses_host)
}

fn disks_of(workload: &Workload) -> Vec<DiskItem> {
    let machine = workload.vm.iter().flat_map(|vm| &vm.disks);
    let machine = machine.map(|disk| (disk.id.as_str(), disk.size_gib, &disk.pool));
    let container = workload.container.iter().map(|one| &one.disk);
    let roots = container.chain(workload.stack.iter().map(|one| &one.disk));
    machine
        .chain(roots.map(|disk| (ROOT_DISK, disk.size_gib, &disk.pool)))
        .map(|(id, size_gib, pool)| DiskItem {
            id: id.to_owned(),
            size: u64::from(size_gib) * GIB,
            pool: pool.clone(),
        })
        .collect()
}

impl From<Workload> for WorkloadItem {
    fn from(workload: Workload) -> Self {
        let (networks, uses_host_network) = networks_of(&workload);
        Self {
            disks: disks_of(&workload),
            networks,
            uses_host_network,
            id: workload.id.to_string(),
            vmid: workload.vmid,
            name: workload.name,
            project: workload.project_id,
            kind: match workload.kind {
                WorkloadKind::KvmVm => Kind::Vm,
                WorkloadKind::LxcCt => Kind::Container,
                WorkloadKind::OciCompose => Kind::Stack,
            },
            status: workload.status.into(),
            host: workload.node,
            vcpus: workload.vcpus,
            memory: workload.memory.to_mib() * MIB,
            address: workload.ip_address,
            tailnet_name: workload.tailscale_dns,
            has_vtpm: workload.shielded_vtpm,
            is_template: workload.vm.is_some_and(|vm| vm.template),
            compose: workload.stack.map(|stack| stack.compose),
            tags: workload.labels.tags.into_iter().collect(),
            notes: workload.labels.notes,
        }
    }
}

/// Load of a workload at the moment.
#[derive(Debug, Clone, uniffi::Record)]
pub struct Usage {
    pub vmid: u32,
    /// In percent of one CPU, so it can exceed 100.
    pub cpu_pct: f32,
    pub memory: u64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct RestorePoint {
    pub id: String,
    pub taken_utc: String,
    pub disk_bytes: u64,
    /// Nobody can delete it before.
    pub protected_until_utc: Option<String>,
}

impl From<BackupPoint> for RestorePoint {
    fn from(point: BackupPoint) -> Self {
        Self {
            id: point.id.to_string(),
            taken_utc: point.taken_utc,
            disk_bytes: point.disk_bytes,
            protected_until_utc: point.protected_until_utc,
        }
    }
}

/// Everything that a repository has of one workload.
#[derive(Debug, Clone, uniffi::Record)]
pub struct BackupSet {
    pub repository: String,
    pub workload_id: String,
    pub vmid: u32,
    pub name: String,
    pub project: String,
    pub stored_bytes: u64,
    pub points: Vec<RestorePoint>,
}

impl BackupSet {
    pub(crate) fn new(repository: &str, stored: StoredBackups) -> Self {
        Self {
            repository: repository.to_owned(),
            workload_id: stored.workload_id.to_string(),
            vmid: stored.vmid,
            name: stored.name,
            project: stored.project_id,
            stored_bytes: stored.stored_bytes,
            points: stored.points.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct StackService {
    pub name: String,
    pub image: String,
    pub state: String,
    pub health: Option<String>,
    pub ports: Vec<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct AuditEntry {
    pub time_utc: String,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub outcome: String,
    /// A language model did it.
    pub via_mcp: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SnapshotPhase {
    /// It is being taken, or that has failed. Nothing can go back to it.
    Incomplete,
    Ready,
    Deleting,
}

/// How a workload finds its disks when it goes back to a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SnapshotQuality {
    /// It was switched off.
    Stopped,
    /// Its file systems were written out before.
    FileSystems,
    /// As if the power had failed at that moment.
    PowerLoss,
}

/// Earlier state of the disks of a workload, next to them.
#[derive(Debug, Clone, uniffi::Record)]
pub struct SnapshotItem {
    pub name: String,
    pub description: String,
    pub created_utc: String,
    pub created_by: String,
    pub phase: SnapshotPhase,
    pub quality: SnapshotQuality,
}

impl From<&Snapshot> for SnapshotItem {
    fn from(snapshot: &Snapshot) -> Self {
        Self {
            name: snapshot.name.clone(),
            description: snapshot.description.clone(),
            created_utc: snapshot.created_at.to_rfc3339(),
            created_by: snapshot.created_by.clone(),
            phase: match snapshot.state {
                SnapshotState::Incomplete => SnapshotPhase::Incomplete,
                SnapshotState::Ready => SnapshotPhase::Ready,
                SnapshotState::Deleting => SnapshotPhase::Deleting,
            },
            quality: match snapshot.content {
                SnapshotContent::Stopped => SnapshotQuality::Stopped,
                SnapshotContent::FileSystems => SnapshotQuality::FileSystems,
                SnapshotContent::PowerLoss => SnapshotQuality::PowerLoss,
            },
        }
    }
}

/// About a single workload.
#[derive(Debug, Clone, uniffi::Record)]
pub struct WorkloadDetails {
    pub addresses: Vec<String>,
    /// The newest one first.
    pub snapshots: Vec<SnapshotItem>,
    /// Snapshot that the workload could not go back to completely. It does not start until it can.
    pub restoring: Option<String>,
    pub services: Vec<StackService>,
    pub autostart: bool,
    pub high_availability: bool,
    pub backups: Vec<BackupSet>,
    pub audit: Vec<AuditEntry>,
}

impl From<Details> for WorkloadDetails {
    fn from(details: Details) -> Self {
        let snapshots = details.snapshots().map(Into::into).collect();
        let restoring = details.snapshots.and_then(|known| known.restoring);
        let services = details.services.into_iter().map(|service| StackService {
            name: service.name,
            image: service.image,
            state: service.state,
            health: service.health,
            ports: service.ports,
        });
        let backups = details.backups.into_iter();
        Self {
            snapshots,
            restoring,
            addresses: details.addresses,
            services: services.collect(),
            autostart: details.policy.as_ref().is_some_and(|known| known.autostart),
            high_availability: details
                .policy
                .as_ref()
                .is_some_and(|known| known.high_availability),
            backups: backups
                .map(|(repository, stored)| BackupSet::new(&repository, stored))
                .collect(),
            audit: details.audit.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<whiter_client::AuditRecord> for AuditEntry {
    fn from(record: whiter_client::AuditRecord) -> Self {
        Self {
            time_utc: record.timestamp_utc,
            actor: record.actor,
            action: record.action,
            target: record.target,
            outcome: record.outcome,
            via_mcp: record.via_mcp,
        }
    }
}

/// The same in both languages.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Wording {
    pub en: String,
    pub tr: String,
}

impl From<Words> for Wording {
    fn from(words: Words) -> Self {
        Self {
            en: words.en,
            tr: words.tr,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum QuestionKind {
    Text,
    Address,
    Port,
    Timezone,
    Choice,
    /// Has to be accepted.
    Agreement,
    Password,
    /// Name of a folder that is shared. Without one, the application keeps the files itself.
    Folder,
}

/// What someone has to say before an application is installed.
#[derive(Debug, Clone, uniffi::Record)]
pub struct StoreQuestion {
    pub name: String,
    pub label: Wording,
    pub kind: QuestionKind,
    pub proposal: Option<String>,
    pub options: Vec<String>,
    /// What has to be accepted.
    pub url: Option<String>,
}

impl StoreQuestion {
    /// `None` if nobody is asked.
    fn new(setting: AppSetting) -> Option<Self> {
        let kind = match setting.kind {
            AppSettingKind::Text => QuestionKind::Text,
            AppSettingKind::Address | AppSettingKind::HostAddress => QuestionKind::Address,
            AppSettingKind::Share => QuestionKind::Folder,
            AppSettingKind::Port => QuestionKind::Port,
            AppSettingKind::Timezone => QuestionKind::Timezone,
            AppSettingKind::Choice => QuestionKind::Choice,
            AppSettingKind::Agreement => QuestionKind::Agreement,
            AppSettingKind::Password => QuestionKind::Password,
            AppSettingKind::Generated => return None,
        };
        Some(Self {
            name: setting.name,
            label: setting.label?.into(),
            kind,
            proposal: setting.default,
            options: setting.options,
            url: setting.url,
        })
    }
}

/// Application that can be installed with a few answers.
#[derive(Debug, Clone, uniffi::Record)]
pub struct StoreApp {
    pub id: String,
    pub name: String,
    /// Such as `media`.
    pub category: String,
    pub about: Wording,
    pub website: String,
    pub memory: u64,
    pub disk_gib: u32,
    pub questions: Vec<StoreQuestion>,
    /// What to do after the installation.
    pub after: Option<Wording>,
}

impl From<AppOffer> for StoreApp {
    fn from(offer: AppOffer) -> Self {
        let questions = offer.settings.into_iter().filter_map(StoreQuestion::new);
        Self {
            questions: questions.collect(),
            id: offer.id,
            name: offer.name,
            category: offer.category,
            about: offer.about.into(),
            website: offer.website,
            memory: offer.memory_mib * MIB,
            disk_gib: offer.disk_gib,
            after: offer.after.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct StoreLink {
    /// Only if there are several.
    pub name: Option<Wording>,
    pub address: String,
    /// Whether a browser can open it.
    pub is_page: bool,
}

/// Stack that was made from an application.
#[derive(Debug, Clone, uniffi::Record)]
pub struct StoreInstallation {
    pub vmid: u32,
    pub app: String,
    pub links: Vec<StoreLink>,
}

impl StoreInstallation {
    pub(crate) fn new(app: InstalledApp, endpoint: &str) -> Self {
        let links = app.links.iter().map(|link| StoreLink {
            name: link.name.clone().map(Into::into),
            address: app.address(link, endpoint),
            is_page: link.is_page(),
        });
        Self {
            vmid: app.vmid,
            links: links.collect(),
            app: app.app,
        }
    }
}

/// What the registries said about the images of a stack.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct StoreUpdate {
    pub vmid: u32,
    /// Services with a newer image.
    pub services: Vec<String>,
}

impl From<AppUpdates> for StoreUpdate {
    fn from(known: AppUpdates) -> Self {
        Self {
            vmid: known.vmid,
            services: known.images.into_iter().map(|one| one.service).collect(),
        }
    }
}

/// Something destructive that waits for another person.
#[derive(Debug, Clone, uniffi::Record)]
pub struct Approval {
    pub id: String,
    pub requested_by: String,
    pub project: String,
    pub action: String,
    pub target: String,
    pub created_utc: String,
    pub expires_utc: String,
}

impl From<JitApproval> for Approval {
    fn from(ticket: JitApproval) -> Self {
        Self {
            id: ticket.id.to_string(),
            requested_by: ticket.requested_by,
            project: ticket.project_id,
            action: ticket.action,
            target: ticket.target,
            created_utc: ticket.created_utc,
            expires_utc: ticket.expires_utc,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum WorkState {
    Running,
    Completed,
    Failed,
}

/// Something long that anyone has started.
#[derive(Debug, Clone, uniffi::Record)]
pub struct TaskItem {
    pub id: String,
    pub host: String,
    pub action: String,
    pub target: String,
    pub state: WorkState,
    /// Between 0 and 1, if it is known.
    pub share: Option<f32>,
    pub error: Option<String>,
    pub created_utc: String,
}

impl From<ServerTask> for TaskItem {
    fn from(task: ServerTask) -> Self {
        Self {
            id: task.id.to_string(),
            host: task.node,
            action: task.action,
            target: task.target,
            state: match task.state {
                TaskState::Running => WorkState::Running,
                TaskState::Completed => WorkState::Completed,
                TaskState::Failed => WorkState::Failed,
            },
            share: share(task.done_bytes, task.total_bytes),
            error: task.error,
            created_utc: task.created_utc,
        }
    }
}

pub(crate) fn share(done: u64, total: u64) -> Option<f32> {
    (total > 0).then(|| (done as f64 / total as f64).clamp(0.0, 1.0) as f32)
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Pool {
    pub name: String,
    pub kind: String,
    pub online: bool,
    pub total: u64,
    pub free: u64,
    /// Missing until enough is known about it.
    pub trend: Option<PoolTrend>,
}

/// How the content of a pool changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct PoolTrend {
    /// Negative if it becomes less.
    pub bytes_per_day: i64,
    /// Missing if it will not be full within a year.
    pub full_in_days: Option<u32>,
}

impl From<StorageForecast> for PoolTrend {
    fn from(known: StorageForecast) -> Self {
        Self {
            bytes_per_day: known.bytes_per_day,
            full_in_days: known.full_in_days,
        }
    }
}

impl From<StoragePoolStatus> for Pool {
    fn from(pool: StoragePoolStatus) -> Self {
        use whiter_core::StorageKind::{CephRbd, Directory, LvmThin, Zfs};
        let kind = match pool.kind {
            Directory => "Directory",
            Zfs => "ZFS",
            LvmThin => "LVM-Thin",
            CephRbd => "Ceph RBD",
        };
        Self {
            name: pool.name,
            kind: kind.to_owned(),
            online: pool.online,
            total: pool.total_bytes,
            free: pool.available_bytes,
            trend: pool.forecast.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Disk {
    pub device: String,
    pub model: String,
    pub capacity: u64,
    pub is_failing: bool,
    pub remaining_pct: Option<u8>,
    pub temperature_c: Option<i32>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Health {
    pub host: String,
    pub score: u8,
    pub disks: Vec<Disk>,
    pub watts: Option<f32>,
}

impl From<HostHealth> for Health {
    fn from(health: HostHealth) -> Self {
        let disks = health.disks.into_iter().map(|disk| Disk {
            device: disk.device,
            model: disk.model,
            capacity: disk.capacity_bytes,
            is_failing: disk.failing,
            remaining_pct: disk.remaining_pct,
            temperature_c: disk.temperature_c,
        });
        Self {
            host: health.node,
            score: health.score,
            disks: disks.collect(),
            watts: health.watts,
        }
    }
}

/// Power that all hosts have used since the beginning of the month.
#[derive(Debug, Clone, uniffi::Record)]
pub struct PowerUse {
    pub watts: Option<f32>,
    pub kwh: f64,
    pub cost: Option<f64>,
    pub currency: Option<String>,
}

impl From<Energy> for PowerUse {
    fn from(energy: Energy) -> Self {
        Self {
            watts: energy.watts,
            kwh: energy.kwh,
            cost: energy.cost,
            currency: energy.price.map(|price| price.currency),
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Tailnet {
    /// `Running`, `Stopped`, `NeedsLogin`, and so on, as Tailscale says it.
    pub state: String,
    pub dns_name: Option<String>,
    pub addresses: Vec<String>,
    pub name: Option<String>,
    pub peers_total: u32,
    pub peers_online: u32,
    pub warnings: Vec<String>,
}

impl From<TailnetStatus> for Tailnet {
    fn from(status: TailnetStatus) -> Self {
        let count = |peers| u32::try_from(peers).unwrap_or(u32::MAX);
        Self {
            state: status.state,
            dns_name: status.dns_name,
            addresses: status.addresses.iter().map(ToString::to_string).collect(),
            name: status.tailnet,
            peers_total: count(status.peers_total),
            peers_online: count(status.peers_online),
            warnings: status.warnings,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct TunnelPeerItem {
    pub name: String,
    pub public_key: String,
    pub allowed: Vec<String>,
    /// Seconds since 1970.
    pub last_handshake: Option<u64>,
    pub received: u64,
    pub sent: u64,
}

/// WireGuard interface of a host.
#[derive(Debug, Clone, uniffi::Record)]
pub struct TunnelItem {
    pub name: String,
    pub host: Option<String>,
    pub address: String,
    pub port: u16,
    pub public_key: String,
    pub active: bool,
    pub error: Option<String>,
    pub peers: Vec<TunnelPeerItem>,
}

impl From<TunnelState> for TunnelItem {
    fn from(state: TunnelState) -> Self {
        let status = state.status;
        let peers = state.tunnel.peers.into_iter().map(|peer| {
            let seen = status
                .iter()
                .find(|seen| seen.public_key == peer.public_key);
            TunnelPeerItem {
                name: peer.name,
                allowed: peer.allowed_ips.iter().map(ToString::to_string).collect(),
                last_handshake: seen.and_then(|seen| seen.last_handshake),
                received: seen.map_or(0, |seen| seen.received_bytes),
                sent: seen.map_or(0, |seen| seen.sent_bytes),
                public_key: peer.public_key,
            }
        });
        Self {
            peers: peers.collect(),
            name: state.tunnel.name,
            host: state.tunnel.node,
            address: state.tunnel.address.to_string(),
            port: state.tunnel.listen_port,
            public_key: state.tunnel.public_key,
            active: state.active,
            error: state.error,
        }
    }
}

/// How far the past goes back that is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum PastRange {
    Hour,
    Day,
    Week,
    Month,
    Year,
}

impl From<PastRange> for HistoryRange {
    fn from(range: PastRange) -> Self {
        match range {
            PastRange::Hour => Self::Hour,
            PastRange::Day => Self::Day,
            PastRange::Week => Self::Week,
            PastRange::Month => Self::Month,
            PastRange::Year => Self::Year,
        }
    }
}

/// Averages of the time that ends at `at`. What is not known is missing.
#[derive(Debug, Clone, uniffi::Record)]
pub struct PastPoint {
    /// Seconds since 1970.
    pub at: u64,
    pub cpu_pct: Option<f32>,
    /// The highest load in that time.
    pub cpu_max_pct: Option<f32>,
    /// In bytes.
    pub memory: Option<f32>,
    /// All of these in bytes per second.
    pub disk_read: Option<f32>,
    pub disk_written: Option<f32>,
    pub net_received: Option<f32>,
    pub net_sent: Option<f32>,
    pub watts: Option<f32>,
}

/// What something has used until now.
#[derive(Debug, Clone, uniffi::Record)]
pub struct Past {
    pub since: u64,
    pub until: u64,
    /// Time between two points. A longer one is a gap.
    pub step_secs: u64,
    pub points: Vec<PastPoint>,
}

impl From<HistoryView> for Past {
    fn from(view: HistoryView) -> Self {
        let points = view.points.into_iter().map(|point| PastPoint {
            at: point.at,
            cpu_pct: point.cpu_pct,
            cpu_max_pct: point.cpu_max_pct,
            memory: point.memory_mib.map(|mib| mib * MIB as f32),
            disk_read: point.disk_read,
            disk_written: point.disk_written,
            net_received: point.net_received,
            net_sent: point.net_sent,
            watts: point.watts,
        });
        Self {
            since: view.since,
            until: view.until,
            step_secs: view.step_secs,
            points: points.collect(),
        }
    }
}

/// Address that a network has given to a workload.
#[derive(Debug, Clone, uniffi::Record)]
pub struct LeaseItem {
    pub vmid: u32,
    /// Its name in the network.
    pub name: String,
    pub address: String,
}

/// What a network is connected to.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkLink {
    /// Nothing outside of the host.
    Internal,
    /// A network card of the host.
    Uplink {
        card: String,
    },
    Vlan {
        card: String,
        number: u16,
    },
    /// Other hosts.
    Vxlan {
        number: u32,
    },
}

impl From<Segment> for NetworkLink {
    fn from(segment: Segment) -> Self {
        match segment {
            Segment::Internal => Self::Internal,
            Segment::Uplink { interface } => Self::Uplink { card: interface },
            Segment::Vlan { interface, vlan } => Self::Vlan {
                card: interface,
                number: vlan,
            },
            Segment::Vxlan { vni, .. } => Self::Vxlan { number: vni },
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct NetworkItem {
    pub name: String,
    pub description: String,
    pub project: Option<String>,
    pub link: NetworkLink,
    pub address: Option<String>,
    /// Lets its workloads reach other networks with the address of the host.
    pub has_nat: bool,
    /// Lets workloads choose a VLAN within it.
    pub is_vlan_aware: bool,
    /// Gives addresses and names to its workloads.
    pub has_dhcp: bool,
    pub leases: Vec<LeaseItem>,
    pub active: bool,
    pub error: Option<String>,
}

impl From<NetworkState> for NetworkItem {
    fn from(state: NetworkState) -> Self {
        let network = state.network;
        let leases = state.leases.into_iter().map(|lease| LeaseItem {
            vmid: lease.vmid,
            name: lease.name,
            address: lease.address.to_string(),
        });
        Self {
            name: network.name,
            description: network.description,
            project: network.project_id,
            link: network.segment.into(),
            has_nat: network.nat,
            is_vlan_aware: network.vlan_aware,
            address: network.address.map(|address| address.to_string()),
            has_dhcp: network.dhcp.is_some(),
            leases: leases.collect(),
            active: state.active,
            error: state.error,
        }
    }
}

/// Where a workload can be reached from outside.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Publication {
    pub vmid: u32,
    /// A domain, or a port in the tailnet.
    pub address: String,
}

impl Publication {
    pub(crate) fn of(state: RouteState) -> Option<Self> {
        let route = state.route;
        let tailnet = route
            .tailnet
            .map(|known| format!("Tailscale :{}", known.port));
        Some(Self {
            vmid: route.vmid,
            address: route.domain.or(tailnet)?,
        })
    }
}

/// Permanent access of a program or a language model.
#[derive(Debug, Clone, uniffi::Record)]
pub struct AccessToken {
    pub id: String,
    pub name: String,
    pub username: String,
    pub scope: String,
    pub projects: Vec<String>,
    pub is_mcp: bool,
    pub expires_utc: String,
}

impl From<TokenState> for AccessToken {
    fn from(token: TokenState) -> Self {
        Self {
            id: token.id.to_string(),
            name: token.name,
            username: token.username,
            scope: token.scope,
            projects: token.projects,
            is_mcp: token.mcp,
            expires_utc: token.expires_utc.to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct BackupRepository {
    pub name: String,
    pub path: String,
    pub available: Option<bool>,
    pub immutable: bool,
    pub protect_days: u16,
    pub total: Option<u64>,
    pub free: Option<u64>,
}

impl From<Repository> for BackupRepository {
    fn from(repository: Repository) -> Self {
        Self {
            name: repository.name,
            path: repository.path,
            available: repository.available,
            immutable: repository.immutable,
            protect_days: repository.protect_days,
            total: repository.total_bytes,
            free: repository.free_bytes,
        }
    }
}

/// A workload that still runs from a repository.
#[derive(Debug, Clone, uniffi::Record)]
pub struct RecoveryItem {
    pub vmid: u32,
    pub name: String,
    pub repository: String,
    pub purpose: String,
    pub error: Option<String>,
}

impl From<Recovery> for RecoveryItem {
    fn from(recovery: Recovery) -> Self {
        Self {
            vmid: recovery.vmid,
            name: recovery.name,
            repository: recovery.repository,
            purpose: recovery.purpose,
            error: recovery.last_error,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Metric {
    Cpu,
    Storage,
    Temperature,
}

impl From<AlertMetric> for Metric {
    fn from(metric: AlertMetric) -> Self {
        match metric {
            AlertMetric::CpuPct => Self::Cpu,
            AlertMetric::ZfsCapacityPct => Self::Storage,
            AlertMetric::NvmeTempC => Self::Temperature,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct AlertItem {
    pub id: String,
    pub project: String,
    pub metric: Metric,
    pub threshold: f32,
    pub duration_secs: u32,
    pub enabled: bool,
}

impl From<AlertRule> for AlertItem {
    fn from(rule: AlertRule) -> Self {
        Self {
            id: rule.id.to_string(),
            project: rule.project_id,
            metric: rule.metric.into(),
            threshold: rule.threshold,
            duration_secs: rule.duration_secs,
            enabled: rule.enabled,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FileKind {
    /// Disk of an installed system.
    Image,
    Iso,
    ContainerTemplate,
}

impl FileKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Iso => "iso",
            Self::ContainerTemplate => "container_template",
        }
    }
}

/// Something a workload can be made from.
#[derive(Debug, Clone, uniffi::Record)]
pub struct SourceFile {
    /// Name in the library.
    pub file: String,
    pub title: String,
    pub version: Option<String>,
    pub size: u64,
    /// Entry of the catalog that it is loaded from first. The host checks what it gets.
    pub catalog_id: Option<String>,
}

/// Key or password in the vault. Its content never leaves the server.
#[derive(Debug, Clone, uniffi::Record)]
pub struct VaultEntry {
    pub id: String,
    pub name: String,
    pub project: String,
}

/// What can be chosen for a new workload.
#[derive(Debug, Clone, uniffi::Record)]
pub struct CreateOptions {
    pub free_vmid: u32,
    pub projects: Vec<String>,
    pub hosts: Vec<String>,
    pub pools: Vec<Pool>,
    pub bridges: Vec<String>,
    pub ssh_keys: Vec<VaultEntry>,
    pub passwords: Vec<VaultEntry>,
    pub tailscale_keys: Vec<VaultEntry>,
    pub images: Vec<SourceFile>,
    pub isos: Vec<SourceFile>,
    pub templates: Vec<SourceFile>,
}

/// The few numbers on the home screen.
#[derive(Debug, Clone, uniffi::Record)]
pub struct Summary {
    pub cluster: String,
    pub running: u32,
    pub total: u32,
    pub isolated: u32,
    pub open_approvals: u32,
    pub cpu_pct: Option<f32>,
    pub memory_pct: Option<f32>,
}
