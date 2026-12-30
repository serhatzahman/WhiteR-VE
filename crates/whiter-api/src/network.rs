//! Keeps the networking of the host in line with the store: networks, tunnels, firewall rules,
//! traffic control, and the routes of the proxy.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::sync::broadcast::{self, error::RecvError};
use tracing::{error, warn};
use uuid::Uuid;
use whiter_core::network::is_workload_address;
use whiter_core::{
    CoreError, CoreResult, FlowEvent, Network, NetworkBackend, NetworkLeases, ProxyRoute, Records,
    TailnetServe, Tunnel, Workload, WorkloadKind, WorkloadStatus,
};
use whiter_proxy::ActiveRoute;
use zeroize::Zeroizing;

use crate::AppState;
use crate::error::ApiError;
use crate::runtime::run_blocking;

const MAX_FLOWS: usize = 2000;
const FLOW_CHANNEL_CAPACITY: usize = 1024;
const CONCURRENT_LOOKUPS: usize = 8;
/// A guest without an agent does not answer at all.
const OBSERVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);
/// Enough to tell a workload from others.
const MAX_OBSERVED: usize = 4;

/// Decision of the firewall with the project it concerns.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Flow {
    pub project_id: String,
    #[serde(flatten)]
    pub event: FlowEvent,
}

/// What does not survive a restart.
pub(crate) struct NetworkRuntime {
    /// Rules are always replaced as a whole, so the last one to write must also have read last.
    firewall: tokio::sync::Mutex<()>,
    /// Changes to networks, tunnels, and the tailnet.
    pub(crate) changes: tokio::sync::Mutex<()>,
    routing: tokio::sync::Mutex<Routing>,
    pub(crate) routes_changed: Notify,
    /// Changes to what the workloads get told about their addresses.
    addresses: tokio::sync::Mutex<()>,
    /// Networks and tunnels that could not be set up, with the reason.
    failures: Mutex<HashMap<String, String>>,
    /// What was last set up on this host. Other hosts can change what is wanted at any time.
    applied: Mutex<Applied>,
    /// Last decisions of the firewall, oldest first.
    flows: Mutex<VecDeque<Flow>>,
    pub(crate) flow_tx: broadcast::Sender<Flow>,
    /// Address of each route that can be reached.
    upstreams: Mutex<HashMap<Uuid, SocketAddr>>,
    tailnet_failure: Mutex<Option<String>>,
    /// Addresses that the running workloads of this host were last seen with, by their number.
    observed: Mutex<BTreeMap<u32, Vec<String>>>,
}

#[derive(Default)]
struct Applied {
    networks: BTreeMap<String, Network>,
    tunnels: BTreeMap<String, Tunnel>,
}

#[derive(Default)]
struct Routing {
    /// What was last to be made available in the tailnet. `None` before the first time.
    served: Option<Vec<TailnetServe>>,
    /// Whether the last attempt to serve them failed.
    is_serving_unclear: bool,
}

impl Default for NetworkRuntime {
    fn default() -> Self {
        Self {
            firewall: tokio::sync::Mutex::default(),
            changes: tokio::sync::Mutex::default(),
            routing: tokio::sync::Mutex::default(),
            routes_changed: Notify::new(),
            addresses: tokio::sync::Mutex::default(),
            failures: Mutex::default(),
            applied: Mutex::default(),
            flows: Mutex::default(),
            flow_tx: broadcast::channel(FLOW_CHANNEL_CAPACITY).0,
            upstreams: Mutex::default(),
            tailnet_failure: Mutex::default(),
            observed: Mutex::default(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Text for administrators, who have to be able to fix the host.
pub(crate) fn explain(err: &CoreError) -> String {
    match err {
        CoreError::Hypervisor(message) | CoreError::Conflict(message) => message.clone(),
        other => other.to_string(),
    }
}

impl NetworkRuntime {
    pub(crate) fn failure(&self, name: &str) -> Option<String> {
        lock(&self.failures).get(name).cloned()
    }

    pub(crate) fn record<T>(&self, name: &str, result: &CoreResult<T>) {
        let mut failures = lock(&self.failures);
        match result {
            Ok(_) => failures.remove(name),
            Err(err) => failures.insert(name.to_owned(), explain(err)),
        };
    }

    pub(crate) fn forget(&self, name: &str) {
        let mut failures = lock(&self.failures);
        failures.remove(name);
        failures.remove(&address_key(name));
        drop(failures);
        let mut applied = lock(&self.applied);
        applied.networks.remove(name);
        applied.tunnels.remove(name);
    }

    /// Why the workloads of a network do not get their addresses.
    pub(crate) fn address_failure(&self, network: &str) -> Option<String> {
        self.failure(&address_key(network))
    }

    pub(crate) fn note_network(&self, network: &Network) {
        let mut applied = lock(&self.applied);
        applied
            .networks
            .insert(network.name.clone(), network.clone());
    }

    /// Names of what is set up but not wanted any more.
    fn outdated(&self, networks: &[Network], tunnels: &[Tunnel]) -> (Vec<String>, Vec<String>) {
        let applied = lock(&self.applied);
        let old_networks = applied.networks.keys().cloned();
        let old_tunnels = applied.tunnels.keys().cloned();
        (
            old_networks
                .filter(|name| !networks.iter().any(|network| network.name == *name))
                .collect(),
            old_tunnels
                .filter(|name| !tunnels.iter().any(|tunnel| tunnel.name == *name))
                .collect(),
        )
    }

    /// Newest first.
    pub(crate) fn flows(&self, is_wanted: impl Fn(&Flow) -> bool, limit: usize) -> Vec<Flow> {
        let flows = lock(&self.flows);
        let wanted = flows.iter().rev().filter(|flow| is_wanted(flow));
        wanted.take(limit).cloned().collect()
    }

    fn add_flow(&self, flow: Flow) {
        let mut flows = lock(&self.flows);
        if flows.len() >= MAX_FLOWS {
            flows.pop_front();
        }
        flows.push_back(flow.clone());
        drop(flows);
        let _ = self.flow_tx.send(flow);
    }

    pub(crate) fn upstream(&self, route: Uuid) -> Option<SocketAddr> {
        lock(&self.upstreams).get(&route).copied()
    }

    pub(crate) fn tailnet_failure(&self) -> Option<String> {
        lock(&self.tailnet_failure).clone()
    }
}

/// Cannot be the name of a network or tunnel.
/// The addresses of a workload that others could reach it at, IPv4 first.
fn reachable_addresses(interfaces: &[whiter_core::GuestInterface]) -> Vec<String> {
    let texts = interfaces.iter().flat_map(|interface| &interface.addresses);
    let mut addresses: Vec<IpAddr> = texts
        .filter_map(|text| text.split('/').next()?.parse().ok())
        .filter(|address| match address {
            IpAddr::V4(address) => {
                !(address.is_loopback() || address.is_link_local() || address.is_unspecified())
            }
            // Those that begin with fe80 only work on the same cable.
            IpAddr::V6(address) => {
                !(address.is_loopback()
                    || address.is_unspecified()
                    || address.segments()[0] & 0xffc0 == 0xfe80)
            }
        })
        .collect();
    addresses.sort_by_key(IpAddr::is_ipv6);
    addresses.dedup();
    addresses.truncate(MAX_OBSERVED);
    addresses.iter().map(ToString::to_string).collect()
}

fn address_key(network: &str) -> String {
    format!("{network}/addresses")
}

/// Private key of a tunnel in the vault of the host.
pub(crate) fn tunnel_secret(name: &str) -> String {
    format!("tunnel/{name}")
}

impl AppState {
    /// Networking of the host, for requests that cannot do without.
    pub(crate) fn require_network(&self) -> Result<&Arc<dyn NetworkBackend>, ApiError> {
        self.network.as_ref().ok_or_else(|| {
            ApiError::Unsupported("networking is not managed on this host".to_owned())
        })
    }

    async fn tunnel_key(&self, name: &str) -> Result<Zeroizing<String>, ApiError> {
        let (store, secret) = (Arc::clone(&self.store), tunnel_secret(name));
        run_blocking(&self.runtime.crypto_permits, move || {
            let key = store.host_secret(&secret)?;
            let key = key.and_then(|key| String::from_utf8(key.to_vec()).ok());
            key.map(Zeroizing::new)
                .ok_or_else(|| ApiError::Internal(format!("{secret} is missing")))
        })
        .await
    }

    pub(crate) async fn apply_tunnel(&self, tunnel: &Tunnel) -> Result<(), ApiError> {
        let network = self.require_network()?;
        let key = self.tunnel_key(&tunnel.name).await?;
        let result = network.apply_tunnel(tunnel, &key).await;
        self.runtime.network.record(&tunnel.name, &result);
        result?;
        let mut applied = lock(&self.runtime.network.applied);
        applied.tunnels.insert(tunnel.name.clone(), tunnel.clone());
        Ok(())
    }

    /// Tunnels that end on this host.
    pub(crate) fn local_tunnels(&self) -> CoreResult<Vec<Tunnel>> {
        let mut tunnels = self.store.list_tunnels()?;
        if self.cluster.is_some() {
            tunnels.retain(|tunnel| tunnel.node.as_ref() == Some(&self.node));
        }
        Ok(tunnels)
    }

    /// Sets up all networks and tunnels, or only those that have changed or failed. Call this
    /// before [`AppState::reconcile_workloads`] and regularly afterwards.
    pub async fn apply_networks(&self, only_changed: bool) -> CoreResult<()> {
        let Some(network) = &self.network else {
            return Ok(());
        };
        let _guard = self.runtime.network.changes.lock().await;
        let runtime = &self.runtime.network;
        let (networks, tunnels) = (self.store.list_networks()?, self.local_tunnels()?);
        let (old_networks, old_tunnels) = runtime.outdated(&networks, &tunnels);
        for name in old_networks {
            match network.remove_network(&name).await {
                Ok(()) => runtime.forget(&name),
                Err(err) => warn!(network = name, error = %err, "failed to remove a network"),
            }
        }
        for name in old_tunnels {
            match network.remove_tunnel(&name).await {
                Ok(()) => runtime.forget(&name),
                Err(err) => warn!(tunnel = name, error = %err, "failed to remove a tunnel"),
            }
        }
        let has_failed = |name: &str| !only_changed || runtime.failure(name).is_some();
        // Networks may use the address of a tunnel.
        for tunnel in tunnels {
            let is_new = lock(&runtime.applied).tunnels.get(&tunnel.name) != Some(&tunnel);
            if (is_new || has_failed(&tunnel.name))
                && let Err(err) = self.apply_tunnel(&tunnel).await
            {
                warn!(tunnel = tunnel.name, error = %err, "failed to set up a tunnel");
            }
        }
        for stored in networks {
            let is_new = lock(&runtime.applied).networks.get(&stored.name) != Some(&stored);
            if is_new || has_failed(&stored.name) {
                let result = network.apply_network(&stored).await;
                runtime.record(&stored.name, &result);
                match result {
                    Ok(()) => runtime.note_network(&stored),
                    Err(err) => {
                        warn!(network = stored.name, error = %err, "failed to set up a network");
                    }
                }
            }
        }
        Ok(())
    }

    /// Brings the rules of the kernel in line with the store.
    pub async fn refresh_firewall(&self) -> CoreResult<()> {
        let Some(network) = &self.network else {
            return Ok(());
        };
        let _guard = self.runtime.network.firewall.lock().await;
        let networks = self.store.list_networks()?;
        // Those that are about to arrive must not find an open door.
        let mut workloads = self.store.list_workloads()?;
        workloads.retain(|workload| self.is_local(workload) || self.is_arriving(workload));
        network.apply_firewall(&networks, &workloads).await
    }

    /// Looks up which addresses the running workloads of this host have: those of containers
    /// are read from the host, those of virtual machines come from their guest agent. Many get
    /// theirs from a router that this program knows nothing about. Call this regularly.
    pub async fn observe_addresses(&self) -> CoreResult<()> {
        let mut workloads = self.local_workloads()?;
        workloads.retain(|workload| {
            workload.status == WorkloadStatus::Running && workload.kind != WorkloadKind::OciCompose
        });
        // Nothing of this is borrowed, so that the lookups can run side by side in a task.
        let asked = workloads.into_iter().map(|workload| {
            let hypervisor = Arc::clone(&self.hypervisor);
            async move {
                let asked = hypervisor.guest_interfaces(workload.vmid, workload.id);
                let answer = tokio::time::timeout(OBSERVE_TIMEOUT, asked).await;
                let addresses = reachable_addresses(&answer.ok()?.ok()?);
                (!addresses.is_empty()).then_some((workload.vmid, addresses))
            }
        });
        let found = futures_util::stream::iter(asked).buffer_unordered(CONCURRENT_LOOKUPS);
        let found: Vec<Option<(u32, Vec<String>)>> = found.collect().await;
        *lock(&self.runtime.network.observed) = found.into_iter().flatten().collect();
        Ok(())
    }

    /// What [`Self::observe_addresses`] has found.
    pub(crate) fn observed_addresses(&self) -> BTreeMap<u32, Vec<String>> {
        lock(&self.runtime.network.observed).clone()
    }

    /// Gives every network card its address, and lets the host tell it to the workloads.
    pub async fn refresh_addresses(&self) -> CoreResult<()> {
        let Some(backend) = &self.network else {
            return Ok(());
        };
        let runtime = &self.runtime.network;
        let _guard = runtime.addresses.lock().await;
        let networks = self.store.list_networks()?;
        let mut stored: Vec<NetworkLeases> = self.store.records()?;
        // Read after the leases, so that nobody is missing whose address is already known.
        let workloads = self.store.list_workloads()?;
        let is_served = |leases: &NetworkLeases| {
            let mut served = networks.iter().filter(|network| network.dhcp.is_some());
            served.any(|network| network.name == leases.network)
        };
        for leases in stored.iter().filter(|leases| !is_served(leases)) {
            backend.stop_addresses(&leases.network).await;
            self.store.delete_record::<NetworkLeases>(&leases.network)?;
            runtime.record(&address_key(&leases.network), &Ok(()));
        }
        for network in networks.iter().filter(|network| network.dhcp.is_some()) {
            let known = stored
                .iter()
                .position(|known| known.network == network.name);
            let known = known.map(|position| stored.swap_remove(position));
            let result = self.serve_network(backend.as_ref(), network, known, &workloads);
            let result = result.await;
            let key = address_key(&network.name);
            if let Err(err) = &result
                && runtime.failure(&key).as_ref() != Some(&explain(err))
            {
                warn!(network = network.name, error = %err, "workloads do not get their addresses");
            }
            runtime.record(&key, &result);
        }
        Ok(())
    }

    async fn serve_network(
        &self,
        backend: &dyn NetworkBackend,
        network: &Network,
        known: Option<NetworkLeases>,
        workloads: &[Workload],
    ) -> CoreResult<()> {
        let empty = NetworkLeases::new(&network.name);
        let mut leases = known.clone().unwrap_or_else(|| empty.clone());
        network.assign_addresses(&mut leases, workloads);
        let mut stored = Ok(());
        if known.as_ref() != Some(&leases) {
            // Another host may do the same at the moment.
            let assigned = self.store.upsert_record(empty.clone(), |leases| {
                network.assign_addresses(leases, &self.store.list_workloads()?);
                Ok(())
            });
            match assigned {
                Ok(assigned) => leases = assigned,
                Err(err) => {
                    // Those that already have an address can still be told.
                    leases = known.unwrap_or(empty);
                    stored = Err(err);
                }
            }
        }
        let is_here = |workload: &Workload| self.is_local(workload) || self.is_arriving(workload);
        if let Some(service) = network.address_service(&leases, workloads, is_here) {
            backend.serve_addresses(&service).await?;
        }
        stored
    }

    /// The daemon repeats this regularly.
    pub(crate) async fn refresh_addresses_or_log(&self) {
        if let Err(err) = self.refresh_addresses().await {
            warn!(error = %err, "failed to give addresses to workloads");
        }
    }

    /// For changes that have already happened. The daemon repeats this regularly.
    pub(crate) async fn refresh_firewall_or_log(&self) {
        if let Err(err) = self.refresh_firewall().await {
            error!(error = %err, "failed to update the firewall");
        }
    }

    /// Makes sure that the rules of a workload are in effect before it can send anything.
    pub(crate) async fn guard_workload(&self, workload: &Workload) -> Result<(), ApiError> {
        self.ensure_in_contact()?;
        // It asks for its address as soon as it starts.
        self.refresh_addresses_or_log().await;
        if workload.network_policy.firewall.is_none() {
            return Ok(());
        }
        self.require_network()?;
        Ok(self.refresh_firewall().await?)
    }

    /// Does right away what the daemon would otherwise do a few seconds later.
    pub(crate) async fn refresh_traffic_or_log(&self, workload: &Workload) {
        if workload.network_policy.traffic.is_some()
            && let Err(err) = self.refresh_traffic().await
        {
            warn!(vmid = workload.vmid, error = %err, "failed to limit or mirror traffic");
        }
    }

    /// Completes when a workload has been started or stopped since the last call.
    pub async fn routes_changed(&self) {
        self.runtime.network.routes_changed.notified().await;
    }

    /// Applies speed limits and mirroring to network cards that have appeared or changed.
    pub async fn refresh_traffic(&self) -> CoreResult<()> {
        match &self.network {
            Some(network) => network.apply_traffic(&self.local_workloads()?).await,
            None => Ok(()),
        }
    }

    /// Passes decisions of the firewall on to those who may see them, until the backend ends.
    pub async fn collect_flows(&self) {
        let Some(network) = &self.network else {
            return std::future::pending().await;
        };
        let mut events = network.flows();
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            };
            // Without a workload nobody knows who may see it.
            if let Ok(Some(workload)) = self.store.get_workload(event.vmid) {
                self.runtime.network.add_flow(Flow {
                    project_id: workload.project_id,
                    event,
                });
            }
        }
    }

    /// Finds the current addresses of all workloads with routes. Call this regularly.
    pub async fn refresh_routes(&self) -> CoreResult<()> {
        let Some(proxy) = &self.proxy else {
            return Ok(());
        };
        let mut routing = self.runtime.network.routing.lock().await;
        let mut routes = self.store.list_proxy_routes()?;
        if self.cluster.is_some() {
            // The proxy of the host that runs a workload also serves its routes.
            let local = self.local_workloads()?;
            routes.retain(|route| local.iter().any(|workload| workload.vmid == route.vmid));
        }
        let mut vmids: Vec<u32> = routes.iter().map(|route| route.vmid).collect();
        vmids.sort_unstable();
        vmids.dedup();
        let lookups = vmids.into_iter().map(|vmid| {
            let routes = routes.iter().filter(move |route| route.vmid == vmid);
            self.find_upstreams(vmid, routes.collect())
        });
        let found: Vec<HashMap<Uuid, SocketAddr>> = futures_util::stream::iter(lookups)
            .buffer_unordered(CONCURRENT_LOOKUPS)
            .collect()
            .await;
        let upstreams: HashMap<Uuid, SocketAddr> = found.into_iter().flatten().collect();
        let active = routes.iter().map(|route| ActiveRoute {
            id: route.id,
            domain: route.domain.clone(),
            https: route.https,
            tailnet: route.tailnet.is_some(),
            upstream: upstreams.get(&route.id).copied(),
        });
        proxy.set_routes(active.collect());
        *lock(&self.runtime.network.upstreams) = upstreams;

        let wanted: Vec<TailnetServe> = routes
            .iter()
            .filter_map(|route| {
                Some(TailnetServe {
                    service: route.tailnet?,
                    target: proxy.local_target(route.id),
                })
            })
            .collect();
        self.serve_in_tailnet(&mut routing, wanted).await;
        Ok(())
    }

    async fn serve_in_tailnet(&self, routing: &mut Routing, wanted: Vec<TailnetServe>) {
        let is_done = match &routing.served {
            Some(served) => *served == wanted,
            None => wanted.is_empty(),
        };
        let Some(network) = &self.network else {
            return;
        };
        if is_done && !routing.is_serving_unclear {
            return;
        }
        let result = network.serve_in_tailnet(&wanted).await;
        // A failed attempt may have changed something, and so it is repeated in any case.
        routing.is_serving_unclear = result.is_err();
        routing.served = Some(wanted);
        *lock(&self.runtime.network.tailnet_failure) = result.err().map(|err| explain(&err));
    }

    async fn find_upstreams(
        &self,
        vmid: u32,
        routes: Vec<&ProxyRoute>,
    ) -> HashMap<Uuid, SocketAddr> {
        let workload = match self.store.get_workload(vmid) {
            Ok(Some(workload)) if workload.status == WorkloadStatus::Running => workload,
            _ => return HashMap::new(),
        };
        let mut upstreams = HashMap::new();
        let mut looked_up = None;
        for route in routes {
            let upstream = match (route.target_address, workload.kind) {
                (Some(address), _) => Some(SocketAddr::new(address, route.port)),
                (None, WorkloadKind::OciCompose) => {
                    self.published_address(&workload, route.port).await
                }
                (None, WorkloadKind::KvmVm | WorkloadKind::LxcCt) => {
                    if looked_up.is_none() {
                        let known = self.runtime.network.upstream(route.id);
                        looked_up = Some(self.find_address(&workload, known).await);
                    }
                    let address = looked_up.flatten();
                    address.map(|address| SocketAddr::new(address, route.port))
                }
            };
            upstreams.extend(upstream.map(|upstream| (route.id, upstream)));
        }
        upstreams
    }

    /// Where the host reaches a published port. Stacks cannot be used to get at other ports.
    async fn published_address(&self, workload: &Workload, port: u16) -> Option<SocketAddr> {
        let hypervisor = &self.hypervisor;
        let services = hypervisor
            .service_status(workload.vmid, workload.id)
            .await
            .ok()?;
        let ports = services.iter().flat_map(|service| &service.ports);
        ports
            .filter_map(|text| parse_published(text))
            .find(|address| address.port() == port)
    }

    /// An address at which the workload itself answers. Guests can claim any address, so only one
    /// with the right MAC address counts.
    async fn find_address(&self, workload: &Workload, known: Option<SocketAddr>) -> Option<IpAddr> {
        let network = self.network.as_ref()?;
        let macs: Vec<&str> = workload.network_ports().map(|port| port.mac).collect();
        if macs.is_empty() {
            return None;
        }
        let mut candidates: Vec<IpAddr> = known.map(|known| known.ip()).into_iter().collect();
        candidates.extend(
            workload
                .ip_address
                .iter()
                .filter_map(|text| text.parse::<IpAddr>().ok()),
        );
        let leases: Vec<NetworkLeases> = self.store.records().unwrap_or_default();
        let given = macs.iter().flat_map(|mac| {
            let given = leases.iter().filter_map(|known| known.address_of(mac));
            given.map(IpAddr::V4)
        });
        candidates.extend(given);
        let nics = workload.container.iter().flat_map(|c| &c.nics);
        candidates.extend(nics.filter_map(|nic| Some(nic.address.as_ref()?.address)));
        let mut tried = Vec::new();
        for is_reported in [false, true] {
            if is_reported {
                let interfaces = self
                    .hypervisor
                    .guest_interfaces(workload.vmid, workload.id)
                    .await
                    .unwrap_or_default();
                let texts = interfaces.iter().flat_map(|interface| &interface.addresses);
                candidates = texts
                    .filter_map(|text| text.split('/').next()?.parse().ok())
                    .collect();
            }
            for address in candidates.drain(..) {
                if tried.len() < MAX_CANDIDATES
                    && !tried.contains(&address)
                    && is_workload_address(address)
                {
                    tried.push(address);
                    if network.is_neighbor(address, &macs).await.unwrap_or(false) {
                        return Some(address);
                    }
                }
            }
        }
        None
    }
}

/// Every address that does not answer takes a moment.
const MAX_CANDIDATES: usize = 8;

/// Reads `[address:]host:container/protocol`.
fn parse_published(text: &str) -> Option<SocketAddr> {
    let (ports, protocol) = text.split_once('/').unwrap_or((text, "tcp"));
    let (host, _container) = ports.rsplit_once(':')?;
    let (address, port) = match host.rsplit_once(':') {
        Some((address, port)) => {
            let address = address.trim_start_matches('[').trim_end_matches(']');
            (address.parse().ok()?, port)
        }
        None => (IpAddr::V4(Ipv4Addr::UNSPECIFIED), host),
    };
    let address = match address {
        IpAddr::V4(v4) if v4.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(v6) if v6.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        other => other,
    };
    (protocol == "tcp").then_some(SocketAddr::new(address, port.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_ports_become_addresses() {
        for (text, address) in [
            ("8080:80/tcp", Some("127.0.0.1:8080")),
            ("0.0.0.0:8080:80/tcp", Some("127.0.0.1:8080")),
            ("192.0.2.1:8080:80/tcp", Some("192.0.2.1:8080")),
            ("[2001:db8::1]:8080:80/tcp", Some("[2001:db8::1]:8080")),
            ("53:53/udp", None),
            ("80", None),
            ("x:80/tcp", None),
        ] {
            let parsed = parse_published(text).map(|address| address.to_string());
            assert_eq!(parsed.as_deref(), address, "{text}");
        }
    }
}
