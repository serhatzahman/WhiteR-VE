//! Files that give a new container its identity.
//!
//! Distributions configure networks in different ways. The container gets a file for whichever
//! it uses, so that addresses stay under its control and are not set twice.

use std::path::Path;

use whiter_core::json::object;
use whiter_core::{ContainerConfig, CoreError, CoreResult, StaticNetwork};
use zeroize::Zeroizing;

use serde_json::Value;

/// Holds the identity of a container in its tailnet.
#[cfg(target_os = "linux")]
pub const TAILSCALE_STATE: &str = "var/lib/tailscale/tailscaled.state";
#[cfg(target_os = "linux")]
pub const SSH_KEY_KINDS: [&str; 3] = ["ed25519", "ecdsa", "rsa"];

#[cfg(target_os = "linux")]
pub fn ssh_host_key(kind: &str) -> String {
    format!("etc/ssh/ssh_host_{kind}_key")
}

/// Software that configures the network inside a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkStyle {
    Netplan,
    Ifupdown,
    Networkd,
    /// Nothing known. Fixed addresses are set by the host, and there is no DHCP.
    Host,
}

impl NetworkStyle {
    /// Looks at an unpacked root file system. The result only selects a file format, so it does
    /// not matter where symbolic links in the template lead.
    pub fn detect(root_fs: &Path) -> Self {
        let exists = |path: &str| root_fs.join(path).is_dir();
        if exists("etc/netplan") {
            Self::Netplan
        } else if exists("etc/network") {
            Self::Ifupdown
        } else if exists("etc/systemd/network") {
            Self::Networkd
        } else {
            Self::Host
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Netplan => "netplan",
            Self::Ifupdown => "ifupdown",
            Self::Networkd => "networkd",
            Self::Host => "host",
        }
    }
}

/// File to be placed in the root file system.
pub struct GuestFile {
    pub path: String,
    pub mode: u32,
    pub content: Zeroizing<Vec<u8>>,
}

impl GuestFile {
    pub fn new(path: impl Into<String>, mode: u32, content: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            mode,
            content: Zeroizing::new(content.into()),
        }
    }
}

/// Workload names may contain `.` and `_`, which host names may not.
pub fn host_name(name: &str) -> String {
    name.replace(['.', '_'], "-").to_ascii_lowercase()
}

pub fn identity_files(name: &str) -> Vec<GuestFile> {
    let name = host_name(name);
    let hosts = format!(
        "127.0.0.1\tlocalhost\n127.0.1.1\t{name}\n::1\tlocalhost ip6-localhost ip6-loopback\n\
         ff02::1\tip6-allnodes\nff02::2\tip6-allrouters\n"
    );
    vec![
        GuestFile::new("etc/hostname", 0o644, format!("{name}\n")),
        GuestFile::new("etc/hosts", 0o644, hosts),
    ]
}

pub fn network_files(style: NetworkStyle, container: &ContainerConfig) -> Vec<GuestFile> {
    let cards = || {
        let cards = container.nics.iter().enumerate();
        cards.map(|(index, nic)| (format!("eth{index}"), nic.address.as_ref()))
    };
    let mut files = match style {
        NetworkStyle::Netplan => {
            let ethernets: serde_json::Map<String, Value> = cards()
                .map(|(name, address)| (name, netplan_card(address)))
                .collect();
            let config = object([(
                "network",
                object([
                    ("version", Value::from(2)),
                    ("ethernets", Value::Object(ethernets)),
                ]),
            )]);
            // JSON is valid YAML.
            let text = format!("{config}\n");
            vec![GuestFile::new("etc/netplan/60-whiter.yaml", 0o600, text)]
        }
        NetworkStyle::Ifupdown => {
            let mut text = "auto lo\niface lo inet loopback\n".to_owned();
            for (name, address) in cards() {
                text.push_str(&interfaces_entry(&name, address));
            }
            vec![GuestFile::new("etc/network/interfaces", 0o644, text)]
        }
        NetworkStyle::Networkd => cards()
            .map(|(name, address)| {
                let path = format!("etc/systemd/network/10-{name}.network");
                GuestFile::new(path, 0o644, networkd_card(&name, address))
            })
            .collect(),
        NetworkStyle::Host => Vec::new(),
    };
    if matches!(style, NetworkStyle::Ifupdown | NetworkStyle::Host) {
        let servers = cards().filter_map(|(_, address)| address);
        let servers: String = servers
            .flat_map(|address| &address.nameservers)
            .map(|server| format!("nameserver {server}\n"))
            .collect();
        if !servers.is_empty() {
            files.push(GuestFile::new("etc/resolv.conf", 0o644, servers));
        }
    }
    files
}

fn cidr(network: &StaticNetwork) -> String {
    format!("{}/{}", network.address, network.prefix_len)
}

fn netplan_card(address: Option<&StaticNetwork>) -> Value {
    let Some(network) = address else {
        return object([("dhcp4", Value::from(true))]);
    };
    let list = |items: Vec<String>| items.into_iter().map(Value::from).collect::<Value>();
    let mut card = vec![("addresses", list(vec![cidr(network)]))];
    if let Some(gateway) = network.gateway {
        let route = object([
            ("to", Value::from("default")),
            ("via", Value::from(gateway.to_string())),
        ]);
        card.push(("routes", Value::Array(vec![route])));
    }
    if !network.nameservers.is_empty() {
        let servers = network.nameservers.iter().map(ToString::to_string);
        card.push((
            "nameservers",
            object([("addresses", list(servers.collect()))]),
        ));
    }
    let card = card.into_iter().map(|(key, value)| (key.to_owned(), value));
    Value::Object(card.collect())
}

fn interfaces_entry(name: &str, address: Option<&StaticNetwork>) -> String {
    let Some(network) = address else {
        return format!("\nauto {name}\niface {name} inet dhcp\n");
    };
    let family = if network.address.is_ipv4() {
        "inet"
    } else {
        "inet6"
    };
    let mut text = format!(
        "\nauto {name}\niface {name} {family} static\n\taddress {}\n",
        cidr(network)
    );
    if let Some(gateway) = network.gateway {
        text.push_str(&format!("\tgateway {gateway}\n"));
    }
    text
}

fn networkd_card(name: &str, address: Option<&StaticNetwork>) -> String {
    let mut text = format!("[Match]\nName={name}\n\n[Network]\n");
    let Some(network) = address else {
        text.push_str("DHCP=yes\n");
        return text;
    };
    text.push_str(&format!("Address={}\n", cidr(network)));
    if let Some(gateway) = network.gateway {
        text.push_str(&format!("Gateway={gateway}\n"));
    }
    for server in &network.nameservers {
        text.push_str(&format!("DNS={server}\n"));
    }
    text
}

/// Packs files for being unpacked with the rights of the container.
pub fn archive(files: &[GuestFile]) -> CoreResult<Zeroizing<Vec<u8>>> {
    let failed = |err: std::io::Error| {
        CoreError::Hypervisor(format!("failed to build the container files: {err}"))
    };
    let mut archive = tar::Builder::new(Vec::new());
    for file in files {
        let mut header = tar::Header::new_gnu();
        header.set_mode(file.mode);
        header.set_uid(0);
        header.set_gid(0);
        header.set_size(file.content.len() as u64);
        archive
            .append_data(&mut header, &file.path, file.content.as_slice())
            .map_err(failed)?;
    }
    archive.into_inner().map(Zeroizing::new).map_err(failed)
}

/// Option of `tar` for an archive with these first bytes.
pub fn decompression(magic: &[u8]) -> Option<&'static str> {
    const KNOWN: [(&[u8], &str); 4] = [
        (&[0x1f, 0x8b], "--gzip"),
        (&[0xfd, b'7', b'z', b'X', b'Z', 0], "--xz"),
        (&[0x28, 0xb5, 0x2f, 0xfd], "--zstd"),
        (b"BZh", "--bzip2"),
    ];
    KNOWN
        .iter()
        .find(|(start, _)| magic.starts_with(start))
        .map(|(_, option)| *option)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{TestResult, container};

    fn text(files: &[GuestFile], path: &str) -> String {
        let file = files.iter().find(|file| file.path == path);
        file.map(|file| String::from_utf8_lossy(&file.content).into_owned())
            .unwrap_or_default()
    }

    #[test]
    fn every_style_describes_fixed_and_dynamic_addresses() -> TestResult {
        let container = container()?;
        let files = network_files(NetworkStyle::Ifupdown, &container);
        let interfaces = text(&files, "etc/network/interfaces");
        assert!(interfaces.contains("iface eth0 inet static\n\taddress 10.0.0.5/24\n"));
        assert!(interfaces.contains("\tgateway 10.0.0.1\n"));
        assert!(interfaces.contains("iface eth1 inet dhcp\n"));
        assert_eq!(text(&files, "etc/resolv.conf"), "nameserver 10.0.0.2\n");

        let files = network_files(NetworkStyle::Networkd, &container);
        assert!(text(&files, "etc/systemd/network/10-eth0.network").contains("DNS=10.0.0.2\n"));
        assert!(text(&files, "etc/systemd/network/10-eth1.network").contains("DHCP=yes\n"));

        let files = network_files(NetworkStyle::Netplan, &container);
        let netplan: Value = serde_json::from_str(&text(&files, "etc/netplan/60-whiter.yaml"))?;
        let at = |pointer: &str| netplan.pointer(pointer).cloned().unwrap_or_default();
        assert_eq!(at("/network/ethernets/eth0/addresses/0"), "10.0.0.5/24");
        assert_eq!(at("/network/ethernets/eth0/routes/0/via"), "10.0.0.1");
        assert_eq!(at("/network/ethernets/eth1/dhcp4"), true);

        let files = network_files(NetworkStyle::Host, &container);
        assert_eq!(files.len(), 1);
        Ok(())
    }

    #[test]
    fn styles_are_detected_from_directories() -> TestResult {
        let dir = tempfile::tempdir()?;
        assert_eq!(NetworkStyle::detect(dir.path()), NetworkStyle::Host);
        for (path, style) in [
            ("etc/systemd/network", NetworkStyle::Networkd),
            ("etc/network", NetworkStyle::Ifupdown),
            ("etc/netplan", NetworkStyle::Netplan),
        ] {
            std::fs::create_dir_all(dir.path().join(path))?;
            assert_eq!(NetworkStyle::detect(dir.path()), style);
        }
        Ok(())
    }

    #[test]
    fn archives_carry_modes_and_content() -> TestResult {
        let bytes = archive(&[
            GuestFile::new("root/.ssh/authorized_keys", 0o600, "key\n"),
            GuestFile::new("etc/hostname", 0o644, "a\n"),
        ])?;
        let mut archive = tar::Archive::new(bytes.as_slice());
        let mut seen = Vec::new();
        for entry in archive.entries()? {
            let entry = entry?;
            let path = entry.path()?.to_string_lossy().into_owned();
            seen.push((path, entry.header().mode()?, entry.size()));
        }
        assert_eq!(
            seen,
            [
                ("root/.ssh/authorized_keys".to_owned(), 0o600, 4),
                ("etc/hostname".to_owned(), 0o644, 2)
            ]
        );
        Ok(())
    }

    #[test]
    fn compression_is_told_from_the_content() {
        assert_eq!(decompression(&[0x1f, 0x8b, 8]), Some("--gzip"));
        assert_eq!(decompression(&[0x28, 0xb5, 0x2f, 0xfd]), Some("--zstd"));
        assert_eq!(decompression(b"./"), None);
        assert_eq!(decompression(&[]), None);
    }
}
