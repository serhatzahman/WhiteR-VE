//! Command line of `podman create`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::net::Ipv4Addr;
use std::path::PathBuf;

use sha2::{Digest, Sha256};
use whiter_core::{CoreError, CoreResult};

use crate::compose::{Mount, MountSource, Network, Service};

/// Label with a digest of everything a container was created from.
pub(crate) const DIGEST_LABEL: &str = "whiter.digest";
/// Containers with this prefix run or have run, those with the other one replace them.
#[cfg(target_os = "linux")]
pub(crate) const CURRENT: &str = "s-";
pub(crate) const NEXT: &str = "n-";
/// Name in `apparmor.profile`.
pub(crate) const APPARMOR_PROFILE: &str = "whiter-stack";
const LOG_LIMIT: &str = "10mb";
/// Addresses of one network, of which every stack has [`crate::compose::MAX_NETWORKS`].
const NETWORK_SIZE: u32 = 32;
const STACK_SIZE: u32 = 256;

/// Network of Podman for a network of a Compose file.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct BridgeNetwork {
    pub(crate) name: String,
    pub(crate) interface: String,
    pub(crate) subnet: String,
    pub(crate) internal: bool,
}

/// Firewall rules and the settings of the name server are shared by the whole host, and only told
/// apart by the name of the network.
fn network_name(vmid: u32, name: &str) -> String {
    format!("c{vmid}-{name}")
}

impl BridgeNetwork {
    /// Bridge on the host for a network of a stack.
    pub(crate) fn interface(vmid: u32, index: u32) -> String {
        format!("wt{vmid:x}s{index}")
    }

    /// Every stack has its own part of the address range, because its instance of Podman does
    /// not know the networks of the others.
    pub(crate) fn plan(vmid: u32, slot: u32, range: Ipv4Addr, networks: &[Network]) -> Vec<Self> {
        networks
            .iter()
            .zip(0..)
            .map(|(network, index)| {
                let offset = slot * STACK_SIZE + index * NETWORK_SIZE;
                let address = Ipv4Addr::from(u32::from(range) + offset);
                Self {
                    name: network_name(vmid, &network.name),
                    interface: Self::interface(vmid, index),
                    subnet: format!("{address}/27"),
                    internal: network.internal,
                }
            })
            .collect()
    }
}

/// What a container needs besides the settings of its service.
pub(crate) struct Placement<'a> {
    pub(crate) vmid: u32,
    pub(crate) first_id: u32,
    pub(crate) id_count: u32,
    pub(crate) cgroup: &'a str,
    pub(crate) log_file: &'a str,
    pub(crate) env_file: &'a str,
    pub(crate) image_id: &'a str,
    /// Paths the image wants to keep.
    pub(crate) image_volumes: &'a BTreeSet<String>,
    /// Names in the storage of Podman by secret, which change with the content.
    pub(crate) secrets: &'a BTreeMap<String, String>,
    pub(crate) networks: &'a [BridgeNetwork],
    /// Paths of shared folders by name.
    pub(crate) folders: &'a BTreeMap<String, PathBuf>,
    /// Whether the host has the AppArmor profile [`APPARMOR_PROFILE`].
    pub(crate) has_apparmor: bool,
}

/// `NAME=value` lines, which Podman takes literally.
pub(crate) fn env_file(service: &Service) -> String {
    let mut file = String::new();
    for (name, value) in &service.environment {
        // Writing to a string cannot fail.
        let _ = writeln!(file, "{name}={value}");
    }
    file
}

fn hex_digest(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update(part.len().to_le_bytes());
        digest.update(part);
    }
    hex::encode(digest.finalize())
}

/// Name for a secret in the storage of Podman, so that new content gets a new name.
pub(crate) fn secret_name(name: &str, content: &str) -> String {
    let digest = hex_digest(&[content]);
    format!("{name}.{}", digest.get(..24).unwrap_or(&digest))
}

/// Volume for a path without a name. It outlives the container, unlike with plain Podman.
fn unnamed_volume(service: &str, path: &str) -> String {
    let digest = hex_digest(&[path.trim_end_matches('/')]);
    format!("u-{service}-{}", digest.get(..16).unwrap_or(&digest))
}

/// Arguments that create the container of a service.
pub(crate) fn create_arguments(
    service: &Service,
    placement: &Placement<'_>,
) -> CoreResult<Vec<String>> {
    let name = &service.name;
    let ids = format!("0:{}:{}", placement.first_id, placement.id_count);
    let mut args: Vec<String> = [
        "create",
        "--pull=never",
        "--restart=no",
        "--http-proxy=false",
        "--sdnotify=ignore",
        "--security-opt=no-new-privileges",
        // Its network is its own, and programs without rights often want to listen on port 80.
        "--sysctl=net.ipv4.ip_unprivileged_port_start=0",
        "--log-driver=k8s-file",
        // WhiteR VE checks the health itself, and keeps volumes of images.
        "--no-healthcheck",
        "--image-volume=ignore",
    ]
    .map(str::to_owned)
    .into();
    let mut option = |name: &str, value: &str| args.push(format!("--{name}={value}"));
    option("name", &format!("{NEXT}{name}"));
    option("uidmap", &ids);
    option("gidmap", &ids);
    option("cgroup-parent", &format!("/{}", placement.cgroup));
    option("log-opt", &format!("path={}", placement.log_file));
    option("log-opt", &format!("max-size={LOG_LIMIT}"));
    option("env-file", placement.env_file);
    option("stop-timeout", &service.stop_grace.as_secs().to_string());

    if placement.has_apparmor {
        option("security-opt", &format!("apparmor={APPARMOR_PROFILE}"));
    }

    if service.networks.is_empty() {
        option("network", "none");
    }
    for (network, aliases) in &service.networks {
        let aliases: Vec<String> = aliases
            .iter()
            .map(|alias| format!("alias={alias}"))
            .collect();
        let network = network_name(placement.vmid, network);
        option("network", &format!("{network}:{}", aliases.join(",")));
    }
    for port in &service.ports {
        option("publish", &port.to_string());
    }
    for (host, address) in &service.extra_hosts {
        option("add-host", &format!("{host}:{address}"));
    }
    if let Some(hostname) = &service.hostname {
        option("hostname", hostname);
    }

    for mount in &service.mounts {
        if let MountSource::Folder(folder) = &mount.source {
            let path = placement.folders.get(folder).and_then(|path| path.to_str());
            let path = path.ok_or_else(|| {
                CoreError::Validation(format!("there is no shared folder {folder}"))
            })?;
            let access = if mount.read_only { "ro" } else { "rw" };
            // Nothing in it can gain rights on the host.
            let options = format!("{access},nosuid,nodev,rprivate");
            option("volume", &format!("{path}:{}:{options}", mount.target));
        }
        mount_option(name, mount, &mut option);
    }
    let is_mounted = |path: &str| {
        let path = path.trim_end_matches('/');
        let mut mounts = service.mounts.iter();
        mounts.any(|mount| mount.target.trim_end_matches('/') == path)
    };
    for path in placement
        .image_volumes
        .iter()
        .filter(|path| !is_mounted(path))
    {
        if path.contains([':', ',']) || !path.starts_with('/') {
            return Err(CoreError::Validation(format!(
                "service {name}: the image has a volume at the unusable path '{path}'"
            )));
        }
        option("volume", &format!("{}:{path}", unnamed_volume(name, path)));
    }
    for file in &service.secrets {
        let source = placement.secrets.get(&file.secret).ok_or_else(|| {
            CoreError::Validation(format!("the secret {} has no value", file.secret))
        })?;
        let (target, uid, gid, mode) = (&file.target, file.uid, file.gid, file.mode);
        let options = format!("target={target},uid={uid},gid={gid},mode={mode:04o}");
        option("secret", &format!("{source},type=mount,{options}"));
    }

    if let Some(entrypoint) = &service.entrypoint {
        let entrypoint = if entrypoint.is_empty() {
            String::new()
        } else {
            serde_json::to_string(entrypoint)
                .map_err(|err| CoreError::Validation(format!("service {name}: {err}")))?
        };
        option("entrypoint", &entrypoint);
    }
    let texts = [
        ("user", &service.user),
        ("workdir", &service.working_dir),
        ("stop-signal", &service.stop_signal),
        ("cpus", &service.limits.cpus),
    ];
    for (name, value) in texts {
        if let Some(value) = value {
            option(name, value);
        }
    }
    let limits = &service.limits;
    if let Some(bytes) = limits.memory_bytes {
        option("memory", &format!("{bytes}b"));
        option("memory-swap", &format!("{bytes}b"));
    }
    if let Some(bytes) = limits.shared_memory_bytes {
        option("shm-size", &format!("{bytes}b"));
    }
    // Without a limit of its own, the one of the stack applies.
    let processes = limits
        .processes
        .map_or("-1".to_owned(), |count| count.to_string());
    option("pids-limit", &processes);
    for (key, value) in &service.labels {
        option("label", &format!("{key}={value}"));
    }
    for capability in &service.cap_drop {
        option("cap-drop", capability);
    }
    for capability in &service.cap_add {
        option("cap-add", capability);
    }
    let flags = [
        ("init", service.init),
        ("read-only", service.read_only),
        ("tty", service.tty),
        ("interactive", service.stdin_open),
    ];
    for (name, _) in flags.iter().filter(|(_, is_set)| *is_set) {
        option(name, "true");
    }
    // Docker does not add writable directories to a read-only container by itself.
    option("read-only-tmpfs", "false");

    let environment = env_file(service);
    let networks = serde_json::to_string(placement.networks)
        .map_err(|err| CoreError::Validation(format!("service {name}: {err}")))?;
    let mut parts: Vec<&str> = args.iter().map(String::as_str).collect();
    parts.extend([placement.image_id, &environment, &networks]);
    parts.extend(service.command.iter().flatten().map(String::as_str));
    let digest = hex_digest(&parts);
    args.push(format!("--label={DIGEST_LABEL}={digest}"));
    args.push(placement.image_id.to_owned());
    args.extend(service.command.iter().flatten().cloned());
    Ok(args)
}

/// The digest among the arguments of [`create_arguments`].
pub(crate) fn digest(args: &[String]) -> Option<&str> {
    let prefix = format!("--label={DIGEST_LABEL}=");
    args.iter().find_map(|arg| arg.strip_prefix(&prefix))
}

fn mount_option(service: &str, mount: &Mount, option: &mut impl FnMut(&str, &str)) {
    let target = &mount.target;
    let access = if mount.read_only { "ro" } else { "rw" };
    match &mount.source {
        MountSource::Volume(name) => option("volume", &format!("v-{name}:{target}:{access}")),
        MountSource::Unnamed => {
            let name = unnamed_volume(service, target);
            option("volume", &format!("{name}:{target}:{access}"));
        }
        MountSource::Folder(_) => {}
        MountSource::Memory { size_bytes, mode } => {
            let mut options = access.to_owned();
            if let Some(size) = size_bytes {
                let _ = write!(options, ",size={size}");
            }
            if let Some(mode) = mode {
                let _ = write!(options, ",mode={mode:04o}");
            }
            option("tmpfs", &format!("{target}:{options}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compose::Stack;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const FILE: &str = r#"
services:
  web:
    image: nginx
    entrypoint: [run, "a b"]
    command: [--flag, "x y"]
    ports: ["8080:80"]
    environment: {A: "1 # '2'"}
    networks: {front: , back: {aliases: [proxy]}}
    volumes: ["data:/data:ro", /cache/, {type: tmpfs, target: /t, tmpfs: {size: 1k, mode: 0o700}}]
    secrets: [{source: key, mode: 0o400}]
    mem_limit: 64m
    read_only: true
  lonely: {image: nginx, networks: [], entrypoint: []}
volumes: {data: }
networks: {front: , back: {internal: true}}
secrets: {key: {external: true}}
"#;

    fn arguments(file: &str, service: &str, image: &str) -> CoreResult<Vec<String>> {
        let stack = Stack::parse(file, &BTreeMap::new())?;
        let networks = BridgeNetwork::plan(300, 257, Ipv4Addr::new(10, 128, 0, 0), &stack.networks);
        let volumes = ["/cache", "/data", "/var/lib/x"].map(str::to_owned).into();
        let secrets = BTreeMap::from([("key".to_owned(), "key.123".to_owned())]);
        let folders = BTreeMap::from([("films".to_owned(), PathBuf::from("/mnt/films"))]);
        let placement = Placement {
            vmid: 300,
            first_id: 5,
            id_count: 65536,
            cgroup: "whiter/300",
            log_file: "/state/web.log",
            env_file: "/run/env",
            image_id: image,
            image_volumes: &volumes,
            secrets: &secrets,
            folders: &folders,
            networks: &networks,
            has_apparmor: true,
        };
        let mut services = stack.services.iter();
        let service = services
            .find(|candidate| candidate.name == service)
            .ok_or_else(|| CoreError::NotFound(service.to_owned()))?;
        create_arguments(service, &placement)
    }

    #[test]
    fn settings_become_separate_arguments() -> TestResult {
        let args = arguments(FILE, "web", "abc")?;
        for expected in [
            "--name=n-web",
            "--uidmap=0:5:65536",
            "--cgroup-parent=/whiter/300",
            "--security-opt=no-new-privileges",
            "--sysctl=net.ipv4.ip_unprivileged_port_start=0",
            "--security-opt=apparmor=whiter-stack",
            "--network=c300-back:alias=proxy,alias=web",
            "--network=c300-front:alias=web",
            "--publish=8080:80/tcp",
            "--volume=v-data:/data:ro",
            "--tmpfs=/t:rw,size=1024,mode=0700",
            "--secret=key.123,type=mount,target=key,uid=0,gid=0,mode=0400",
            "--entrypoint=[\"run\",\"a b\"]",
            "--memory=67108864b",
            "--read-only=true",
        ] {
            assert!(
                args.iter().any(|arg| arg == expected),
                "{expected}: {args:?}"
            );
        }
        // One for the setting, and one for what the image wants besides.
        let volumes = args.iter().filter(|arg| arg.starts_with("--volume=u-web-"));
        assert_eq!(volumes.count(), 2, "{args:?}");
        assert!(args.ends_with(&["abc", "--flag", "x y"].map(str::to_owned)));
        // Values are not for everybody who can list processes.
        assert!(!args.iter().any(|arg| arg.contains("1 # '2'")));

        let lonely = arguments(FILE, "lonely", "abc")?;
        assert!(lonely.contains(&"--network=none".to_owned()));
        assert!(lonely.contains(&"--entrypoint=".to_owned()));
        Ok(())
    }

    #[test]
    fn the_digest_covers_everything() -> TestResult {
        let digest_of = |file: &str, image: &str| -> CoreResult<Option<String>> {
            Ok(digest(&arguments(file, "web", image)?).map(str::to_owned))
        };
        let original = digest_of(FILE, "abc")?;
        assert!(original.is_some());
        assert_eq!(original, digest_of(FILE, "abc")?);
        assert_ne!(original, digest_of(FILE, "abd")?);
        for (old, new) in [
            ("1 # '2'", "1"),
            ("x y", "x"),
            ("internal: true", "internal: false"),
            ("64m", "65m"),
        ] {
            assert_ne!(
                original,
                digest_of(&FILE.replace(old, new), "abc")?,
                "{old}"
            );
        }
        assert_ne!(secret_name("a", "1"), secret_name("a", "2"));
        Ok(())
    }

    #[test]
    fn stacks_have_separate_networks() {
        let networks = ["a", "b"].map(|name| Network {
            name: name.to_owned(),
            internal: false,
        });
        let range = Ipv4Addr::new(10, 128, 0, 0);
        let subnets = |slot| {
            let plan = BridgeNetwork::plan(u32::MAX, slot, range, &networks);
            assert!(plan.iter().all(|network| network.interface.len() <= 15));
            plan.into_iter()
                .map(|network| network.subnet)
                .collect::<Vec<_>>()
        };
        assert_eq!(subnets(0), ["10.128.0.0/27", "10.128.0.32/27"]);
        assert_eq!(subnets(4095), ["10.143.255.0/27", "10.143.255.32/27"]);
    }
}
