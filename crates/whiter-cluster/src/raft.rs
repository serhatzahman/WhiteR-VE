//! Running member of a cluster.

use std::collections::HashMap;
use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use openraft::error::{ChangeMembershipError, ClientWriteError, RaftError};
use openraft::{ChangeMembers, Config, Raft, ServerState, SnapshotPolicy};
use serde::{Deserialize, Serialize};
use tokio::runtime::Runtime;
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tracing::{info, warn};
use whiter_core::{
    ChangeSet, CoreError, CoreResult, NodeStatus, NodeView, RedbStateStore, Replicator,
};

use crate::identity::{Identity, storage_error};
use crate::log::LogStore;
use crate::rpc::{self, Network, RpcClient};
use crate::state::StateMachine;

/// A host as Raft knows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub name: String,
    pub address: String,
    /// Fingerprint of its certificate.
    pub certificate: String,
}

openraft::declare_raft_types!(
    pub TypeConfig:
        D = ChangeSet,
        R = bool,
        NodeId = u64,
        Node = Member,
        SnapshotData = Cursor<Vec<u8>>,
);

pub(crate) type NodeId = u64;
pub(crate) type LogId = openraft::LogId<NodeId>;
pub(crate) type Vote = openraft::Vote<NodeId>;
pub(crate) type Entry = openraft::Entry<TypeConfig>;
pub(crate) type StoredMembership = openraft::StoredMembership<NodeId, Member>;
type Metrics = openraft::RaftMetrics<NodeId, Member>;

const HEARTBEAT: Duration = Duration::from_millis(400);
const RPC_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a change may take, including the election of a new leader.
const PROPOSE_TIMEOUT: Duration = Duration::from_secs(12);
const RETRY_INTERVAL: Duration = Duration::from_millis(200);
/// More would only make changes slower. Further hosts keep a copy without a vote.
const MAX_VOTERS: usize = 7;
const PROMOTION_INTERVAL: Duration = Duration::from_secs(1);
/// How long a host that is about to be switched off stays without a vote.
const RETIREMENT: Duration = Duration::from_secs(300);
/// A new host may be this many changes behind when it gets its vote.
const PROMOTION_LAG: u64 = 20;

/// When a host counts as lost. All hosts need the same values.
#[derive(Debug, Clone, Copy)]
pub struct LeaseConfig {
    /// A host that has not reached the leader for this long has to stop its workloads.
    pub duration: Duration,
    /// Time the host has for that before others may start them.
    pub grace: Duration,
}

impl Default for LeaseConfig {
    fn default() -> Self {
        Self {
            duration: Duration::from_secs(30),
            grace: Duration::from_secs(20),
        }
    }
}

pub struct ClusterConfig {
    /// Where this host listens for the others.
    pub bind: SocketAddr,
    pub lease: LeaseConfig,
}

/// What the leader has heard from a host.
struct Report {
    at: Instant,
    status: Option<NodeStatus>,
}

#[derive(Default)]
struct Reports {
    /// Term in which this host has been collecting them as the leader.
    term: u64,
    /// All members. One that has not reported yet is waited for since it was first seen here.
    by_node: HashMap<NodeId, Report>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct HeartbeatRequest {
    pub(crate) id: NodeId,
    pub(crate) status: NodeStatus,
}

/// Outcome of a change and the position after which it is visible.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Proposed {
    pub(crate) applied: bool,
    pub(crate) index: u64,
}

/// This host as a member of a cluster. Dropping it ends its participation.
pub struct Cluster {
    pub(crate) inner: Arc<Inner>,
    /// Agreement must go on while the rest of the daemon is busy waiting for it.
    runtime: Mutex<Option<Runtime>>,
    tasks: Vec<AbortHandle>,
}

pub(crate) struct Inner {
    pub(crate) identity: Arc<Identity>,
    pub(crate) raft: Raft<TypeConfig>,
    pub(crate) store: Arc<RedbStateStore>,
    pub(crate) lease: LeaseConfig,
    pub(crate) handle: tokio::runtime::Handle,
    /// Hosts that are about to be switched off do not get their vote back at once.
    retired: Mutex<HashMap<NodeId, Instant>>,
    /// Serves requests that hosts forward to each other.
    pub(crate) router: std::sync::OnceLock<(axum::Router, tokio::runtime::Handle)>,
    clients: Mutex<HashMap<NodeId, (Member, RpcClient)>>,
    reports: Mutex<Reports>,
    view: watch::Sender<Vec<NodeView>>,
    lease_until: watch::Sender<Instant>,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // No critical section leaves the data half-updated, so poisoning carries no meaning.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unavailable(reason: &str) -> CoreError {
    CoreError::Unavailable(reason.to_owned())
}

impl Cluster {
    /// Starts taking part. From then on every change to `store` needs the majority of the hosts.
    pub fn start(
        identity: Identity,
        store: Arc<RedbStateStore>,
        config: &ClusterConfig,
    ) -> CoreResult<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("whiter-cluster")
            .enable_all()
            .build()
            .map_err(|err| storage_error("failed to start the cluster threads", err))?;
        let raft_config = Config {
            cluster_name: identity.settings.cluster_id.to_string(),
            heartbeat_interval: 400,
            election_timeout_min: 1_500,
            election_timeout_max: 3_000,
            install_snapshot_timeout: 120_000,
            max_payload_entries: 100,
            snapshot_policy: SnapshotPolicy::LogsSinceLast(2_000),
            max_in_snapshot_log_to_keep: 500,
            ..Config::default()
        };
        let raft_config = raft_config
            .validate()
            .map_err(|err| storage_error("the Raft settings are not usable", err))?;
        let identity = Arc::new(identity);
        let log = LogStore::open(&identity.log_path())?;
        let network = Network {
            identity: Arc::clone(&identity),
        };
        let machine = StateMachine::new(Arc::clone(&store));
        let raft = Raft::new(
            identity.settings.node_id,
            Arc::new(raft_config),
            network,
            log,
            machine,
        );
        let raft = async {
            let raft = raft.await;
            raft.map_err(|err| storage_error("failed to start Raft", err))
        };
        // On a thread of its own, because this may be called from another runtime.
        let raft = std::thread::scope(|scope| scope.spawn(|| runtime.block_on(raft)).join())
            .map_err(|_| unavailable("the cluster failed to start"))??;
        let now = Instant::now();
        let inner = Arc::new(Inner {
            identity,
            raft,
            store: Arc::clone(&store),
            lease: config.lease,
            handle: runtime.handle().clone(),
            router: std::sync::OnceLock::new(),
            retired: Mutex::default(),
            clients: Mutex::default(),
            reports: Mutex::default(),
            view: watch::Sender::new(Vec::new()),
            lease_until: watch::Sender::new(now),
        });
        let listener = std::net::TcpListener::bind(config.bind).map_err(|err| {
            storage_error(
                &format!("failed to listen on {} for the cluster", config.bind),
                err,
            )
        })?;
        let server = crate::server::serve(Arc::clone(&inner), listener)?;
        let tasks = vec![
            runtime.spawn(server).abort_handle(),
            runtime
                .spawn(promote_members(Arc::clone(&inner)))
                .abort_handle(),
        ];
        store.replicate_through(Arc::new(Proposer(Arc::clone(&inner))))?;
        info!(
            node = inner.identity.node_name(),
            address = inner.identity.address(),
            "cluster membership is active"
        );
        Ok(Self {
            inner,
            runtime: Mutex::new(Some(runtime)),
            tasks,
        })
    }

    /// Answers requests of other hosts from now on with `router`, on the current runtime.
    pub fn serve_requests(&self, router: axum::Router) {
        let _ = self
            .inner
            .router
            .set((router, tokio::runtime::Handle::current()));
    }

    pub fn node_name(&self) -> &str {
        self.inner.identity.node_name()
    }

    /// `host:port` that the other hosts connect to.
    pub fn address(&self) -> &str {
        self.inner.identity.address()
    }

    pub fn cluster_id(&self) -> uuid::Uuid {
        self.inner.identity.settings.cluster_id
    }

    pub fn is_leader(&self) -> bool {
        self.inner.is_leader()
    }

    /// `None` during an election or without a majority.
    pub fn leader(&self) -> Option<String> {
        let metrics = self.inner.metrics();
        let leader = metrics.current_leader?;
        let membership = metrics.membership_config.membership();
        membership.get_node(&leader).map(|node| node.name.clone())
    }

    /// Names of all hosts, including those that are switched off.
    pub fn member_names(&self) -> Vec<String> {
        let members = self.inner.members();
        members.into_iter().map(|(_, node)| node.name).collect()
    }

    /// Waits until this host has seen every change made before now.
    pub async fn catch_up(&self, timeout: Duration) -> CoreResult<()> {
        self.on_runtime(|inner| async move { inner.catch_up(timeout).await })
            .await
    }

    /// Sends a report to the leader. If it answers, it knows that this host is alive, and the
    /// lease is renewed. The current reports of all hosts are then in [`Cluster::nodes`].
    pub async fn heartbeat(&self, status: NodeStatus) -> CoreResult<()> {
        self.on_runtime(|inner| async move { inner.send_heartbeat(status).await })
            .await
    }

    /// Reports of all hosts, as of the last heartbeat of this one.
    pub fn nodes(&self) -> Vec<NodeView> {
        let view = self.inner.view.borrow().clone();
        if !view.is_empty() {
            return view;
        }
        self.inner.view_without_leader()
    }

    /// The point in time up to which the other hosts rely on the workloads of this one.
    pub fn lease_until(&self) -> Instant {
        *self.inner.lease_until.borrow()
    }

    pub fn lease(&self) -> LeaseConfig {
        self.inner.lease
    }

    /// Does without the vote of a host that is about to be switched off, so that the others keep
    /// their majority. It gets its vote back when it returns. Only the leader can do this.
    pub async fn retire(&self, node: &str) -> CoreResult<()> {
        let node = node.to_owned();
        self.on_runtime(|inner| async move { inner.retire(&node).await })
            .await
    }

    /// Changes whenever the shared state has changed.
    pub fn changes(&self) -> StateChanges {
        StateChanges {
            metrics: self.inner.raft.metrics(),
        }
    }

    pub(crate) async fn on_runtime<T, F>(&self, work: impl FnOnce(Arc<Inner>) -> F) -> CoreResult<T>
    where
        T: Send + 'static,
        F: Future<Output = CoreResult<T>> + Send + 'static,
    {
        let work = work(Arc::clone(&self.inner));
        let handle = &self.inner.handle;
        handle
            .spawn(work)
            .await
            .map_err(|err| CoreError::Storage(format!("a cluster task failed: {err}")))?
    }
}

impl Cluster {
    /// Ends the participation of this host without a word to the others. Nothing can be changed
    /// any more afterwards.
    pub fn shut_down(&self) {
        for task in &self.tasks {
            task.abort();
        }
        if let Some(runtime) = lock(&self.runtime).take() {
            let raft = self.inner.raft.clone();
            runtime.spawn(async move { raft.shutdown().await });
            // Waiting is not allowed here if another runtime is dropping this.
            runtime.shutdown_background();
        }
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// Notices changes of the shared state.
pub struct StateChanges {
    metrics: watch::Receiver<Metrics>,
}

impl StateChanges {
    /// Waits for a change after `seen`, a value this returned before. Starts at `None`.
    pub async fn after(&mut self, seen: Option<u64>) -> Option<u64> {
        let index = |metrics: &Metrics| metrics.last_applied.map(|id| id.index);
        let changed = self
            .metrics
            .wait_for(|metrics| index(metrics) != seen)
            .await;
        let changed = changed.ok().map(|metrics| index(&metrics));
        match changed {
            Some(index) => index,
            // The cluster has shut down, so nothing will change any more.
            None => std::future::pending().await,
        }
    }
}

impl Inner {
    /// Whether a host takes part at the moment and is not about to leave.
    fn is_in_use(&self, id: NodeId) -> bool {
        let retired = lock(&self.retired).get(&id).copied();
        if retired.is_some_and(|since| since.elapsed() < RETIREMENT) {
            return false;
        }
        let reports = lock(&self.reports);
        // A new host has nothing to report before it knows the state, so silence is fine for it.
        reports.by_node.get(&id).is_none_or(|report| {
            report.status.is_none() || report.at.elapsed() < self.lease.duration
        })
    }

    /// Takes the vote of a host that is about to be switched off. Runs on the leader only.
    pub(crate) async fn retire(&self, name: &str) -> CoreResult<()> {
        let members = self.members().into_iter();
        let mut found = members.filter(|(_, member)| member.name == name);
        let (id, _) = found
            .next()
            .ok_or_else(|| CoreError::NotFound(format!("node '{name}' is not in the cluster")))?;
        lock(&self.retired).insert(id, Instant::now());
        let metrics = self.metrics();
        if !metrics
            .membership_config
            .voter_ids()
            .any(|voter| voter == id)
        {
            return Ok(());
        }
        self.change_members(ChangeMembers::RemoveVoters([id].into()), true)
            .await
    }

    /// Only one change of the members can be under way, so this waits for others to end.
    pub(crate) async fn change_members(
        &self,
        change: ChangeMembers<NodeId, Member>,
        keep_as_learners: bool,
    ) -> CoreResult<()> {
        let deadline = Instant::now() + PROPOSE_TIMEOUT;
        loop {
            let changed = self
                .raft
                .change_membership(change.clone(), keep_as_learners);
            match changed.await {
                Ok(_) => return Ok(()),
                Err(RaftError::APIError(ClientWriteError::ChangeMembershipError(
                    ChangeMembershipError::InProgress(_),
                ))) if Instant::now() < deadline => tokio::time::sleep(RETRY_INTERVAL).await,
                Err(err) => {
                    return Err(CoreError::Conflict(format!(
                        "the members cannot be changed now: {err}"
                    )));
                }
            }
        }
    }

    pub(crate) fn metrics(&self) -> Metrics {
        self.raft.metrics().borrow().clone()
    }

    pub(crate) fn is_leader(&self) -> bool {
        let metrics = self.metrics();
        metrics.state == ServerState::Leader
            && metrics
                .millis_since_quorum_ack
                .is_some_and(|age| u128::from(age) < HEARTBEAT.as_millis() * 8)
    }

    pub(crate) fn members(&self) -> Vec<(NodeId, Member)> {
        let metrics = self.metrics();
        let nodes = metrics.membership_config.nodes();
        nodes.map(|(id, node)| (*id, node.clone())).collect()
    }

    pub(crate) fn member(&self, name: &str) -> CoreResult<Member> {
        let members = self.members();
        let found = members.into_iter().find(|(_, node)| node.name == name);
        found
            .map(|(_, node)| node)
            .ok_or_else(|| CoreError::NotFound(format!("node '{name}' is not in the cluster")))
    }

    fn client(&self, id: NodeId, member: &Member) -> CoreResult<RpcClient> {
        let mut clients = lock(&self.clients);
        if let Some((known, client)) = clients.get(&id)
            && known == member
        {
            return Ok(client.clone());
        }
        let client = RpcClient::new(&self.identity, &member.name, &member.address)?;
        clients.insert(id, (member.clone(), client.clone()));
        Ok(client)
    }

    /// The current leader, or `None` if it is this host.
    pub(crate) async fn find_leader(&self, deadline: Instant) -> CoreResult<Option<RpcClient>> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let mut metrics = self.raft.metrics();
        // A new host hears from the leader before it knows the members.
        let known = metrics.wait_for(|metrics| {
            let membership = metrics.membership_config.membership();
            let leader = metrics.current_leader;
            leader.is_some_and(|leader| membership.get_node(&leader).is_some())
        });
        let metrics = match tokio::time::timeout(remaining, known).await {
            Ok(Ok(metrics)) => metrics.clone(),
            _ => {
                return Err(unavailable(
                    "the majority of the hosts cannot be reached, so nothing can be changed",
                ));
            }
        };
        let Some(leader) = metrics.current_leader else {
            return Err(unavailable("there is no leader"));
        };
        if leader == self.identity.settings.node_id {
            return Ok(None);
        }
        let member = metrics.membership_config.membership().get_node(&leader);
        let member = member.ok_or_else(|| unavailable("the leader is unknown"))?;
        self.client(leader, member).map(Some)
    }

    /// Runs on the leader only.
    pub(crate) async fn write_as_leader(&self, changes: ChangeSet) -> CoreResult<Proposed> {
        match self.raft.client_write(changes).await {
            Ok(response) => Ok(Proposed {
                applied: response.data,
                index: response.log_id.index,
            }),
            Err(RaftError::APIError(ClientWriteError::ForwardToLeader(_))) => {
                Err(unavailable("this host is not the leader any more"))
            }
            Err(err) => Err(unavailable(&err.to_string())),
        }
    }

    async fn propose(&self, changes: ChangeSet) -> CoreResult<bool> {
        let deadline = Instant::now() + PROPOSE_TIMEOUT;
        loop {
            // Repeating it is safe: it only applies to the version it is based on, so not twice.
            let attempt = match self.find_leader(deadline).await? {
                None => {
                    let write = self.write_as_leader(changes.clone());
                    tokio::time::timeout(RPC_TIMEOUT, write)
                        .await
                        .unwrap_or_else(|_| Err(unavailable("the other hosts do not answer")))
                }
                Some(client) => client.call(rpc::PROPOSE, &changes, RPC_TIMEOUT).await,
            };
            match attempt {
                Ok(proposed) => {
                    self.wait_applied(proposed.index, deadline).await?;
                    return Ok(proposed.applied);
                }
                Err(CoreError::Unavailable(reason)) if Instant::now() < deadline => {
                    tracing::debug!(reason, "repeating a change");
                    tokio::time::sleep(RETRY_INTERVAL).await;
                }
                Err(err) => return Err(err),
            }
        }
    }

    pub(crate) async fn wait_applied(&self, index: u64, deadline: Instant) -> CoreResult<()> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let applied = |metrics: &Metrics| metrics.last_applied.is_some_and(|id| id.index >= index);
        let mut metrics = self.raft.metrics();
        match tokio::time::timeout(remaining, metrics.wait_for(applied)).await {
            Ok(Ok(_)) => Ok(()),
            _ => Err(unavailable("this host is behind the others")),
        }
    }

    /// Position of the newest change. Runs on the leader only.
    pub(crate) async fn read_index(&self) -> CoreResult<u64> {
        let index = self.raft.ensure_linearizable().await;
        let index = index.map_err(|err| unavailable(&err.to_string()))?;
        Ok(index.map_or(0, |id| id.index))
    }

    async fn catch_up(&self, timeout: Duration) -> CoreResult<()> {
        let deadline = Instant::now() + timeout;
        loop {
            let index = match self.find_leader(deadline).await? {
                None => self.read_index().await,
                Some(client) => client.call(rpc::READ_INDEX, &(), RPC_TIMEOUT).await,
            };
            match index {
                Ok(index) => return self.wait_applied(index, deadline).await,
                Err(err) if Instant::now() >= deadline => return Err(err),
                Err(_) => tokio::time::sleep(RETRY_INTERVAL).await,
            }
        }
    }

    async fn send_heartbeat(&self, status: NodeStatus) -> CoreResult<()> {
        // Measured from before the request, so that it never ends after the leader thinks it does.
        let sent = Instant::now();
        let request = HeartbeatRequest {
            id: self.identity.settings.node_id,
            status,
        };
        let view = match self.find_leader(sent + RPC_TIMEOUT).await? {
            None => self.receive_heartbeat(request).await?,
            Some(client) => client.call(rpc::HEARTBEAT, &request, RPC_TIMEOUT).await?,
        };
        self.view.send_replace(view);
        self.lease_until.send_replace(sent + self.lease.duration);
        Ok(())
    }

    /// Runs on the leader only. The answer extends the lease of the sender.
    pub(crate) async fn receive_heartbeat(
        &self,
        request: HeartbeatRequest,
    ) -> CoreResult<Vec<NodeView>> {
        // A leader that has been replaced without noticing must not extend any lease: the new one
        // starts to wait for reports at the moment it takes over.
        self.read_index().await?;
        let metrics = self.metrics();
        let now = Instant::now();
        let mut reports = lock(&self.reports);
        if reports.term != metrics.current_term {
            *reports = Reports {
                term: metrics.current_term,
                by_node: HashMap::new(),
            };
        }
        reports.by_node.insert(
            request.id,
            Report {
                at: now,
                status: Some(request.status),
            },
        );
        let members = metrics.membership_config.membership();
        reports
            .by_node
            .retain(|id, _| members.get_node(id).is_some());
        let voters: Vec<NodeId> = metrics.membership_config.voter_ids().collect();
        let nodes = metrics.membership_config.nodes().map(|(id, node)| {
            let report = reports.by_node.entry(*id).or_insert(Report {
                at: now,
                status: None,
            });
            let silent = now.duration_since(report.at);
            NodeView {
                id: *id,
                name: node.name.clone(),
                address: node.address.clone(),
                voter: voters.contains(id),
                online: report.status.is_some() && silent < self.lease.duration / 2,
                lease_expired: silent > self.lease.duration + self.lease.grace,
                status: report.status.clone(),
            }
        });
        Ok(nodes.collect())
    }

    /// Before the first heartbeat nothing is known about the others.
    fn view_without_leader(&self) -> Vec<NodeView> {
        let metrics = self.metrics();
        let voters: Vec<NodeId> = metrics.membership_config.voter_ids().collect();
        let nodes = metrics
            .membership_config
            .nodes()
            .map(|(id, node)| NodeView {
                id: *id,
                name: node.name.clone(),
                address: node.address.clone(),
                voter: voters.contains(id),
                online: *id == self.identity.settings.node_id,
                lease_expired: false,
                status: None,
            });
        nodes.collect()
    }
}

/// Gives hosts that have caught up a vote.
async fn promote_members(inner: Arc<Inner>) {
    loop {
        tokio::time::sleep(PROMOTION_INTERVAL).await;
        if !inner.is_leader() {
            continue;
        }
        let metrics = inner.metrics();
        let membership = metrics.membership_config.membership();
        let voters = membership.voter_ids().count();
        let last = metrics.last_log_index.unwrap_or(0);
        let ready = membership.learner_ids().find(|id| {
            if !inner.is_in_use(*id) {
                return false;
            }
            let replication = metrics.replication.as_ref();
            let matched = replication.and_then(|by_node| by_node.get(id).copied().flatten());
            matched.is_some_and(|matched| matched.index + PROMOTION_LAG >= last)
        });
        let Some(id) = ready.filter(|_| voters < MAX_VOTERS) else {
            continue;
        };
        let change = ChangeMembers::AddVoterIds([id].into());
        match inner.change_members(change, true).await {
            Ok(_) => info!(
                id,
                "a new host has caught up and now counts for the majority"
            ),
            Err(err) => warn!(id, error = %err, "failed to give a new host its vote"),
        }
    }
}

struct Proposer(Arc<Inner>);

impl Replicator for Proposer {
    fn propose(&self, changes: ChangeSet) -> CoreResult<bool> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let inner = Arc::clone(&self.0);
        self.0.handle.spawn(async move {
            let _ = sender.send(inner.propose(changes).await);
        });
        receiver
            .recv()
            .map_err(|_| unavailable("the cluster is shutting down"))?
    }
}
