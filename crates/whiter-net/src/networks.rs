//! Managed networks: bridges, and what connects them to the outside.

use std::net::IpAddr;
use std::path::Path;

use sha2::{Digest, Sha256};
use whiter_core::network::{PORT_PREFIX, UPLINK_PREFIX};
use whiter_core::{CoreError, CoreResult, IpPrefix, Network, Segment};
use whiter_storage::process::run;

use crate::bridge::{exists, remove_port};
use crate::link::{self, conflict, ip};

/// Room for the headers that a VXLAN adds to every packet, for IPv4 and IPv6 underneath.
const VXLAN_OVERHEAD: [u16; 2] = [50, 70];
const DEFAULT_MTU: u16 = 1500;

fn digest(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// Name of the interface between the bridge and the outside, if there has to be one.
fn helper_name(network: &str) -> String {
    let digest = digest(network);
    format!("{UPLINK_PREFIX}{}", digest.get(..10).unwrap_or(&digest))
}

/// Address that stays the same whatever joins the bridge.
fn bridge_mac(network: &str) -> String {
    let digest = digest(&format!("mac:{network}"));
    let pairs: Vec<&str> = (0..5)
        .filter_map(|i| digest.get(i * 2..i * 2 + 2))
        .collect();
    format!("02:{}", pairs.join(":"))
}

/// Creates the bridge or changes it to match. Workloads that are connected stay connected.
pub(crate) async fn apply(network: &Network, reserved: &[IpPrefix]) -> CoreResult<()> {
    network.validate()?;
    let name = network.name.as_str();
    link::ensure_own(name)?;
    let subnet: Vec<IpPrefix> = network.address.iter().map(IpPrefix::network).collect();
    if let Some(range) = reserved
        .iter()
        .find(|range| subnet.iter().any(|subnet| subnet.overlaps(range)))
    {
        return conflict(format!("the addresses {range} are reserved for stacks"));
    }
    link::ensure_unused(name, &subnet).await?;
    let port = check_segment(network).await?;

    if !exists(name) {
        ip(&["link", "add", "name", name, "type", "bridge"]).await?;
        link::mark(name, "network").await?;
        let mac = bridge_mac(name);
        ip(&["link", "set", "dev", name, "address", &mac]).await?;
    }
    let vlan_filtering = if network.vlan_aware { "1" } else { "0" };
    ip(&[
        "link",
        "set",
        "dev",
        name,
        "type",
        "bridge",
        "forward_delay",
        "0",
        "vlan_filtering",
        vlan_filtering,
    ])
    .await?;
    restrict_host(network)?;
    connect(network, port.as_ref()).await?;
    let mtu = network
        .mtu
        .or_else(|| link::mtu(&port.as_ref()?.name))
        .unwrap_or(DEFAULT_MTU)
        .to_string();
    ip(&["link", "set", "dev", name, "mtu", &mtu]).await?;
    link::set_address(name, network.address).await?;
    if network.nat {
        link::set_kernel_option("ipv4/ip_forward", "1")?;
    }
    ip(&["link", "set", "dev", name, "up"]).await.map(|_| ())
}

/// The host only takes part in a network where it has an address.
fn restrict_host(network: &Network) -> CoreResult<()> {
    let name = &network.name;
    let has_ipv6 = network.address.is_some_and(|a| a.address.is_ipv6());
    let disable_ipv6 = if has_ipv6 { "0" } else { "1" };
    link::set_kernel_option(&format!("ipv6/conf/{name}/disable_ipv6"), disable_ipv6)?;
    link::set_kernel_option(&format!("ipv6/conf/{name}/accept_ra"), "0")?;
    // Otherwise the host answers for all of its addresses everywhere.
    link::set_kernel_option(&format!("ipv4/conf/{name}/arp_ignore"), "1")
}

/// Interface that connects the bridge to the outside.
struct Port {
    name: String,
    /// Arguments of `ip link add` after the name. `None` for a card that exists anyway.
    create: Option<Vec<String>>,
    peers: Vec<IpAddr>,
    mtu: Option<u16>,
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

/// Checks everything that could go wrong before anything is changed.
async fn check_segment(network: &Network) -> CoreResult<Option<Port>> {
    let helper = helper_name(&network.name);
    let ensure_exists = |interface: &str| {
        if exists(interface) {
            Ok(())
        } else {
            conflict(format!("interface {interface} does not exist on this host"))
        }
    };
    let port = match &network.segment {
        Segment::Internal => return Ok(None),
        Segment::Uplink { interface } => {
            ensure_exists(interface)?;
            if link::marked(interface).is_some() || exists(&format!("{interface}/bridge")) {
                return conflict(format!("interface {interface} is a virtual one"));
            }
            if link::master(interface).is_some_and(|master| master != network.name) {
                return conflict(format!("interface {interface} is already in use"));
            }
            let addresses = link::addresses().await?;
            if addresses.iter().any(|(name, _)| name == interface) {
                return conflict(format!(
                    "interface {interface} has addresses, and the host could become unreachable"
                ));
            }
            Port {
                name: interface.clone(),
                create: None,
                peers: Vec::new(),
                mtu: network.mtu,
            }
        }
        Segment::Vlan { interface, vlan } => {
            ensure_exists(interface)?;
            Port {
                name: helper.clone(),
                create: Some(words(&format!(
                    "link {interface} mtu {} type vlan id {vlan}",
                    network
                        .mtu
                        .or_else(|| link::mtu(interface))
                        .unwrap_or(DEFAULT_MTU)
                ))),
                peers: Vec::new(),
                mtu: None,
            }
        }
        Segment::Vxlan {
            vni,
            local,
            peers,
            port,
        } => {
            let addresses = link::addresses().await?;
            let Some((interface, _)) = addresses.iter().find(|(_, own)| own.address == *local)
            else {
                return conflict(format!("the host does not have the address {local}"));
            };
            let overhead = VXLAN_OVERHEAD[usize::from(local.is_ipv6())];
            let available = link::mtu(interface).unwrap_or(DEFAULT_MTU);
            let mtu = network
                .mtu
                .unwrap_or_else(|| available.saturating_sub(overhead));
            Port {
                name: helper.clone(),
                create: Some(words(&format!(
                    "mtu {mtu} type vxlan id {vni} local {local} dstport {port} ttl 64"
                ))),
                peers: peers.clone(),
                mtu: None,
            }
        }
    };
    Ok(Some(port))
}

async fn connect(network: &Network, port: Option<&Port>) -> CoreResult<()> {
    let bridge = network.name.as_str();
    // Replacing the helper drops packets, so it only happens if it has to.
    let plan = port.and_then(|port| {
        let create = port.create.as_ref()?;
        let peers: Vec<String> = port.peers.iter().map(IpAddr::to_string).collect();
        let plan = format!("{} {}", create.join(" "), peers.join(" "));
        digest(&plan).get(..32).map(str::to_owned)
    });
    let helper = helper_name(bridge);
    if plan.is_none() || link::marked(&helper) != plan {
        remove_port(&helper).await?;
    }
    for other in link::bridge_ports(bridge)? {
        let is_wanted = port.is_some_and(|port| port.name == other);
        if !is_wanted && !other.starts_with(PORT_PREFIX) {
            release(&other).await?;
        }
    }
    let Some(port) = port else {
        return Ok(());
    };
    let name = port.name.as_str();
    if let (Some(create), Some(plan), false) = (&port.create, &plan, exists(name)) {
        if let Segment::Vlan { interface, .. } = &network.segment {
            ip(&["link", "set", "dev", interface, "up"]).await?;
        }
        let mut args = vec!["link", "add"];
        // `ip` wants the interface underneath before the name of the new one.
        let position = create.iter().position(|word| word == "type").unwrap_or(0);
        let (before, after) = create.split_at(position);
        args.extend(before.iter().map(String::as_str));
        args.extend(["name", name]);
        args.extend(after.iter().map(String::as_str));
        ip(&args).await?;
        for peer in &port.peers {
            let peer = peer.to_string();
            let all = "00:00:00:00:00:00";
            let args = ["fdb", "append", all, "dev", name, "dst", &peer];
            run(Path::new("bridge"), &args, None).await?;
        }
        // Last, so that an incomplete one is replaced the next time.
        link::mark(name, plan).await?;
    }
    if let Some(mtu) = port.mtu {
        let mtu = mtu.to_string();
        ip(&["link", "set", "dev", name, "mtu", &mtu]).await?;
    }
    link::set_kernel_option(&format!("ipv6/conf/{name}/disable_ipv6"), "1")?;
    ip(&["link", "set", "dev", name, "master", bridge, "up"]).await?;
    if network.vlan_aware {
        let args = ["vlan", "add", "dev", name, "vid", "2-4094"];
        run(Path::new("bridge"), &args, None).await?;
    }
    Ok(())
}

/// Gives a network card back to the host.
async fn release(interface: &str) -> CoreResult<()> {
    ip(&["link", "set", "dev", interface, "nomaster"]).await?;
    link::set_kernel_option(&format!("ipv6/conf/{interface}/disable_ipv6"), "0")
}

/// Leaves interfaces alone that were not created here.
pub(crate) async fn remove(name: &str) -> CoreResult<()> {
    if exists(name) && link::marked(name).is_some() {
        let ports = link::bridge_ports(name)?;
        if let Some(port) = ports.iter().find(|port| port.starts_with(PORT_PREFIX)) {
            return Err(CoreError::Conflict(format!(
                "network {name} is still in use by {port}"
            )));
        }
    }
    remove_port(&helper_name(name)).await?;
    if exists(name) && link::marked(name).is_some() {
        for port in link::bridge_ports(name)? {
            release(&port).await?;
        }
    }
    link::remove_own(name).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_names_are_stable_and_valid() {
        let helper = helper_name("lan1");
        assert!(helper.len() == 12 && helper.starts_with(UPLINK_PREFIX));
        assert_ne!(helper, helper_name("lan2"));
        let mac = bridge_mac("lan1");
        assert!(mac.len() == 17 && mac.starts_with("02:"), "{mac}");
        assert_ne!(mac, bridge_mac("lan2"));
    }
}
