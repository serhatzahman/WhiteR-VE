//! The supported part of the Compose specification.
//!
//! A stack belongs to a project whose members are not administrators of the host. Everything
//! that would reach outside of the stack, such as host directories, devices, or privileged mode,
//! is refused, and so is anything unknown: silently ignoring a setting would run something other
//! than what the file describes.

mod raw;
mod values;

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value;
#[cfg(target_os = "linux")]
pub(crate) use values::FIRST_FREE_PORT;
use whiter_core::{CoreError, CoreResult};

use crate::image::ImageRef;
use crate::interpolate::interpolate;

const MAX_SERVICES: usize = 50;
/// Number of networks a stack can have.
pub const MAX_NETWORKS: u32 = 8;
/// Addresses of a network without its own, its gateway, and its broadcast address.
const MAX_SERVICES_PER_NETWORK: usize = 29;
const DEFAULT_NETWORK: &str = "default";

/// Checked content of a Compose file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stack {
    /// Every service comes after those it depends on.
    pub services: Vec<Service>,
    /// Networks in use, sorted by name.
    pub networks: Vec<Network>,
    pub volumes: BTreeSet<String>,
    /// Names of all external secrets that services use.
    pub secrets: BTreeSet<String>,
    /// Names of all shared folders of the host that services use.
    pub folders: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub name: String,
    /// Without a way to the outside.
    pub internal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    pub image: ImageRef,
    pub pull: PullPolicy,
    pub entrypoint: Option<Vec<String>>,
    pub command: Option<Vec<String>>,
    pub environment: BTreeMap<String, String>,
    pub user: Option<String>,
    pub working_dir: Option<String>,
    pub hostname: Option<String>,
    pub init: bool,
    pub read_only: bool,
    pub tty: bool,
    pub stdin_open: bool,
    pub stop_signal: Option<String>,
    pub stop_grace: Duration,
    pub restart: RestartPolicy,
    pub health: HealthCheck,
    pub depends_on: BTreeMap<String, Condition>,
    pub ports: Vec<Port>,
    pub mounts: Vec<Mount>,
    pub secrets: Vec<SecretFile>,
    pub labels: BTreeMap<String, String>,
    pub cap_add: Vec<String>,
    pub cap_drop: Vec<String>,
    pub extra_hosts: BTreeMap<String, IpAddr>,
    /// Other names of the service by network.
    pub networks: BTreeMap<String, BTreeSet<String>>,
    pub limits: ServiceLimits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PullPolicy {
    Always,
    #[default]
    Missing,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RestartPolicy {
    #[default]
    No,
    Always,
    OnFailure {
        /// `None` never gives up.
        retries: Option<u32>,
    },
}

/// When a service that depends on another one may start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    Started,
    Healthy,
    CompletedSuccessfully,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HealthCheck {
    /// Whatever the image defines.
    #[default]
    Image,
    Disabled,
    /// Missing settings come from the image.
    Custom(HealthOptions),
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HealthOptions {
    /// Command to run in the container.
    pub test: Option<Vec<String>>,
    pub interval: Option<Duration>,
    pub timeout: Option<Duration>,
    pub start_period: Option<Duration>,
    pub retries: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Protocol {
    Tcp,
    Udp,
}

impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }
}

/// Port of the host that leads to a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Port {
    /// `None` listens on all addresses.
    pub host_ip: Option<Ipv4Addr>,
    pub host: u16,
    pub container: u16,
    pub protocol: Protocol,
}

impl Port {
    /// Whether both cannot be published at the same time.
    pub fn conflicts_with(&self, other: &Self) -> bool {
        let shares_address = match (self.host_ip, other.host_ip) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        self.host == other.host && self.protocol == other.protocol && shares_address
    }
}

impl std::fmt::Display for Port {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(address) = self.host_ip {
            write!(f, "{address}:")?;
        }
        let protocol = self.protocol.as_str();
        write!(f, "{}:{}/{protocol}", self.host, self.container)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub source: MountSource,
    pub target: String,
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountSource {
    Volume(String),
    /// Shared folder of the host.
    Folder(String),
    /// Volume without a name, which belongs to this service and path.
    Unnamed,
    Memory {
        size_bytes: Option<u64>,
        mode: Option<u32>,
    },
}

/// Secret as a file in `/run/secrets`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretFile {
    pub secret: String,
    pub target: String,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

/// Limits below those of the whole stack.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServiceLimits {
    pub memory_bytes: Option<u64>,
    pub cpus: Option<String>,
    pub processes: Option<u32>,
    pub shared_memory_bytes: Option<u64>,
}

impl Stack {
    /// Reads a Compose file after replacing `${NAME}` with the value from `variables`.
    pub fn parse(compose: &str, variables: &BTreeMap<String, String>) -> CoreResult<Self> {
        let malformed = |err: serde_yaml_ng::Error| {
            CoreError::Validation(format!("the Compose file is not valid: {err}"))
        };
        let mut file: Value = serde_yaml_ng::from_str(compose).map_err(malformed)?;
        file.apply_merge().map_err(malformed)?;
        interpolate(&mut file, variables)?;
        remove_extensions(&mut file);
        let file: raw::File = serde_yaml_ng::from_value(file).map_err(malformed)?;
        file.check(variables)
    }

    pub fn ports(&self) -> impl Iterator<Item = &Port> {
        self.services.iter().flat_map(|service| &service.ports)
    }

    /// Checks what concerns more than one service and sorts them.
    fn new(
        services: Vec<Service>,
        networks: &BTreeMap<String, bool>,
        volumes: &BTreeSet<String>,
        secrets: &BTreeSet<String>,
    ) -> CoreResult<Self> {
        if services.is_empty() || services.len() > MAX_SERVICES {
            return invalid(format!("a stack needs 1 to {MAX_SERVICES} services"));
        }
        let mut members = BTreeMap::<&str, usize>::new();
        let mut ports: Vec<&Port> = Vec::new();
        for service in &services {
            let name = &service.name;
            for network in service.networks.keys() {
                if network != DEFAULT_NETWORK && !networks.contains_key(network) {
                    return invalid(format!("service {name}: network {network} is not defined"));
                }
                *members.entry(network).or_default() += 1;
            }
            for mount in &service.mounts {
                if let MountSource::Volume(volume) = &mount.source
                    && !volumes.contains(volume)
                {
                    return invalid(format!("service {name}: volume {volume} is not defined"));
                }
            }
            for file in &service.secrets {
                if !secrets.contains(&file.secret) {
                    let secret = &file.secret;
                    return invalid(format!("service {name}: secret {secret} is not defined"));
                }
            }
            for port in &service.ports {
                if ports.iter().any(|other| other.conflicts_with(port)) {
                    return invalid(format!("port {port} is published twice"));
                }
                ports.push(port);
            }
        }
        if members.len() > MAX_NETWORKS as usize {
            return invalid(format!("a stack can have at most {MAX_NETWORKS} networks"));
        }
        if members
            .values()
            .any(|count| *count > MAX_SERVICES_PER_NETWORK)
        {
            return invalid(format!(
                "a network can connect at most {MAX_SERVICES_PER_NETWORK} services"
            ));
        }
        let networks = members
            .keys()
            .map(|name| Network {
                name: (*name).to_owned(),
                internal: networks.get(*name).copied().unwrap_or(false),
            })
            .collect();
        let secrets = services
            .iter()
            .flat_map(|service| &service.secrets)
            .map(|file| file.secret.clone())
            .collect();
        let mounts = services.iter().flat_map(|service| &service.mounts);
        let folders = mounts
            .filter_map(|mount| match &mount.source {
                MountSource::Folder(name) => Some(name.clone()),
                _ => None,
            })
            .collect();
        Ok(Self {
            services: sort(services)?,
            networks,
            volumes: volumes.clone(),
            secrets,
            folders,
        })
    }
}

fn invalid<T>(reason: impl Into<String>) -> CoreResult<T> {
    Err(CoreError::Validation(reason.into()))
}

/// Removes `x-` entries, which the specification reserves for other tools.
fn remove_extensions(value: &mut Value) {
    match value {
        Value::Mapping(entries) => {
            entries.retain(|key, _| !key.as_str().is_some_and(|key| key.starts_with("x-")));
            entries
                .iter_mut()
                .for_each(|(_, item)| remove_extensions(item));
        }
        Value::Sequence(items) => items.iter_mut().for_each(remove_extensions),
        _ => {}
    }
}

/// Puts services after those they depend on.
fn sort(mut waiting: Vec<Service>) -> CoreResult<Vec<Service>> {
    let names: BTreeSet<String> = waiting.iter().map(|service| service.name.clone()).collect();
    for service in &waiting {
        for other in service.depends_on.keys() {
            if !names.contains(other) {
                let name = &service.name;
                return invalid(format!(
                    "service {name} depends on {other}, which is not defined"
                ));
            }
        }
    }
    let mut sorted: Vec<Service> = Vec::with_capacity(waiting.len());
    let mut done = BTreeSet::new();
    while !waiting.is_empty() {
        let (ready, blocked): (Vec<_>, Vec<_>) = waiting
            .into_iter()
            .partition(|service| service.depends_on.keys().all(|name| done.contains(name)));
        if ready.is_empty() {
            let names: Vec<&str> = blocked
                .iter()
                .map(|service| service.name.as_str())
                .collect();
            return invalid(format!(
                "services depend on each other in a circle: {}",
                names.join(", ")
            ));
        }
        done.extend(ready.iter().map(|service| service.name.clone()));
        sorted.extend(ready);
        waiting = blocked;
    }
    Ok(sorted)
}

#[cfg(test)]
mod tests;
