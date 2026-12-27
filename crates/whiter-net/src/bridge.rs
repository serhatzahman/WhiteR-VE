//! Ports of host bridges for virtual machines and containers.

use std::path::Path;

use whiter_core::{CoreError, CoreResult, Traffic};

use whiter_storage::process::run;

pub use crate::firewall::port_name;

const SYS_CLASS_NET: &str = "/sys/class/net";

pub fn exists(interface: &str) -> bool {
    Path::new(SYS_CLASS_NET).join(interface).exists()
}

/// Largest packet that `bridge` takes, if it is not the usual one and guests have to know.
pub fn unusual_mtu(bridge: &str) -> Option<u16> {
    crate::link::mtu(bridge).filter(|mtu| *mtu != 1500)
}

/// What a workload has received and sent, through the ports of its cards and the bridges of its
/// own networks. Services that talk to each other there do not count.
pub fn traffic_of(vmid: u32) -> Traffic {
    traffic_below(Path::new(SYS_CLASS_NET), vmid)
}

fn traffic_below(interfaces: &Path, vmid: u32) -> Traffic {
    let prefix = format!("wt{vmid:x}");
    let is_own = |name: &str| {
        let rest = name.strip_prefix(&prefix);
        let number = rest.and_then(|rest| rest.strip_prefix(['n', 's']));
        number.is_some_and(|number| number.parse::<u32>().is_ok())
    };
    let mut traffic = Traffic::default();
    let entries = std::fs::read_dir(interfaces).into_iter().flatten();
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(is_own) {
            continue;
        }
        let count = |file: &str| {
            let text = std::fs::read_to_string(entry.path().join("statistics").join(file));
            let count = text.ok().and_then(|text| text.trim().parse::<u64>().ok());
            count.unwrap_or(0)
        };
        // What the host receives from its port is what the workload has sent.
        traffic.net_sent = traffic.net_sent.saturating_add(count("rx_bytes"));
        traffic.net_received = traffic.net_received.saturating_add(count("tx_bytes"));
    }
    traffic
}

/// Checks that workloads can be connected to `bridge`, separated by VLAN if one is given.
pub fn ensure_bridge(bridge: &str, vlan: Option<u16>) -> CoreResult<()> {
    let bridge_dir = Path::new(SYS_CLASS_NET).join(bridge).join("bridge");
    if !bridge_dir.exists() {
        return Err(CoreError::Conflict(format!(
            "bridge {bridge} does not exist on this host"
        )));
    }
    let vlan_filtering = std::fs::read_to_string(bridge_dir.join("vlan_filtering"));
    // Without filtering the kernel accepts VLAN settings but does not separate anything.
    if vlan.is_some() && vlan_filtering.map(|text| text.trim() == "1").ok() != Some(true) {
        return Err(CoreError::Conflict(format!(
            "bridge {bridge} does not filter VLANs"
        )));
    }
    Ok(())
}

/// Creates `tap` as a port of `bridge`, limited to one VLAN if given.
pub async fn create_tap(tap: &str, bridge: &str, vlan: Option<u16>) -> CoreResult<()> {
    ensure_bridge(bridge, vlan)?;
    remove_port(tap).await?;
    let result = configure_tap(tap, bridge, vlan).await;
    if result.is_err() {
        // The first error is the interesting one.
        let _ = remove_port(tap).await;
    }
    result
}

async fn configure_tap(tap: &str, bridge: &str, vlan: Option<u16>) -> CoreResult<()> {
    ip(&["tuntap", "add", "dev", tap, "mode", "tap"]).await?;
    ip(&["link", "set", "dev", tap, "master", bridge]).await?;
    if let Some(mtu) = unusual_mtu(bridge) {
        ip(&["link", "set", "dev", tap, "mtu", &mtu.to_string()]).await?;
    }
    if let Some(vlan) = vlan {
        let vlan = vlan.to_string();
        let program = Path::new("bridge");
        run(program, &["vlan", "del", "dev", tap, "vid", "1"], None).await?;
        let add = ["vlan", "add", "dev", tap, "vid", &vlan, "pvid", "untagged"];
        run(program, &add, None).await?;
    }
    ip(&["link", "set", "dev", tap, "up"]).await
}

pub async fn set_down(port: &str) -> CoreResult<()> {
    if exists(port) {
        ip(&["link", "set", "dev", port, "down"]).await?;
    }
    Ok(())
}

/// Deletes a tap interface, or a veth pair of which `port` is one end.
pub async fn remove_port(port: &str) -> CoreResult<()> {
    if exists(port) {
        ip(&["link", "delete", "dev", port]).await?;
    }
    Ok(())
}

async fn ip(args: &[&str]) -> CoreResult<()> {
    run(Path::new("ip"), args, None).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_ports_of_the_workload_count() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        for name in ["wt64n0", "wt64n1", "wt64s0", "wt640n0", "wt6n4", "vmbr0"] {
            let statistics = dir.path().join(name).join("statistics");
            std::fs::create_dir_all(&statistics)?;
            std::fs::write(statistics.join("rx_bytes"), "10\n")?;
            std::fs::write(statistics.join("tx_bytes"), "2\n")?;
        }
        let expected = Traffic {
            net_received: 6,
            net_sent: 30,
            ..Traffic::default()
        };
        assert_eq!(traffic_below(dir.path(), 100), expected);
        Ok(())
    }
}
