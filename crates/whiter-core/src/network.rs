//! Host networks, firewall policies, WireGuard tunnels, the host's tailnet, and proxy routes.
//!
//! Every name here ends up in an `ip`, `tc`, `nft`, or `wg` command or script, so the validation
//! accepts small allowlists only.

use std::collections::HashSet;
use std::fmt;
use std::net::{IpAddr, Ipv6Addr};
use std::str::FromStr;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::sync::broadcast;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::vm::{ensure, validate_interface_name};
use crate::{
    AddressService, CoreError, CoreResult, Dhcp, NicNetwork, Workload, WorkloadKind,
    validate_project_id, validate_tailscale_dns,
};

/// Prefix of the interfaces of workloads, which nothing else may use.
pub const PORT_PREFIX: &str = "wt";
/// Prefix of the helpers that connect a network to the outside.
pub const UPLINK_PREFIX: &str = "wu";
/// Part of the path of everything that is made available in the tailnet, which tells it from
/// services somebody else has configured.
pub const TAILNET_PATH: &str = "/_whiter/";
const MAX_RULES: usize = 200;
const MAX_LIST: usize = 100;
const MAX_TEXT: usize = 200;
const MAX_MBIT: u32 = 400_000;
const MAX_VNI: u32 = (1 << 24) - 1;

fn invalid<T>(message: impl Into<String>) -> CoreResult<T> {
    Err(CoreError::Validation(message.into()))
}

/// Address with the length of its network prefix, written as `10.0.0.1/24`. Without a length it
/// stands for a single address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IpPrefix {
    pub address: IpAddr,
    pub length: u8,
}

impl IpPrefix {
    fn bits(address: IpAddr) -> u128 {
        match address {
            IpAddr::V4(v4) => u128::from(u32::from(v4)) << 96,
            IpAddr::V6(v6) => u128::from(v6),
        }
    }

    fn mask(length: u8) -> u128 {
        u128::MAX.checked_shl(128 - u32::from(length)).unwrap_or(0)
    }

    /// Whether both share at least one address.
    pub fn overlaps(&self, other: &Self) -> bool {
        let mask = Self::mask(self.length.min(other.length));
        self.address.is_ipv4() == other.address.is_ipv4()
            && Self::bits(self.address) & mask == Self::bits(other.address) & mask
    }

    pub fn contains(&self, address: IpAddr) -> bool {
        let mask = Self::mask(self.length);
        self.address.is_ipv4() == address.is_ipv4()
            && Self::bits(self.address) & mask == Self::bits(address) & mask
    }

    /// The same network with all host bits cleared.
    pub fn network(&self) -> Self {
        let bits = Self::bits(self.address) & Self::mask(self.length);
        let address = match self.address {
            IpAddr::V4(_) => {
                let [a, b, c, d, ..] = bits.to_be_bytes();
                IpAddr::from([a, b, c, d])
            }
            IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::from(bits)),
        };
        Self { address, ..*self }
    }

    pub fn is_single(&self) -> bool {
        self.length == if self.address.is_ipv4() { 32 } else { 128 }
    }
}

impl fmt::Display for IpPrefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.address, self.length)
    }
}

impl FromStr for IpPrefix {
    type Err = CoreError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (address, length) = match text.split_once('/') {
            Some((address, length)) => (address, Some(length)),
            None => (text, None),
        };
        let parsed = address.parse::<IpAddr>().ok().and_then(|address| {
            let max = if address.is_ipv4() { 32 } else { 128 };
            let length = match length {
                Some(text) if text.bytes().all(|b| b.is_ascii_digit()) => text.parse().ok()?,
                Some(_) => return None,
                None => max,
            };
            (length <= max).then_some(Self { address, length })
        });
        parsed.ok_or_else(|| {
            CoreError::Validation("addresses must look like 10.0.0.1 or 10.0.0.0/24".to_owned())
        })
    }
}

/// Port or range of ports, written as `80` or `8000-8010`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PortRange {
    pub first: u16,
    pub last: u16,
}

impl fmt::Display for PortRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.first == self.last {
            write!(f, "{}", self.first)
        } else {
            write!(f, "{}-{}", self.first, self.last)
        }
    }
}

impl FromStr for PortRange {
    type Err = CoreError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let port = |text: &str| {
            let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
            let port = digits.then(|| text.parse::<u16>().ok()).flatten();
            port.filter(|port| *port > 0)
        };
        let (first, last) = text.split_once('-').unwrap_or((text, text));
        match (port(first), port(last)) {
            (Some(first), Some(last)) if first <= last => Ok(Self { first, last }),
            _ => invalid("ports must look like 80 or 8000-8010"),
        }
    }
}

macro_rules! serde_as_text {
    ($($type:ty),*) => {$(
        impl Serialize for $type {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $type {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = String::deserialize(deserializer)?;
                text.parse().map_err(serde::de::Error::custom)
            }
        }
    )*};
}

serde_as_text!(IpPrefix, PortRange);

fn default_true() -> bool {
    true
}

/// What a network is connected to besides the workloads on this host.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Segment {
    /// Nothing.
    #[default]
    Internal,
    /// A network card of the host, which the network takes over completely.
    Uplink { interface: String },
    /// One VLAN of a network card, which the host can keep using.
    Vlan { interface: String, vlan: u16 },
    /// Layer 2 tunnel to other hosts. It is not encrypted, unless `local` and `peers` are
    /// addresses of a WireGuard tunnel.
    Vxlan {
        vni: u32,
        local: IpAddr,
        peers: Vec<IpAddr>,
        #[serde(default = "default_vxlan_port")]
        port: u16,
    },
}

fn default_vxlan_port() -> u16 {
    4789
}

/// Virtual network: a bridge on the host that workloads can be connected to by its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    /// Also the name of the bridge.
    pub name: String,
    /// The only project that may use it. `None` shares it with all projects.
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub segment: Segment,
    /// Lets network cards select a VLAN within the network.
    #[serde(default)]
    pub vlan_aware: bool,
    /// Address of the host in the network, which makes it reachable from there and for the proxy.
    #[serde(default)]
    pub address: Option<IpPrefix>,
    /// Lets workloads reach other networks with the address of the host.
    #[serde(default)]
    pub nat: bool,
    #[serde(default)]
    pub mtu: Option<u16>,
    /// Gives addresses and names to the workloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dhcp: Option<Dhcp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowDirection {
    /// Towards the workload.
    In,
    Out,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowVerdict {
    Accept,
    Drop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirewallProtocol {
    #[default]
    Any,
    Tcp,
    Udp,
    /// ICMP and ICMPv6.
    Icmp,
}

/// The first matching rule decides. Answers to accepted connections are always accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirewallRule {
    pub direction: FlowDirection,
    pub action: FlowVerdict,
    #[serde(default)]
    pub protocol: FirewallProtocol,
    /// Destination ports. For stacks and `in` these are the published ones. Empty for all.
    #[serde(default)]
    pub ports: Vec<PortRange>,
    /// Addresses on the other side. Empty for all.
    #[serde(default)]
    pub remotes: Vec<IpPrefix>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub comment: String,
}

/// Which decisions the flow inspector gets to see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowLog {
    None,
    #[default]
    Dropped,
    /// Also the beginning of every accepted connection.
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Firewall {
    /// What happens to connections to the workload that no rule matches.
    pub inbound: FlowVerdict,
    pub outbound: FlowVerdict,
    #[serde(default)]
    pub rules: Vec<FirewallRule>,
    #[serde(default)]
    pub log: FlowLog,
    /// Drops what does not come from the MAC address of the network card.
    #[serde(default = "default_true")]
    pub mac_filter: bool,
    /// If not empty, the workload can only send from these addresses.
    #[serde(default)]
    pub addresses: Vec<IpPrefix>,
}

/// Network card of another workload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MirrorTarget {
    pub vmid: u32,
    /// `net0`, `net1`, ...
    pub nic: String,
    /// Set by the server, so that a later workload with the same `vmid` does not get the copy.
    #[serde(default)]
    pub workload_id: Option<Uuid>,
}

/// Speed limits for every single network card, and mirroring.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrafficControl {
    #[serde(default)]
    pub inbound_mbit: Option<u32>,
    #[serde(default)]
    pub outbound_mbit: Option<u32>,
    /// Gets a copy of everything the workload sends and receives.
    #[serde(default)]
    pub mirror_to: Option<MirrorTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NetworkPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firewall: Option<Firewall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic: Option<TrafficControl>,
}

impl NetworkPolicy {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// For a copy of the workload, which has addresses of its own.
    #[must_use]
    pub fn for_clone(&self) -> Self {
        let mut policy = self.clone();
        if let Some(firewall) = &mut policy.firewall {
            firewall.addresses.clear();
        }
        if let Some(traffic) = &mut policy.traffic {
            traffic.mirror_to = None;
        }
        policy
    }
}

/// Connection of a workload to a bridge of the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkPort<'a> {
    pub nic: &'a str,
    pub mac: &'a str,
    pub bridge: &'a str,
    pub vlan: Option<u16>,
}

impl Workload {
    pub fn network_ports(&self) -> impl Iterator<Item = NetworkPort<'_>> {
        let nics = self.vm.iter().flat_map(|vm| &vm.nics);
        let vm_ports = nics.filter_map(|nic| match &nic.network {
            NicNetwork::Bridge { bridge, vlan } => Some(NetworkPort {
                nic: &nic.id,
                mac: &nic.mac,
                bridge,
                vlan: *vlan,
            }),
            NicNetwork::User | NicNetwork::Isolated => None,
        });
        let nics = self.container.iter().flat_map(|container| &container.nics);
        vm_ports.chain(nics.map(|nic| NetworkPort {
            nic: &nic.id,
            mac: &nic.mac,
            bridge: &nic.bridge,
            vlan: nic.vlan,
        }))
    }
}

/// Another host at the end of a tunnel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TunnelPeer {
    pub name: String,
    pub public_key: String,
    /// `host:port`. Without it, the other side has to connect first.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Addresses that are reachable through the peer.
    pub allowed_ips: Vec<IpPrefix>,
    #[serde(default)]
    pub keepalive_secs: Option<u16>,
}

/// WireGuard interface of the host. Its private key is stored separately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tunnel {
    pub name: String,
    /// Host of the cluster it belongs to. `None` on a host of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    pub address: IpPrefix,
    pub listen_port: u16,
    pub mtu: Option<u16>,
    pub public_key: String,
    pub peers: Vec<TunnelPeer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelPeerStatus {
    pub name: String,
    pub public_key: String,
    pub endpoint: Option<String>,
    /// Seconds since 1970. A peer that is connected has one within the last three minutes.
    pub last_handshake: Option<u64>,
    pub received_bytes: u64,
    pub sent_bytes: u64,
}

/// How this host takes part in a tailnet.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TailnetSettings {
    /// Headscale or another control server. `None` uses Tailscale's own.
    #[serde(default)]
    pub login_server: Option<String>,
    #[serde(default)]
    pub hostname: Option<String>,
    /// Uses the name server of the tailnet, which includes MagicDNS.
    #[serde(default)]
    pub accept_dns: bool,
    #[serde(default)]
    pub accept_routes: bool,
    /// Networks that other members can reach through this host.
    #[serde(default)]
    pub advertise_routes: Vec<IpPrefix>,
    #[serde(default)]
    pub advertise_exit_node: bool,
    /// Lets members log in to the host as the access rules of the tailnet say.
    #[serde(default)]
    pub ssh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TailnetStatus {
    /// `Running`, `Stopped`, `NeedsLogin`, ... as reported by Tailscale.
    pub state: String,
    pub dns_name: Option<String>,
    pub addresses: Vec<IpAddr>,
    pub tailnet: Option<String>,
    pub peers_total: usize,
    pub peers_online: usize,
    /// Problems Tailscale has noticed.
    pub warnings: Vec<String>,
}

/// Makes a port of the proxy available in the tailnet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TailnetService {
    /// Port in the tailnet.
    pub port: u16,
    /// Uses a certificate from Tailscale, which Headscale does not offer. The tailnet encrypts
    /// everything in any case.
    #[serde(default = "default_true")]
    pub https: bool,
}

/// What [`NetworkBackend::serve_in_tailnet`] is asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailnetServe {
    pub service: TailnetService,
    /// Address of the proxy on this host.
    pub target: String,
}

/// Forwards HTTP requests to a workload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyRoute {
    pub id: Uuid,
    pub project_id: String,
    pub vmid: u32,
    /// Port of the workload. For stacks this is the published one.
    pub port: u16,
    /// Name the route is reachable under from everywhere.
    pub domain: Option<String>,
    /// Gets a certificate for the domain and redirects plain HTTP.
    pub https: bool,
    /// Makes the route available to the tailnet of the host.
    pub tailnet: Option<TailnetService>,
    /// Replaces the address of the workload. Only for administrators, because the proxy reaches
    /// more than its users do.
    pub target_address: Option<IpAddr>,
}

/// Decision of the firewall about one connection or packet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowEvent {
    pub timestamp_utc: String,
    pub vmid: u32,
    pub direction: FlowDirection,
    pub verdict: FlowVerdict,
    /// `tcp`, `udp`, `icmp`, `arp`, or the number of another protocol.
    pub protocol: String,
    pub source: Option<IpAddr>,
    pub source_port: Option<u16>,
    pub destination: Option<IpAddr>,
    pub destination_port: Option<u16>,
}

/// Networking of the host. Like [`crate::HypervisorBackend`] it can be replaced for another
/// kernel. All operations can be repeated.
#[async_trait]
pub trait NetworkBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;

    /// Creates the network or changes it to match.
    async fn apply_network(&self, network: &Network) -> CoreResult<()>;
    async fn remove_network(&self, name: &str) -> CoreResult<()>;
    /// Replaces all rules at once with those of `workloads`. Those that are isolated are cut off.
    async fn apply_firewall(&self, networks: &[Network], workloads: &[Workload]) -> CoreResult<()>;
    /// Gives addresses and names to the workloads in a network, instead of what was given there
    /// before. Cheap if nothing has changed.
    async fn serve_addresses(&self, service: &AddressService) -> CoreResult<()>;
    /// Ends that for a network.
    async fn stop_addresses(&self, network: &str);
    /// Applies limits and mirroring to the network cards that exist at the moment. Cheap if
    /// nothing has changed.
    async fn apply_traffic(&self, workloads: &[Workload]) -> CoreResult<()>;
    /// Decisions as they are made. Slow readers lose the oldest ones.
    fn flows(&self) -> broadcast::Receiver<FlowEvent>;
    /// Whether the host reaches `address` directly at one of `macs`. Anything else at that
    /// address is not the workload it is supposed to be.
    async fn is_neighbor(&self, address: IpAddr, macs: &[&str]) -> CoreResult<bool>;

    async fn apply_tunnel(&self, tunnel: &Tunnel, private_key: &str) -> CoreResult<()>;
    async fn remove_tunnel(&self, name: &str) -> CoreResult<()>;
    async fn tunnel_status(&self, tunnel: &Tunnel) -> CoreResult<Vec<TunnelPeerStatus>>;

    async fn tailnet_status(&self) -> CoreResult<TailnetStatus>;
    /// Joins, or changes the settings of a member. The key is only needed to join.
    async fn join_tailnet(
        &self,
        settings: &TailnetSettings,
        auth_key: Option<&str>,
    ) -> CoreResult<()>;
    async fn leave_tailnet(&self) -> CoreResult<()>;
    /// Replaces everything this backend has made available before.
    async fn serve_in_tailnet(&self, services: &[TailnetServe]) -> CoreResult<()>;
}

fn validate_text(text: &str, label: &str) -> CoreResult<()> {
    ensure(
        text.len() <= MAX_TEXT && !text.chars().any(char::is_control),
        format!("{label} must have at most {MAX_TEXT} characters on one line"),
    )
}

/// Name of an interface that is created here, so it must not look like one that something else
/// creates.
fn validate_own_interface(name: &str) -> CoreResult<()> {
    let is_simple = name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase());
    ensure(
        (2..=15).contains(&name.len()) && is_simple,
        "names of networks and tunnels must be 2 to 15 lowercase letters, digits, or '-', \
         starting with a letter",
    )?;
    let reserved = [
        PORT_PREFIX,
        UPLINK_PREFIX,
        "all",
        "default",
        "docker",
        "podman",
        "tailscale",
        "veth",
    ];
    match reserved.iter().find(|prefix| name.starts_with(**prefix)) {
        Some(prefix) => invalid(format!("names must not start with '{prefix}'")),
        None => Ok(()),
    }
}

/// Address of an interface: a host within its network, and not one with a special meaning.
fn validate_host_address(prefix: &IpPrefix) -> CoreResult<()> {
    let bits = if prefix.address.is_ipv4() { 32 } else { 128 };
    ensure(
        (8..bits).contains(&prefix.length) && is_usable(prefix.address),
        "the address must look like 10.0.0.1/24",
    )?;
    ensure(
        prefix.length + 1 >= bits || prefix.network().address != prefix.address,
        "the address must be one of a host, not that of the network",
    )
}

fn is_usable(address: IpAddr) -> bool {
    let is_broadcast =
        matches!(address, IpAddr::V4(v4) if v4.is_broadcast() || v4.octets()[0] == 0);
    !address.is_unspecified()
        && !address.is_multicast()
        && !address.is_loopback()
        && !is_link_local(address)
        && !is_broadcast
}

fn is_link_local(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_unicast_link_local() || v6.to_ipv4_mapped().is_some(),
    }
}

fn validate_mtu(mtu: Option<u16>) -> CoreResult<()> {
    ensure(
        mtu.is_none_or(|mtu| (1280..=9216).contains(&mtu)),
        "the mtu must be between 1280 and 9216",
    )
}

impl Network {
    pub fn validate(&self) -> CoreResult<()> {
        validate_own_interface(&self.name)?;
        if let Some(project) = &self.project_id {
            validate_project_id(project)?;
        }
        validate_text(&self.description, "description")?;
        validate_mtu(self.mtu)?;
        if let Some(address) = &self.address {
            validate_host_address(address)?;
        }
        ensure(
            !self.nat
                || self
                    .address
                    .is_some_and(|address| address.address.is_ipv4()),
            "nat needs an IPv4 address",
        )?;
        self.validate_dhcp()?;
        match &self.segment {
            Segment::Internal => Ok(()),
            Segment::Uplink { interface } => validate_uplink(interface),
            Segment::Vlan { interface, vlan } => {
                validate_uplink(interface)?;
                ensure((1..=4094).contains(vlan), "vlan must be between 1 and 4094")
            }
            Segment::Vxlan {
                vni,
                local,
                peers,
                port,
            } => {
                ensure(
                    (1..=MAX_VNI).contains(vni) && *port > 0,
                    format!("vni must be between 1 and {MAX_VNI}"),
                )?;
                let addresses: HashSet<&IpAddr> = peers.iter().chain([local]).collect();
                ensure(
                    (1..=MAX_LIST).contains(&peers.len()) && addresses.len() == peers.len() + 1,
                    format!("a vxlan needs 1 to {MAX_LIST} different peers"),
                )?;
                ensure(
                    addresses
                        .iter()
                        .all(|a| is_usable(**a) && a.is_ipv4() == local.is_ipv4()),
                    "local and peers must be addresses of the same IP version",
                )
            }
        }
    }
}

fn validate_uplink(interface: &str) -> CoreResult<()> {
    validate_interface_name(interface)?;
    ensure(
        ![PORT_PREFIX, UPLINK_PREFIX, "lo"]
            .iter()
            .any(|prefix| interface.starts_with(prefix)),
        "this interface cannot connect a network to the outside",
    )
}

/// Validates the policy of a workload, which must already have valid hardware.
pub fn validate_network_policy(workload: &Workload) -> CoreResult<()> {
    let policy = &workload.network_policy;
    if let Some(firewall) = &policy.firewall {
        validate_firewall(firewall)?;
        let nics = workload.vm.iter().flat_map(|vm| &vm.nics);
        ensure(
            nics.filter(|nic| nic.network.is_internal()).count() == 0,
            "network cards in user mode cannot be filtered, use a bridge",
        )?;
        ensure(
            firewall.addresses.is_empty() || workload.kind != WorkloadKind::OciCompose,
            "stacks always have their own addresses",
        )?;
    }
    if let Some(traffic) = &policy.traffic {
        ensure(
            [traffic.inbound_mbit, traffic.outbound_mbit]
                .iter()
                .flatten()
                .all(|mbit| (1..=MAX_MBIT).contains(mbit)),
            format!("speed limits must be between 1 and {MAX_MBIT} Mbit/s"),
        )?;
        if let Some(target) = &traffic.mirror_to {
            let number = target.nic.strip_prefix("net").unwrap_or_default();
            ensure(
                (1..=2).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit()),
                "network cards are named net0, net1, ...",
            )?;
            ensure(
                target.vmid != workload.vmid,
                "a workload cannot be mirrored to itself",
            )?;
        }
    }
    Ok(())
}

fn validate_firewall(firewall: &Firewall) -> CoreResult<()> {
    ensure(
        firewall.rules.len() <= MAX_RULES && firewall.addresses.len() <= MAX_LIST,
        format!("a firewall can have at most {MAX_RULES} rules and {MAX_LIST} addresses"),
    )?;
    for rule in &firewall.rules {
        ensure(
            rule.ports.len() <= MAX_LIST && rule.remotes.len() <= MAX_LIST,
            format!("a rule can have at most {MAX_LIST} ports and addresses"),
        )?;
        ensure(
            rule.ports.is_empty()
                || matches!(rule.protocol, FirewallProtocol::Tcp | FirewallProtocol::Udp),
            "only rules for tcp or udp can have ports",
        )?;
        validate_text(&rule.comment, "comment")?;
    }
    Ok(())
}

/// New private and public key.
pub fn generate_tunnel_keys() -> (Zeroizing<String>, String) {
    let secret = x25519_dalek::StaticSecret::random_from_rng(rand::rngs::OsRng);
    let public = x25519_dalek::PublicKey::from(&secret);
    let private = Zeroizing::new(secret.to_bytes());
    (
        Zeroizing::new(BASE64.encode(private.as_slice())),
        BASE64.encode(public.as_bytes()),
    )
}

impl Tunnel {
    pub fn validate(&self) -> CoreResult<()> {
        validate_own_interface(&self.name)?;
        validate_host_address(&self.address)?;
        validate_mtu(self.mtu)?;
        ensure(self.listen_port > 0, "listen_port must not be 0")?;
        ensure(
            self.peers.len() <= MAX_LIST,
            format!("a tunnel can have at most {MAX_LIST} peers"),
        )?;
        let mut keys = HashSet::from([&self.public_key]);
        let mut routes = HashSet::new();
        for peer in &self.peers {
            validate_text(&peer.name, "name")?;
            // Another spelling of the same key would get around the check for duplicates.
            let key = BASE64.decode(&peer.public_key).unwrap_or_default();
            ensure(
                key.len() == 32 && BASE64.encode(&key) == peer.public_key,
                "public_key must be a WireGuard key",
            )?;
            ensure(
                keys.insert(&peer.public_key),
                "every peer needs a public key of its own",
            )?;
            if let Some(endpoint) = &peer.endpoint {
                validate_endpoint(endpoint)?;
            }
            ensure(
                (1..=MAX_LIST).contains(&peer.allowed_ips.len()),
                format!("every peer needs 1 to {MAX_LIST} allowed_ips"),
            )?;
            for prefix in &peer.allowed_ips {
                ensure(
                    prefix.length >= 8 && prefix.network() == *prefix,
                    "allowed_ips must be networks with a prefix of at least 8 bits",
                )?;
                ensure(
                    routes.insert(*prefix),
                    "every network can only be reached through one peer",
                )?;
            }
        }
        Ok(())
    }
}

fn validate_endpoint(endpoint: &str) -> CoreResult<()> {
    let is_name = |host: &str| validate_tailscale_dns(host).is_ok();
    let is_valid = endpoint.parse::<std::net::SocketAddr>().is_ok()
        || endpoint.rsplit_once(':').is_some_and(|(host, port)| {
            is_name(host) && port.parse::<PortRange>().is_ok_and(|p| p.first == p.last)
        });
    ensure(is_valid, "endpoints must look like vpn.example.com:51820")
}

/// `https://` address of a Tailscale control server.
pub fn validate_login_server(server: &str) -> CoreResult<()> {
    let host = server.strip_prefix("https://").unwrap_or_default();
    ensure(
        (1..=253).contains(&host.len())
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'/'))
            && host
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric()),
        "login_server must be an https:// URL",
    )
}

pub fn validate_auth_key(key: &str) -> CoreResult<()> {
    ensure(
        (8..=256).contains(&key.len())
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "the Tailscale auth key contains unexpected characters",
    )
}

impl TailnetSettings {
    pub fn validate(&self) -> CoreResult<()> {
        if let Some(server) = &self.login_server {
            validate_login_server(server)?;
        }
        if let Some(name) = &self.hostname {
            ensure(
                !name.contains('.') && validate_tailscale_dns(name).is_ok(),
                "hostname must be a name without dots",
            )?;
        }
        ensure(
            self.advertise_routes.len() <= MAX_LIST
                && self
                    .advertise_routes
                    .iter()
                    .all(|route| route.length >= 8 && route.network() == *route),
            "advertise_routes must be networks with a prefix of at least 8 bits",
        )
    }
}

impl ProxyRoute {
    pub fn validate(&self) -> CoreResult<()> {
        validate_project_id(&self.project_id)?;
        ensure(self.port > 0, "port must not be 0")?;
        ensure(
            self.domain.is_some() || self.tailnet.is_some(),
            "a route needs a domain, a tailnet service, or both",
        )?;
        ensure(
            !self.https || self.domain.is_some(),
            "only routes with a domain can have a certificate",
        )?;
        if let Some(domain) = &self.domain {
            validate_domain(domain)?;
        }
        ensure(
            self.tailnet.is_none_or(|service| service.port > 0),
            "port must not be 0",
        )?;
        ensure(
            self.target_address
                .is_none_or(|a| is_usable(a) || a.is_loopback()),
            "target_address is not the address of a server",
        )
    }
}

/// Lowercase name with at least two parts, of which the last cannot be a number.
fn validate_domain(domain: &str) -> CoreResult<()> {
    let is_lowercase = !domain.bytes().any(|b| b.is_ascii_uppercase());
    let top = domain.rsplit_once('.').map(|(_, top)| top);
    let is_name = top.is_some_and(|top| top.bytes().any(|b| b.is_ascii_alphabetic()));
    ensure(
        validate_tailscale_dns(domain).is_ok() && is_lowercase && is_name,
        "domains must look like www.example.com",
    )
}

/// Where the proxy may connect to on behalf of a workload.
pub fn is_workload_address(address: IpAddr) -> bool {
    is_usable(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn network() -> CoreResult<Network> {
        Ok(Network {
            name: "lan1".to_owned(),
            project_id: None,
            description: String::new(),
            segment: Segment::Internal,
            vlan_aware: false,
            address: Some("10.1.0.1/24".parse()?),
            nat: true,
            mtu: None,
            dhcp: None,
        })
    }

    #[test]
    fn prefixes_are_parsed_and_compared() -> TestResult {
        let prefix: IpPrefix = "10.1.2.3/20".parse()?;
        assert_eq!(prefix.network().to_string(), "10.1.0.0/20");
        assert!(prefix.contains("10.1.15.255".parse()?));
        assert!(!prefix.contains("10.1.16.0".parse()?));
        assert!(!prefix.contains("::1".parse()?));
        assert!(prefix.overlaps(&"10.0.0.0/8".parse()?));
        assert!(!prefix.overlaps(&"10.1.16.0/24".parse()?));
        assert!(
            "0.0.0.0/0"
                .parse::<IpPrefix>()?
                .contains("1.2.3.4".parse()?)
        );
        let v6: IpPrefix = "fd00::1:0:0:1/64".parse()?;
        assert_eq!(
            v6.network().to_string(),
            "fd00:0:0:0:1::/64".replace("0:0:0:1::", ":")
        );
        assert!("192.0.2.7".parse::<IpPrefix>()?.is_single());
        for text in [
            "",
            "10.0.0.0/33",
            "10.0.0.0/+8",
            "10.0.0/8",
            "::/129",
            "a/8",
            "10.0.0.1/",
        ] {
            assert!(text.parse::<IpPrefix>().is_err(), "{text}");
        }
        Ok(())
    }

    #[test]
    fn ports_are_parsed() -> TestResult {
        assert_eq!("80".parse::<PortRange>()?.to_string(), "80");
        assert_eq!("80-90".parse::<PortRange>()?.to_string(), "80-90");
        for text in ["", "0", "90-80", "1-", "-1", "+1", "65536", "80,81", "80 }"] {
            assert!(text.parse::<PortRange>().is_err(), "{text}");
        }
        Ok(())
    }

    #[test]
    fn networks_are_checked() -> TestResult {
        network()?.validate()?;
        let vxlan = |local: &str, peers: &[&str], vni| -> TestResult2<Segment> {
            Ok(Segment::Vxlan {
                vni,
                local: local.parse()?,
                peers: peers.iter().map(|p| p.parse()).collect::<Result<_, _>>()?,
                port: 4789,
            })
        };
        let uplink = |interface: &str| Segment::Uplink {
            interface: interface.to_owned(),
        };
        for segment in [
            uplink("enp1s0"),
            vxlan("10.9.0.1", &["10.9.0.2", "10.9.0.3"], 7)?,
        ] {
            let mut good = network()?;
            good.segment = segment;
            good.validate()?;
        }
        for segment in [
            uplink("wt64n0"),
            uplink("a b"),
            Segment::Vlan {
                interface: "enp1s0".to_owned(),
                vlan: 4095,
            },
            vxlan("10.9.0.1", &[], 7)?,
            vxlan("10.9.0.1", &["10.9.0.1"], 7)?,
            vxlan("10.9.0.1", &["fd00::1"], 7)?,
            vxlan("10.9.0.1", &["10.9.0.2"], 0)?,
            vxlan("0.0.0.0", &["10.9.0.2"], 7)?,
        ] {
            let mut bad = network()?;
            bad.segment = segment.clone();
            assert!(bad.validate().is_err(), "{segment:?}");
        }
        for name in [
            "",
            "a",
            "Lan",
            "wt1",
            "tailscale0",
            "0lan",
            "lan 1",
            "a-very-long-name",
        ] {
            let mut bad = network()?;
            bad.name = name.to_owned();
            assert!(bad.validate().is_err(), "{name}");
        }
        for address in [
            "10.1.0.0/24",
            "10.1.0.1",
            "127.0.0.1/8",
            "169.254.0.1/16",
            "fd00::1/64",
        ] {
            let mut bad = network()?;
            bad.address = Some(address.parse()?);
            assert!(bad.validate().is_err(), "{address}");
        }
        Ok(())
    }

    type TestResult2<T> = Result<T, Box<dyn std::error::Error>>;

    #[test]
    fn tunnels_are_checked() -> TestResult {
        let (private, public) = generate_tunnel_keys();
        assert_eq!((private.len(), public.len()), (44, 44));
        let peer = |allowed: &[&str], endpoint: Option<&str>| -> TestResult2<TunnelPeer> {
            Ok(TunnelPeer {
                name: "node-2".to_owned(),
                public_key: generate_tunnel_keys().1,
                endpoint: endpoint.map(str::to_owned),
                allowed_ips: allowed
                    .iter()
                    .map(|p| p.parse())
                    .collect::<Result<_, _>>()?,
                keepalive_secs: Some(25),
            })
        };
        let tunnel = |peers| -> CoreResult<Tunnel> {
            Ok(Tunnel {
                name: "mesh0".to_owned(),
                node: None,
                address: "10.9.0.1/24".parse()?,
                listen_port: 51820,
                mtu: None,
                public_key: public.clone(),
                peers,
            })
        };
        tunnel(vec![
            peer(&["10.9.0.2"], Some("vpn.example.com:51820"))?,
            peer(&["10.9.0.3", "10.20.0.0/16"], Some("[2001:db8::1]:51820"))?,
        ])?
        .validate()?;
        let mut own = peer(&["10.9.0.2"], None)?;
        own.public_key.clone_from(&public);
        let mut short = peer(&["10.9.0.2"], None)?;
        short.public_key.truncate(40);
        for peers in [
            vec![own],
            vec![short],
            vec![peer(&[], None)?],
            vec![peer(&["0.0.0.0/0"], None)?],
            vec![peer(&["10.9.0.2/24"], None)?],
            vec![peer(&["10.9.0.2"], None)?, peer(&["10.9.0.2"], None)?],
            vec![peer(&["10.9.0.2"], Some("vpn.example.com"))?],
            vec![peer(&["10.9.0.2"], Some("a\nb:1"))?],
        ] {
            assert!(tunnel(peers.clone())?.validate().is_err(), "{peers:?}");
        }
        Ok(())
    }

    #[test]
    fn routes_are_checked() -> TestResult {
        let route = ProxyRoute {
            id: Uuid::new_v4(),
            project_id: "p".to_owned(),
            vmid: 100,
            port: 80,
            domain: Some("www.example.com".to_owned()),
            https: true,
            tailnet: None,
            target_address: None,
        };
        route.validate()?;
        for domain in [
            "localhost",
            "10.0.0.1",
            "WWW.example.com",
            "a..b",
            "*.example.com",
            "a b.c",
        ] {
            let mut bad = route.clone();
            bad.domain = Some(domain.to_owned());
            assert!(bad.validate().is_err(), "{domain}");
        }
        let mut nowhere = route.clone();
        nowhere.domain = None;
        assert!(nowhere.validate().is_err());
        nowhere.https = false;
        assert!(nowhere.validate().is_err());
        nowhere.tailnet = Some(TailnetService {
            port: 443,
            https: true,
        });
        nowhere.validate()?;
        for address in [
            "127.0.0.1",
            "0.0.0.0",
            "169.254.169.254",
            "224.0.0.1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!is_workload_address(address.parse()?), "{address}");
        }
        Ok(())
    }
}
