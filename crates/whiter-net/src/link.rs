//! Interfaces and addresses of the host.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use whiter_core::{CoreError, CoreResult, IpPrefix};
use whiter_storage::process::{io_error, run};

use crate::bridge::exists;

const SYS_CLASS_NET: &str = "/sys/class/net";
/// Start of the alias of every interface that is created here.
const MARK: &str = "whiter:";

pub(crate) fn conflict<T>(message: impl Into<String>) -> CoreResult<T> {
    Err(CoreError::Conflict(message.into()))
}

pub(crate) async fn ip(args: &[&str]) -> CoreResult<String> {
    run(Path::new("ip"), args, None).await
}

fn attribute_path(interface: &str, attribute: &str) -> PathBuf {
    Path::new(SYS_CLASS_NET).join(interface).join(attribute)
}

/// Content of a file the kernel provides about an interface.
pub(crate) fn attribute(interface: &str, attribute: &str) -> Option<String> {
    let text = std::fs::read_to_string(attribute_path(interface, attribute)).ok()?;
    Some(text.trim().to_owned())
}

/// Changes whenever an interface is replaced with another one of the same name.
pub(crate) fn index(interface: &str) -> Option<u32> {
    attribute(interface, "ifindex")?.parse().ok()
}

pub fn mtu(interface: &str) -> Option<u16> {
    attribute(interface, "mtu")?.parse().ok()
}

/// Bridge an interface is a port of.
pub(crate) fn master(interface: &str) -> Option<String> {
    let link = std::fs::read_link(attribute_path(interface, "master")).ok()?;
    Some(link.file_name()?.to_str()?.to_owned())
}

/// Names of all interfaces.
pub(crate) fn all() -> CoreResult<Vec<String>> {
    names_in(Path::new(SYS_CLASS_NET))
}

pub(crate) fn bridge_ports(bridge: &str) -> CoreResult<Vec<String>> {
    names_in(&attribute_path(bridge, "brif"))
}

fn names_in(dir: &Path) -> CoreResult<Vec<String>> {
    let entries = std::fs::read_dir(dir).map_err(io_error("read", dir))?;
    let names = entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
    Ok(names.collect())
}

/// What [`mark`] has written, if the interface was created here.
pub(crate) fn marked(interface: &str) -> Option<String> {
    let alias = attribute(interface, "ifalias")?;
    alias.strip_prefix(MARK).map(str::to_owned)
}

pub(crate) async fn mark(interface: &str, text: &str) -> CoreResult<()> {
    let alias = format!("{MARK}{text}");
    let args = ["link", "set", "dev", interface, "alias", &alias];
    ip(&args).await.map(|_| ())
}

/// Fails if somebody else has created an interface of that name.
pub(crate) fn ensure_own(interface: &str) -> CoreResult<()> {
    if exists(interface) && marked(interface).is_none() {
        return conflict(format!(
            "interface {interface} already exists and is not managed by WhiteR VE"
        ));
    }
    Ok(())
}

/// Deletes an interface that was created here, and nothing else.
pub(crate) async fn remove_own(interface: &str) -> CoreResult<()> {
    if exists(interface) && marked(interface).is_some() {
        ip(&["link", "delete", "dev", interface]).await?;
    }
    Ok(())
}

pub(crate) fn set_kernel_option(path: &str, value: &str) -> CoreResult<()> {
    let path = Path::new("/proc/sys/net").join(path);
    // Without IPv6 in the kernel there is nothing to turn off.
    if path.exists() {
        std::fs::write(&path, value).map_err(io_error("write", &path))?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Link {
    #[serde(default)]
    ifname: String,
    #[serde(default)]
    addr_info: Vec<Address>,
}

#[derive(Deserialize)]
struct Address {
    local: Option<IpAddr>,
    prefixlen: u8,
    #[serde(default)]
    scope: String,
}

#[derive(Deserialize)]
struct Route {
    dst: String,
    dev: Option<String>,
}

fn parse<T: serde::de::DeserializeOwned>(output: &str) -> CoreResult<Vec<T>> {
    let text = output.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(text)
        .map_err(|err| CoreError::Hypervisor(format!("unexpected output of ip: {err}")))
}

/// Interfaces with their addresses, except link-local ones.
pub(crate) async fn addresses() -> CoreResult<Vec<(String, IpPrefix)>> {
    let links: Vec<Link> = parse(&ip(&["-j", "address", "show"]).await?)?;
    let addresses = links.into_iter().flat_map(|link| {
        let name = link.ifname;
        link.addr_info.into_iter().filter_map(move |address| {
            let prefix = IpPrefix {
                address: address.local?,
                length: address.prefixlen,
            };
            (address.scope != "link").then(|| (name.clone(), prefix))
        })
    });
    Ok(addresses.collect())
}

/// Networks the host reaches in a particular way, with the interface. Default routes are left
/// out, because everything else is more specific.
async fn routes() -> CoreResult<Vec<(String, IpPrefix)>> {
    let mut routes = Vec::new();
    for family in ["-4", "-6"] {
        let output = ip(&["-j", family, "route", "show", "table", "main"]).await?;
        let entries: Vec<Route> = parse(&output)?;
        routes.extend(entries.into_iter().filter_map(|route| {
            let prefix: IpPrefix = route.dst.parse().ok()?;
            let is_link_local = prefix.address.is_ipv6() && route.dst.starts_with("fe80:");
            (!is_link_local).then_some((route.dev?, prefix))
        }));
    }
    Ok(routes)
}

/// Fails if the host already reaches one of the networks somewhere else than at `interface`.
pub(crate) async fn ensure_unused(interface: &str, wanted: &[IpPrefix]) -> CoreResult<()> {
    if wanted.is_empty() {
        return Ok(());
    }
    let mut known = addresses().await?;
    known.extend(routes().await?);
    for (name, prefix) in known {
        if name != interface && wanted.iter().any(|wanted| wanted.overlaps(&prefix)) {
            return conflict(format!(
                "the addresses overlap with {prefix} on interface {name}"
            ));
        }
    }
    Ok(())
}

/// Makes `address` the only one of the interface.
pub(crate) async fn set_address(interface: &str, address: Option<IpPrefix>) -> CoreResult<()> {
    let present = addresses().await?;
    let present = present.iter().filter(|(name, _)| name == interface);
    let mut is_present = false;
    for (_, other) in present {
        if Some(*other) == address {
            is_present = true;
        } else {
            let other = other.to_string();
            ip(&["address", "delete", &other, "dev", interface]).await?;
        }
    }
    match address {
        Some(address) if !is_present => {
            let address = address.to_string();
            let mut args = vec!["address", "add", &address, "dev", interface];
            if address.contains(':') {
                // Otherwise nothing can use it for a second.
                args.push("nodad");
            }
            ip(&args).await.map(|_| ())
        }
        _ => Ok(()),
    }
}

/// Makes `wanted` the only networks that are reached through the interface, besides its own.
pub(crate) async fn set_routes(interface: &str, wanted: &[IpPrefix]) -> CoreResult<()> {
    for family in ["-4", "-6"] {
        let args = [
            "-j", family, "route", "show", "dev", interface, "proto", "static",
        ];
        let present: Vec<Route> = parse(&ip(&args).await?)?;
        for route in present {
            let is_wanted = route
                .dst
                .parse::<IpPrefix>()
                .is_ok_and(|prefix| wanted.contains(&prefix));
            if !is_wanted {
                let (dst, dev) = (route.dst.as_str(), interface);
                ip(&[family, "route", "delete", dst, "dev", dev]).await?;
            }
        }
    }
    for prefix in wanted {
        let family = if prefix.address.is_ipv4() { "-4" } else { "-6" };
        let prefix = prefix.to_string();
        let args = [
            family, "route", "replace", &prefix, "dev", interface, "proto", "static",
        ];
        ip(&args).await?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Neighbor {
    lladdr: Option<String>,
    #[serde(default)]
    state: Vec<String>,
}

/// MAC addresses that currently answer for `address`.
pub(crate) async fn neighbors(address: IpAddr) -> CoreResult<Vec<String>> {
    let address = address.to_string();
    let output = ip(&["-j", "neighbor", "show", "to", &address]).await?;
    let neighbors: Vec<Neighbor> = parse(&output)?;
    let known = neighbors.into_iter().filter(|neighbor| {
        let is_failed = |state: &String| state == "FAILED" || state == "INCOMPLETE";
        !neighbor.state.iter().any(is_failed)
    });
    Ok(known.filter_map(|neighbor| neighbor.lladdr).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_of_ip_is_read() -> CoreResult<()> {
        let links: Vec<Link> = parse(
            r#"[{"ifname":"lo","addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8,"scope":"host"}]},{},{"ifname":"x","addr_info":[]}]"#,
        )?;
        assert_eq!((links.len(), links[0].addr_info.len()), (3, 1));
        let routes: Vec<Route> = parse(
            r#"[{"dst":"default","gateway":"10.0.2.2","dev":"eth0"},{"dst":"10.0.2.0/24","dev":"eth0","scope":"link"}]"#,
        )?;
        assert!(routes[0].dst.parse::<IpPrefix>().is_err());
        assert!(parse::<Route>("")?.is_empty() && parse::<Route>("x").is_err());
        Ok(())
    }
}
