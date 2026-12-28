//! Compose files as they are written, with their many alternative notations.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::time::Duration;

use serde::Deserialize;
use serde_yaml_ng::Value;
use whiter_core::{
    CoreError, CoreResult, validate_secret_name, validate_share_name, validate_variable_name,
};

use super::values::{bytes, duration, new_port, port, words};
use super::{
    Condition, DEFAULT_NETWORK, HealthCheck, HealthOptions, Mount, MountSource, Port, PullPolicy,
    RestartPolicy, SecretFile, Service, ServiceLimits, Stack, invalid,
};
use crate::image::ImageRef;

const DEFAULT_STOP_GRACE: Duration = Duration::from_secs(10);
const MAX_STOP_GRACE: Duration = Duration::from_secs(600);
/// What Docker grants by default, and some that only affect the container itself.
const CAPABILITIES: [&str; 18] = [
    "AUDIT_WRITE",
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "FSETID",
    "IPC_LOCK",
    "KILL",
    "MKNOD",
    "NET_ADMIN",
    "NET_BIND_SERVICE",
    "NET_RAW",
    "SETFCAP",
    "SETGID",
    "SETPCAP",
    "SETUID",
    "SYS_CHROOT",
    "SYS_NICE",
    "SYS_RESOURCE",
];
/// Common settings that are refused, with the reason.
const REFUSED: [(&str, &str); 19] = [
    (
        "build",
        "images have to be built elsewhere and pushed to a registry",
    ),
    ("cgroup", "it would show the control groups of the host"),
    ("cgroup_parent", "it would escape the limits of the stack"),
    ("configs", "use secrets or a volume instead"),
    (
        "device_cgroup_rules",
        "host devices are out of reach for stacks",
    ),
    ("devices", "host devices are out of reach for stacks"),
    (
        "env_file",
        "use 'environment' and the variables of the stack",
    ),
    ("extends", "every service has to be complete"),
    ("gpus", "host devices are out of reach for stacks"),
    (
        "ipc",
        "it would share memory with the host or other containers",
    ),
    ("links", "services reach each other by name anyway"),
    ("logging", "logs are always kept by the host"),
    ("network_mode", "use 'networks'"),
    (
        "pid",
        "it would show the processes of the host or other containers",
    ),
    ("profiles", "leave out services that should not run"),
    ("sysctls", "kernel settings are up to the host"),
    ("userns_mode", "every stack has its own user ids"),
    ("uts", "it would change the name of the host"),
    ("volumes_from", "use named volumes"),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct File {
    #[serde(rename = "version")]
    _version: Option<Value>,
    #[serde(rename = "name")]
    _name: Option<Value>,
    #[serde(default)]
    services: BTreeMap<String, Value>,
    volumes: Option<BTreeMap<String, Option<RawVolume>>>,
    networks: Option<BTreeMap<String, Option<RawNetwork>>>,
    secrets: Option<BTreeMap<String, RawSecret>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawVolume {
    driver: Option<String>,
    #[serde(default)]
    external: bool,
    #[serde(rename = "labels")]
    _labels: Option<Value>,
    /// Name of the shared folder of the host behind an external one.
    name: Option<Scalar>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNetwork {
    driver: Option<String>,
    #[serde(default)]
    external: bool,
    #[serde(default)]
    internal: bool,
    #[serde(rename = "labels")]
    _labels: Option<Value>,
    #[serde(rename = "name")]
    _name: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSecret {
    #[serde(default)]
    external: bool,
}

/// Number or text, because variables always produce text.
#[derive(Deserialize)]
#[serde(untagged)]
enum Scalar {
    Bool(bool),
    Integer(i64),
    Float(f64),
    Text(String),
}

impl Scalar {
    fn into_text(self) -> String {
        match self {
            Self::Bool(value) => value.to_string(),
            Self::Integer(value) => value.to_string(),
            Self::Float(value) => value.to_string(),
            Self::Text(value) => value,
        }
    }

    fn into_bool(self) -> CoreResult<bool> {
        match self.into_text().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => invalid(format!("'{other}' is neither true nor false")),
        }
    }

    fn into_number(self) -> CoreResult<u32> {
        let text = self.into_text();
        text.parse()
            .or_else(|_| invalid(format!("'{text}' is not a number in range")))
    }

    /// Permissions. YAML has already read `0o440` as a number, but not `0440`.
    fn into_mode(self) -> CoreResult<u32> {
        let mode = match self {
            Self::Integer(value) => u32::try_from(value).ok(),
            other => u32::from_str_radix(&other.into_text(), 8).ok(),
        };
        match mode {
            Some(mode) if mode <= 0o7777 => Ok(mode),
            _ => invalid("permissions must be written like 0440"),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Command {
    Line(String),
    Words(Vec<Scalar>),
}

impl Command {
    fn into_words(self) -> CoreResult<Vec<String>> {
        match self {
            Self::Line(line) => words(&line),
            Self::Words(words) => Ok(words.into_iter().map(Scalar::into_text).collect()),
        }
    }
}

/// `[NAME=value]` or `{NAME: value}`
#[derive(Deserialize)]
#[serde(untagged)]
enum Pairs {
    Map(BTreeMap<String, Option<Scalar>>),
    List(Vec<String>),
}

impl Pairs {
    fn into_map(self, separators: &[char]) -> BTreeMap<String, Option<String>> {
        match self {
            Self::Map(map) => map
                .into_iter()
                .map(|(name, value)| (name, value.map(Scalar::into_text)))
                .collect(),
            Self::List(list) => list
                .into_iter()
                .map(|entry| match entry.split_once(separators) {
                    Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
                    None => (entry, None),
                })
                .collect(),
        }
    }
}

/// `[name]` or `{name: settings}`
#[derive(Deserialize)]
#[serde(untagged)]
enum Names<T> {
    List(Vec<String>),
    Map(BTreeMap<String, Option<T>>),
}

impl<T> Names<T> {
    fn into_map(self) -> BTreeMap<String, Option<T>> {
        match self {
            Self::List(names) => names.into_iter().map(|name| (name, None)).collect(),
            Self::Map(map) => map,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(item) => vec![item],
            Self::Many(items) => items,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ShortOr<T> {
    Short(Scalar),
    Long(T),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDependency {
    condition: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAttachment {
    #[serde(default)]
    aliases: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPort {
    target: Scalar,
    published: Option<Scalar>,
    host_ip: Option<String>,
    protocol: Option<String>,
    #[serde(rename = "mode")]
    _mode: Option<String>,
    #[serde(rename = "name")]
    _name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMount {
    #[serde(rename = "type")]
    kind: String,
    source: Option<String>,
    target: String,
    read_only: Option<Scalar>,
    tmpfs: Option<RawMemory>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMemory {
    size: Option<Scalar>,
    mode: Option<Scalar>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSecretFile {
    source: String,
    target: Option<String>,
    uid: Option<Scalar>,
    gid: Option<Scalar>,
    mode: Option<Scalar>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHealth {
    test: Option<Command>,
    interval: Option<String>,
    timeout: Option<String>,
    start_period: Option<String>,
    retries: Option<Scalar>,
    disable: Option<Scalar>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawDeploy {
    replicas: Option<Scalar>,
    resources: Option<RawResources>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawResources {
    limits: Option<RawLimits>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawLimits {
    cpus: Option<Scalar>,
    memory: Option<Scalar>,
    pids: Option<Scalar>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawService {
    image: Option<String>,
    pull_policy: Option<String>,
    container_name: Option<String>,
    entrypoint: Option<Command>,
    command: Option<Command>,
    environment: Option<Pairs>,
    user: Option<Scalar>,
    working_dir: Option<String>,
    hostname: Option<String>,
    init: Option<Scalar>,
    read_only: Option<Scalar>,
    tty: Option<Scalar>,
    stdin_open: Option<Scalar>,
    privileged: Option<Scalar>,
    security_opt: Option<Vec<String>>,
    stop_signal: Option<String>,
    stop_grace_period: Option<String>,
    restart: Option<Scalar>,
    healthcheck: Option<RawHealth>,
    depends_on: Option<Names<RawDependency>>,
    ports: Option<Vec<ShortOr<RawPort>>>,
    /// Only documentation: services of a network reach all ports of each other.
    #[serde(rename = "expose")]
    _expose: Option<Value>,
    volumes: Option<Vec<ShortOr<RawMount>>>,
    tmpfs: Option<OneOrMany>,
    secrets: Option<Vec<ShortOr<RawSecretFile>>>,
    labels: Option<Pairs>,
    cap_add: Option<Vec<String>>,
    cap_drop: Option<Vec<String>>,
    extra_hosts: Option<Pairs>,
    networks: Option<Names<RawAttachment>>,
    mem_limit: Option<Scalar>,
    cpus: Option<Scalar>,
    pids_limit: Option<Scalar>,
    shm_size: Option<Scalar>,
    deploy: Option<RawDeploy>,
}

impl File {
    pub(super) fn check(self, variables: &BTreeMap<String, String>) -> CoreResult<Stack> {
        let mut volumes = BTreeSet::new();
        let mut folders = BTreeMap::new();
        for (name, volume) in self.volumes.unwrap_or_default() {
            check_name("volume", &name)?;
            match volume {
                Some(volume) if volume.external => {
                    let folder = volume.name.map(Scalar::into_text);
                    let folder = folder.unwrap_or_else(|| name.clone());
                    validate_share_name(&folder)?;
                    folders.insert(name, folder);
                }
                Some(volume) => {
                    check_driver("volume", &name, volume.driver, false, "local")?;
                    volumes.insert(name);
                }
                None => {
                    volumes.insert(name);
                }
            }
        }
        let mut networks = BTreeMap::new();
        for (name, network) in self.networks.unwrap_or_default() {
            check_name("network", &name)?;
            let mut internal = false;
            if let Some(network) = network {
                check_driver("network", &name, network.driver, network.external, "bridge")?;
                internal = network.internal;
            }
            networks.insert(name, internal);
        }
        let mut secrets = BTreeSet::new();
        for (name, secret) in self.secrets.unwrap_or_default() {
            validate_secret_name(&name)?;
            if !secret.external {
                return invalid(format!(
                    "secret {name} must be 'external: true' and come from the vault"
                ));
            }
            secrets.insert(name);
        }
        let mut services = self
            .services
            .into_iter()
            .map(|(name, service)| {
                check_name("service", &name)?;
                read_service(&name, service, variables).map_err(|err| match err {
                    CoreError::Validation(reason) => {
                        CoreError::Validation(format!("service {name}: {reason}"))
                    }
                    other => other,
                })
            })
            .collect::<CoreResult<Vec<_>>>()?;
        for mount in services.iter_mut().flat_map(|service| &mut service.mounts) {
            if let MountSource::Volume(name) = &mount.source
                && let Some(folder) = folders.get(name)
            {
                mount.source = MountSource::Folder(folder.clone());
            }
        }
        Stack::new(services, &networks, &volumes, &secrets)
    }
}

fn check_driver(
    kind: &str,
    name: &str,
    driver: Option<String>,
    external: bool,
    supported: &str,
) -> CoreResult<()> {
    if external {
        return invalid(format!("{kind} {name} cannot come from outside the stack"));
    }
    match driver {
        Some(driver) if driver != supported && driver != "default" => {
            invalid(format!("{kind} {name}: driver '{driver}' is not supported"))
        }
        _ => Ok(()),
    }
}

/// Names become names of containers, volumes, and hosts.
fn check_name(kind: &str, name: &str) -> CoreResult<()> {
    let is_valid = (1..=63).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    if is_valid {
        return Ok(());
    }
    invalid(format!(
        "{kind} names must be 1 to 63 letters, digits, '_', '.' or '-': '{name}'"
    ))
}

fn check_text(what: &str, text: &str) -> CoreResult<()> {
    if text.chars().any(char::is_control) {
        return invalid(format!("{what} must not contain control characters"));
    }
    Ok(())
}

/// Absolute path inside a container that can be part of a mount option.
fn check_path(path: &str) -> CoreResult<()> {
    let is_valid = path.starts_with('/')
        && !path.contains([':', ','])
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|part| part == "..");
    if is_valid {
        return Ok(());
    }
    invalid(format!("'{path}' is not an absolute path"))
}

fn check_mount_target(path: &str) -> CoreResult<()> {
    check_path(path)?;
    let mut parts = path.split('/').filter(|part| !matches!(*part, "" | "."));
    match parts.next() {
        None | Some("proc" | "sys") => invalid(format!("nothing can be mounted at {path}")),
        Some(_) => Ok(()),
    }
}

fn flag(value: Option<Scalar>) -> CoreResult<bool> {
    value.map_or(Ok(false), Scalar::into_bool)
}

fn read_service(
    name: &str,
    service: Value,
    variables: &BTreeMap<String, String>,
) -> CoreResult<Service> {
    for (key, reason) in REFUSED {
        if service.get(key).is_some() {
            return invalid(format!("'{key}' is not supported: {reason}"));
        }
    }
    let raw: RawService =
        serde_yaml_ng::from_value(service).or_else(|err| invalid(err.to_string()))?;
    let Some(image) = raw.image else {
        return invalid("'image' is missing");
    };
    if flag(raw.privileged)? {
        return invalid("'privileged' would give access to the host");
    }
    for option in raw.security_opt.unwrap_or_default() {
        // This is always on.
        if !matches!(
            option.as_str(),
            "no-new-privileges" | "no-new-privileges:true" | "no-new-privileges=true"
        ) {
            return invalid(format!("security option '{option}' is not supported"));
        }
    }
    let deploy = raw.deploy.unwrap_or_default();
    if let Some(replicas) = deploy.replicas
        && replicas.into_number()? != 1
    {
        return invalid("only one replica is supported");
    }
    let limits = deploy.resources.and_then(|resources| resources.limits);
    let limits = limits.unwrap_or_default();

    let mut networks = BTreeMap::new();
    let attached = match raw.networks {
        Some(networks) => networks.into_map(),
        None => BTreeMap::from([(DEFAULT_NETWORK.to_owned(), None)]),
    };
    for (network, attachment) in attached {
        let mut aliases = BTreeSet::from([name.to_owned()]);
        aliases.extend(raw.container_name.clone());
        aliases.extend(attachment.into_iter().flat_map(|item| item.aliases));
        for alias in &aliases {
            check_name("host", alias)?;
        }
        networks.insert(network, aliases);
    }

    let mut mounts = Vec::new();
    for mount in raw.volumes.unwrap_or_default() {
        mounts.push(match mount {
            ShortOr::Short(text) => short_mount(&text.into_text())?,
            ShortOr::Long(mount) => long_mount(mount)?,
        });
    }
    for text in raw.tmpfs.map(OneOrMany::into_vec).unwrap_or_default() {
        mounts.push(memory_mount(&text)?);
    }
    let mut targets = BTreeSet::new();
    for mount in &mounts {
        if !targets.insert(mount.target.trim_end_matches('/')) {
            return invalid(format!("{} is mounted twice", mount.target));
        }
    }

    Ok(Service {
        name: name.to_owned(),
        image: ImageRef::parse(&image)?,
        pull: pull_policy(raw.pull_policy.as_deref())?,
        entrypoint: raw.entrypoint.map(Command::into_words).transpose()?,
        command: raw.command.map(Command::into_words).transpose()?,
        environment: environment(raw.environment, variables)?,
        user: raw.user.map(user).transpose()?,
        working_dir: raw
            .working_dir
            .map(|path| check_path(&path).map(|()| path))
            .transpose()?,
        hostname: raw
            .hostname
            .map(|host| check_name("host", &host).map(|()| host))
            .transpose()?,
        init: flag(raw.init)?,
        read_only: flag(raw.read_only)?,
        tty: flag(raw.tty)?,
        stdin_open: flag(raw.stdin_open)?,
        stop_signal: raw.stop_signal.map(signal).transpose()?,
        stop_grace: match raw.stop_grace_period {
            Some(text) => duration(&text)?.min(MAX_STOP_GRACE),
            None => DEFAULT_STOP_GRACE,
        },
        restart: restart_policy(raw.restart)?,
        health: raw.healthcheck.map(health).transpose()?.unwrap_or_default(),
        depends_on: dependencies(raw.depends_on)?,
        ports: raw
            .ports
            .unwrap_or_default()
            .into_iter()
            .map(read_port)
            .collect::<CoreResult<_>>()?,
        mounts,
        secrets: raw
            .secrets
            .unwrap_or_default()
            .into_iter()
            .map(secret_file)
            .collect::<CoreResult<_>>()?,
        labels: labels(raw.labels)?,
        cap_add: capabilities(raw.cap_add, false)?,
        cap_drop: capabilities(raw.cap_drop, true)?,
        extra_hosts: extra_hosts(raw.extra_hosts)?,
        networks,
        limits: ServiceLimits {
            memory_bytes: raw
                .mem_limit
                .or(limits.memory)
                .map(|size| bytes(&size.into_text()))
                .transpose()?,
            cpus: raw.cpus.or(limits.cpus).map(cpus).transpose()?,
            processes: raw
                .pids_limit
                .or(limits.pids)
                .map(Scalar::into_number)
                .transpose()?,
            shared_memory_bytes: raw
                .shm_size
                .map(|size| bytes(&size.into_text()))
                .transpose()?,
        },
    })
}

fn pull_policy(text: Option<&str>) -> CoreResult<PullPolicy> {
    match text {
        None | Some("missing" | "if_not_present") => Ok(PullPolicy::Missing),
        Some("always") => Ok(PullPolicy::Always),
        Some("never") => Ok(PullPolicy::Never),
        Some(other) => invalid(format!("pull policy '{other}' is not supported")),
    }
}

fn environment(
    pairs: Option<Pairs>,
    variables: &BTreeMap<String, String>,
) -> CoreResult<BTreeMap<String, String>> {
    let pairs = pairs.map(|pairs| pairs.into_map(&['=']));
    let mut environment = BTreeMap::new();
    for (name, value) in pairs.unwrap_or_default() {
        validate_variable_name(&name)?;
        // Without a value, it is passed through from the variables of the stack.
        let Some(value) = value.or_else(|| variables.get(&name).cloned()) else {
            return invalid(format!("the variable {name} has no value"));
        };
        if value.contains(['\n', '\r', '\0']) {
            return invalid(format!("the value of {name} must be a single line"));
        }
        environment.insert(name, value);
    }
    Ok(environment)
}

fn user(user: Scalar) -> CoreResult<String> {
    let user = user.into_text();
    let is_name = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    if user.splitn(2, ':').all(is_name) {
        return Ok(user);
    }
    invalid(format!("'{user}' is not a user"))
}

fn signal(signal: String) -> CoreResult<String> {
    let is_valid = signal.len() <= 16
        && !signal.is_empty()
        && signal
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'+');
    if is_valid {
        return Ok(signal);
    }
    invalid(format!("'{signal}' is not a signal"))
}

fn restart_policy(policy: Option<Scalar>) -> CoreResult<RestartPolicy> {
    let policy = policy.map_or_else(|| "no".to_owned(), Scalar::into_text);
    let (kind, retries) = match policy.split_once(':') {
        Some((kind, retries)) => (kind, Some(retries)),
        None => (policy.as_str(), None),
    };
    match (kind, retries.map(str::parse)) {
        // YAML 1.1 reads a bare `no` as false.
        ("no" | "false", None) => Ok(RestartPolicy::No),
        // Stacks that were stopped are never started again by themselves.
        ("always" | "unless-stopped", None) => Ok(RestartPolicy::Always),
        ("on-failure", None) => Ok(RestartPolicy::OnFailure { retries: None }),
        ("on-failure", Some(Ok(retries))) => Ok(RestartPolicy::OnFailure {
            retries: Some(retries),
        }),
        _ => invalid(format!("restart policy '{policy}' is not supported")),
    }
}

fn health(raw: RawHealth) -> CoreResult<HealthCheck> {
    let test = match raw.test {
        Some(Command::Line(line)) => Some(vec!["/bin/sh".to_owned(), "-c".to_owned(), line]),
        Some(Command::Words(words)) => {
            let mut words = words.into_iter().map(Scalar::into_text);
            match words.next().as_deref() {
                Some("NONE") => return Ok(HealthCheck::Disabled),
                Some("CMD") => Some(words.collect()),
                Some("CMD-SHELL") => {
                    let shell = ["/bin/sh".to_owned(), "-c".to_owned()];
                    Some(shell.into_iter().chain(words).collect())
                }
                _ => return invalid("health checks must start with CMD, CMD-SHELL, or NONE"),
            }
        }
        None => None,
    };
    if flag(raw.disable)? {
        return Ok(HealthCheck::Disabled);
    }
    if test.as_ref().is_some_and(Vec::is_empty) {
        return invalid("the health check has no command");
    }
    let time = |text: Option<String>| text.map(|text| duration(&text)).transpose();
    Ok(HealthCheck::Custom(HealthOptions {
        test,
        interval: time(raw.interval)?,
        timeout: time(raw.timeout)?,
        start_period: time(raw.start_period)?,
        retries: raw.retries.map(Scalar::into_number).transpose()?,
    }))
}

fn dependencies(raw: Option<Names<RawDependency>>) -> CoreResult<BTreeMap<String, Condition>> {
    raw.map(Names::into_map)
        .unwrap_or_default()
        .into_iter()
        .map(|(name, dependency)| {
            let condition = dependency.and_then(|dependency| dependency.condition);
            let condition = match condition.as_deref() {
                None | Some("service_started") => Condition::Started,
                Some("service_healthy") => Condition::Healthy,
                Some("service_completed_successfully") => Condition::CompletedSuccessfully,
                Some(other) => return invalid(format!("condition '{other}' is not supported")),
            };
            Ok((name, condition))
        })
        .collect()
}

fn read_port(raw: ShortOr<RawPort>) -> CoreResult<Port> {
    let raw = match raw {
        ShortOr::Short(text) => return port(&text.into_text()),
        ShortOr::Long(raw) => raw,
    };
    let target = raw.target.into_text();
    let Some(published) = raw.published else {
        return invalid(format!("port {target} needs a fixed port on the host"));
    };
    let (address, protocol) = (raw.host_ip.as_deref(), raw.protocol.as_deref());
    new_port(address, &published.into_text(), &target, protocol)
}

fn volume_source(name: &str) -> CoreResult<MountSource> {
    if name.starts_with(['/', '.', '~']) {
        return invalid(format!(
            "'{name}' is a directory of the host, which stacks cannot use; define a volume"
        ));
    }
    check_name("volume", name)?;
    Ok(MountSource::Volume(name.to_owned()))
}

fn short_mount(text: &str) -> CoreResult<Mount> {
    let parts: Vec<&str> = text.split(':').collect();
    let (source, target, options) = match parts.as_slice() {
        [target] => (MountSource::Unnamed, *target, ""),
        [source, target] => (volume_source(source)?, *target, ""),
        [source, target, options] => (volume_source(source)?, *target, *options),
        _ => return invalid(format!("volume '{text}' is not understood")),
    };
    check_mount_target(target)?;
    let read_only = match options {
        "" | "rw" => false,
        "ro" => true,
        other => return invalid(format!("volume option '{other}' is not supported")),
    };
    Ok(Mount {
        source,
        target: target.to_owned(),
        read_only,
    })
}

fn long_mount(raw: RawMount) -> CoreResult<Mount> {
    check_mount_target(&raw.target)?;
    let source = match (raw.kind.as_str(), raw.source, raw.tmpfs) {
        ("volume", Some(name), None) => volume_source(&name)?,
        ("volume", None, None) => MountSource::Unnamed,
        ("tmpfs", None, options) => {
            let (size, mode) = options.map_or((None, None), |options| (options.size, options.mode));
            MountSource::Memory {
                size_bytes: size.map(|size| bytes(&size.into_text())).transpose()?,
                mode: mode.map(Scalar::into_mode).transpose()?,
            }
        }
        ("bind", ..) => return invalid("directories of the host are out of reach for stacks"),
        (kind, ..) => return invalid(format!("this mount of type '{kind}' is not supported")),
    };
    Ok(Mount {
        source,
        target: raw.target,
        read_only: flag(raw.read_only)?,
    })
}

/// `/path[:size=64m,mode=1777]`
fn memory_mount(text: &str) -> CoreResult<Mount> {
    let (target, options) = text.split_once(':').unwrap_or((text, ""));
    check_mount_target(target)?;
    let (mut size_bytes, mut mode, mut read_only) = (None, None, false);
    for option in options.split(',').filter(|option| !option.is_empty()) {
        match option.split_once('=') {
            Some(("size", size)) => size_bytes = Some(bytes(size)?),
            Some(("mode", text)) => mode = Some(Scalar::Text(text.to_owned()).into_mode()?),
            None if option == "ro" => read_only = true,
            // These are always on, or the default.
            None if matches!(option, "rw" | "nosuid" | "nodev") => {}
            _ => return invalid(format!("tmpfs option '{option}' is not supported")),
        }
    }
    Ok(Mount {
        source: MountSource::Memory { size_bytes, mode },
        target: target.to_owned(),
        read_only,
    })
}

fn secret_file(raw: ShortOr<RawSecretFile>) -> CoreResult<SecretFile> {
    let raw = match raw {
        ShortOr::Short(name) => RawSecretFile {
            source: name.into_text(),
            target: None,
            uid: None,
            gid: None,
            mode: None,
        },
        ShortOr::Long(raw) => raw,
    };
    let target = raw.target.unwrap_or_else(|| raw.source.clone());
    validate_secret_name(&target)?;
    Ok(SecretFile {
        secret: raw.source,
        target,
        uid: raw.uid.map_or(Ok(0), Scalar::into_number)?,
        gid: raw.gid.map_or(Ok(0), Scalar::into_number)?,
        mode: raw.mode.map_or(Ok(0o444), Scalar::into_mode)?,
    })
}

fn labels(pairs: Option<Pairs>) -> CoreResult<BTreeMap<String, String>> {
    let pairs = pairs.map(|pairs| pairs.into_map(&['=']));
    let mut labels = BTreeMap::new();
    for (name, value) in pairs.unwrap_or_default() {
        let value = value.unwrap_or_default();
        check_text("labels", &name)?;
        check_text("labels", &value)?;
        if name.is_empty() || name.contains('=') || name.starts_with("whiter.") {
            return invalid(format!("'{name}' cannot be the name of a label"));
        }
        labels.insert(name, value);
    }
    Ok(labels)
}

fn capabilities(names: Option<Vec<String>>, dropped: bool) -> CoreResult<Vec<String>> {
    names
        .unwrap_or_default()
        .into_iter()
        .map(|name| {
            let name = name.to_ascii_uppercase();
            let name = name.strip_prefix("CAP_").unwrap_or(&name);
            if CAPABILITIES.contains(&name) || (dropped && name == "ALL") {
                return Ok(name.to_owned());
            }
            invalid(format!("capability {name} is not available to stacks"))
        })
        .collect()
}

fn extra_hosts(pairs: Option<Pairs>) -> CoreResult<BTreeMap<String, IpAddr>> {
    let pairs = pairs.map(|pairs| pairs.into_map(&['=', ':']));
    let mut hosts = BTreeMap::new();
    for (name, address) in pairs.unwrap_or_default() {
        check_name("host", &name)?;
        let address = address.unwrap_or_default();
        let address = address.trim_start_matches('[').trim_end_matches(']');
        match address.parse() {
            Ok(address) => hosts.insert(name, address),
            Err(_) => return invalid(format!("host {name} needs an address, not '{address}'")),
        };
    }
    Ok(hosts)
}

fn cpus(cpus: Scalar) -> CoreResult<String> {
    let cpus = cpus.into_text();
    match cpus.parse::<f64>() {
        Ok(number) if number > 0.0 && number <= 4096.0 => Ok(cpus),
        _ => invalid(format!("'{cpus}' is not a number of CPUs")),
    }
}
