//! Makes the hosts of a cluster look like one. Every host can answer questions about the shared
//! state, and passes on what only another host can do.

use std::collections::BTreeSet;

use axum::Json;
use axum::body::{Body, to_bytes};
use axum::extract::{FromRequestParts, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tower::ServiceExt;
use tracing::warn;
use uuid::Uuid;
use whiter_cluster::{Cluster, Peer};
use whiter_core::{
    ClusterNode, ContainerConfig, CoreResult, CpuModel, Network, NodeStatus, NodeView, ProxyRoute,
    Records, SelfFencing, StoragePoolStatus, Tunnel, Workload, WorkloadKind, WorkloadSnapshots,
    WorkloadStatus, WorkloadUsage, validate_node_name,
};
use whiter_ha::{
    Guest, Host, HostPool, NodeSettings, Placement, PlacementRule, Priority, WorkloadPolicy,
};

use crate::auth::extract_bearer_token;
use crate::error::ApiError;
use crate::handlers::shares::folders_of;
use crate::request::{HEADER_REQUEST_ID, RequestMeta};
use crate::telemetry::TelemetryEvent;
use crate::tokens::is_access_token;
use crate::{AppState, build_router};

/// Names the host that shall answer, like the query parameter `node`.
pub const HEADER_NODE: &str = "x-whiter-node";
/// Address of the client. Only believed if another host sends it.
pub(crate) const HEADER_CLIENT: &str = "x-whiter-client";
/// Why the cluster acts on its own. Only believed if another host sends it.
pub(crate) const HEADER_SYSTEM: &str = "x-whiter-system";

/// Same as the limit for requests that are answered here.
const MAX_JSON_BYTES: usize = 2 * 1024 * 1024;

/// Many changes often come at once, and one reaction is enough for all of them.
const CHANGES_PAUSE: std::time::Duration = std::time::Duration::from_millis(200);

/// Marks a request the cluster makes on its own, with the reason.
#[derive(Debug, Clone)]
pub(crate) struct SystemCall(pub(crate) String);

/// Extractor for endpoints that only other hosts of the cluster may use. Everyone else gets the
/// same answer as for an unknown path.
pub(crate) struct FromPeer(pub(crate) Peer);

impl FromRequestParts<AppState> for FromPeer {
    type Rejection = StatusCode;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts.extensions.get::<Peer>().cloned();
        peer.map(Self).ok_or(StatusCode::NOT_FOUND)
    }
}

/// The part of the shared state that hosts react to.
struct Followed {
    networks: Vec<Network>,
    tunnels: Vec<Tunnel>,
    routes: Vec<ProxyRoute>,
    guarded: Vec<Workload>,
    workloads: Vec<Workload>,
}

/// A host with everything that is known about it.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct NodeInfo {
    #[serde(flatten)]
    pub(crate) node: ClusterNode,
    pub(crate) online: bool,
    /// Switched off by the cluster to save energy.
    pub(crate) standby: bool,
    /// Runs nothing, and only counts for the majority of the cluster.
    pub(crate) witness: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) watts: Option<f32>,
    pub(crate) workloads: usize,
}

impl AppState {
    /// Whether this host is responsible for the workload.
    pub(crate) fn is_local(&self, workload: &Workload) -> bool {
        self.cluster.is_none() || workload.node == self.node
    }

    /// Workloads of this host.
    pub(crate) fn local_workloads(&self) -> CoreResult<Vec<Workload>> {
        let mut workloads = self.store.list_workloads()?;
        workloads.retain(|workload| self.is_local(workload));
        Ok(workloads)
    }

    pub(crate) fn require_cluster(&self) -> Result<&std::sync::Arc<Cluster>, ApiError> {
        self.cluster.as_ref().ok_or_else(|| {
            ApiError::Unsupported("this host is not a member of a cluster".to_owned())
        })
    }

    /// Whether this host decides for all of them at the moment.
    pub(crate) fn is_in_charge(&self) -> bool {
        self.cluster
            .as_ref()
            .is_none_or(|cluster| cluster.is_leader())
    }

    pub(crate) fn node_settings(&self, node: &str) -> CoreResult<NodeSettings> {
        let settings = self.store.record::<NodeSettings>(node)?;
        Ok(settings.unwrap_or_else(|| NodeSettings::new(node)))
    }

    /// Reports of the hosts. The last one of this host if it is on its own.
    pub(crate) fn node_views(&self) -> Vec<NodeView> {
        match &self.cluster {
            Some(cluster) => cluster.nodes(),
            None => vec![NodeView {
                id: 0,
                name: self.node.clone(),
                address: String::new(),
                voter: true,
                online: true,
                lease_expired: false,
                status: self.runtime.last_status(),
            }],
        }
    }

    /// Current state of all hosts, as far as it is known.
    pub(crate) fn nodes(&self) -> CoreResult<Vec<ClusterNode>> {
        let nodes = self.node_infos()?.into_iter();
        Ok(nodes.map(|info| info.node).collect())
    }

    pub(crate) fn node_infos(&self) -> CoreResult<Vec<NodeInfo>> {
        let views = self.node_views();
        let workloads = self.store.list_workloads()?;
        let mut infos = Vec::new();
        for stored in self.store.list_nodes()? {
            let view = views.iter().find(|view| view.name == stored.name);
            let status = view.and_then(|view| view.status.as_ref());
            let settings = self.node_settings(&stored.name)?;
            let mut node = status.map_or(stored, |status| status.node.clone());
            node.maintenance_mode = settings.maintenance.is_some();
            let hosted = workloads.iter().filter(|w| w.node == node.name);
            infos.push(NodeInfo {
                online: self.cluster.is_none() || view.is_some_and(|view| view.online),
                standby: settings.standby.is_some(),
                witness: status.is_some_and(|status| status.witness),
                watts: status.and_then(|status| status.watts),
                workloads: hosted.count(),
                node,
            });
        }
        Ok(infos)
    }

    /// Takes stock of this host.
    pub async fn sample_status(
        &self,
        mut pools: Vec<StoragePoolStatus>,
        self_fencing: SelfFencing,
    ) -> CoreResult<NodeStatus> {
        let mut node = self.host_os.sample_local_node()?;
        node.name.clone_from(&self.node);
        node.maintenance_mode = self.node_settings(&self.node)?.maintenance.is_some();
        self.add_forecasts(&mut pools);
        let capabilities = self.hypervisor.capabilities();
        let status = NodeStatus {
            node,
            cpus: self.host_os.cpus(),
            cpu_signature: self.host_os.cpu_signature(),
            self_fencing,
            runs_vms: capabilities.runs_vms,
            runs_containers: capabilities.runs_containers,
            witness: self.witness,
            pools,
            usage: self.workload_usage().await?,
            watts: self.host_os.watts(),
        };
        self.runtime.note_status(&status);
        self.note_history(&status)?;
        Ok(status)
    }

    async fn workload_usage(&self) -> CoreResult<Vec<WorkloadUsage>> {
        let mut workloads = self.local_workloads()?;
        workloads.retain(|workload| workload.status == WorkloadStatus::Running);
        let present: Vec<Uuid> = workloads.iter().map(|workload| workload.id).collect();
        self.runtime.forget_other_usages(&present);
        let mut usages = Vec::new();
        for workload in workloads {
            let usage = self
                .hypervisor
                .workload_usage(workload.vmid, workload.id)
                .await;
            // It may just have ended.
            let Ok(usage) = usage else { continue };
            if let Some((cpu_pct, traffic)) = self.runtime.rates(workload.id, usage) {
                usages.push(WorkloadUsage {
                    vmid: workload.vmid,
                    cpu_pct,
                    memory_mib: usage.memory_bytes / (1024 * 1024),
                    traffic,
                });
            }
        }
        Ok(usages)
    }

    /// Everything that matters for deciding where workloads run.
    pub(crate) fn placement(&self) -> CoreResult<Placement> {
        let views = self.node_views();
        let mut hosts = Vec::new();
        for view in &views {
            let Some(status) = &view.status else { continue };
            // A witness takes nothing, and is not switched off to save energy either.
            if status.witness {
                continue;
            }
            let settings = self.node_settings(&view.name)?;
            let pools = status.pools.iter().filter(|pool| pool.online);
            hosts.push(Host {
                name: view.name.clone(),
                cpus: status.cpus,
                memory_mib: status.node.memory_total_mib,
                cpu_pct: status.node.cpu_usage_pct,
                available: view.online && settings.takes_workloads(),
                runs_vms: status.runs_vms,
                runs_containers: status.runs_containers,
                cpu_signature: status.cpu_signature.clone(),
                pools: pools
                    .map(|pool| HostPool {
                        name: pool.name.clone(),
                        available_bytes: pool.available_bytes,
                        shared: pool.shared,
                    })
                    .collect(),
            });
        }
        let usages: Vec<&WorkloadUsage> = views
            .iter()
            .filter_map(|view| view.status.as_ref())
            .flat_map(|status| &status.usage)
            .collect();
        let workloads = self.store.list_workloads()?;
        let policies: Vec<WorkloadPolicy> = self.store.records()?;
        let snapshots: Vec<WorkloadSnapshots> = self.store.records()?;
        let is_shared = |host: &str, pool: &String| {
            let host = hosts.iter().find(|known: &&Host| known.name == host);
            let mut pools = host.iter().flat_map(|host| &host.pools);
            pools.any(|known| known.name == *pool && known.shared)
        };
        let guests = workloads.iter().map(|workload| {
            let usage = usages.iter().find(|usage| usage.vmid == workload.vmid);
            let policy = policies
                .iter()
                .find(|policy| policy.workload == workload.id);
            let cpu_pct = usage.map(|usage| usage.cpu_pct);
            let mut guest = describe_guest(workload, cpu_pct, policy, &workloads);
            let mut kept = snapshots.iter().filter(|known| known.workload == guest.id);
            if guest.stuck.is_none()
                && kept.any(|known| !known.snapshots.is_empty())
                && !guest.pools.keys().all(|pool| is_shared(&guest.host, pool))
            {
                // Copies of the disks would not contain them.
                guest.stuck = Some("has snapshots that only its host has".to_owned());
            }
            guest
        });
        let rules: Vec<PlacementRule> = self.store.records()?;
        let guests = guests.collect();
        Ok(Placement::new(hosts, guests, rules))
    }

    /// Reacts to what other hosts have changed, until the daemon ends.
    pub async fn follow_cluster(&self) {
        let Some(cluster) = &self.cluster else {
            return std::future::pending().await;
        };
        let mut changes = cluster.changes();
        let mut seen = None;
        let mut known = None;
        loop {
            seen = changes.after(seen).await;
            tokio::time::sleep(CHANGES_PAUSE).await;
            match self.react(known.as_ref()).await {
                Ok(current) => known = Some(current),
                Err(err) => warn!(error = %err, "failed to follow the changes of other hosts"),
            }
        }
    }

    async fn react(&self, known: Option<&Followed>) -> CoreResult<Followed> {
        let workloads = self.store.list_workloads()?;
        let relevant = workloads
            .iter()
            .filter(|workload| self.is_local(workload) || self.is_arriving(workload));
        let current = Followed {
            networks: self.store.list_networks()?,
            tunnels: self.local_tunnels()?,
            routes: self.store.list_proxy_routes()?,
            // Not everything matters for the firewall, but changes are rare.
            guarded: relevant.cloned().collect(),
            workloads,
        };
        let Some(known) = known else {
            // Everything was set up when the daemon started.
            self.announce_notices()?;
            return Ok(current);
        };
        let networks_changed = known.networks != current.networks;
        if networks_changed || known.tunnels != current.tunnels {
            self.apply_networks(true).await?;
        }
        if networks_changed || known.guarded != current.guarded {
            self.refresh_firewall_or_log().await;
            self.runtime.network.routes_changed.notify_one();
        }
        if known.routes != current.routes {
            self.runtime.network.routes_changed.notify_one();
        }
        self.announce_changes(&known.workloads, &current.workloads);
        self.announce_notices()?;
        Ok(current)
    }

    /// Tells the clients of this host what has happened on others.
    fn announce_changes(&self, before: &[Workload], now: &[Workload]) {
        let send = |event| {
            // Fails only if nobody listens.
            let _ = self.telemetry_tx.send(event);
        };
        for workload in now {
            let old = before.iter().find(|old| old.id == workload.id);
            if self.is_local(workload) && old.is_none_or(|old| self.is_local(old)) {
                continue;
            }
            match old {
                None => send(TelemetryEvent::WorkloadCreated {
                    workload: Box::new(workload.clone()),
                }),
                Some(old) if old.status != workload.status || old.node != workload.node => {
                    send(TelemetryEvent::WorkloadStateChanged {
                        vmid: workload.vmid,
                        project_id: workload.project_id.clone(),
                        status: workload.status,
                    });
                }
                Some(_) => {}
            }
        }
        for old in before {
            if !self.is_local(old) && !now.iter().any(|workload| workload.id == old.id) {
                send(TelemetryEvent::WorkloadDeleted {
                    vmid: old.vmid,
                    project_id: old.project_id.clone(),
                });
            }
        }
    }

    /// Whether the workload is on its way to this host.
    pub(crate) fn is_arriving(&self, workload: &Workload) -> bool {
        self.cluster.is_some()
            && workload
                .migration
                .as_ref()
                .is_some_and(|migration| migration.to == self.node)
    }

    /// Ticket for a WebSocket as the client gets it. Any host can use it to find the right one.
    pub(crate) fn ticket_text(&self, ticket: Uuid) -> String {
        match &self.cluster {
            Some(_) => format!("{ticket}.{}", self.node),
            None => ticket.to_string(),
        }
    }

    /// Chooses a host for the workload that a client wants to create.
    async fn choose_host(&self, request: &NewWorkload, body: &Value) -> Result<String, ApiError> {
        let mut pools = BTreeSet::new();
        collect_pools(body, &mut pools);
        let guest = Guest {
            id: Uuid::nil(),
            vmid: request.vmid,
            kind: request.kind,
            host: String::new(),
            running: true,
            vcpus: request.vcpus,
            memory_mib: request.memory.to_mib(),
            cpu_pct: f32::from(request.vcpus) * 25.0,
            pools: pools.into_iter().map(|pool| (pool, 0)).collect(),
            needs_same_cpu: false,
            stuck: None,
            moves_live: false,
            pinned: false,
            priority: Priority::Normal,
        };
        let cluster = self.require_cluster()?;
        let mut placement = self.placement()?;
        loop {
            let host = placement.place(&guest)?;
            if host == self.node || cluster.is_reachable(&host).await {
                return Ok(host);
            }
            placement.exclude(&host);
        }
    }

    /// Finds the host that has to answer. `None` for this one.
    async fn find_host(&self, request: &mut Request) -> Result<Option<String>, ApiError> {
        let Some(path) = request.uri().path().strip_prefix("/api/v1/") else {
            return Ok(None);
        };
        let path = path.to_owned();
        let query = Query::<Destination>::try_from_uri(request.uri());
        let query = query.map(|Query(query)| query).unwrap_or_default();
        if matches!(path.as_str(), "terminal" | "display" | "ws") {
            let ticket = query.ticket.as_deref().unwrap_or_default();
            let node = ticket.split_once('.').map(|(_, node)| node.to_owned());
            return Ok(node.filter(|node| *node != self.node));
        }
        if path.starts_with("auth/sso/") {
            // Only the host where somebody has begun to sign in knows about it.
            let ticket = query.ticket.or(query.state).unwrap_or_default();
            let node = ticket.split_once('.').map(|(_, node)| node.to_owned());
            return Ok(node.filter(|node| *node != self.node));
        }
        let header = request.headers().get(HEADER_NODE);
        let header = header.and_then(|value| value.to_str().ok());
        let explicit = header.map(str::to_owned).or(query.node);
        let mut segments = path.split('/');
        let node = match (segments.next(), segments.next(), segments.next()) {
            (Some("cluster"), _, _) => {
                let cluster = self.require_cluster()?;
                let leader = cluster.leader().ok_or_else(|| {
                    ApiError::Unavailable("the cluster has no leader at the moment".to_owned())
                })?;
                Some(leader)
            }
            _ if explicit.is_some() => explicit,
            (Some("workloads"), None, _) | (Some("apps"), Some(_), Some("install"))
                if request.method() == Method::POST =>
            {
                self.authenticate_client(request)?;
                let content = std::mem::take(request.body_mut());
                let content = to_bytes(content, MAX_JSON_BYTES).await;
                let content = content
                    .map_err(|_| ApiError::BadRequest("the request is too large".to_owned()))?;
                *request.body_mut() = Body::from(content.clone());
                // Problems with the content are reported by the endpoint itself.
                let mut body: Value = serde_json::from_slice(&content).unwrap_or_default();
                let app = path.strip_prefix("apps/");
                let app = app.map(|id| id.trim_end_matches("/install"));
                if let Some(id) = app {
                    self.describe_app(id, &mut body);
                }
                let host_of_folders = self.host_of_folders(app, &body);
                match NewWorkload::deserialize(&body) {
                    Ok(NewWorkload {
                        node: Some(node), ..
                    }) => Some(node),
                    Ok(_) if host_of_folders.is_some() => host_of_folders,
                    // If there is none, the endpoint gives a better explanation.
                    Ok(new) => self.choose_host(&new, &body).await.ok(),
                    Err(_) => None,
                }
            }
            (Some("backup"), Some("repositories"), Some(name)) => {
                let repository = self.repository(name).ok();
                repository.and_then(|repository| repository.node)
            }
            // Known everywhere, and most important while the workload's host is down.
            (Some("workloads"), Some(_), Some("policy")) => None,
            // Every host on which the workload has been knows a part of it.
            (Some("workloads"), Some(_), Some("history")) => None,
            (Some("workloads"), Some(vmid), action)
                if action.is_some() || request.method() != Method::GET =>
            {
                let vmid = vmid.parse::<u32>().ok();
                let workload = vmid.map(|vmid| self.store.get_workload(vmid)).transpose()?;
                workload.flatten().map(|workload| workload.node)
            }
            _ => None,
        };
        let Some(node) = node.filter(|node| *node != self.node) else {
            return Ok(None);
        };
        self.authenticate_client(request)?;
        let is_known = validate_node_name(&node).is_ok()
            && self
                .cluster
                .as_ref()
                .is_some_and(|cluster| cluster.member_names().contains(&node));
        if !is_known {
            return Err(ApiError::NotFound("there is no such node".to_owned()));
        }
        Ok(Some(node))
    }

    /// Strangers cannot make this host talk to others. Those check everything else.
    fn authenticate_client(&self, request: &Request) -> Result<(), ApiError> {
        let token = extract_bearer_token(request.headers())?;
        if is_access_token(token) {
            return self.check_token(token).map(|_| ());
        }
        self.jwt.verify_token(token).map(|_| ())
    }

    /// Lets a host do something on behalf of the cluster, which is audited there as done by
    /// `system:<reason>`.
    pub(crate) fn call<T: DeserializeOwned + Send + 'static>(
        &self,
        node: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
        reason: &'static str,
    ) -> impl Future<Output = Result<T, ApiError>> + Send + 'static {
        let (state, node, path) = (self.clone(), node.to_owned(), path.to_owned());
        // Boxed, because the endpoints that answer can make such calls themselves.
        let answer: std::pin::Pin<Box<dyn Future<Output = Result<Value, ApiError>> + Send>> =
            Box::pin(async move { state.call_now(&node, method, &path, body, reason).await });
        async move {
            serde_json::from_value(answer.await?)
                .map_err(|err| ApiError::Internal(format!("unexpected answer: {err}")))
        }
    }

    async fn call_now(
        &self,
        node: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
        reason: &str,
    ) -> Result<Value, ApiError> {
        let broken = |err: axum::http::Error| ApiError::Internal(err.to_string());
        let mut request = Request::builder().method(method).uri(path);
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
        let response = if node == self.node {
            let request = request
                .extension(SystemCall(reason.to_owned()))
                .body(body)
                .map_err(broken)?;
            let Ok(response) = build_router(self.clone()).oneshot(request).await;
            response
        } else {
            let request = request
                .header(HEADER_SYSTEM, reason)
                .body(body)
                .map_err(broken)?;
            self.require_cluster()?.forward(node, request).await?
        };
        read_answer(response).await
    }

    /// Asks all other hosts that are online the same question as the client asked this one.
    pub(crate) async fn ask_others(&self, parts: &AskedAs, path: &str) -> Vec<(String, Value)> {
        let Some(cluster) = self.cluster.as_ref().filter(|_| !parts.is_from_peer) else {
            return Vec::new();
        };
        let nodes = cluster.nodes().into_iter();
        let others = nodes.filter(|view| view.online && view.name != self.node);
        let questions = others.map(|view| async move {
            let request = Request::get(path)
                .header(header::AUTHORIZATION, parts.authorization.clone())
                .header(HEADER_REQUEST_ID, &parts.request_id)
                .body(Body::empty())
                .map_err(|err| ApiError::Internal(err.to_string()))?;
            let answer = read_answer(cluster.forward(&view.name, request).await?).await?;
            Ok::<_, ApiError>((view.name, answer))
        });
        let answers = futures_util::future::join_all(questions).await.into_iter();
        // A host that does not answer has nothing to contribute.
        answers.filter_map(Result::ok).collect()
    }
}

/// How the client asked, for passing the question on to others.
pub(crate) struct AskedAs {
    authorization: HeaderValue,
    request_id: String,
    is_from_peer: bool,
}

impl FromRequestParts<AppState> for AskedAs {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Ok(meta) = RequestMeta::from_request_parts(parts, state).await;
        let authorization = parts.headers.get(header::AUTHORIZATION).cloned();
        Ok(Self {
            authorization: authorization.unwrap_or_else(|| HeaderValue::from_static("")),
            request_id: meta.request_id,
            is_from_peer: parts.extensions.get::<Peer>().is_some()
                || parts.extensions.get::<SystemCall>().is_some(),
        })
    }
}

pub(crate) fn describe_guest(
    workload: &Workload,
    cpu_pct: Option<f32>,
    policy: Option<&WorkloadPolicy>,
    all: &[Workload],
) -> Guest {
    const GIB: u64 = 1024 * 1024 * 1024;
    let mut pools = std::collections::BTreeMap::new();
    let config = workload.vm_config();
    let disks = config.disks.iter();
    let disks = disks.map(|disk| (&disk.pool, disk.size_gib));
    let root = workload.root_disk();
    let root = root.map(|disk| (&disk.pool, disk.size_gib));
    for (pool, size_gib) in disks.chain(root) {
        *pools.entry(pool.clone()).or_insert(0) += u64::from(size_gib) * GIB;
    }
    // One that is on its way still counts as running.
    let status = workload
        .migration
        .as_ref()
        .map_or(workload.status, |migration| migration.was);
    let running = !matches!(status, WorkloadStatus::Stopped | WorkloadStatus::Isolated);
    let is_vm = workload.kind == WorkloadKind::KvmVm;
    Guest {
        id: workload.id,
        vmid: workload.vmid,
        kind: workload.kind,
        host: workload.node.clone(),
        running,
        vcpus: workload.vcpus,
        memory_mib: workload.memory.to_mib(),
        cpu_pct: cpu_pct.unwrap_or(0.0),
        pools,
        needs_same_cpu: is_vm && config.cpu == CpuModel::Host,
        stuck: why_stuck(workload, all),
        moves_live: is_vm,
        pinned: policy.is_some_and(|policy| policy.pinned),
        priority: policy.map(|policy| policy.priority).unwrap_or_default(),
    }
}

/// Why the workload cannot leave its host.
fn why_stuck(workload: &Workload, all: &[Workload]) -> Option<String> {
    if workload.migration.is_some() {
        return Some("is already moving".to_owned());
    }
    match workload.status {
        WorkloadStatus::Running | WorkloadStatus::Stopped => {}
        WorkloadStatus::Isolated => {
            return Some("is isolated, and evidence stays where it is".to_owned());
        }
        _ => return Some("has to be running or stopped first".to_owned()),
    }
    let config = workload.vm_config();
    let has_usb = |container: &ContainerConfig| !container.usb_devices.is_empty();
    if config.devices().any(|device| device.is_host_device())
        || workload.container.as_ref().is_some_and(has_usb)
    {
        return Some("uses a device of its host".to_owned());
    }
    if let Some(folder) = folders_of(workload).first() {
        return Some(format!("uses the shared folder {folder} of its host"));
    }
    let is_base = |other: &Workload| {
        let disks = other.vm.iter().flat_map(|vm| &vm.disks);
        let mut linked = disks.filter(|disk| disk.is_linked_to(workload.id, None));
        linked.next().is_some()
    };
    if config.template && all.iter().any(is_base) {
        return Some("has linked clones that need it".to_owned());
    }
    None
}

async fn read_answer(response: Response) -> Result<Value, ApiError> {
    #[derive(Deserialize)]
    struct Problem {
        error: String,
    }
    let status = response.status();
    let content = to_bytes(response.into_body(), 16 * MAX_JSON_BYTES)
        .await
        .map_err(|err| ApiError::Unavailable(format!("the answer broke off: {err}")))?;
    if status.is_success() {
        if content.is_empty() {
            return Ok(Value::Null);
        }
        return serde_json::from_slice(&content)
            .map_err(|err| ApiError::Internal(format!("unexpected answer: {err}")));
    }
    let message = serde_json::from_slice::<Problem>(&content).map_or_else(
        |_| String::from_utf8_lossy(&content).into_owned(),
        |problem| problem.error,
    );
    Err(ApiError::from_answer(status, message))
}

#[derive(Default, Deserialize)]
struct Destination {
    node: Option<String>,
    ticket: Option<String>,
    /// The name of a ticket when somebody comes back from a sign-in service.
    state: Option<String>,
}

/// What matters for choosing a host.
#[derive(Deserialize)]
struct NewWorkload {
    vmid: u32,
    kind: WorkloadKind,
    #[serde(default)]
    node: Option<String>,
    vcpus: u16,
    memory: whiter_core::MemorySpec,
}

/// Finds all storage pools a request mentions, whatever they are for.
fn collect_pools(value: &Value, pools: &mut BTreeSet<String>) {
    match value {
        Value::Object(fields) => {
            if let Some(Value::String(pool)) = fields.get("pool") {
                pools.insert(pool.clone());
            }
            fields
                .values()
                .for_each(|value| collect_pools(value, pools));
        }
        Value::Array(items) => items.iter().for_each(|value| collect_pools(value, pools)),
        _ => {}
    }
}

/// Passes requests on to the host that has to answer them.
pub(crate) async fn route_to_host(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let extensions = request.extensions();
    // What another host has sent stays here, so that nothing can go around in circles.
    let is_final = extensions.get::<Peer>().is_some() || extensions.get::<SystemCall>().is_some();
    let Some(cluster) = state.cluster.clone().filter(|_| !is_final) else {
        return next.run(request).await;
    };
    let node = match state.find_host(&mut request).await {
        Ok(Some(node)) => node,
        Ok(None) => return next.run(request).await,
        Err(err) => return err.into_response(),
    };
    let meta = request.extensions().get::<RequestMeta>().cloned();
    if let Some(meta) = meta {
        let headers = request.headers_mut();
        if let Ok(id) = HeaderValue::from_str(&meta.request_id) {
            headers.insert(HEADER_REQUEST_ID, id);
        }
        let client = meta.client.map(|client| client.to_string());
        if let Some(Ok(client)) = client.map(|client| HeaderValue::from_str(&client)) {
            headers.insert(HEADER_CLIENT, client);
        }
    }
    match cluster.forward(&node, request).await {
        Ok(response) => response,
        Err(err) => {
            warn!(node, error = %err, "failed to pass on a request");
            ApiError::from(err).into_response()
        }
    }
}

/// Acknowledges something that has no other answer.
pub(crate) fn done() -> Json<Value> {
    Json(Value::Object(serde_json::Map::new()))
}
