//! Addresses and names that a host gives to the workloads in its networks.
//!
//! Every network card has the same address for as long as it exists. It is chosen before the
//! workload asks for it, so that everybody can know it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::vm::ensure;
use crate::{CoreResult, IpPrefix, Network, Record, Workload};

/// Domain of the names of workloads. It is reserved for networks that are not public.
pub const LOCAL_DOMAIN: &str = "internal";
/// How many addresses are looked at to find a free one.
const MAX_PROBES: u32 = 1 << 16;

/// Lets the host give addresses to workloads (DHCP) and tell them the names of others (DNS).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dhcp {
    /// First and last address to give away. All of the network if there are none.
    #[serde(default)]
    pub first: Option<Ipv4Addr>,
    #[serde(default)]
    pub last: Option<Ipv4Addr>,
}

/// Addresses that belong to the network cards of a network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkLeases {
    pub network: String,
    /// By MAC address in lowercase.
    pub leases: BTreeMap<String, Ipv4Addr>,
}

impl Record for NetworkLeases {
    const KIND: &'static str = "network_leases";

    fn key(&self) -> String {
        self.network.clone()
    }
}

impl NetworkLeases {
    pub fn new(network: &str) -> Self {
        Self {
            network: network.to_owned(),
            leases: BTreeMap::new(),
        }
    }

    pub fn address_of(&self, mac: &str) -> Option<Ipv4Addr> {
        self.leases.get(&mac.to_ascii_lowercase()).copied()
    }
}

/// Network card with an address that is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkHost {
    pub workload: Uuid,
    pub project_id: String,
    /// Name of the workload as a part of a domain name.
    pub name: String,
    pub mac: String,
    pub address: Ipv4Addr,
    /// Whether this host answers when the card asks for its address. Another host of the cluster
    /// does it for its own workloads, and some have an address without asking.
    pub is_served: bool,
}

/// What a host has to answer in one of its networks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressService {
    pub network: String,
    pub address: Ipv4Addr,
    /// Length of the network prefix.
    pub length: u8,
    /// The host connects the network to others, and also answers for names from outside.
    pub is_router: bool,
    /// Workloads of different projects share the network, and only get to know names of their own.
    pub is_shared: bool,
    pub hosts: Vec<NetworkHost>,
}

/// Range of an IPv4 network with an address that a host can have.
#[derive(Clone, Copy)]
struct Subnet {
    host: Ipv4Addr,
    length: u8,
}

impl Subnet {
    fn of(prefix: &IpPrefix) -> Option<Self> {
        match prefix.address {
            IpAddr::V4(host) => Some(Self {
                host,
                length: prefix.length,
            }),
            IpAddr::V6(_) => None,
        }
    }

    fn mask(self) -> u32 {
        u32::MAX
            .checked_shl(32 - u32::from(self.length))
            .unwrap_or(0)
    }

    /// First and last address that hosts can have.
    fn bounds(self) -> (u32, u32) {
        let network = u32::from(self.host) & self.mask();
        let broadcast = network | !self.mask();
        (network.saturating_add(1), broadcast.saturating_sub(1))
    }

    /// Whether a workload can have the address.
    fn offers(self, address: Ipv4Addr) -> bool {
        let (first, last) = self.bounds();
        (first..=last).contains(&u32::from(address)) && address != self.host
    }
}

/// Always the same number for the same network card (FNV-1a), so that one that comes back most
/// likely gets the address it had, and one that is new most likely not that of another.
fn spread(mac: &str) -> u32 {
    mac.bytes().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

/// Turns a name into a part of a domain name.
fn host_name(name: &str) -> String {
    let safe = name.chars().map(|c| {
        if c.is_ascii_alphanumeric() {
            c.to_ascii_lowercase()
        } else {
            '-'
        }
    });
    let safe: String = safe.take(63).collect();
    safe.trim_matches('-').to_owned()
}

/// Network card in a network that gives away addresses.
struct Card<'a> {
    workload: &'a Workload,
    mac: String,
    /// Set in the container itself, so it never asks.
    fixed: Option<Ipv4Addr>,
}

impl Card<'_> {
    /// Networks the firewall lets the workload send from. Empty for all.
    fn allowed(&self) -> Vec<Subnet> {
        let firewall = self.workload.network_policy.firewall.as_ref();
        let addresses = firewall.iter().flat_map(|firewall| &firewall.addresses);
        addresses.filter_map(Subnet::of).collect()
    }

    /// Addresses somebody has chosen for the workload.
    fn wanted(&self) -> Vec<Ipv4Addr> {
        let allowed = self.allowed();
        let single = allowed.iter().filter(|subnet| subnet.length == 32);
        let mut wanted: Vec<Ipv4Addr> = single.map(|subnet| subnet.host).collect();
        let shown = self.workload.ip_address.as_ref();
        let shown = shown.and_then(|text| text.parse::<Ipv4Addr>().ok());
        wanted.extend(shown.filter(|address| may_send(&allowed, *address)));
        wanted
    }
}

fn may_send(allowed: &[Subnet], address: Ipv4Addr) -> bool {
    allowed.is_empty()
        || allowed
            .iter()
            .any(|subnet| (u32::from(address) ^ u32::from(subnet.host)) & subnet.mask() == 0)
}

impl Network {
    pub(crate) fn validate_dhcp(&self) -> CoreResult<()> {
        let Some(dhcp) = &self.dhcp else {
            return Ok(());
        };
        let subnet = self.address.as_ref().and_then(Subnet::of);
        let Some(subnet) = subnet.filter(|subnet| subnet.length <= 30) else {
            return ensure(
                false,
                "dhcp needs an IPv4 address with a prefix of at most 30 bits",
            );
        };
        let (first, last) = subnet.bounds();
        let is_inside = |address: &Ipv4Addr| (first..=last).contains(&u32::from(*address));
        ensure(
            dhcp.first.iter().chain(&dhcp.last).all(is_inside),
            "first and last must be addresses of hosts in the network",
        )?;
        ensure(
            dhcp.first
                .zip(dhcp.last)
                .is_none_or(|(first, last)| first <= last),
            "first must not come after last",
        )
    }

    fn cards<'a>(&'a self, workloads: &'a [Workload]) -> impl Iterator<Item = Card<'a>> {
        let mut workloads: Vec<&Workload> = workloads.iter().collect();
        workloads.sort_by_key(|workload| workload.vmid);
        workloads.into_iter().flat_map(move |workload| {
            let is_template = workload.vm.as_ref().is_some_and(|vm| vm.template);
            let ports = workload.network_ports().filter(move |port| {
                // The host does not take part in the VLANs of a network.
                !is_template && port.bridge == self.name && port.vlan.is_none()
            });
            ports.map(move |port| {
                let mut nics = workload.container.iter().flat_map(|c| &c.nics);
                let nic = nics.find(|nic| nic.id == port.nic);
                let fixed = nic.and_then(|nic| match nic.address.as_ref()?.address {
                    IpAddr::V4(address) => Some(address),
                    IpAddr::V6(_) => None,
                });
                Card {
                    workload,
                    mac: port.mac.to_ascii_lowercase(),
                    fixed,
                }
            })
        })
    }

    /// Brings `known` in line with the network cards of `workloads`, which have to be all of the
    /// cluster. Cards keep their addresses if possible.
    pub fn assign_addresses(&self, known: &mut NetworkLeases, workloads: &[Workload]) {
        let subnet = self.address.as_ref().and_then(Subnet::of);
        let (Some(dhcp), Some(subnet)) = (&self.dhcp, subnet) else {
            known.leases.clear();
            return;
        };
        let bounds = subnet.bounds();
        let first = dhcp.first.map_or(bounds.0, u32::from);
        let last = dhcp.last.map_or(bounds.1, u32::from);
        let cards: Vec<Card<'_>> = self.cards(workloads).collect();
        let fixed: HashSet<Ipv4Addr> = cards.iter().filter_map(|card| card.fixed).collect();
        let asking: Vec<&Card<'_>> = cards.iter().filter(|card| card.fixed.is_none()).collect();
        let present: HashSet<&str> = asking.iter().map(|card| card.mac.as_str()).collect();
        known.leases.retain(|mac, address| {
            present.contains(mac.as_str()) && subnet.offers(*address) && !fixed.contains(address)
        });
        let mut owners: HashMap<Ipv4Addr, String> = HashMap::new();
        for (mac, address) in &known.leases {
            owners.insert(*address, mac.clone());
        }
        for card in asking {
            let allowed = card.allowed();
            let is_free = |address: Ipv4Addr| {
                subnet.offers(address)
                    && !fixed.contains(&address)
                    && owners.get(&address).is_none_or(|owner| *owner == card.mac)
                    && may_send(&allowed, address)
            };
            let in_range = |address: Ipv4Addr| (first..=last).contains(&u32::from(address));
            let current = known.leases.get(&card.mac).copied();
            let wanted = card.wanted().into_iter().find(|address| is_free(*address));
            let kept = || current.filter(|address| is_free(*address) && in_range(*address));
            let found = || {
                let size = (last - first).saturating_add(1);
                let start = spread(&card.mac) % size;
                let next = |step: u32| {
                    let offset = (u64::from(start) + u64::from(step)) % u64::from(size);
                    Ipv4Addr::from(first + u32::try_from(offset).unwrap_or(0))
                };
                let anywhere = (0..size.min(MAX_PROBES)).map(next);
                // Only a small part of the network may be left.
                let allowed = allowed.iter().flat_map(|subnet| {
                    let first = u32::from(subnet.host) & subnet.mask();
                    (first..=first | !subnet.mask())
                        .take(MAX_PROBES as usize)
                        .map(Ipv4Addr::from)
                });
                anywhere
                    .chain(allowed)
                    .find(|address| in_range(*address) && is_free(*address))
            };
            let address = wanted.or_else(kept).or_else(found);
            if let Some(old) = current.filter(|old| Some(*old) != address) {
                owners.remove(&old);
                known.leases.remove(&card.mac);
            }
            if let Some(address) = address {
                owners.insert(address, card.mac.clone());
                known.leases.insert(card.mac.clone(), address);
            }
        }
    }

    /// What a host has to answer here. `None` if it does not give away addresses.
    pub fn address_service(
        &self,
        known: &NetworkLeases,
        workloads: &[Workload],
        is_local: impl Fn(&Workload) -> bool,
    ) -> Option<AddressService> {
        self.dhcp.as_ref()?;
        let subnet = self.address.as_ref().and_then(Subnet::of)?;
        let hosts = self.cards(workloads).filter_map(|card| {
            Some(NetworkHost {
                workload: card.workload.id,
                project_id: card.workload.project_id.clone(),
                name: host_name(&card.workload.name),
                address: card.fixed.or_else(|| known.address_of(&card.mac))?,
                is_served: card.fixed.is_none() && is_local(card.workload),
                mac: card.mac,
            })
        });
        Some(AddressService {
            network: self.name.clone(),
            address: subnet.host,
            length: subnet.length,
            is_router: self.nat,
            is_shared: self.project_id.is_none(),
            hosts: hosts.collect(),
        })
    }
}

impl AddressService {
    pub fn netmask(&self) -> Ipv4Addr {
        Ipv4Addr::from(self.subnet().mask())
    }

    pub fn broadcast(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.address) | !self.subnet().mask())
    }

    fn subnet(&self) -> Subnet {
        Subnet {
            host: self.address,
            length: self.length,
        }
    }

    pub fn contains(&self, address: Ipv4Addr) -> bool {
        (u32::from(address) ^ u32::from(self.address)) & self.subnet().mask() == 0
    }

    /// The network card a request comes from, if this host has to answer it.
    pub fn served(&self, mac: &str) -> Option<&NetworkHost> {
        let mut hosts = self.hosts.iter();
        hosts.find(|host| host.is_served && host.mac == mac)
    }

    /// Hosts that `asker` can know. Otherwise somebody could give a workload the name of a
    /// database of another project, and receive its passwords.
    fn visible(&self, asker: Ipv4Addr) -> impl Iterator<Item = &NetworkHost> {
        let mut hosts = self.hosts.iter();
        let project = hosts.find(|host| host.address == asker);
        let project = project.map(|host| host.project_id.as_str());
        self.hosts
            .iter()
            .filter(move |host| !self.is_shared || project == Some(host.project_id.as_str()))
    }

    pub fn addresses_of(&self, name: &str, asker: Ipv4Addr) -> Vec<Ipv4Addr> {
        let named = || self.visible(asker).filter(|host| host.name == name);
        // One name, one workload.
        let workload = named().next().map(|host| host.workload);
        let own = named().filter(|host| Some(host.workload) == workload);
        own.map(|host| host.address).collect()
    }

    pub fn name_of(&self, address: Ipv4Addr, asker: Ipv4Addr) -> Option<&str> {
        let mut visible = self.visible(asker);
        let host = visible.find(|host| host.address == address)?;
        (!host.name.is_empty()).then_some(host.name.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Firewall, FlowLog, FlowVerdict, MemorySpec, MemoryUnit, NicNetwork, NicSpec, Segment,
        VmConfig, WorkloadKind, WorkloadStatus,
    };

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn network(address: &str, dhcp: Option<Dhcp>) -> CoreResult<Network> {
        Ok(Network {
            name: "lan1".to_owned(),
            project_id: None,
            description: String::new(),
            segment: Segment::Internal,
            vlan_aware: false,
            address: Some(address.parse()?),
            nat: true,
            mtu: None,
            dhcp,
        })
    }

    fn vm(vmid: u32, name: &str) -> Workload {
        Workload {
            id: Uuid::new_v4(),
            vmid,
            project_id: "p".to_owned(),
            name: name.to_owned(),
            kind: WorkloadKind::KvmVm,
            status: WorkloadStatus::Running,
            node: "n".to_owned(),
            vcpus: 1,
            memory: MemorySpec {
                value: 1,
                unit: MemoryUnit::Gb,
            },
            ip_address: None,
            tailscale_dns: None,
            shielded_vtpm: false,
            vm: Some(VmConfig {
                nics: vec![NicSpec {
                    id: "net0".to_owned(),
                    mac: format!("52:54:00:AB:00:{:02X}", vmid % 256),
                    model: Default::default(),
                    network: NicNetwork::Bridge {
                        bridge: "lan1".to_owned(),
                        vlan: None,
                    },
                }],
                ..VmConfig::default()
            }),
            container: None,
            stack: None,
            network_policy: Default::default(),
            cpu_control: Default::default(),
            migration: None,
            labels: Default::default(),
            revision: 1,
        }
    }

    fn only_from(addresses: &[&str]) -> CoreResult<Option<Firewall>> {
        Ok(Some(Firewall {
            inbound: FlowVerdict::Accept,
            outbound: FlowVerdict::Accept,
            rules: Vec::new(),
            log: FlowLog::None,
            mac_filter: true,
            addresses: addresses
                .iter()
                .map(|text| text.parse())
                .collect::<Result<_, _>>()?,
        }))
    }

    #[test]
    fn ranges_are_checked() -> TestResult {
        let range = |first: &str, last: &str| -> Result<Dhcp, std::net::AddrParseError> {
            Ok(Dhcp {
                first: Some(first.parse()?),
                last: Some(last.parse()?),
            })
        };
        network("10.0.0.1/24", Some(Dhcp::default()))?.validate()?;
        network("10.0.0.1/24", Some(range("10.0.0.10", "10.0.0.20")?))?.validate()?;
        for (address, dhcp) in [
            ("10.0.0.1/31", Dhcp::default()),
            ("fd00::1/64", Dhcp::default()),
            ("10.0.0.1/24", range("10.0.0.20", "10.0.0.10")?),
            ("10.0.0.1/24", range("10.0.0.0", "10.0.0.10")?),
            ("10.0.0.1/24", range("10.0.0.10", "10.0.0.255")?),
            ("10.0.0.1/24", range("10.0.1.10", "10.0.1.20")?),
        ] {
            let mut bad = network(address, Some(dhcp))?;
            bad.nat = false;
            assert!(bad.validate().is_err(), "{bad:?}");
        }
        Ok(())
    }

    #[test]
    fn every_card_keeps_an_address_of_its_own() -> TestResult {
        let lan = network("10.0.0.1/29", Some(Dhcp::default()))?;
        let mut workloads: Vec<Workload> = (100..105).map(|vmid| vm(vmid, "w")).collect();
        let mut known = NetworkLeases::new("lan1");
        lan.assign_addresses(&mut known, &workloads);
        let distinct: HashSet<Ipv4Addr> = known.leases.values().copied().collect();
        assert_eq!(distinct.len(), 5, "{known:?}");
        assert!(!distinct.contains(&"10.0.0.1".parse()?));
        assert!(!distinct.contains(&"10.0.0.7".parse()?));
        let before = known.clone();
        // There is no room for another one, until one of them leaves.
        workloads.push(vm(105, "late"));
        lan.assign_addresses(&mut known, &workloads);
        assert_eq!(known, before);
        workloads.remove(0);
        lan.assign_addresses(&mut known, &workloads);
        assert_eq!(known.leases.len(), 5);
        assert_eq!(
            known.address_of("52:54:00:AB:00:69"),
            before.address_of("52:54:00:ab:00:64")
        );
        for (mac, address) in &before.leases {
            assert!(known.leases.get(mac).is_none_or(|now| now == address));
        }
        // Without the switch, nothing is left of it.
        network("10.0.0.1/29", None)?.assign_addresses(&mut known, &workloads);
        assert!(known.leases.is_empty());
        Ok(())
    }

    #[test]
    fn choices_and_firewalls_are_respected() -> TestResult {
        let mut lan = network("10.0.0.1/16", Some(Dhcp::default()))?;
        let mut known = NetworkLeases::new("lan1");
        let (mut a, mut b, mut c) = (vm(100, "a"), vm(101, "b"), vm(102, "c"));
        a.ip_address = Some("10.0.0.50".to_owned());
        b.ip_address = Some("10.0.0.50".to_owned());
        c.network_policy.firewall = only_from(&["10.0.7.0/30", "fd00::/8"])?;
        let address = |known: &NetworkLeases, vmid: u32| {
            known.address_of(&format!("52:54:00:ab:00:{vmid:02x}"))
        };
        let all = [a.clone(), b.clone(), c.clone()];
        lan.assign_addresses(&mut known, &all);
        assert_eq!(address(&known, 100), Some("10.0.0.50".parse()?));
        assert!(address(&known, 101).is_some_and(|b| Some(b) != address(&known, 100)));
        let third = address(&known, 102).ok_or("no address")?;
        assert!("10.0.7.0/30".parse::<IpPrefix>()?.contains(third.into()));

        // A choice made later moves the card, and one outside of the network does not count.
        c.network_policy.firewall = only_from(&["10.0.9.9"])?;
        a.ip_address = Some("192.168.0.9".to_owned());
        lan.assign_addresses(&mut known, &[a, b, c]);
        assert_eq!(address(&known, 102), Some("10.0.9.9".parse()?));
        assert_eq!(address(&known, 100), Some("10.0.0.50".parse()?), "kept");

        // Cards leave a range that has become smaller.
        lan.dhcp = Some(Dhcp {
            first: Some("10.0.3.0".parse()?),
            last: Some("10.0.3.9".parse()?),
        });
        let others: Vec<Workload> = (110..115).map(|vmid| vm(vmid, "w")).collect();
        lan.assign_addresses(&mut known, &others);
        assert_eq!(known.leases.len(), 5);
        assert!(known.leases.values().all(|a| a.octets()[2] == 3));
        Ok(())
    }

    #[test]
    fn names_belong_to_a_project() -> TestResult {
        let mut lan = network("10.0.0.1/24", Some(Dhcp::default()))?;
        let (web, database, mut other) = (vm(100, "web_1"), vm(101, "db"), vm(102, "db"));
        other.project_id = "q".to_owned();
        let all = [web, other, database];
        let mut known = NetworkLeases::new("lan1");
        lan.assign_addresses(&mut known, &all);
        let service = lan.address_service(&known, &all, |w| w.vmid != 102);
        let service = service.ok_or("no service")?;
        let address = |vmid: u32| {
            let mac = format!("52:54:00:ab:00:{vmid:02x}");
            known.address_of(&mac).ok_or("no address")
        };
        assert_eq!(service.addresses_of("db", address(100)?), [address(101)?]);
        assert_eq!(service.addresses_of("db", address(102)?), [address(102)?]);
        assert!(service.addresses_of("web-1", address(102)?).is_empty());
        assert!(service.addresses_of("db", "10.0.0.250".parse()?).is_empty());
        assert_eq!(service.name_of(address(100)?, address(101)?), Some("web-1"));
        assert_eq!(service.name_of(address(100)?, address(102)?), None);
        assert!(service.served("52:54:00:ab:00:64").is_some());
        assert!(
            service.served("52:54:00:ab:00:66").is_none(),
            "runs elsewhere"
        );
        assert_eq!(service.netmask().to_string(), "255.255.255.0");
        assert_eq!(service.broadcast().to_string(), "10.0.0.255");

        lan.project_id = Some("p".to_owned());
        let service = lan.address_service(&known, &all, |_| true);
        let service = service.ok_or("no service")?;
        assert_eq!(
            service.addresses_of("web-1", "10.0.0.250".parse()?),
            [address(100)?]
        );
        Ok(())
    }
}
