//! Networks, tunnels, and the tailnet of the host, which only administrators can change, and the
//! network policies of workloads.

use std::net::Ipv4Addr;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use serde::{Deserialize, Serialize};
use tracing::error;
use whiter_core::network::Segment;
use whiter_core::{
    CoreError, Dhcp, Firewall, IpPrefix, Network, NetworkLeases, NetworkPolicy, Records,
    TailnetSettings, TailnetStatus, TrafficControl, Tunnel, TunnelPeer, TunnelPeerStatus, Workload,
    WorkloadChange, generate_tunnel_keys, validate_workload,
};
use zeroize::Zeroizing;

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::workloads::{audit_target, ensure_changeable, lock_operable};
use crate::network::{Flow, explain, tunnel_secret};
use crate::runtime::{detached, run_blocking};

const DEFAULT_FLOWS: usize = 200;
const MAX_FLOWS: usize = 2000;

/// Administrators get to know what the host says, because they have to fix it.
fn host_error(err: CoreError) -> ApiError {
    match err {
        CoreError::Hypervisor(_) => ApiError::Conflict(explain(&err)),
        other => other.into(),
    }
}

/// Runs a change of the host's networking, one at a time and audited.
async fn change_host<T, F>(
    state: AppState,
    auth: AuthContext,
    action: &'static str,
    target: String,
    change: impl FnOnce(AppState) -> F + Send + 'static,
) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    state.audit_denial(&auth, "*", action, &target, auth.require_admin())?;
    state.require_network()?;
    detached(async move {
        let scope = AuditScope::begin(&state, &auth, "*", action, &target)?;
        let _guard = state.runtime.network.changes.lock().await;
        scope.finish(change(state.clone()).await)
    })
    .await
}

#[derive(Serialize)]
pub(crate) struct NetworkView {
    #[serde(flatten)]
    network: Network,
    active: bool,
    /// Why it is not active. Only for administrators.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// Addresses the host has given to workloads that the caller may see.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    leases: Vec<LeaseView>,
}

#[derive(Serialize)]
struct LeaseView {
    vmid: u32,
    name: String,
    mac: String,
    address: Ipv4Addr,
}

impl NetworkView {
    fn new(state: &AppState, network: Network, auth: &AuthContext) -> Result<Self, ApiError> {
        let runtime = &state.runtime.network;
        let error = runtime.failure(&network.name);
        let active = state.network.is_some() && error.is_none();
        let error = error.or_else(|| runtime.address_failure(&network.name));
        Ok(Self {
            active,
            error: error.filter(|_| auth.require_admin().is_ok()),
            leases: Self::leases(state, &network, auth)?,
            network,
        })
    }

    fn leases(
        state: &AppState,
        network: &Network,
        auth: &AuthContext,
    ) -> Result<Vec<LeaseView>, ApiError> {
        let known = state.store.record::<NetworkLeases>(&network.name)?;
        let Some(known) = known.filter(|_| network.dhcp.is_some()) else {
            return Ok(Vec::new());
        };
        let mut workloads = state.store.list_workloads()?;
        workloads.retain(|workload| auth.can_access_project(&workload.project_id));
        let mut leases = Vec::new();
        for workload in &workloads {
            leases.extend(workload.network_ports().filter_map(|port| {
                Some(LeaseView {
                    vmid: workload.vmid,
                    name: workload.name.clone(),
                    mac: port.mac.to_owned(),
                    address: known.address_of(port.mac)?,
                })
            }));
        }
        Ok(leases)
    }
}

/// Networks the caller can connect workloads to.
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<NetworkView>>, ApiError> {
    let mut networks = state.store.list_networks()?;
    networks.retain(|network| {
        let project = network.project_id.as_deref();
        project.is_none_or(|project| auth.can_access_project(project))
    });
    let views = networks
        .into_iter()
        .map(|network| NetworkView::new(&state, network, &auth));
    Ok(Json(views.collect::<Result<_, _>>()?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NetworkRequest {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    description: String,
    #[serde(default)]
    segment: Segment,
    #[serde(default)]
    vlan_aware: bool,
    #[serde(default)]
    address: Option<IpPrefix>,
    #[serde(default)]
    nat: bool,
    #[serde(default)]
    mtu: Option<u16>,
    #[serde(default)]
    dhcp: Option<Dhcp>,
}

/// Creates or changes a network. If the host refuses the change, everything stays as it was.
pub(crate) async fn put(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(req): Json<NetworkRequest>,
) -> Result<Json<NetworkView>, ApiError> {
    let network = Network {
        name,
        project_id: req.project_id,
        description: req.description,
        segment: req.segment,
        vlan_aware: req.vlan_aware,
        address: req.address,
        nat: req.nat,
        mtu: req.mtu,
        dhcp: req.dhcp,
    };
    // Validate first so that no unchecked input reaches the audit log.
    network.validate()?;
    let target = format!("network/{}", network.name);
    let viewer = auth.clone();
    change_host(state, auth, "network.apply", target, |state| async move {
        let backend = state.require_network()?;
        let mut stored = state.store.list_networks()?.into_iter();
        let previous = stored.find(|stored| stored.name == network.name);
        state.store.put_network(&network)?;
        let result = backend.apply_network(&network).await;
        if let Err(err) = result {
            take_back_network(&state, &network.name, previous).await;
            return Err(host_error(err));
        }
        state.runtime.network.record(&network.name, &result);
        state.runtime.network.note_network(&network);
        state.refresh_firewall_or_log().await;
        state.refresh_addresses_or_log().await;
        NetworkView::new(&state, network, &viewer).map(Json)
    })
    .await
}

async fn take_back_network(state: &AppState, name: &str, previous: Option<Network>) {
    let Ok(backend) = state.require_network() else {
        return;
    };
    let result = match previous {
        Some(previous) => match state.store.put_network(&previous) {
            Ok(()) => {
                let result = backend.apply_network(&previous).await;
                state.runtime.network.record(name, &result);
                result
            }
            Err(err) => Err(err),
        },
        None => match state.store.delete_network(name) {
            Ok(_) => backend.remove_network(name).await,
            Err(err) => Err(err),
        },
    };
    if let Err(err) = result {
        error!(network = name, error = %err, "failed to take back a change of a network");
    }
}

/// The name has not been checked and is not repeated.
fn no_such(what: &str) -> ApiError {
    ApiError::NotFound(format!("there is no {what} of that name"))
}

/// Only possible while no workload uses the network.
pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Network>, ApiError> {
    auth.require_admin()?;
    // Also keeps unchecked input out of the audit log.
    let mut networks = state.store.list_networks()?.into_iter();
    let network = networks
        .find(|network| network.name == name)
        .ok_or_else(|| no_such("network"))?;
    let target = format!("network/{name}");
    change_host(state, auth, "network.delete", target, |state| async move {
        let removed = state.store.delete_network(&name)?;
        let network = removed.unwrap_or(network);
        let removed = state.require_network()?.remove_network(&name).await;
        if let Err(err) = removed {
            // Otherwise nobody would know about what is left of it.
            state.store.put_network(&network)?;
            return Err(host_error(err));
        }
        state.runtime.network.forget(&name);
        state.refresh_firewall_or_log().await;
        state.refresh_addresses_or_log().await;
        Ok(Json(network))
    })
    .await
}

async fn change_policy(
    state: AppState,
    auth: AuthContext,
    vmid: u32,
    action: &'static str,
    change: impl FnOnce(&AppState, &mut NetworkPolicy) -> Result<(), ApiError> + Send + 'static,
) -> Result<Json<Workload>, ApiError> {
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, action).await?;
        let target = audit_target(&workload);
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, action, &target)?;
        let result = async {
            ensure_changeable(&workload)?;
            let mut changed = workload.clone();
            change(&state, &mut changed.network_policy)?;
            if !changed.network_policy.is_empty() {
                state.require_network()?;
            }
            validate_workload(&changed)?;
            let store = |current: &Workload, policy: &NetworkPolicy| {
                let change = WorkloadChange::NetworkPolicy(policy.clone());
                let (id, revision) = (current.id, current.revision);
                state.store.update_workload(vmid, id, revision, change)
            };
            let stored = store(&workload, &changed.network_policy)?;
            let applied = match state.refresh_firewall().await {
                Ok(()) => state.refresh_traffic().await,
                Err(err) => Err(err),
            };
            if let Err(err) = applied {
                if let Err(err) = store(&stored, &workload.network_policy) {
                    error!(vmid, error = %err, "failed to take back a network policy");
                }
                state.refresh_firewall_or_log().await;
                return Err(err.into());
            }
            Ok(Json(stored))
        }
        .await;
        scope.finish(result)
    })
    .await
}

const ACTION_FIREWALL: &str = "workload.firewall";

/// Replaces the firewall of a workload. Connections that already exist stay open.
pub(crate) async fn put_firewall(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(firewall): Json<Firewall>,
) -> Result<Json<Workload>, ApiError> {
    change_policy(state, auth, vmid, ACTION_FIREWALL, |_, policy| {
        policy.firewall = Some(firewall);
        Ok(())
    })
    .await
}

pub(crate) async fn delete_firewall(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<Workload>, ApiError> {
    change_policy(state, auth, vmid, ACTION_FIREWALL, |_, policy| {
        policy.firewall = None;
        Ok(())
    })
    .await
}

/// Sets speed limits and mirroring. Administrators only: limits protect the host from the owners
/// of workloads, and mirrors see everything.
pub(crate) async fn put_traffic(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(mut traffic): Json<TrafficControl>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.traffic";
    let target = format!("vm/{vmid}");
    state.audit_denial(&auth, "*", ACTION, &target, auth.require_admin())?;
    change_policy(state, auth, vmid, ACTION, move |state, policy| {
        if let Some(target) = &mut traffic.mirror_to {
            let receiver = state.store.get_workload(target.vmid)?;
            let has_nic = |receiver: &Workload| {
                let mut ports = receiver.network_ports();
                ports.any(|port| port.nic == target.nic)
            };
            let Some(receiver) = receiver.filter(has_nic) else {
                return Err(ApiError::BadRequest(format!(
                    "workload {} has no network card {} on a bridge",
                    target.vmid, target.nic
                )));
            };
            // Two that mirror each other would copy the copies forever.
            let mirrors = receiver.network_policy.traffic.as_ref();
            if mirrors.is_some_and(|traffic| traffic.mirror_to.is_some()) {
                return Err(ApiError::Conflict(format!(
                    "workload {} is mirrored itself",
                    receiver.vmid
                )));
            }
            target.workload_id = Some(receiver.id);
        }
        if traffic.mirror_to.is_some() {
            let workloads = state.store.list_workloads()?;
            let is_target = |workload: &Workload| {
                let traffic = workload.network_policy.traffic.as_ref();
                let target = traffic.and_then(|traffic| traffic.mirror_to.as_ref());
                target.is_some_and(|target| target.vmid == vmid)
            };
            if workloads.iter().any(is_target) {
                return Err(ApiError::Conflict(format!(
                    "workload {vmid} receives the traffic of others"
                )));
            }
        }
        policy.traffic = Some(traffic).filter(|traffic| *traffic != TrafficControl::default());
        Ok(())
    })
    .await
}

#[derive(Deserialize)]
pub(crate) struct FlowQuery {
    #[serde(default)]
    vmid: Option<u32>,
    #[serde(default)]
    limit: Option<usize>,
}

/// Last decisions of the firewall about the caller's workloads, newest first.
pub(crate) async fn flows(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<FlowQuery>,
) -> Json<Vec<Flow>> {
    let limit = query.limit.unwrap_or(DEFAULT_FLOWS).min(MAX_FLOWS);
    let is_wanted = |flow: &Flow| {
        query.vmid.is_none_or(|vmid| flow.event.vmid == vmid)
            && auth.can_access_project(&flow.project_id)
    };
    Json(state.runtime.network.flows(is_wanted, limit))
}

#[derive(Serialize)]
pub(crate) struct TunnelView {
    #[serde(flatten)]
    tunnel: Tunnel,
    active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    status: Vec<TunnelPeerStatus>,
}

async fn view_tunnel(state: &AppState, tunnel: Tunnel) -> Result<TunnelView, ApiError> {
    let status = state.require_network()?.tunnel_status(&tunnel).await;
    let error = state.runtime.network.failure(&tunnel.name);
    let error = error.or_else(|| status.as_ref().err().map(explain));
    Ok(TunnelView {
        tunnel,
        active: error.is_none(),
        error,
        status: status.unwrap_or_default(),
    })
}

pub(crate) async fn list_tunnels(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<TunnelView>>, ApiError> {
    auth.require_admin()?;
    let mut views = Vec::new();
    for tunnel in state.local_tunnels()? {
        views.push(view_tunnel(&state, tunnel).await?);
    }
    Ok(Json(views))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TunnelRequest {
    address: IpPrefix,
    listen_port: u16,
    #[serde(default)]
    mtu: Option<u16>,
    #[serde(default)]
    peers: Vec<TunnelPeer>,
}

/// Creates or changes a tunnel. Its private key is generated here and never leaves the host.
pub(crate) async fn put_tunnel(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(req): Json<TunnelRequest>,
) -> Result<Json<TunnelView>, ApiError> {
    let (private_key, public_key) = generate_tunnel_keys();
    let mut tunnel = Tunnel {
        name,
        node: state.cluster.is_some().then(|| state.node.clone()),
        address: req.address,
        listen_port: req.listen_port,
        mtu: req.mtu,
        public_key,
        peers: req.peers,
    };
    tunnel.validate()?;
    let target = format!("tunnel/{}", tunnel.name);
    change_host(state, auth, "tunnel.apply", target, |state| async move {
        let mut stored = state.store.list_tunnels()?.into_iter();
        let previous = stored.find(|stored| stored.name == tunnel.name);
        match &previous {
            Some(previous) => {
                ensure_tunnel_is_local(&state, previous)?;
                tunnel.public_key.clone_from(&previous.public_key);
                tunnel.validate()?;
            }
            None => {
                let (store, secret) = (Arc::clone(&state.store), tunnel_secret(&tunnel.name));
                run_blocking(&state.runtime.crypto_permits, move || {
                    Ok(store.put_host_secret(&secret, private_key.as_bytes())?)
                })
                .await?;
            }
        }
        state.store.put_tunnel(&tunnel)?;
        if let Err(err) = state.apply_tunnel(&tunnel).await {
            take_back_tunnel(&state, &tunnel.name, previous).await;
            return Err(match err {
                ApiError::Internal(message) => ApiError::Conflict(message),
                other => other,
            });
        }
        view_tunnel(&state, tunnel).await.map(Json)
    })
    .await
}

/// Every tunnel ends on one host, and only that one can change it.
fn ensure_tunnel_is_local(state: &AppState, tunnel: &Tunnel) -> Result<(), ApiError> {
    match &tunnel.node {
        Some(node) if state.cluster.is_some() && *node != state.node => Err(ApiError::Conflict(
            format!("the tunnel belongs to node '{node}', name it with ?node={node}"),
        )),
        _ => Ok(()),
    }
}

async fn take_back_tunnel(state: &AppState, name: &str, previous: Option<Tunnel>) {
    let result = match previous {
        Some(previous) => match state.store.put_tunnel(&previous) {
            Ok(()) => state.apply_tunnel(&previous).await,
            Err(err) => Err(err.into()),
        },
        None => remove_tunnel(state, name).await.map(|_| ()),
    };
    if let Err(err) = result {
        error!(tunnel = name, error = %err, "failed to take back a change of a tunnel");
    }
}

async fn remove_tunnel(state: &AppState, name: &str) -> Result<Option<Tunnel>, ApiError> {
    let removed = state.require_network()?.remove_tunnel(name).await;
    removed.map_err(host_error)?;
    let tunnel = state.store.delete_tunnel(name)?;
    state.store.delete_host_secret(&tunnel_secret(name))?;
    state.runtime.network.forget(name);
    Ok(tunnel)
}

pub(crate) async fn delete_tunnel(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Tunnel>, ApiError> {
    auth.require_admin()?;
    let mut tunnels = state.store.list_tunnels()?.into_iter();
    let known = tunnels.find(|tunnel| tunnel.name == name);
    ensure_tunnel_is_local(&state, &known.ok_or_else(|| no_such("tunnel"))?)?;
    let target = format!("tunnel/{name}");
    change_host(state, auth, "tunnel.delete", target, |state| async move {
        let removed = remove_tunnel(&state, &name).await?;
        removed.map(Json).ok_or_else(|| no_such("tunnel"))
    })
    .await
}

pub(crate) async fn tailnet_status(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<TailnetStatus>, ApiError> {
    auth.require_admin()?;
    let status = state.require_network()?.tailnet_status().await;
    status.map(Json).map_err(host_error)
}

#[derive(Deserialize)]
pub(crate) struct TailnetRequest {
    #[serde(flatten)]
    settings: TailnetSettings,
    /// Only needed to join. It is not stored.
    #[serde(default)]
    auth_key: Option<Zeroizing<String>>,
}

/// Joins a tailnet with this host, or changes how it takes part.
pub(crate) async fn join_tailnet(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<TailnetRequest>,
) -> Result<Json<TailnetStatus>, ApiError> {
    req.settings.validate()?;
    let target = "tailnet".to_owned();
    change_host(state, auth, "tailscale.up", target, |state| async move {
        let network = state.require_network()?;
        let key = req.auth_key.as_ref().map(|key| key.as_str());
        let joined = network.join_tailnet(&req.settings, key).await;
        joined.map_err(host_error)?;
        network.tailnet_status().await.map(Json).map_err(host_error)
    })
    .await
}

pub(crate) async fn leave_tailnet(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<TailnetStatus>, ApiError> {
    let target = "tailnet".to_owned();
    change_host(
        state,
        auth,
        "tailscale.logout",
        target,
        |state| async move {
            let network = state.require_network()?;
            network.leave_tailnet().await.map_err(host_error)?;
            network.tailnet_status().await.map(Json).map_err(host_error)
        },
    )
    .await
}
