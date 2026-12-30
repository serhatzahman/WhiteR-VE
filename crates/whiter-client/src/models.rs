//! What the API answers, as far as clients show it.

use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;
use uuid::Uuid;
use whiter_core::{
    ImageUpdate, Network, Notice, ProxyRoute, ServiceStatus, Share, Snapshot, Tunnel,
    TunnelPeerStatus, UpsSettings, UpsStatus, Workload, WorkloadSnapshots, WorkloadStatus,
};

use crate::{ApiRequest, StoredBackups, TaskState, WhiteRClient};

/// What people should hear about.
#[derive(Debug, Clone, Deserialize)]
pub struct Notices {
    /// To ask for what comes next.
    pub last: u64,
    /// The oldest one first.
    pub notices: Vec<Notice>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HostHealth {
    pub node: String,
    /// From 0 to 100, that of the worst disk.
    pub score: u8,
    pub disks: Vec<DiskHealth>,
    pub watts: Option<f32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DiskHealth {
    pub device: String,
    pub model: String,
    pub capacity_bytes: u64,
    pub failing: bool,
    pub remaining_pct: Option<u8>,
    pub temperature_c: Option<i32>,
}

/// A folder that several programs and people use.
#[derive(Debug, Clone, Deserialize)]
pub struct ShareState {
    #[serde(flatten)]
    pub share: Share,
    /// Workloads that use it.
    pub used_by: Vec<u32>,
}

/// How notices are sent as e-mails.
#[derive(Debug, Clone, Deserialize)]
pub struct MailState {
    pub settings: Option<MailSettings>,
    /// Why the last one did not arrive.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MailSettings {
    pub server: String,
    pub port: u16,
    /// `tls`, `start_tls`, or `none`.
    pub security: String,
    pub username: Option<String>,
    pub from: String,
    pub to: Vec<String>,
    pub critical_only: bool,
}

/// Which version of the server a host has.
#[derive(Debug, Clone, Deserialize)]
pub struct HostUpdate {
    pub current: String,
    /// Only if it is newer.
    pub latest: Option<String>,
    /// What is new in it.
    pub page: Option<String>,
    pub checked_utc: Option<String>,
    pub problem: Option<String>,
    /// Whether the host can install it by itself.
    pub can_install: bool,
    pub installation: Installation,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Installation {
    Idle,
    Running,
    Failed { reason: String },
}

/// The battery that a host relies on when the power fails.
#[derive(Debug, Clone, Deserialize)]
pub struct UpsState {
    pub settings: Option<UpsSettings>,
    pub status: Option<UpsStatus>,
    /// Why nothing is known about it.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Energy {
    pub price: Option<EnergyPrice>,
    pub since: NaiveDate,
    pub watts: Option<f32>,
    pub kwh: f64,
    pub cost: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EnergyPrice {
    pub per_kwh: f64,
    pub currency: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuditPage {
    pub records: Vec<AuditRecord>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuditRecord {
    pub sequence: u64,
    pub timestamp_utc: String,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub via_mcp: bool,
    pub jit_approved: bool,
    pub outcome: String,
}

/// Something long that anyone has started.
#[derive(Debug, Clone, Deserialize)]
pub struct ServerTask {
    pub id: Uuid,
    pub node: String,
    pub action: String,
    pub target: String,
    pub state: TaskState,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub error: Option<String>,
    pub created_utc: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NetworkState {
    #[serde(flatten)]
    pub network: Network,
    pub active: bool,
    pub error: Option<String>,
    #[serde(default)]
    pub leases: Vec<Lease>,
}

/// An address that a network has given to a workload.
#[derive(Debug, Clone, Deserialize)]
pub struct Lease {
    pub vmid: u32,
    pub name: String,
    pub mac: String,
    pub address: std::net::Ipv4Addr,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TunnelState {
    #[serde(flatten)]
    pub tunnel: Tunnel,
    pub active: bool,
    pub error: Option<String>,
    pub status: Vec<TunnelPeerStatus>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RouteState {
    #[serde(flatten)]
    pub route: ProxyRoute,
    pub upstream: Option<String>,
    pub certificate: Option<Certificate>,
    pub tailnet_error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Certificate {
    Pending,
    Valid { expires_utc: String },
    Failed { error: String },
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenState {
    pub id: Uuid,
    pub name: String,
    pub username: String,
    pub scope: String,
    pub projects: Vec<String>,
    pub mcp: bool,
    pub expires_utc: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Repository {
    pub name: String,
    /// Directory, or address of a far place.
    pub path: String,
    pub node: Option<String>,
    /// Set if it is not a directory of a host.
    #[serde(default)]
    pub remote: Option<RemotePlace>,
    /// File system of a disk that is only connected at times.
    #[serde(default)]
    pub removable: Option<String>,
    pub immutable: bool,
    pub protect_days: u16,
    pub available: Option<bool>,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemotePlace {
    /// `s3` or `sftp`
    pub kind: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Plan {
    pub name: String,
    pub repository: String,
    pub calendar: String,
    pub timezone: String,
    pub copy_to: Option<String>,
    pub enabled: bool,
    #[serde(default)]
    pub select: PlanSelection,
}

/// What a plan backs up: everything, or what one of the lists names.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PlanSelection {
    pub all: bool,
    pub projects: Vec<String>,
    pub tags: Vec<String>,
    pub vmids: Vec<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Recovery {
    pub vmid: u32,
    pub workload_id: Uuid,
    pub name: String,
    pub repository: String,
    pub purpose: String,
    pub settles_on_its_own: bool,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Schedule {
    pub id: Uuid,
    pub name: String,
    pub calendar: String,
    pub action: serde_json::Value,
    pub enabled: bool,
    pub next_run_local: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BootEnvironment {
    pub name: String,
    pub used_bytes: u64,
    pub running: bool,
    pub default: bool,
    pub next: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LibraryItem {
    pub kind: String,
    pub name: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CatalogItem {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub os_family: String,
    pub version: String,
    pub arch: String,
    pub file_name: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub in_library: bool,
}

/// Text in both languages of the apps.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Words {
    pub en: String,
    pub tr: String,
}

/// Application that can be installed as a stack.
#[derive(Debug, Clone, Deserialize)]
pub struct AppOffer {
    pub id: String,
    pub name: String,
    /// Such as `media`.
    pub category: String,
    pub about: Words,
    pub website: String,
    pub vcpus: u16,
    pub memory_mib: u64,
    pub disk_gib: u32,
    pub settings: Vec<AppSetting>,
    /// What to do after the installation.
    pub after: Option<Words>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AppSetting {
    pub name: String,
    pub label: Option<Words>,
    pub kind: AppSettingKind,
    pub default: Option<String>,
    #[serde(default)]
    pub options: Vec<String>,
    /// What has to be accepted.
    pub url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppSettingKind {
    Address,
    Port,
    /// IPv4 address of the host.
    HostAddress,
    /// Name of a folder that is shared, or nothing.
    Share,
    Timezone,
    Choice,
    Agreement,
    Password,
    /// Nobody is asked.
    Generated,
    /// Also anything that is newer than this client.
    #[serde(other)]
    Text,
}

/// Stack that was made from an application.
#[derive(Debug, Clone, Deserialize)]
pub struct InstalledApp {
    pub vmid: u32,
    pub project_id: String,
    pub app: String,
    /// Address of its host, unless that is where the client is connected.
    pub host: Option<String>,
    pub links: Vec<InstalledLink>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InstalledLink {
    pub name: Option<Words>,
    pub scheme: String,
    pub port: u16,
    pub path: String,
}

impl InstalledApp {
    /// Where to reach `link` for somebody who is connected with `endpoint`.
    pub fn address(&self, link: &InstalledLink, endpoint: &str) -> String {
        let own = || {
            let (_, rest) = endpoint.split_once("://")?;
            let authority = rest.split('/').next()?;
            match authority.rsplit_once(':') {
                // The colons of an IPv6 address are inside of the brackets.
                Some((host, port)) if !port.contains(']') => Some(host.to_owned()),
                _ => Some(authority.to_owned()),
            }
        };
        let host = self.host.clone().or_else(own).unwrap_or_default();
        let (port, path) = (link.port, &link.path);
        if link.is_page() {
            format!("{}://{host}:{port}{path}", link.scheme)
        } else {
            format!("{host}:{port}")
        }
    }
}

/// What the registries said about the images of a stack.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AppUpdates {
    pub vmid: u32,
    pub name: String,
    pub checked_utc: String,
    /// Services with a newer image.
    #[serde(default)]
    pub images: Vec<ImageUpdate>,
    #[serde(default)]
    pub problem: Option<String>,
}

impl InstalledLink {
    /// Whether a browser can open it.
    pub fn is_page(&self) -> bool {
        matches!(self.scheme.as_str(), "http" | "https")
    }
}

/// About a single workload, loaded when it is selected.
#[derive(Debug, Clone, Default)]
pub struct Details {
    pub addresses: Vec<String>,
    pub services: Vec<ServiceStatus>,
    pub policy: Option<Policy>,
    pub snapshots: Option<WorkloadSnapshots>,
    /// Backups by repository.
    pub backups: Vec<(String, StoredBackups)>,
    pub audit: Vec<AuditRecord>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Policy {
    pub high_availability: bool,
    pub autostart: bool,
    pub priority: String,
    pub pinned: bool,
    /// Lower numbers start first after the host.
    #[serde(default)]
    pub start_order: u16,
    /// How long the next ones wait after this one.
    #[serde(default)]
    pub start_delay_secs: u32,
}

impl Details {
    /// Newest first.
    pub fn snapshots(&self) -> impl Iterator<Item = &Snapshot> {
        let all = self.snapshots.iter().flat_map(|known| &known.snapshots);
        all.rev()
    }

    /// Leaves out what the workload does not have or the user may not see.
    pub async fn load(client: &WhiteRClient, workload: &Workload) -> Self {
        let vmid = workload.vmid.to_string();
        let path = |rest: &'static [&'static str]| {
            let start = ["workloads", &vmid].into_iter();
            ApiRequest::get(&start.chain(rest.iter().copied()).collect::<Vec<_>>())
        };
        let is_running = workload.status == WorkloadStatus::Running;
        let mut details = Self::default();
        if is_running && workload.vm.is_some() {
            #[derive(Deserialize)]
            struct Interface {
                addresses: Vec<String>,
            }
            let interfaces: Result<Vec<Interface>, _> =
                client.read(&path(&["guest", "interfaces"])).await;
            let interfaces = interfaces.unwrap_or_default().into_iter();
            details.addresses = interfaces.flat_map(|card| card.addresses).collect();
        }
        if details.addresses.is_empty() {
            // Those that the host gives out itself are known without the help of the guest.
            let networks: Result<Vec<NetworkState>, _> = client.get(&["networks"]).await;
            let networks = networks.unwrap_or_default().into_iter();
            let leases = networks.flat_map(|network| network.leases);
            let own = leases.filter(|lease| lease.vmid == workload.vmid);
            details.addresses = own.map(|lease| lease.address.to_string()).collect();
        }
        if is_running && workload.stack.is_some() {
            details.services = client.read(&path(&["services"])).await.unwrap_or_default();
        }
        details.policy = client.read(&path(&["policy"])).await.ok();
        details.snapshots = client.read(&path(&["snapshots"])).await.ok();
        let repositories: Result<Vec<Repository>, _> = client
            .read(&ApiRequest::get(&["backup", "repositories"]))
            .await;
        for repository in repositories.unwrap_or_default() {
            let stored = client.list_backups(&repository.name).await;
            let own = stored.unwrap_or_default().into_iter();
            let own = own.filter(|stored| stored.workload_id == workload.id);
            details
                .backups
                .extend(own.map(|stored| (repository.name.clone(), stored)));
        }
        let audit = ApiRequest::get(&["audit"]).query("limit", "1000");
        let audit: Result<AuditPage, _> = client.read(&audit).await;
        let id = workload.id.to_string();
        details.audit = audit.map(|page| page.records).unwrap_or_default();
        details.audit.retain(|record| record.target.contains(&id));
        details
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applications_are_reached_where_the_client_is_connected() {
        let link = |scheme: &str| InstalledLink {
            name: None,
            scheme: scheme.to_owned(),
            port: 8080,
            path: "/ui".to_owned(),
        };
        let mut app = InstalledApp {
            vmid: 100,
            project_id: "p".to_owned(),
            app: "a".to_owned(),
            host: None,
            links: Vec::new(),
        };
        for (endpoint, expected) in [
            ("https://10.0.0.5:8006", "http://10.0.0.5:8080/ui"),
            ("https://ve.example.com/", "http://ve.example.com:8080/ui"),
            ("https://[fd00::1]:8006", "http://[fd00::1]:8080/ui"),
            ("https://[fd00::1]", "http://[fd00::1]:8080/ui"),
        ] {
            assert_eq!(app.address(&link("http"), endpoint), expected);
        }
        app.host = Some("10.0.0.9".to_owned());
        let game = app.address(&link("minecraft"), "https://10.0.0.5:8006");
        assert_eq!(game, "10.0.0.9:8080");
    }
}
