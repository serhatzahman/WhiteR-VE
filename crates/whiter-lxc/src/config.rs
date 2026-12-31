//! Configuration files for LXC.
//!
//! LXC reads one `key = value` pair per line. Every value is either generated here or has been
//! validated against an allowlist without line breaks.

use std::path::Path;

use whiter_core::{ContainerConfig, CoreError, CoreResult, Workload};
use whiter_storage::path_text;

use crate::guest::host_name;
use crate::usb::DeviceNode;

const DISTRIBUTION_CONFIG: &str = "/usr/share/lxc/config";
const CONSOLE_LOG_LIMIT: &str = "1MB";

/// Host side of a container.
#[derive(Debug, Clone, Copy)]
pub struct Host<'a> {
    pub root_fs: &'a Path,
    pub console_log: &'a Path,
    /// While this file exists the container must not start, not even by rebooting itself.
    pub isolation_marker: &'a Path,
    /// Relative to the root of the cgroup hierarchy.
    pub cgroup: &'a str,
    /// Host id of the container's root user, and how many ids follow.
    pub first_id: u32,
    pub id_count: u32,
    /// Name of the host side of a network card.
    pub port_name: fn(u32, &str) -> String,
    /// Largest packet of a bridge, if it is not the usual one.
    pub mtu: fn(&str) -> Option<u16>,
    /// Whether fixed addresses are set from outside, because the container cannot do it.
    pub sets_addresses: bool,
    /// Device files of the host that appear in the container.
    pub devices: &'a [DeviceNode],
}

/// Paths end up in a hook, which LXC runs through a shell.
pub fn validate_path(path: &Path) -> CoreResult<&str> {
    let text = path_text(path)?;
    let is_plain = text.starts_with('/')
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-'));
    if is_plain {
        return Ok(text);
    }
    Err(CoreError::Validation(format!(
        "{} must be an absolute path of letters, digits, '.', '_' and '-'",
        path.display()
    )))
}

pub fn lxc_config(
    workload: &Workload,
    container: &ContainerConfig,
    host: &Host<'_>,
) -> CoreResult<String> {
    let mut lines = Vec::new();
    let mut set = |key: &str, value: &str| lines.push(format!("{key} = {value}"));
    set("lxc.include", &format!("{DISTRIBUTION_CONFIG}/common.conf"));
    set("lxc.include", &format!("{DISTRIBUTION_CONFIG}/userns.conf"));
    if container.nesting {
        set(
            "lxc.include",
            &format!("{DISTRIBUTION_CONFIG}/nesting.conf"),
        );
    }
    set("lxc.arch", "linux64");
    set("lxc.uts.name", &host_name(&workload.name));
    for kind in ["u", "g"] {
        let map = format!("{kind} 0 {} {}", host.first_id, host.id_count);
        set("lxc.idmap", &map);
    }
    set(
        "lxc.rootfs.path",
        &format!("dir:{}", validate_path(host.root_fs)?),
    );
    set("lxc.apparmor.profile", "generated");
    let nesting = if container.nesting { "1" } else { "0" };
    set("lxc.apparmor.allow_nesting", nesting);
    // Otherwise arguments would be added to the command.
    set("lxc.hook.version", "1");
    set(
        "lxc.hook.pre-start",
        &format!("test ! -e {}", validate_path(host.isolation_marker)?),
    );
    // The limits are on the parent of these groups, out of reach for the container.
    for (key, group) in [
        ("lxc.cgroup.dir.container", "guest"),
        ("lxc.cgroup.dir.monitor", "monitor"),
    ] {
        set(key, &format!("{}/{group}", host.cgroup));
    }
    set("lxc.cgroup.dir.container.inner", "ns");
    set("lxc.console.logfile", validate_path(host.console_log)?);
    set("lxc.console.size", CONSOLE_LOG_LIMIT);
    if container.tun {
        // No device rules: a single one would forbid everything else, and containers without
        // privileges cannot create device nodes anyway.
        set(
            "lxc.mount.entry",
            "/dev/net/tun dev/net/tun none bind,create=file 0 0",
        );
    }
    for node in host.devices {
        // Like the tunnel device, without device rules.
        let entry = format!(
            "{} {} none bind,create=file 0 0",
            validate_path(&node.host)?,
            node.inside
        );
        set("lxc.mount.entry", &entry);
    }
    for (index, nic) in container.nics.iter().enumerate() {
        let mut set = |key: &str, value: &str| set(&format!("lxc.net.{index}.{key}"), value);
        set("type", "veth");
        set("link", &nic.bridge);
        set("flags", "up");
        set("name", &format!("eth{index}"));
        set("hwaddr", &nic.mac);
        set("veth.pair", &(host.port_name)(workload.vmid, &nic.id));
        if let Some(mtu) = (host.mtu)(&nic.bridge) {
            set("mtu", &mtu.to_string());
        }
        if let Some(vlan) = nic.vlan {
            set("veth.vlan.id", &vlan.to_string());
        }
        if let Some(address) = nic.address.as_ref().filter(|_| host.sets_addresses) {
            let family = if address.address.is_ipv4() {
                "ipv4"
            } else {
                "ipv6"
            };
            set(
                &format!("{family}.address"),
                &format!("{}/{}", address.address, address.prefix_len),
            );
            if let Some(gateway) = address.gateway {
                set(&format!("{family}.gateway"), &gateway.to_string());
            }
        }
    }
    lines.push(String::new());
    Ok(lines.join("\n"))
}

#[cfg(test)]
pub(crate) mod tests {
    use uuid::Uuid;
    use whiter_core::{
        ContainerNic, MemorySpec, MemoryUnit, RootDisk, StaticNetwork, WorkloadKind, WorkloadStatus,
    };

    use super::*;

    pub(crate) type TestResult = Result<(), Box<dyn std::error::Error>>;

    pub(crate) fn container() -> Result<ContainerConfig, std::net::AddrParseError> {
        Ok(ContainerConfig {
            template: "alpine.tar.xz".to_owned(),
            disk: RootDisk {
                size_gib: 4,
                pool: "local".to_owned(),
                encrypted: false,
            },
            nics: vec![
                ContainerNic {
                    id: "net0".to_owned(),
                    mac: "02:00:00:00:00:01".to_owned(),
                    bridge: "vmbr0".to_owned(),
                    vlan: Some(20),
                    address: Some(StaticNetwork {
                        address: "10.0.0.5".parse()?,
                        prefix_len: 24,
                        gateway: Some("10.0.0.1".parse()?),
                        nameservers: vec!["10.0.0.2".parse()?],
                    }),
                },
                ContainerNic {
                    id: "net1".to_owned(),
                    mac: "02:00:00:00:00:02".to_owned(),
                    bridge: "vmbr1".to_owned(),
                    vlan: None,
                    address: None,
                },
            ],
            nesting: false,
            tun: false,
            usb_devices: Vec::new(),
        })
    }

    pub(crate) fn workload(container: ContainerConfig) -> Workload {
        Workload {
            id: Uuid::nil(),
            vmid: 200,
            project_id: "p".to_owned(),
            name: "Web_1.a".to_owned(),
            kind: WorkloadKind::LxcCt,
            status: WorkloadStatus::Stopped,
            node: "n".to_owned(),
            vcpus: 1,
            memory: MemorySpec {
                value: 256,
                unit: MemoryUnit::Mb,
            },
            ip_address: None,
            tailscale_dns: None,
            shielded_vtpm: false,
            vm: None,
            container: Some(container),
            stack: None,
            network_policy: Default::default(),
            cpu_control: Default::default(),
            migration: None,
            labels: Default::default(),
            revision: 0,
        }
    }

    fn render(container: ContainerConfig, sets_addresses: bool) -> CoreResult<String> {
        let host = Host {
            root_fs: Path::new("/run/whiter/disk"),
            console_log: Path::new("/var/lib/whiter/console.log"),
            isolation_marker: Path::new("/var/lib/whiter/isolated"),
            cgroup: "whiter/200",
            first_id: 1_000_000_000,
            id_count: 65_536,
            port_name: |vmid, nic| format!("wt{vmid}-{nic}"),
            mtu: |bridge| (bridge == "vmbr0").then_some(1450),
            sets_addresses,
            devices: &[DeviceNode {
                host: "/dev/whiter/200-a/ttyUSB0".into(),
                inside: "dev/ttyUSB0".to_owned(),
            }],
        };
        let workload = workload(container.clone());
        lxc_config(&workload, &container, &host)
    }

    #[test]
    fn containers_are_always_unprivileged_and_confined() -> TestResult {
        let text = render(container()?, false)?;
        for line in [
            "lxc.uts.name = web-1-a",
            "lxc.idmap = u 0 1000000000 65536",
            "lxc.idmap = g 0 1000000000 65536",
            "lxc.apparmor.profile = generated",
            "lxc.apparmor.allow_nesting = 0",
            "lxc.net.0.link = vmbr0",
            "lxc.net.0.mtu = 1450",
            "lxc.net.0.veth.vlan.id = 20",
            "lxc.net.1.name = eth1",
            "lxc.mount.entry = /dev/whiter/200-a/ttyUSB0 dev/ttyUSB0 none bind,create=file 0 0",
        ] {
            assert!(text.lines().any(|l| l == line), "{line} in {text}");
        }
        assert!(!text.contains("ipv4"), "{text}");
        assert!(!text.contains("nesting.conf"), "{text}");
        assert!(!text.contains("tun"), "{text}");
        Ok(())
    }

    #[test]
    fn optional_features_have_to_be_asked_for() -> TestResult {
        let config = ContainerConfig {
            nesting: true,
            tun: true,
            ..container()?
        };
        let text = render(config, true)?;
        for line in [
            "lxc.include = /usr/share/lxc/config/nesting.conf",
            "lxc.apparmor.allow_nesting = 1",
            "lxc.mount.entry = /dev/net/tun dev/net/tun none bind,create=file 0 0",
            "lxc.net.0.ipv4.address = 10.0.0.5/24",
            "lxc.net.0.ipv4.gateway = 10.0.0.1",
        ] {
            assert!(text.lines().any(|l| l == line), "{line} in {text}");
        }
        assert!(!text.contains("lxc.net.1.ipv4"), "{text}");
        Ok(())
    }

    #[test]
    fn paths_must_be_harmless_for_a_shell() {
        assert!(validate_path(Path::new("/var/lib/whiter-ve/a_1.b")).is_ok());
        for bad in ["relative", "/a b", "/a;b", "/a\nb", "/$(x)"] {
            assert!(validate_path(Path::new(bad)).is_err(), "{bad}");
        }
    }
}
