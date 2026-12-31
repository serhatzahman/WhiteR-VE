//! What is known about the cluster. Every part is loaded on its own, because not everybody may
//! see everything, and a part that is missing must not hide the others.

use std::collections::{HashMap, VecDeque};

use whiter_client::{
    ApiRequest, ClientError, ClusterOverview, LiveEvent, ObservedFlow, WhiteRClient,
};
use whiter_core::{
    AlertRule, ClusterNode, JitApproval, JitApprovalStatus, NoticeKind, ProjectQuota, SecretEntry,
    ShareAccount, StoragePoolStatus, TailnetStatus, UserPublicView, Workload, WorkloadStatus,
    WorkloadUsage,
};

pub use whiter_client::{
    AppOffer, AppUpdates, AuditPage, AuditRecord, BootEnvironment, CatalogItem, Certificate,
    Checkup, Computer, DeletedWorkload, Details, DiskPool, Energy, HostHealth, HostUpdate,
    InstalledApp, LibraryItem, MailState, NetworkFolder, NetworkState, Notices, Plan, Policy,
    Protection, Recovery, RecoveryPlan, Repository, RollingState, RouteState, Schedule, ServerTask,
    ShareState, SpareDisk, SsoLink, SsoOffer, SsoState, SyslogState, SystemUpdates, TokenState,
    TunnelState, UpsState, WebAccessState,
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
                        let answer = client.read(&request.on(host)).await;
                        // Someone has to log in again.
                        if let Err(ClientError::Rejected { status: 401, .. }) = &answer {
                            return Err(answer.err().unwrap_or(ClientError::Profile(String::new())));
                        }
                        Ok(Loaded::$name(answer.map_err(|err| err.explain())))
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
    notices Notices: Notices = ["notices"];
    secrets Secrets: Vec<SecretEntry> = ["vault"];
    approvals Approvals: Vec<JitApproval> = ["jit", "requests"];
    audit Audit: AuditPage = ["audit"];
    tasks Tasks: Vec<ServerTask> = ["tasks"];
    networks Networks: Vec<NetworkState> = ["networks"];
    bridges Bridges: Vec<String> = ["host", "bridges"] host;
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
    apps Apps: Vec<AppOffer> = ["apps"];
    installed Installed: Vec<InstalledApp> = ["apps", "installed"];
    app_updates AppUpdates: Vec<AppUpdates> = ["apps", "updates"];
    shares Shares: Vec<ShareState> = ["shares"];
    share_accounts ShareAccounts: Vec<ShareAccount> = ["share-accounts"];
    users Users: Vec<UserPublicView> = ["auth", "users"];
    sso_offer SsoOffer: SsoOffer = ["auth", "sso"];
    sso Sso: SsoState = ["auth", "sso", "settings"];
    sso_links SsoLinks: Vec<SsoLink> = ["auth", "sso", "links"];
    mail Mail: MailState = ["notices", "mail"];
    update Update: HostUpdate = ["host", "update"] host;
    ups Ups: UpsState = ["host", "ups"] host;
    checkup Checkup: Checkup = ["host", "checkup"] host;
    host_pools HostPools: Vec<DiskPool> = ["host", "pools"] host;
    spare_disks SpareDisks: Vec<SpareDisk> = ["host", "disks"] host;
    deleted Deleted: Vec<DeletedWorkload> = ["workloads", "deleted"];
    protection Protection: Protection = ["backup", "protection"];
    computers Computers: Vec<Computer> = ["computers"];
    recovery_plans RecoveryPlans: Vec<RecoveryPlan> = ["replication", "plans"];
    web_access WebAccess: WebAccessState = ["web", "access"];
    syslog Syslog: SyslogState = ["syslog"];
    rolling Rolling: RollingState = ["cluster", "update"];
    system_updates SystemUpdates: SystemUpdates = ["host", "system-updates"] host;
    network_folders NetworkFolders: Vec<NetworkFolder> = ["host", "network-folders"] host;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub cpu_pct: f32,
    pub memory_pct: f32,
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
    /// How many notices have arrived since someone has looked at them.
    pub unheard: usize,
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

    /// All tags that are in use, in alphabetical order.
    pub fn tags(&self) -> Vec<String> {
        let all = self.workloads.all().iter();
        let all: std::collections::BTreeSet<&String> =
            all.flat_map(|known| &known.labels.tags).collect();
        all.into_iter().cloned().collect()
    }

    /// The last answers about newer versions of a stack.
    pub fn updates_of(&self, vmid: u32) -> Option<&AppUpdates> {
        self.app_updates
            .all()
            .iter()
            .find(|known| known.vmid == vmid)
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
                let used: u64 = nodes.iter().map(|node| node.memory_used_mib).sum();
                let whole: u64 = nodes.iter().map(|node| node.memory_total_mib).sum();
                self.live.history.push_back(Sample {
                    cpu_pct: nodes.iter().map(|node| node.cpu_usage_pct).sum::<f32>() / count,
                    memory_pct: crate::ui::share(used as f64, whole as f64) * 100.0,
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
            LiveEvent::NoticeAdded { notice } => {
                // Approvals are counted on their own, for as long as they are open.
                if !matches!(notice.what, NoticeKind::ApprovalWaiting { .. }) {
                    self.live.unheard += 1;
                }
                &[Topic::Notices]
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
            // There is a notice for every alert, too.
            LiveEvent::AlertTriggered { .. } | LiveEvent::Unknown => &[],
        }
    }

    fn set_status(&mut self, vmid: u32, status: WorkloadStatus) {
        let known = self.workloads.value.iter_mut().flatten();
        for workload in known.filter(|known| known.vmid == vmid) {
            workload.status = status;
        }
    }
}

#[cfg(test)]
mod tests {
    use whiter_core::{Notice, Traffic};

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
                traffic: Traffic::default(),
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

        let lost = NoticeKind::HostLost {
            node: "b".to_owned(),
        };
        let notice = Notice {
            id: 1,
            time_utc: String::new(),
            severity: lost.severity(),
            project_id: "*".to_owned(),
            what: lost,
        };
        let notice = Box::new(notice);
        assert_eq!(
            data.note(LiveEvent::NoticeAdded { notice }),
            [Topic::Notices]
        );
        assert_eq!(data.live.unheard, 1);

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
