//! What is known about the cluster. Every part is loaded on its own, because not everybody may
//! see everything, and a part that is missing must not hide the others.

use std::collections::{BTreeMap, HashMap, VecDeque};

use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;
use uuid::Uuid;
use whiter_client::{
    ApiRequest, ClientError, ClusterOverview, LiveEvent, ObservedFlow, StoredBackups, TaskState,
    WhiteRClient,
};
use whiter_core::{
    AlertEvent, AlertRule, ClusterNode, JitApproval, JitApprovalStatus, Network, ProjectQuota,
    ProxyRoute, SecretEntry, ServiceStatus, StoragePoolStatus, TailnetStatus, Tunnel,
    TunnelPeerStatus, Workload, WorkloadStatus, WorkloadUsage,
};

/// Points of the graph, one for every snapshot.
pub const HISTORY: usize = 90;
const FLOWS: usize = 200;

/// Something that was asked for.
#[derive(Debug, Clone)]
pub struct Slot<T> {
    pub value: Option<T>,
    pub error: Option<String>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            value: None,
            error: None,
        }
    }
}

impl<T> Slot<T> {
    fn put(&mut self, result: Result<T, String>) {
        match result {
            Ok(value) => {
                self.value = Some(value);
                self.error = None;
            }
            // What was known before is still better than nothing.
            Err(error) => self.error = Some(error),
        }
    }
}

impl<T> Slot<Vec<T>> {
    pub fn all(&self) -> &[T] {
        self.value.as_deref().unwrap_or_default()
    }
}

macro_rules! topics {
    ($($field:ident $name:ident: $type:ty = [$($part:literal),+] $($of_host:ident)?;)*) => {
        /// A part that can be loaded.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Topic {
            $($name),*
        }

        #[derive(Debug, Clone)]
        pub enum Loaded {
            $($name(Result<$type, String>)),*
        }

        #[derive(Default)]
        pub struct Data {
            $(pub $field: Slot<$type>,)*
            pub live: Live,
        }

        impl Topic {
            #[cfg(test)]
            pub const ALL: &[Self] = &[$(Self::$name),*];

            /// `host` answers about itself, if it is not the one that is connected.
            pub async fn load(
                self,
                client: &WhiteRClient,
                host: Option<&str>,
            ) -> Result<Loaded, ClientError> {
                match self {
                    $(Self::$name => {
                        let request = ApiRequest::get(&[$($part),+]);
                        let host = host.filter(|_| topics!(@of_host $($of_host)?));
                        let answer = read(client, request.on(host)).await;
                        // Someone has to log in again.
                        if let Err(ClientError::Rejected { status: 401, .. }) = &answer {
                            return Err(answer.err().unwrap_or(ClientError::Profile(String::new())));
                        }
                        Ok(Loaded::$name(answer.map_err(|err| crate::work::explain(&err))))
                    })*
                }
            }
        }

        impl Data {
            /// What could not be loaded, and why.
            #[cfg(test)]
            pub fn errors(&self) -> Vec<(Topic, &str)> {
                let mut errors = Vec::new();
                $(errors.extend(self.$field.error.as_deref().map(|why| (Topic::$name, why)));)*
                errors
            }

            pub fn put(&mut self, loaded: Loaded) {
                match loaded {
                    $(Loaded::$name(result) => self.$field.put(result)),*
                }
            }
        }
    };
    (@of_host host) => { true };
    (@of_host) => { false };
}

topics! {
    cluster Cluster: ClusterOverview = ["cluster"];
    workloads Workloads: Vec<Workload> = ["workloads"];
    quotas Quotas: Vec<ProjectQuota> = ["quotas"];
    pools Pools: Vec<StoragePoolStatus> = ["storage", "pools"] host;
    health Health: HostHealth = ["host", "health"] host;
    energy Energy: Energy = ["cluster", "energy"];
    alerts Alerts: Vec<AlertRule> = ["alerts"];
    secrets Secrets: Vec<SecretEntry> = ["vault"];
    approvals Approvals: Vec<JitApproval> = ["jit", "requests"];
    audit Audit: AuditPage = ["audit"];
    tasks Tasks: Vec<ServerTask> = ["tasks"];
    networks Networks: Vec<NetworkState> = ["networks"];
    tunnels Tunnels: Vec<TunnelState> = ["wireguard"];
    tailnet Tailnet: TailnetStatus = ["tailscale"] host;
    routes Routes: Vec<RouteState> = ["proxy", "routes"];
    tokens Tokens: Vec<TokenState> = ["auth", "tokens"];
    repositories Repositories: Vec<Repository> = ["backup", "repositories"];
    plans Plans: Vec<Plan> = ["backup", "plans"];
    recoveries Recoveries: Vec<Recovery> = ["backup", "recoveries"];
    schedules Schedules: Vec<Schedule> = ["cluster", "schedules"];
    environments Environments: Vec<BootEnvironment> = ["host", "boot-environments"] host;
    library Library: Vec<LibraryItem> = ["library"] host;
    catalog Catalog: Vec<CatalogItem> = ["catalog"];
}

async fn read<T: serde::de::DeserializeOwned>(
    client: &WhiteRClient,
    request: ApiRequest,
) -> Result<T, ClientError> {
    let answer = client.call(&request).await?;
    serde_json::from_value(answer).map_err(|err| ClientError::UnexpectedAnswer(err.to_string()))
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
    pub path: String,
    pub node: Option<String>,
    pub immutable: bool,
    pub protect_days: u16,
    pub available: Option<bool>,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Plan {
    pub name: String,
    pub repository: String,
    pub calendar: String,
    pub timezone: String,
    pub copy_to: Option<String>,
    pub enabled: bool,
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub cpu_pct: f32,
    pub iops: f32,
}

/// What arrives without being asked for.
#[derive(Default)]
pub struct Live {
    pub is_connected: bool,
    pub nodes: Vec<ClusterNode>,
    pub usage: HashMap<u32, WorkloadUsage>,
    pub history: VecDeque<Sample>,
    pub flows: VecDeque<ObservedFlow>,
    pub alerts: Vec<AlertEvent>,
}

/// What has to be loaded again after an event.
pub type Outdated = &'static [Topic];

impl Data {
    pub fn workload(&self, vmid: u32) -> Option<&Workload> {
        self.workloads.all().iter().find(|known| known.vmid == vmid)
    }

    /// The hosts with their latest load.
    pub fn nodes(&self) -> &[ClusterNode] {
        &self.live.nodes
    }

    pub fn open_approvals(&self) -> impl Iterator<Item = &JitApproval> {
        let all = self.approvals.all().iter();
        all.filter(|ticket| ticket.status == JitApprovalStatus::Pending)
    }

    /// By project, in the order of their names.
    pub fn projects(&self) -> BTreeMap<&str, Vec<&Workload>> {
        let mut projects: BTreeMap<&str, Vec<&Workload>> = BTreeMap::new();
        for workload in self.workloads.all() {
            let project = projects.entry(&workload.project_id).or_default();
            project.push(workload);
        }
        for workloads in projects.values_mut() {
            workloads.sort_by_key(|workload| workload.vmid);
        }
        projects
    }

    /// Names of all projects, including those without workloads.
    pub fn project_names(&self) -> Vec<String> {
        let quotas = self
            .quotas
            .all()
            .iter()
            .map(|quota| quota.project_id.clone());
        let used = self
            .workloads
            .all()
            .iter()
            .map(|known| known.project_id.clone());
        let mut names: Vec<String> = quotas.chain(used).filter(|name| name != "*").collect();
        names.sort();
        names.dedup();
        names
    }

    /// The lowest number from 100 that nothing uses.
    pub fn free_vmid(&self) -> u32 {
        let used: std::collections::HashSet<u32> = self
            .workloads
            .all()
            .iter()
            .map(|known| known.vmid)
            .collect();
        (100..).find(|vmid| !used.contains(vmid)).unwrap_or(100)
    }

    pub fn note(&mut self, event: LiveEvent) -> Outdated {
        match event {
            LiveEvent::ClusterSnapshot { nodes, usage, .. } => {
                let count = nodes.len().max(1) as f32;
                self.live.history.push_back(Sample {
                    cpu_pct: nodes.iter().map(|node| node.cpu_usage_pct).sum::<f32>() / count,
                    iops: nodes.iter().map(|node| node.disk_iops).sum(),
                });
                if self.live.history.len() > HISTORY {
                    self.live.history.pop_front();
                }
                self.live.nodes = nodes;
                self.live.usage = usage.into_iter().map(|usage| (usage.vmid, usage)).collect();
                &[]
            }
            LiveEvent::WorkloadStateChanged { vmid, status } => {
                self.set_status(vmid, status);
                &[Topic::Workloads]
            }
            LiveEvent::WorkloadCreated { .. } | LiveEvent::WorkloadDeleted { .. } => &[
                Topic::Workloads,
                Topic::Quotas,
                Topic::Cluster,
                Topic::Pools,
            ],
            LiveEvent::AlertTriggered { event } => {
                self.live.alerts.insert(0, event);
                self.live.alerts.truncate(50);
                &[]
            }
            LiveEvent::FlowObserved { flow } => {
                self.live.flows.push_front(flow);
                self.live.flows.truncate(FLOWS);
                &[]
            }
            LiveEvent::AuditAppended { action, .. } if action.starts_with("jit.") => {
                &[Topic::Approvals, Topic::Audit]
            }
            LiveEvent::AuditAppended { .. } => &[Topic::Audit],
            LiveEvent::Unknown => &[],
        }
    }

    fn set_status(&mut self, vmid: u32, status: WorkloadStatus) {
        let known = self.workloads.value.iter_mut().flatten();
        for workload in known.filter(|known| known.vmid == vmid) {
            workload.status = status;
        }
    }
}

/// About a single workload, loaded when it is selected.
#[derive(Debug, Clone, Default)]
pub struct Details {
    pub addresses: Vec<String>,
    pub services: Vec<ServiceStatus>,
    pub policy: Option<Policy>,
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
}

impl Details {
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
                read(client, path(&["guest", "interfaces"])).await;
            let interfaces = interfaces.unwrap_or_default().into_iter();
            details.addresses = interfaces.flat_map(|card| card.addresses).collect();
        }
        if is_running && workload.stack.is_some() {
            details.services = read(client, path(&["services"])).await.unwrap_or_default();
        }
        details.policy = read(client, path(&["policy"])).await.ok();
        let repositories: Result<Vec<Repository>, _> =
            read(client, ApiRequest::get(&["backup", "repositories"])).await;
        for repository in repositories.unwrap_or_default() {
            let stored = client.list_backups(&repository.name).await;
            let own = stored.unwrap_or_default().into_iter();
            let own = own.filter(|stored| stored.workload_id == workload.id);
            details
                .backups
                .extend(own.map(|stored| (repository.name.clone(), stored)));
        }
        let audit = ApiRequest::get(&["audit"]).query("limit", "1000");
        let audit: Result<AuditPage, _> = read(client, audit).await;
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
    fn events_change_what_is_shown_at_once() {
        let mut data = Data::default();
        let snapshot = |cpu_pct| LiveEvent::ClusterSnapshot {
            cluster: "c".to_owned(),
            nodes: vec![
                crate::sample::node("a", cpu_pct),
                crate::sample::node("b", 0.0),
            ],
            workloads_total: 1,
            workloads_running: 1,
            usage: vec![WorkloadUsage {
                vmid: 100,
                cpu_pct: 5.0,
                memory_mib: 7,
            }],
        };
        for _ in 0..=HISTORY {
            assert!(data.note(snapshot(50.0)).is_empty());
        }
        assert_eq!(data.live.history.len(), HISTORY);
        assert_eq!(
            data.live.history.back().map(|last| last.cpu_pct),
            Some(25.0)
        );
        assert_eq!(
            data.live.usage.get(&100).map(|usage| usage.memory_mib),
            Some(7)
        );

        data.workloads.put(Ok(crate::sample::workloads()));
        let changed = data.note(LiveEvent::WorkloadStateChanged {
            vmid: 100,
            status: WorkloadStatus::Isolated,
        });
        assert_eq!(changed, [Topic::Workloads]);
        let status = data.workload(100).map(|workload| workload.status);
        assert_eq!(status, Some(WorkloadStatus::Isolated));
        assert!(data.workload(data.free_vmid()).is_none());

        // An error does not hide what is already known.
        data.workloads.put(Err("no answer".to_owned()));
        assert!(!data.workloads.all().is_empty());
    }
}
