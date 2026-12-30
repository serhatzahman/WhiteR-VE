//! Turns the policies of workloads into one script that `nft` applies completely or not at all.
//!
//! Virtual machines and system containers are filtered on their bridge ports, whatever network
//! they are in. Stacks are behind bridges of their own and are filtered where the host forwards
//! packets. Rules match the names of interfaces, so they are in effect before those exist.

use std::fmt::{self, Display, Write};

use whiter_core::network::PORT_PREFIX;
use whiter_core::{
    Firewall, FirewallProtocol, FirewallRule, FlowDirection, FlowLog, FlowVerdict, IpPrefix,
    Network, Workload, WorkloadKind, WorkloadStatus,
};

/// Netlink group the kernel sends logged packets to.
pub const LOG_GROUP: u16 = 4277;
/// Bytes of each packet, enough for the headers.
pub const LOG_BYTES: u32 = 128;
/// Start of the text attached to logged packets, followed by [`log_tag`].
pub const LOG_PREFIX: &str = "whiter:";
const LOG_RATE: u32 = 20;
const TABLES: [&str; 4] = [
    "bridge whiter_ports",
    "inet whiter_routed",
    "inet whiter_networks",
    "bridge whiter_addresses",
];

/// `<vmid>:<i|o>:<a|d>`
fn log_tag(vmid: u32, direction: FlowDirection, verdict: FlowVerdict) -> String {
    let direction = match direction {
        FlowDirection::In => 'i',
        FlowDirection::Out => 'o',
    };
    let verdict = match verdict {
        FlowVerdict::Accept => 'a',
        FlowVerdict::Drop => 'd',
    };
    format!("{vmid}:{direction}:{verdict}")
}

/// Reverses [`log_tag`] including the prefix.
pub fn parse_log_prefix(prefix: &str) -> Option<(u32, FlowDirection, FlowVerdict)> {
    let mut parts = prefix.strip_prefix(LOG_PREFIX)?.split(':');
    let vmid = parts.next()?.parse().ok()?;
    let direction = match parts.next()? {
        "i" => FlowDirection::In,
        "o" => FlowDirection::Out,
        _ => return None,
    };
    let verdict = match parts.next()? {
        "a" => FlowVerdict::Accept,
        "d" => FlowVerdict::Drop,
        _ => return None,
    };
    Some((vmid, direction, verdict))
}

fn set<T: Display>(items: impl IntoIterator<Item = T>) -> String {
    let items: Vec<String> = items.into_iter().map(|item| item.to_string()).collect();
    format!("{{ {} }}", items.join(", "))
}

fn quoted(name: &str) -> String {
    format!("\"{name}\"")
}

/// All interfaces of a workload.
fn interfaces(workload: &Workload) -> String {
    let kind = match workload.kind {
        WorkloadKind::KvmVm | WorkloadKind::LxcCt => 'n',
        WorkloadKind::OciCompose => 's',
    };
    format!("\"{PORT_PREFIX}{:x}{kind}*\"", workload.vmid)
}

fn is_routed(workload: &Workload) -> bool {
    workload.kind == WorkloadKind::OciCompose
}

struct Script(String);

impl Script {
    /// Writing to a string cannot fail.
    fn line(&mut self, text: fmt::Arguments<'_>) {
        let _ = self.0.write_fmt(text);
        self.0.push('\n');
    }
}

macro_rules! line {
    ($script:expr, $($format:tt)*) => {
        $script.line(format_args!($($format)*))
    };
}

/// Rules of one workload and direction.
struct Chain<'a> {
    workload: &'a Workload,
    firewall: &'a Firewall,
    direction: FlowDirection,
}

impl Chain<'_> {
    fn name(&self) -> String {
        chain_name(self.workload.vmid, self.direction)
    }

    /// Conditions of a rule, one line for every combination that needs its own.
    fn matches(&self, rule: &FirewallRule) -> Vec<String> {
        let ports = || set(rule.ports.iter());
        let protocol = match rule.protocol {
            FirewallProtocol::Any => String::new(),
            FirewallProtocol::Icmp => "meta l4proto { icmp, ipv6-icmp } ".to_owned(),
            FirewallProtocol::Tcp | FirewallProtocol::Udp => {
                let name = if rule.protocol == FirewallProtocol::Tcp {
                    "tcp"
                } else {
                    "udp"
                };
                let is_published = is_routed(self.workload) && self.direction == FlowDirection::In;
                match (rule.ports.is_empty(), is_published) {
                    (true, _) => format!("meta l4proto {name} "),
                    (false, false) => format!("{name} dport {} ", ports()),
                    // The destination has already been replaced with the service.
                    (false, true) => {
                        format!("meta l4proto {name} ct original proto-dst {} ", ports())
                    }
                }
            }
        };
        if rule.remotes.is_empty() {
            return vec![protocol];
        }
        let side = match self.direction {
            FlowDirection::In => "saddr",
            FlowDirection::Out => "daddr",
        };
        let families = [("ip", true), ("ip6", false)];
        let lines = families.iter().filter_map(|(family, is_ipv4)| {
            let addresses = addresses_of(&rule.remotes, *is_ipv4);
            (!addresses.is_empty())
                .then(|| format!("{family} {side} {} {protocol}", set(addresses)))
        });
        lines.collect()
    }

    /// Logs if wanted, and decides. Accepted packets go on, because the rules of the workload on
    /// the other side may still have a say.
    fn decide(&self, script: &mut Script, condition: &str, verdict: FlowVerdict) {
        let is_logged = match self.firewall.log {
            FlowLog::None => false,
            FlowLog::Dropped => verdict == FlowVerdict::Drop,
            FlowLog::All => true,
        };
        if is_logged {
            let tag = log_tag(self.workload.vmid, self.direction, verdict);
            line!(
                script,
                "    {condition}limit rate {LOG_RATE}/second burst {} packets \
                 log prefix \"{LOG_PREFIX}{tag}\" group {LOG_GROUP} snaplen {LOG_BYTES}",
                LOG_RATE * 3
            );
        }
        let verdict = match verdict {
            FlowVerdict::Accept => "return",
            FlowVerdict::Drop => "drop",
        };
        line!(script, "    {condition}{verdict}");
    }

    /// Drops what pretends to come from somebody else.
    fn check_sender(&self, script: &mut Script) {
        if self.firewall.mac_filter {
            let ports = self.workload.network_ports().map(|port| {
                let name = port_name(self.workload.vmid, port.nic);
                format!("\"{name}\" . {}", port.mac)
            });
            let ports: Vec<String> = ports.collect();
            // New network cards are not known here at first, and send nothing until they are.
            let condition = if ports.is_empty() {
                String::new()
            } else {
                format!("iifname . ether saddr != {} ", set(ports))
            };
            self.decide(script, &condition, FlowVerdict::Drop);
        }
        line!(script, "    udp sport 68 udp dport 67 return");
        line!(script, "    udp sport 546 udp dport 547 return");
        let own = &self.firewall.addresses;
        if !own.is_empty() {
            let v4 = addresses_of(own, true);
            let v6 = addresses_of(own, false);
            let unspecified = ["0.0.0.0".to_owned()];
            let arp = set(v4.iter().chain(&unspecified));
            self.decide(
                script,
                &format!("arp saddr ip != {arp} "),
                FlowVerdict::Drop,
            );
            let v4_filter = if v4.is_empty() {
                "meta protocol ip ".to_owned()
            } else {
                format!("ip saddr != {} ", set(v4))
            };
            self.decide(script, &v4_filter, FlowVerdict::Drop);
            // Neighbor discovery needs the other two.
            let link_local = ["fe80::/10".to_owned(), "::".to_owned()];
            let v6 = set(v6.iter().chain(&link_local));
            self.decide(script, &format!("ip6 saddr != {v6} "), FlowVerdict::Drop);
            // Whatever could carry another address without these filters noticing.
            let others = "meta protocol != { arp, ip, ip6 } ";
            self.decide(script, others, FlowVerdict::Drop);
        }
    }

    fn write(&self, script: &mut Script) {
        line!(script, "  chain {} {{", self.name());
        if self.workload.status == WorkloadStatus::Isolated {
            line!(script, "    drop\n  }}");
            return;
        }
        let is_inbound = self.direction == FlowDirection::In;
        if is_routed(self.workload) {
            // Services talk to each other through these rules if br_netfilter is loaded.
            let key = if is_inbound { "iifname" } else { "oifname" };
            line!(script, "    {key} {} return", interfaces(self.workload));
        } else {
            if !is_inbound {
                self.check_sender(script);
            }
            line!(script, "    meta protocol arp return");
            if is_inbound {
                line!(script, "    udp sport 67 udp dport 68 return");
                line!(script, "    udp sport 547 udp dport 546 return");
            }
        }
        line!(script, "    ct state established,related return");
        // Without these there is no IPv6 at all.
        line!(
            script,
            "    icmpv6 type {{ nd-neighbor-solicit, nd-neighbor-advert, nd-router-{} }} return",
            if is_inbound { "advert" } else { "solicit" }
        );
        for rule in &self.firewall.rules {
            if rule.enabled && rule.direction == self.direction {
                for condition in self.matches(rule) {
                    self.decide(script, &condition, rule.action);
                }
            }
        }
        let default = if is_inbound {
            self.firewall.inbound
        } else {
            self.firewall.outbound
        };
        self.decide(script, "", default);
        line!(script, "  }}");
    }
}

fn addresses_of(prefixes: &[IpPrefix], is_ipv4: bool) -> Vec<String> {
    let networks = prefixes.iter().map(IpPrefix::network);
    let mut networks: Vec<IpPrefix> = networks
        .filter(|prefix| prefix.address.is_ipv4() == is_ipv4)
        .collect();
    // Sets must not contain overlapping ranges. Shorter prefixes come first.
    networks.sort_by_key(|prefix| prefix.length);
    let mut distinct: Vec<IpPrefix> = Vec::new();
    for network in networks {
        if !distinct.iter().any(|other| other.overlaps(&network)) {
            distinct.push(network);
        }
    }
    let text = |prefix: &IpPrefix| {
        if prefix.is_single() {
            prefix.address.to_string()
        } else {
            prefix.to_string()
        }
    };
    distinct.iter().map(text).collect()
}

/// Interface name derived from the workload and card number: at most 15 characters, and unique on
/// the host.
pub fn port_name(vmid: u32, nic_id: &str) -> String {
    let number = nic_id.trim_start_matches("net");
    format!("{PORT_PREFIX}{vmid:x}n{number}")
}

fn chain_name(vmid: u32, direction: FlowDirection) -> String {
    match direction {
        FlowDirection::In => format!("in_{vmid}"),
        FlowDirection::Out => format!("out_{vmid}"),
    }
}

/// Policy for isolated workloads without a firewall. Only its existence matters.
static CLOSED: Firewall = Firewall {
    inbound: FlowVerdict::Drop,
    outbound: FlowVerdict::Drop,
    rules: Vec::new(),
    log: FlowLog::None,
    mac_filter: false,
    addresses: Vec::new(),
};

/// The complete script for `nft -f`. It replaces what an earlier one has created.
pub fn compile(networks: &[Network], workloads: &[Workload]) -> String {
    let mut script = Script(String::new());
    for table in TABLES {
        // Only what exists can be deleted.
        line!(script, "add table {table}");
        line!(script, "delete table {table}");
    }
    let filtered: Vec<(&Workload, &Firewall)> = workloads
        .iter()
        .filter_map(|workload| {
            let policy = workload.network_policy.firewall.as_ref();
            let is_isolated = workload.status == WorkloadStatus::Isolated;
            let firewall = policy.or_else(|| is_isolated.then_some(&CLOSED))?;
            Some((workload, firewall))
        })
        .collect();
    for (table, routed) in [(TABLES[0], false), (TABLES[1], true)] {
        let mut members = filtered.clone();
        members.retain(|(workload, _)| is_routed(workload) == routed);
        if !members.is_empty() {
            write_ports(&mut script, table, &members, routed);
        }
    }
    write_networks(&mut script, networks);
    write_addresses(&mut script, networks);
    script.0
}

fn write_ports(
    script: &mut Script,
    table: &str,
    members: &[(&Workload, &Firewall)],
    is_routed: bool,
) {
    line!(script, "table {table} {{");
    for (workload, firewall) in members {
        for direction in [FlowDirection::In, FlowDirection::Out] {
            Chain {
                workload,
                firewall,
                direction,
            }
            .write(script);
        }
    }
    for (chain, key, direction) in [
        ("from", "iifname", FlowDirection::Out),
        ("to", "oifname", FlowDirection::In),
    ] {
        let jumps = members.iter().map(|(workload, _)| {
            let target = chain_name(workload.vmid, direction);
            format!("{} : jump {target}", interfaces(workload))
        });
        line!(script, "  chain {chain} {{");
        line!(script, "    {key} vmap {}", set(jumps));
        line!(script, "  }}");
    }
    let hook = |script: &mut Script, hook: &str, jumps: &[&str]| {
        line!(script, "  chain {hook} {{");
        line!(
            script,
            "    type filter hook {hook} priority -5; policy accept;"
        );
        if is_routed && hook == "input" {
            // The name server of the stack runs on the host.
            line!(script, "    meta l4proto {{ tcp, udp }} th dport 53 accept");
        }
        // Forwarded packets have already been decided about.
        let condition = match hook {
            "postrouting" => "fib saddr type local ",
            _ => "",
        };
        for jump in jumps {
            line!(script, "    {condition}jump {jump}");
        }
        line!(script, "  }}");
    };
    hook(script, "input", &["from"]);
    hook(script, "forward", &["from", "to"]);
    if is_routed {
        // Published ports are redirected during output, where the interface is still the old one.
        hook(script, "postrouting", &["to"]);
    } else {
        hook(script, "output", &["to"]);
    }
    line!(script, "}}");
}

/// Keeps networks apart that the host could forward packets between, and translates addresses.
fn write_networks(script: &mut Script, networks: &[Network]) {
    if networks.is_empty() {
        return;
    }
    let names = || networks.iter().map(|network| quoted(&network.name));
    let translated: Vec<(&Network, IpPrefix)> = networks
        .iter()
        .filter(|network| network.nat)
        .filter_map(|network| Some((network, network.address?)))
        .collect();
    line!(script, "table inet whiter_networks {{");
    line!(script, "  chain forward {{");
    line!(
        script,
        "    type filter hook forward priority -10; policy accept;"
    );
    let same = set(names().map(|name| format!("{name} . {name}")));
    line!(script, "    iifname . oifname {same} accept");
    // Ports that stacks have published are open to everybody.
    line!(script, "    ct status dnat accept");
    let (all, stacks) = (set(names()), quoted(&format!("{PORT_PREFIX}*")));
    line!(script, "    iifname {all} oifname {all} drop");
    line!(script, "    iifname {all} oifname {stacks} drop");
    line!(script, "    iifname {stacks} oifname {all} drop");
    if !translated.is_empty() {
        let inside = set(translated.iter().map(|(network, _)| quoted(&network.name)));
        line!(
            script,
            "    oifname {inside} ct state established,related accept"
        );
        line!(script, "    oifname {inside} drop");
    }
    line!(script, "  }}");
    let silent = networks.iter().filter(|n| n.address.is_none());
    let silent: Vec<String> = silent.map(|network| quoted(&network.name)).collect();
    if !silent.is_empty() {
        // The host is not part of these, even if somebody guesses its addresses.
        line!(script, "  chain input {{");
        line!(
            script,
            "    type filter hook input priority -10; policy accept;"
        );
        line!(script, "    iifname {} drop", set(silent));
        line!(script, "  }}");
    }
    if !translated.is_empty() {
        line!(script, "  chain postrouting {{");
        line!(
            script,
            "    type nat hook postrouting priority srcnat; policy accept;"
        );
        for (network, address) in translated {
            let (name, subnet) = (quoted(&network.name), address.network());
            line!(
                script,
                "    ip saddr {subnet} ip daddr != {subnet} oifname != {name} masquerade"
            );
        }
        line!(script, "  }}");
    }
    line!(script, "}}");
}

/// Where the host gives addresses to the workloads, nobody else does: a workload could otherwise
/// become the router of all others.
fn write_addresses(script: &mut Script, networks: &[Network]) {
    let served = networks.iter().filter(|network| network.dhcp.is_some());
    let served: Vec<String> = served.map(|network| quoted(&network.name)).collect();
    if served.is_empty() {
        return;
    }
    line!(script, "table {} {{", TABLES[3]);
    line!(script, "  chain forward {{");
    line!(
        script,
        "    type filter hook forward priority -10; policy accept;"
    );
    let served = set(served);
    line!(
        script,
        "    meta ibrname {served} udp dport {{ 67, 68 }} drop"
    );
    line!(script, "  }}");
    line!(script, "}}");
}

#[cfg(test)]
mod tests {
    use whiter_core::{
        CoreResult, MemorySpec, MemoryUnit, NetworkPolicy, NicNetwork, NicSpec, Segment, VmConfig,
    };

    use super::*;

    fn workload(vmid: u32, kind: WorkloadKind, firewall: Option<Firewall>) -> Workload {
        Workload {
            id: Default::default(),
            vmid,
            project_id: "p".to_owned(),
            name: "w".to_owned(),
            kind,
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
            vm: (kind == WorkloadKind::KvmVm).then(|| VmConfig {
                nics: vec![NicSpec {
                    id: "net0".to_owned(),
                    mac: "02:00:00:00:00:01".to_owned(),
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
            network_policy: NetworkPolicy {
                firewall,
                traffic: None,
            },
            cpu_control: Default::default(),
            migration: None,
            labels: Default::default(),
            revision: 1,
        }
    }

    fn rule(
        direction: FlowDirection,
        ports: &[&str],
        remotes: &[&str],
    ) -> CoreResult<FirewallRule> {
        Ok(FirewallRule {
            direction,
            action: FlowVerdict::Accept,
            protocol: if ports.is_empty() {
                FirewallProtocol::Any
            } else {
                FirewallProtocol::Tcp
            },
            ports: ports.iter().map(|p| p.parse()).collect::<Result<_, _>>()?,
            remotes: remotes
                .iter()
                .map(|p| p.parse())
                .collect::<Result<_, _>>()?,
            enabled: true,
            comment: "for \"nobody\" }".to_owned(),
        })
    }

    fn firewall(rules: Vec<FirewallRule>) -> Firewall {
        Firewall {
            inbound: FlowVerdict::Drop,
            outbound: FlowVerdict::Accept,
            rules,
            log: FlowLog::Dropped,
            mac_filter: true,
            addresses: Vec::new(),
        }
    }

    #[test]
    fn nothing_is_filtered_without_a_policy() {
        let script = compile(&[], &[workload(100, WorkloadKind::KvmVm, None)]);
        assert_eq!(script.lines().count(), 2 * TABLES.len(), "{script}");
        assert!(!script.contains("ct state"));
    }

    #[test]
    fn rules_are_written_for_both_families_and_kinds() -> CoreResult<()> {
        let mut disabled = rule(FlowDirection::In, &["9"], &[])?;
        disabled.enabled = false;
        let rules = vec![
            rule(FlowDirection::In, &["80", "8000-8010"], &[])?,
            rule(
                FlowDirection::In,
                &["22"],
                &["10.0.0.7/8", "10.1.0.0/16", "fd00::/8", "1.2.3.4"],
            )?,
            disabled,
            rule(FlowDirection::Out, &[], &["192.0.2.0/24"])?,
        ];
        let vm = workload(100, WorkloadKind::KvmVm, Some(firewall(rules.clone())));
        let stack = workload(300, WorkloadKind::OciCompose, Some(firewall(rules)));
        let script = compile(&[], &[vm, stack]);
        for expected in [
            "iifname . ether saddr != { \"wt64n0\" . 02:00:00:00:00:01 } drop",
            "    tcp dport { 80, 8000-8010 } return",
            "    ip saddr { 10.0.0.0/8, 1.2.3.4 } tcp dport { 22 } return",
            "    ip6 saddr { fd00::/8 } tcp dport { 22 } return",
            "    ip daddr { 192.0.2.0/24 } return",
            "log prefix \"whiter:100:i:d\" group 4277",
            "    iifname vmap { \"wt64n*\" : jump out_100 }",
            "    meta l4proto tcp ct original proto-dst { 80, 8000-8010 } return",
            "    oifname vmap { \"wt12cs*\" : jump in_300 }",
            "chain in_300 {\n    iifname \"wt12cs*\" return",
        ] {
            assert!(script.contains(expected), "{expected}\n{script}");
        }
        for unexpected in ["nobody", "dport { 9 }", ":a\""] {
            assert!(!script.contains(unexpected), "{unexpected}\n{script}");
        }
        Ok(())
    }

    #[test]
    fn isolated_workloads_are_cut_off_with_and_without_a_firewall() {
        for policy in [None, Some(firewall(Vec::new()))] {
            let mut vm = workload(100, WorkloadKind::KvmVm, policy);
            vm.status = WorkloadStatus::Isolated;
            let script = compile(&[], &[vm]);
            assert!(script.contains("chain in_100 {\n    drop\n  }"), "{script}");
            assert!(script.contains("chain out_100 {\n    drop\n  }"));
        }
    }

    #[test]
    fn networks_are_separated_and_translated() -> CoreResult<()> {
        let network = |name: &str, nat| -> CoreResult<Network> {
            Ok(Network {
                name: name.to_owned(),
                project_id: None,
                description: String::new(),
                segment: Segment::Internal,
                vlan_aware: false,
                address: Some("10.1.0.1/24".parse()?),
                nat,
                mtu: None,
                dhcp: None,
            })
        };
        let mut served = network("a1", true)?;
        served.dhcp = Some(Default::default());
        let script = compile(&[served, network("b1", false)?], &[]);
        for expected in [
            "iifname . oifname { \"a1\" . \"a1\", \"b1\" . \"b1\" } accept",
            "iifname { \"a1\", \"b1\" } oifname { \"a1\", \"b1\" } drop",
            "oifname { \"a1\" } drop",
            "meta ibrname { \"a1\" } udp dport { 67, 68 } drop",
            "ip saddr 10.1.0.0/24 ip daddr != 10.1.0.0/24 oifname != \"a1\" masquerade",
        ] {
            assert!(script.contains(expected), "{expected}\n{script}");
        }
        let script = compile(&[network("b1", false)?], &[]);
        assert!(!script.contains("masquerade") && !script.contains("ibrname"));
        Ok(())
    }

    #[test]
    fn log_prefixes_are_read_back() {
        let tag = log_tag(4_294_967, FlowDirection::Out, FlowVerdict::Accept);
        let parsed = parse_log_prefix(&format!("{LOG_PREFIX}{tag}"));
        assert_eq!(
            parsed,
            Some((4_294_967, FlowDirection::Out, FlowVerdict::Accept))
        );
        for other in [
            "",
            "kernel:1:i:a",
            "whiter:x:i:a",
            "whiter:1:x:a",
            "whiter:1:i",
        ] {
            assert_eq!(parse_log_prefix(other), None, "{other}");
        }
    }

    #[test]
    fn port_names_fit_the_kernel_limit() {
        assert_eq!(port_name(100, "net0"), "wt64n0");
        assert!(port_name(999_999_999, "net99").len() <= 15);
    }
}
