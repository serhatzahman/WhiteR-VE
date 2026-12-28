//! What is on the map, and what is connected to what.

use std::collections::HashSet;

use whiter_client::{NetworkState, NodeOverview};
use whiter_core::{NicNetwork, Segment, Workload};

use crate::app::App;
use crate::pages::workload::addresses;
use crate::ui::Tone;

/// Where the network cards of a workload lead to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Link {
    Network(String),
    /// It uses the network of the host, but others cannot see it.
    Host,
    Nowhere,
}

/// Something on the map that can be chosen.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Workload(u32),
    Network(String),
    Host(String),
    /// The workloads of a host that share a network.
    Lane(String, Link),
    /// A network card, or what connects a network with other hosts.
    Card(String),
    /// A VPN.
    Way(String),
}

/// All networks of a workload. It is shown beside the first one.
pub fn links(workload: &Workload) -> Vec<Link> {
    let mut networks: Vec<Link> = Vec::new();
    let mut uses_host = workload.stack.is_some();
    let machines = workload.vm.iter().flat_map(|vm| &vm.nics);
    let machines = machines.filter_map(|nic| match &nic.network {
        NicNetwork::Bridge { bridge, .. } => Some(bridge),
        NicNetwork::User => {
            uses_host = true;
            None
        }
        NicNetwork::Isolated => None,
    });
    let machines: Vec<&String> = machines.collect();
    let containers = workload.container.iter().flat_map(|one| &one.nics);
    for name in machines
        .into_iter()
        .chain(containers.map(|nic| &nic.bridge))
    {
        let link = Link::Network(name.clone());
        if !networks.contains(&link) {
            networks.push(link);
        }
    }
    match (networks.is_empty(), uses_host) {
        (false, _) => networks,
        (true, true) => vec![Link::Host],
        (true, false) => vec![Link::Nowhere],
    }
}

pub struct Network<'a> {
    pub name: String,
    /// Unknown for a bridge that was made without the cluster.
    pub about: Option<&'a NetworkState>,
}

impl Network<'_> {
    pub fn is_broken(&self) -> bool {
        self.about.is_some_and(|about| !about.active)
    }
}

pub struct Host<'a> {
    pub known: &'a NodeOverview,
    pub lanes: Vec<(Link, Vec<&'a Workload>)>,
}

impl Host<'_> {
    pub fn name(&self) -> &str {
        &self.known.node.name
    }
}

pub struct Card {
    pub name: String,
    pub is_tunnel: bool,
    pub networks: Vec<String>,
}

pub struct Way {
    pub name: String,
    pub kind: String,
    pub tone: Tone,
    pub address: Option<String>,
    pub devices: usize,
    pub error: Option<String>,
    pub host: String,
}

pub struct Survey<'a> {
    pub all: Vec<&'a Workload>,
    pub networks: Vec<Network<'a>>,
    pub hosts: Vec<Host<'a>>,
    pub cards: Vec<Card>,
    pub ways: Vec<Way>,
}

impl<'a> Survey<'a> {
    pub fn new(app: &'a App) -> Self {
        let all = app.data.workloads.all().iter();
        let mut all: Vec<&Workload> = all.filter(|one| app.shows(&one.project_id)).collect();
        all.sort_by_key(|one| one.vmid);

        let known = app.data.networks.all().iter();
        let mut networks: Vec<Network> = known
            .map(|about| Network {
                name: about.network.name.clone(),
                about: Some(about),
            })
            .collect();
        for link in all.iter().flat_map(|one| links(one)) {
            if let Link::Network(name) = link
                && !networks.iter().any(|one| one.name == name)
            {
                networks.push(Network { name, about: None });
            }
        }

        // The host that answers is the first one.
        let nodes = app.data.cluster.value.as_ref();
        let nodes = nodes.map_or(&[][..], |cluster| cluster.nodes.as_slice());
        let health = app.data.health.value.as_ref();
        let own = match (health, nodes) {
            (Some(health), _) => health.node.clone(),
            (None, [only]) => only.node.name.clone(),
            _ => String::new(),
        };
        let mut nodes: Vec<&NodeOverview> = nodes.iter().collect();
        nodes.sort_by_key(|one| one.node.name != own);
        let hosts = nodes.into_iter().map(|known| {
            let of_networks = networks.iter().map(|one| Link::Network(one.name.clone()));
            let lanes = of_networks.chain([Link::Host, Link::Nowhere]);
            let lanes = lanes.map(|link| {
                let here = all.iter().filter(|one| one.node == known.node.name);
                let here = here.filter(|one| links(one).first() == Some(&link));
                let here: Vec<&Workload> = here.copied().collect();
                (link, here)
            });
            Host {
                known,
                lanes: lanes.filter(|(_, here)| !here.is_empty()).collect(),
            }
        });
        let hosts = hosts.collect();

        let cards = cards_of(&networks);
        Self {
            all,
            networks,
            hosts,
            cards,
            ways: ways_of(app, &own),
        }
    }

    /// Everything on the way of what is `key`.
    pub fn reach(&self, key: &Key) -> HashSet<Key> {
        let mut found = HashSet::from([key.clone()]);
        match key {
            Key::Workload(vmid) => {
                let one = self.all.iter().find(|one| one.vmid == *vmid);
                one.into_iter()
                    .for_each(|one| self.reach_workload(one, &mut found));
            }
            Key::Network(name) => {
                self.reach_network(name, &mut found);
                let link = Link::Network(name.clone());
                for one in &self.all {
                    let own = links(one);
                    if own.contains(&link) {
                        let host = || one.node.clone();
                        found.insert(Key::Workload(one.vmid));
                        found.insert(Key::Host(host()));
                        found.insert(Key::Lane(host(), link.clone()));
                        let first = own.into_iter().next();
                        found.extend(first.map(|first| Key::Lane(host(), first)));
                    }
                }
            }
            Key::Card(name) => {
                let card = self.cards.iter().find(|card| card.name == *name);
                for network in card.into_iter().flat_map(|card| &card.networks) {
                    found.extend(self.reach(&Key::Network(network.clone())));
                }
            }
            Key::Host(name) => {
                for one in self.all.iter().filter(|one| one.node == *name) {
                    self.reach_workload(one, &mut found);
                }
                let ways = self.ways.iter().filter(|way| way.host == *name);
                found.extend(ways.map(|way| Key::Way(way.name.clone())));
            }
            Key::Way(name) => {
                let way = self.ways.iter().find(|way| way.name == *name);
                found.extend(way.map(|way| Key::Host(way.host.clone())));
            }
            Key::Lane(..) => {}
        }
        found
    }

    fn reach_network(&self, name: &str, found: &mut HashSet<Key>) {
        found.insert(Key::Network(name.to_owned()));
        let cards = self.cards.iter();
        let cards = cards.filter(|card| card.networks.iter().any(|one| one == name));
        found.extend(cards.map(|card| Key::Card(card.name.clone())));
    }

    fn reach_workload(&self, one: &Workload, found: &mut HashSet<Key>) {
        found.insert(Key::Workload(one.vmid));
        found.insert(Key::Host(one.node.clone()));
        for link in links(one) {
            if let Link::Network(name) = &link {
                self.reach_network(name, found);
            }
            // A second network has its line only where the host has a place for it.
            found.insert(Key::Lane(one.node.clone(), link));
        }
    }

    /// What is found, together with its way.
    pub fn matching(&self, app: &App, search: &str) -> HashSet<Key> {
        let search = search.trim().to_lowercase();
        let has = |text: &str| text.to_lowercase().contains(&search);
        let workloads = self.all.iter().filter(|one| {
            has(&one.name)
                || has(&one.vmid.to_string())
                || has(&one.project_id)
                || addresses(app, one).iter().any(|address| has(address))
        });
        let mut keys: Vec<Key> = workloads.map(|one| Key::Workload(one.vmid)).collect();
        let networks = self.networks.iter().filter(|one| {
            let address = one.about.and_then(|about| about.network.address.as_ref());
            has(&one.name) || address.is_some_and(|address| has(&address.to_string()))
        });
        keys.extend(networks.map(|one| Key::Network(one.name.clone())));
        let hosts = self.hosts.iter().filter(|host| has(host.name()));
        keys.extend(hosts.map(|host| Key::Host(host.name().to_owned())));
        keys.iter().flat_map(|key| self.reach(key)).collect()
    }

    pub fn has(&self, key: &Key) -> bool {
        match key {
            Key::Workload(vmid) => self.all.iter().any(|one| one.vmid == *vmid),
            Key::Network(name) => self.networks.iter().any(|one| one.name == *name),
            Key::Host(name) => self.hosts.iter().any(|one| one.name() == name),
            Key::Card(name) => self.cards.iter().any(|one| one.name == *name),
            Key::Way(name) => self.ways.iter().any(|one| one.name == *name),
            Key::Lane(..) => false,
        }
    }
}

fn cards_of(networks: &[Network]) -> Vec<Card> {
    let mut cards: Vec<Card> = Vec::new();
    for network in networks {
        let segment = network.about.map(|about| &about.network.segment);
        let (name, is_tunnel) = match segment {
            Some(Segment::Uplink { interface } | Segment::Vlan { interface, .. }) => {
                (interface.as_str(), false)
            }
            Some(Segment::Vxlan { .. }) => ("VXLAN", true),
            Some(Segment::Internal) | None => continue,
        };
        match cards.iter_mut().find(|card| card.name == name) {
            Some(card) => card.networks.push(network.name.clone()),
            None => cards.push(Card {
                name: name.to_owned(),
                is_tunnel,
                networks: vec![network.name.clone()],
            }),
        }
    }
    cards
}

fn ways_of(app: &App, own: &str) -> Vec<Way> {
    let tunnels = app.data.tunnels.all().iter().map(|known| Way {
        name: known.tunnel.name.clone(),
        kind: "WireGuard".to_owned(),
        tone: if known.active { Tone::Ok } else { Tone::Err },
        address: Some(known.tunnel.address.to_string()),
        devices: known.tunnel.peers.len(),
        error: known.error.clone(),
        host: known.tunnel.node.clone().unwrap_or_else(|| own.to_owned()),
    });
    let tailnet = app.data.tailnet.value.iter().map(|known| Way {
        name: "Tailscale".to_owned(),
        kind: known.tailnet.clone().unwrap_or_else(|| "VPN".to_owned()),
        tone: if known.state == "Running" {
            Tone::Ok
        } else {
            Tone::Warn
        },
        address: known.addresses.first().map(ToString::to_string),
        devices: known.peers_total,
        error: known.warnings.first().cloned(),
        host: own.to_owned(),
    });
    tunnels.chain(tailnet).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_reaches_everything_on_its_way() {
        let app = crate::sample::app();
        let map = Survey::new(&app);
        let network = |name: &str| Key::Network(name.to_owned());
        let host = |name: &str| Key::Host(name.to_owned());
        let found = map.reach(&Key::Workload(100));
        for key in [
            network("vmbr0"),
            host("pve-01"),
            Key::Card("eno1".to_owned()),
            Key::Lane("pve-01".to_owned(), Link::Network("vmbr0".to_owned())),
        ] {
            assert!(found.contains(&key), "{key:?}");
        }
        assert!(!found.contains(&network("vmbr1")));
        assert!(!found.contains(&Key::Workload(101)));
        assert!(map.reach(&network("vmbr0")).contains(&Key::Workload(101)));
        // The VPN ends at its host.
        let way = map.reach(&Key::Way("wg0".to_owned()));
        assert_eq!(way.len(), 2);
        assert!(way.contains(&host("pve-01")));
        assert!(map.matching(&app, "db-prim").contains(&Key::Workload(101)));
        assert!(map.matching(&app, "nothing like this").is_empty());
        assert!(!map.has(&Key::Workload(1)));
    }
}
