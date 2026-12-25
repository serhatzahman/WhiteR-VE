//! Networks, tunnels, proxy routes, and secrets of the host itself.

use redb::TableDefinition;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{PROJECT_QUOTAS_TABLE, RedbStateStore, Table, Writer};
use crate::vault::{EncryptedBlob, length_prefixed_aad};
use crate::{CoreError, CoreResult, Network, ProjectQuota, ProxyRoute, Tunnel, Workload};

pub(super) const NETWORKS_TABLE: Table = TableDefinition::new("networks");
pub(super) const TUNNELS_TABLE: Table = TableDefinition::new("tunnels");
pub(super) const PROXY_ROUTES_TABLE: Table = TableDefinition::new("proxy_routes");
/// Private keys and certificates that belong to no project, sealed with the vault passphrase.
pub(super) const HOST_SECRETS_TABLE: Table = TableDefinition::new("host_secrets");
pub(super) const TABLES: [Table; 4] = [
    NETWORKS_TABLE,
    TUNNELS_TABLE,
    PROXY_ROUTES_TABLE,
    HOST_SECRETS_TABLE,
];
const HOST_SECRET_AAD_DOMAIN: &[u8] = b"whiter-host-secret-v1";

/// Part of [`super::StateStore`]. Every change is checked and written within one transaction.
pub trait NetworkStore {
    fn list_networks(&self) -> CoreResult<Vec<Network>>;
    /// Creates or replaces a network. It cannot be taken away from projects that use it.
    fn put_network(&self, network: &Network) -> CoreResult<()>;
    /// Fails while a workload uses the network. `None` if there is no such network.
    fn delete_network(&self, name: &str) -> CoreResult<Option<Network>>;

    fn list_tunnels(&self) -> CoreResult<Vec<Tunnel>>;
    fn put_tunnel(&self, tunnel: &Tunnel) -> CoreResult<()>;
    fn delete_tunnel(&self, name: &str) -> CoreResult<Option<Tunnel>>;

    fn list_proxy_routes(&self) -> CoreResult<Vec<ProxyRoute>>;
    /// Stores a new route for a workload of the same project. Routes disappear together with their
    /// workload.
    fn create_proxy_route(&self, route: &ProxyRoute) -> CoreResult<()>;
    fn delete_proxy_route(&self, id: Uuid) -> CoreResult<Option<ProxyRoute>>;

    /// Costs an Argon2id run, like every other access to encrypted data.
    fn put_host_secret(&self, name: &str, content: &[u8]) -> CoreResult<()>;
    fn host_secret(&self, name: &str) -> CoreResult<Option<Zeroizing<Vec<u8>>>>;
    fn delete_host_secret(&self, name: &str) -> CoreResult<()>;
}

fn conflict<T>(message: impl Into<String>) -> CoreResult<T> {
    Err(CoreError::Conflict(message.into()))
}

/// Whether both names could exist at the same time.
fn ensure_free_name<'a>(
    name: &str,
    mut others: impl Iterator<Item = &'a String>,
) -> CoreResult<()> {
    if others.any(|other| other == name) {
        return conflict(format!("the name '{name}' is already in use"));
    }
    Ok(())
}

/// Checks that `candidate` may use its networks, and returns the VLANs that count against the
/// quota of its project: those on bridges that are not managed, and on networks that are shared.
pub(super) fn check_networks(txn: &Writer, candidate: &Workload) -> CoreResult<Vec<u16>> {
    /// VLAN of an untagged port.
    const UNTAGGED: u16 = 1;
    let networks: Vec<Network> = txn.all(NETWORKS_TABLE)?;
    let mut vlans = Vec::new();
    for port in candidate.network_ports() {
        let network = networks.iter().find(|network| network.name == port.bridge);
        if let (Some(network), Some(vlan)) = (network, port.vlan)
            && !network.vlan_aware
        {
            return Err(CoreError::Validation(format!(
                "network {} has no VLAN {vlan}, because it is not vlan_aware",
                network.name
            )));
        }
        let owner = network.map(|network| &network.project_id);
        match owner {
            Some(Some(project)) if *project != candidate.project_id => {
                // Its existence is none of the business of other projects.
                return Err(CoreError::Validation(format!(
                    "bridge '{}' is not available to workloads",
                    port.bridge
                )));
            }
            Some(Some(_)) => {}
            Some(None) => vlans.extend(port.vlan),
            None => vlans.push(port.vlan.unwrap_or(UNTAGGED)),
        }
    }
    Ok(vlans)
}

/// Deletes the routes to a workload that is being deleted.
pub(super) fn forget_routes(txn: &Writer, workload: &Workload) -> CoreResult<()> {
    let routes: Vec<ProxyRoute> = txn.all(PROXY_ROUTES_TABLE)?;
    for route in routes.iter().filter(|route| route.vmid == workload.vmid) {
        txn.remove::<ProxyRoute>(PROXY_ROUTES_TABLE, &route.id.to_string())?;
    }
    Ok(())
}

fn host_secret_aad(name: &str) -> CoreResult<Vec<u8>> {
    length_prefixed_aad(&[HOST_SECRET_AAD_DOMAIN, name.as_bytes()])
}

impl NetworkStore for RedbStateStore {
    fn list_networks(&self) -> CoreResult<Vec<Network>> {
        self.read_table(NETWORKS_TABLE)
    }

    fn put_network(&self, network: &Network) -> CoreResult<()> {
        network.validate()?;
        self.write(|txn| {
            let tunnels: Vec<Tunnel> = txn.all(TUNNELS_TABLE)?;
            ensure_free_name(&network.name, tunnels.iter().map(|tunnel| &tunnel.name))?;
            if let Some(project) = &network.project_id {
                txn.get::<ProjectQuota>(PROJECT_QUOTAS_TABLE, project)?
                    .ok_or_else(|| {
                        CoreError::NotFound(format!("project quota '{project}' not found"))
                    })?;
                let is_foreign = |workload: &Workload| {
                    workload.project_id != *project
                        && workload
                            .network_ports()
                            .any(|port| port.bridge == network.name)
                };
                if txn.workloads()?.iter().any(is_foreign) {
                    return conflict(format!(
                        "network {} is used by workloads of other projects",
                        network.name
                    ));
                }
            }
            if !network.vlan_aware {
                // They would suddenly all be together.
                let uses_vlan = |workload: &Workload| {
                    let mut ports = workload.network_ports();
                    ports.any(|port| port.bridge == network.name && port.vlan.is_some())
                };
                if txn.workloads()?.iter().any(uses_vlan) {
                    return conflict(format!(
                        "workloads use VLANs of network {}, so it has to stay vlan_aware",
                        network.name
                    ));
                }
            }
            let others: Vec<Network> = txn.all(NETWORKS_TABLE)?;
            let addresses = others
                .iter()
                .filter(|other| other.name != network.name)
                .filter_map(|other| Some((&other.name, other.address?)))
                .chain(tunnels.iter().map(|tunnel| (&tunnel.name, tunnel.address)));
            for (name, address) in addresses {
                if network.address.is_some_and(|own| own.overlaps(&address)) {
                    return conflict(format!("the address overlaps with that of {name}"));
                }
            }
            txn.put(NETWORKS_TABLE, &network.name, network)
        })
    }

    fn delete_network(&self, name: &str) -> CoreResult<Option<Network>> {
        self.write(|txn| {
            let uses = |workload: &&Workload| {
                let mut ports = workload.network_ports();
                ports.any(|port| port.bridge == name)
            };
            let users = txn.workloads()?.iter().filter(uses).count();
            if users > 0 {
                return conflict(format!("{users} workloads still use network {name}"));
            }
            txn.remove(NETWORKS_TABLE, name)
        })
    }

    fn list_tunnels(&self) -> CoreResult<Vec<Tunnel>> {
        self.read_table(TUNNELS_TABLE)
    }

    fn put_tunnel(&self, tunnel: &Tunnel) -> CoreResult<()> {
        tunnel.validate()?;
        self.write(|txn| {
            let networks: Vec<Network> = txn.all(NETWORKS_TABLE)?;
            ensure_free_name(&tunnel.name, networks.iter().map(|network| &network.name))?;
            let mut others: Vec<Tunnel> = txn.all(TUNNELS_TABLE)?;
            others.retain(|other| other.name != tunnel.name);
            if others.iter().any(|o| o.listen_port == tunnel.listen_port) {
                return conflict("another tunnel has the same listen_port");
            }
            let networks = networks.iter().filter_map(|n| Some((&n.name, n.address?)));
            let tunnels = others.iter().map(|other| (&other.name, other.address));
            for (name, address) in networks.chain(tunnels) {
                let mut routes = tunnel.peers.iter().flat_map(|peer| &peer.allowed_ips);
                if tunnel.address.overlaps(&address) || routes.any(|r| r.overlaps(&address)) {
                    return conflict(format!("the addresses overlap with those of {name}"));
                }
            }
            txn.put(TUNNELS_TABLE, &tunnel.name, tunnel)
        })
    }

    fn delete_tunnel(&self, name: &str) -> CoreResult<Option<Tunnel>> {
        self.write(|txn| txn.remove(TUNNELS_TABLE, name))
    }

    fn list_proxy_routes(&self) -> CoreResult<Vec<ProxyRoute>> {
        self.read_table(PROXY_ROUTES_TABLE)
    }

    fn create_proxy_route(&self, route: &ProxyRoute) -> CoreResult<()> {
        route.validate()?;
        self.write(|txn| {
            let workloads = txn.workloads()?;
            let target = workloads
                .iter()
                .find(|workload| workload.vmid == route.vmid);
            if target.is_none_or(|workload| workload.project_id != route.project_id) {
                return Err(CoreError::NotFound(format!(
                    "workload {} not found",
                    route.vmid
                )));
            }
            let others: Vec<ProxyRoute> = txn.all(PROXY_ROUTES_TABLE)?;
            let tailnet_port = |route: &ProxyRoute| route.tailnet.map(|service| service.port);
            for other in &others {
                if other.id == route.id || (route.domain.is_some() && other.domain == route.domain)
                {
                    return conflict("the domain already has a route");
                }
                if route.tailnet.is_some() && tailnet_port(other) == tailnet_port(route) {
                    return conflict("the port is already used in the tailnet");
                }
            }
            txn.put(PROXY_ROUTES_TABLE, &route.id.to_string(), route)
        })
    }

    fn delete_proxy_route(&self, id: Uuid) -> CoreResult<Option<ProxyRoute>> {
        self.write(|txn| txn.remove(PROXY_ROUTES_TABLE, &id.to_string()))
    }

    fn put_host_secret(&self, name: &str, content: &[u8]) -> CoreResult<()> {
        let blob = self.vault.encrypt_blob(&host_secret_aad(name)?, content)?;
        self.write(|txn| txn.put(HOST_SECRETS_TABLE, name, &blob))
    }

    fn host_secret(&self, name: &str) -> CoreResult<Option<Zeroizing<Vec<u8>>>> {
        let blob: Option<EncryptedBlob> = self.read(HOST_SECRETS_TABLE, name)?;
        blob.map(|blob| self.vault.decrypt_blob(&host_secret_aad(name)?, &blob))
            .transpose()
    }

    fn delete_host_secret(&self, name: &str) -> CoreResult<()> {
        self.write(|txn| {
            txn.remove::<EncryptedBlob>(HOST_SECRETS_TABLE, name)
                .map(|_| ())
        })
    }
}
