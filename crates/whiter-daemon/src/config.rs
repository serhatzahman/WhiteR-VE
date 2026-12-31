//! Command-line and environment configuration, secret loading, and exposure checks.

use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, bail};
use clap::{ArgAction, Parser, ValueEnum};
use rand::RngCore;
use rand::rngs::OsRng;
use whiter_api::AppCatalog;
use whiter_api::auth::MIN_JWT_SECRET_BYTES;
use whiter_api::update::{RELEASE_KEY, RELEASES, Updates};
use whiter_api::webhook::WebhookTarget;
use whiter_core::{CoreError, validate_pool_name};
use whiter_migrate::{Catalog, Library, LibraryDirs, Mirror};
use whiter_proxy::{AcmeConfig, LETS_ENCRYPT, ProxyConfig};
use whiter_storage::PoolSpec;
use whiter_web::WebAccess;
use zeroize::Zeroizing;

use crate::fencing::MIN_GRACE_SECS;
use crate::membership::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum HypervisorKind {
    /// Virtual machines through QEMU, and containers if the host has LXC and Podman. Linux only.
    Kvm,
    /// Only containers, for hosts without hardware virtualization. Linux only.
    Containers,
    /// Simulation that runs nothing.
    Stub,
    /// Runs nothing. The host only counts for the majority of its cluster, as the third one
    /// beside two hosts, so that either of them can fail. A small computer is enough.
    Witness,
}

/// Storage pool given as `name=location`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoragePool {
    pub name: String,
    pub location: PoolSpec,
}

impl FromStr for StoragePool {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (name, location) = text.split_once('=').ok_or("expected NAME=LOCATION")?;
        validate_pool_name(name).map_err(|err| err.to_string())?;
        Ok(Self {
            name: name.to_owned(),
            location: location.parse().map_err(|err: CoreError| err.to_string())?,
        })
    }
}

// Deliberately not `Debug`, so secrets cannot end up in logs.
/// WhiteR VE Virtual Environment Daemon
///
/// Every secret can come from the environment or, preferably, from a file named by the matching
/// `*_FILE` variable.
#[derive(Parser)]
#[command(name = "whiterd", version)]
pub struct DaemonArgs {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Listen address. Anything but loopback requires --tls-cert and --tls-key.
    #[arg(long, env = "WHITER_BIND", default_value = "127.0.0.1:8443")]
    pub bind: SocketAddr,
    #[arg(long, env = "WHITER_DATA_DIR", default_value = "./data/whiterd")]
    pub data_dir: PathBuf,
    #[arg(long, env = "WHITER_CLUSTER_NAME", default_value = "whiter-prod-01")]
    pub cluster_name: String,

    /// Where this host listens for the other hosts of its cluster. Defaults to all addresses with
    /// the port that was given when it became a member.
    #[arg(long, env = "WHITER_CLUSTER_BIND")]
    pub cluster_bind: Option<SocketAddr>,
    /// Seconds without contact to the cluster after which this host stops its important workloads.
    /// Has to be the same on all hosts.
    #[arg(long, env = "WHITER_LEASE_SECS", default_value_t = 30,
          value_parser = clap::value_parser!(u64).range(15..=600))]
    pub lease_secs: u64,
    /// Seconds the other hosts wait after that before they start those workloads.
    #[arg(long, env = "WHITER_GRACE_SECS", default_value_t = 20,
          value_parser = clap::value_parser!(u64).range(MIN_GRACE_SECS..=600))]
    pub grace_secs: u64,
    /// Watchdog that resets this host if it hangs, such as /dev/watchdog. Without one, or a
    /// management controller, someone has to confirm that a host is off before its important
    /// workloads start elsewhere.
    #[arg(long, env = "WHITER_WATCHDOG")]
    pub watchdog: Option<PathBuf>,

    /// Development mode on a loopback address only: adds a sample workload and generates missing
    /// secrets into the data directory.
    #[arg(long)]
    pub dev: bool,

    /// PEM certificate chain for HTTPS.
    #[arg(long, env = "WHITER_TLS_CERT")]
    pub tls_cert: Option<PathBuf>,
    /// PEM private key for HTTPS.
    #[arg(long, env = "WHITER_TLS_KEY")]
    pub tls_key: Option<PathBuf>,

    /// From where the web interface can be opened: `vpn` for Tailscale, WireGuard, and this host
    /// itself, `lan` for every address the API can be reached at, or `off`. Desktop, Android, and
    /// the command line do not depend on it.
    #[arg(
        long,
        env = "WHITER_WEB_ACCESS",
        default_value = "vpn",
        value_name = "vpn|lan|off"
    )]
    pub web_access: WebAccess,

    /// JWT signing secret, at least 32 bytes. If neither this nor the file is set, a random secret
    /// is kept in <data-dir>/jwt.key.
    #[arg(
        long,
        env = "WHITER_JWT_SECRET",
        hide_env_values = true,
        hide_default_value = true
    )]
    pub jwt_secret: Option<String>,
    #[arg(long, env = "WHITER_JWT_SECRET_FILE")]
    pub jwt_secret_file: Option<PathBuf>,

    /// Passphrase protecting the Secrets Vault. Required outside --dev.
    #[arg(
        long,
        env = "WHITER_VAULT_PASSPHRASE",
        hide_env_values = true,
        hide_default_value = true
    )]
    pub vault_passphrase: Option<String>,
    #[arg(long, env = "WHITER_VAULT_PASSPHRASE_FILE")]
    pub vault_passphrase_file: Option<PathBuf>,

    /// Administrator created on the first start.
    #[arg(long, env = "WHITER_ADMIN_USER", default_value = "admin")]
    pub admin_user: String,
    /// Initial administrator password, used only if that account does not exist yet. Outside
    /// --dev it is one-time: it must be changed before the account can do anything else.
    #[arg(
        long,
        env = "WHITER_ADMIN_PASSWORD",
        hide_env_values = true,
        hide_default_value = true
    )]
    pub admin_password: Option<String>,
    #[arg(long, env = "WHITER_ADMIN_PASSWORD_FILE")]
    pub admin_password_file: Option<PathBuf>,

    /// Bearer token for scraping /metrics, at least 16 bytes. Without it only administrators can.
    #[arg(
        long,
        env = "WHITER_METRICS_TOKEN",
        hide_env_values = true,
        hide_default_value = true
    )]
    pub metrics_token: Option<String>,
    /// Expected Ed25519 public key of the audit log in hex. Startup fails if it does not match.
    #[arg(long, env = "WHITER_PINNED_AUDIT_PUBKEY")]
    pub pinned_audit_pubkey: Option<String>,

    /// Require an approved JIT ticket for stopping, deleting, and isolating workloads.
    #[arg(
        long,
        env = "WHITER_REQUIRE_JIT_DESTRUCTIVE",
        action = ArgAction::Set,
        num_args = 0..=1,
        default_value_t = true,
        default_missing_value = "true"
    )]
    pub require_jit_destructive: bool,
    /// Turn --require-jit-destructive off.
    #[arg(long)]
    pub disable_jit_destructive: bool,
    /// Let administrators approve their own JIT tickets. Every use is audited as
    /// jit.breakglass_approve. Without it a second administrator has to approve.
    #[arg(long, env = "WHITER_ALLOW_SELF_APPROVE_BREAKGLASS")]
    pub allow_self_approve_breakglass: bool,

    #[arg(long, env = "WHITER_TELEMETRY_INTERVAL_SECS", default_value_t = 5)]
    pub telemetry_interval_secs: u64,

    /// What runs the workloads. Defaults to kvm on Linux and to stub with --dev or elsewhere.
    #[arg(long, env = "WHITER_HYPERVISOR", value_enum)]
    pub hypervisor: Option<HypervisorKind>,
    /// Images that new disks can be copied from. Defaults to <data-dir>/images.
    #[arg(long, env = "WHITER_IMAGE_DIR")]
    pub image_dir: Option<PathBuf>,
    /// Installation and rescue media. Defaults to <data-dir>/iso.
    #[arg(long, env = "WHITER_ISO_DIR")]
    pub iso_dir: Option<PathBuf>,
    /// Root file systems of containers. Defaults to <data-dir>/templates.
    #[arg(long, env = "WHITER_TEMPLATE_DIR")]
    pub template_dir: Option<PathBuf>,
    /// Archives with images for stacks. Defaults to <data-dir>/archives.
    #[arg(long, env = "WHITER_ARCHIVE_DIR")]
    pub archive_dir: Option<PathBuf>,
    /// Virtual machines of other hypervisors to import. Defaults to <data-dir>/import.
    #[arg(long, env = "WHITER_IMPORT_DIR")]
    pub import_dir: Option<PathBuf>,
    /// Keeps copies of workloads of other clusters in this directory. Without it this host does
    /// not accept any.
    #[arg(long, env = "WHITER_REPLICA_DIR")]
    pub replica_dir: Option<PathBuf>,
    /// Backups of the computers of people go to this directory, unless the settings name another
    /// one. Defaults to <data-dir>/computers.
    #[arg(long, env = "WHITER_COMPUTER_DIR")]
    pub computer_dir: Option<PathBuf>,
    /// JSON file with own catalog entries, which are added to the built-in ones.
    #[arg(long, env = "WHITER_CATALOG")]
    pub catalog: Option<PathBuf>,
    /// YAML file with own applications for the app store, which are added to the built-in ones.
    #[arg(long, env = "WHITER_APPS")]
    pub apps: Option<PathBuf>,
    /// JSON file with services such as Telegram or ntfy that get every notice. Only its owner may
    /// read it, because the addresses often contain a password.
    #[arg(long, env = "WHITER_WEBHOOKS")]
    pub webhooks: Option<PathBuf>,
    /// Directory or HTTP address with the files of the catalog, used instead of the internet.
    #[arg(long, env = "WHITER_CATALOG_MIRROR")]
    pub catalog_mirror: Option<Mirror>,
    /// Never download anything from the internet, only from --catalog-mirror. Images for stacks
    /// have to come from --archive-dir.
    #[arg(long, env = "WHITER_AIR_GAPPED")]
    pub air_gapped: bool,
    /// Address with the releases of WhiteR VE in the format of GitHub. This host asks there once a
    /// day whether there is a new version. Installs only what the project has signed.
    #[arg(long, env = "WHITER_UPDATE_SOURCE", default_value = RELEASES)]
    pub update_source: String,
    /// Never look for new versions. --air-gapped includes that.
    #[arg(long, env = "WHITER_NO_UPDATE_CHECK")]
    pub no_update_check: bool,
    /// Place for disks as NAME=LOCATION, where the location is a directory, zfs:<dataset>,
    /// lvmthin:<volume group>/<thin pool>, rbd:[<user>@]<pool>, or shared:<directory> for a file
    /// system that all hosts of a cluster have mounted. Can be repeated or comma-separated.
    /// Defaults to local=<data-dir>/disks.
    #[arg(
        long = "storage-pool",
        env = "WHITER_STORAGE_POOLS",
        value_delimiter = ','
    )]
    pub storage_pools: Vec<StoragePool>,
    /// Pools that were added later and cannot be used right now, with the reason. Found when the
    /// daemon starts, so that a disk that has died does not keep the host from starting.
    #[arg(skip)]
    pub unusable_pools: std::collections::BTreeMap<String, String>,
    /// Existing host bridge that VMs and containers may be connected to. Can be repeated or comma-separated.
    #[arg(long = "bridge", env = "WHITER_BRIDGES", value_delimiter = ',')]
    pub bridges: Vec<String>,
    /// Directory with the OVMF UEFI firmware.
    #[arg(long, env = "WHITER_FIRMWARE_DIR", default_value = "/usr/share/OVMF")]
    pub firmware_dir: PathBuf,
    #[arg(long, env = "WHITER_QEMU", default_value = "qemu-system-x86_64")]
    pub qemu: PathBuf,
    #[arg(long, env = "WHITER_QEMU_IMG", default_value = "qemu-img")]
    pub qemu_img: PathBuf,
    #[arg(long, env = "WHITER_SWTPM", default_value = "swtpm")]
    pub swtpm: PathBuf,
    #[arg(long, env = "WHITER_QEMU_NBD", default_value = "qemu-nbd")]
    pub qemu_nbd: PathBuf,
    /// Offers shared folders of the host to virtual machines.
    #[arg(
        long,
        env = "WHITER_VIRTIOFSD",
        default_value = "/usr/libexec/virtiofsd"
    )]
    pub virtiofsd: PathBuf,

    /// Where the disks of containers are mounted. Has to be empty after a restart of the host,
    /// and its path must be short.
    #[arg(long, env = "WHITER_RUNTIME_DIR", default_value = "/run/whiter")]
    pub runtime_dir: PathBuf,
    /// Registry that stacks may pull images from. Can be repeated or comma-separated.
    #[arg(
        long = "registry",
        env = "WHITER_REGISTRIES",
        value_delimiter = ',',
        default_value = "docker.io,ghcr.io,quay.io,lscr.io,gcr.io,registry.k8s.io,\
                         mcr.microsoft.com,public.ecr.aws"
    )]
    pub registries: Vec<String>,
    /// First address of a private /12 for the networks of stacks. Nothing else may use it.
    #[arg(long, env = "WHITER_STACK_NETWORK", default_value = "10.128.0.0")]
    pub stack_network: Ipv4Addr,
    /// Port of this host that stacks cannot publish. Can be repeated or comma-separated. The port
    /// of --bind is always reserved.
    #[arg(
        long = "reserved-port",
        env = "WHITER_RESERVED_PORTS",
        value_delimiter = ',',
        default_value = "22"
    )]
    pub reserved_ports: Vec<u16>,
    /// Port below 1024 that stacks can publish on an address of this host. Can be repeated or
    /// comma-separated. By default only DNS, for example for Pi-hole.
    #[arg(
        long = "stack-service-port",
        env = "WHITER_STACK_SERVICE_PORTS",
        value_delimiter = ',',
        default_value = "53,853"
    )]
    pub stack_service_ports: Vec<u16>,

    /// Where the folders of new shares are created. Everybody must be able to pass through its
    /// parents.
    #[arg(long, env = "WHITER_SHARE_DIR", default_value = "/srv/whiter")]
    pub share_dir: PathBuf,
    /// Folder below which administrators can choose existing folders for shares. Can be repeated
    /// or comma-separated.
    #[arg(
        long = "share-root",
        env = "WHITER_SHARE_ROOTS",
        value_delimiter = ',',
        default_value = "/srv,/mnt,/media"
    )]
    pub share_roots: Vec<PathBuf>,

    /// Address where the reverse proxy accepts HTTP, such as 0.0.0.0:80. Off by default.
    #[arg(long, env = "WHITER_PROXY_HTTP")]
    pub proxy_http: Option<SocketAddr>,
    /// Address where the reverse proxy accepts HTTPS, such as 0.0.0.0:443. Off by default.
    #[arg(long, env = "WHITER_PROXY_HTTPS")]
    pub proxy_https: Option<SocketAddr>,
    /// Get certificates for the domains of the reverse proxy automatically. By using this you
    /// agree to the terms of service of the certificate authority.
    #[arg(long, env = "WHITER_ACME")]
    pub acme: bool,
    /// ACME directory of the certificate authority.
    #[arg(long, env = "WHITER_ACME_DIRECTORY", default_value = LETS_ENCRYPT)]
    pub acme_directory: String,
    /// Mail address the certificate authority can send warnings to.
    #[arg(long, env = "WHITER_ACME_CONTACT")]
    pub acme_contact: Option<String>,
    /// PEM file with the root certificate of a private certificate authority.
    #[arg(long, env = "WHITER_ACME_ROOT")]
    pub acme_root: Option<PathBuf>,
}

fn absolute(path: PathBuf) -> anyhow::Result<PathBuf> {
    std::path::absolute(&path).with_context(|| format!("failed to resolve {}", path.display()))
}

pub struct TlsPaths {
    pub cert: PathBuf,
    pub key: PathBuf,
}

impl DaemonArgs {
    pub fn jit_required(&self) -> bool {
        self.require_jit_destructive && !self.disable_jit_destructive
    }

    pub fn hypervisor_kind(&self) -> HypervisorKind {
        self.hypervisor
            .unwrap_or(if self.dev || !cfg!(target_os = "linux") {
                HypervisorKind::Stub
            } else {
                HypervisorKind::Kvm
            })
    }

    /// Directory for library files or VMs. QEMU and its helpers must not depend on the working
    /// directory.
    fn directory(&self, configured: Option<&PathBuf>, name: &str) -> anyhow::Result<PathBuf> {
        absolute(configured.map_or_else(|| self.data_dir.join(name), Clone::clone))
    }

    fn image_dir(&self) -> anyhow::Result<PathBuf> {
        self.directory(self.image_dir.as_ref(), "images")
    }

    fn iso_dir(&self) -> anyhow::Result<PathBuf> {
        self.directory(self.iso_dir.as_ref(), "iso")
    }

    fn template_dir(&self) -> anyhow::Result<PathBuf> {
        self.directory(self.template_dir.as_ref(), "templates")
    }

    fn archive_dir(&self) -> anyhow::Result<PathBuf> {
        self.directory(self.archive_dir.as_ref(), "archives")
    }

    fn import_dir(&self) -> anyhow::Result<PathBuf> {
        self.directory(self.import_dir.as_ref(), "import")
    }

    pub fn open_library(&self) -> anyhow::Result<Library> {
        Library::open(LibraryDirs {
            images: self.image_dir()?,
            isos: self.iso_dir()?,
            container_templates: self.template_dir()?,
            container_images: self.archive_dir()?,
            imports: self.import_dir()?,
        })
        .context("failed to open the library")
    }

    pub fn open_catalog(&self) -> anyhow::Result<Catalog> {
        let mirror = self.catalog_mirror.clone();
        Catalog::open(self.catalog.as_deref(), mirror, self.air_gapped)
            .context("failed to open the catalog")
    }

    /// `None` if this host does not look for new versions.
    pub fn updates(&self) -> anyhow::Result<Option<Updates>> {
        if self.air_gapped || self.no_update_check {
            return Ok(None);
        }
        let dir = self.data_dir.join("updates");
        Ok(Some(Updates::new(&self.update_source, &RELEASE_KEY, dir)?))
    }

    pub fn read_webhooks(&self) -> anyhow::Result<Vec<WebhookTarget>> {
        let Some(path) = &self.webhooks else {
            return Ok(Vec::new());
        };
        ensure_private(path)?;
        let text = std::fs::read(path)
            .map(Zeroizing::new)
            .with_context(|| format!("failed to read {}", path.display()))?;
        serde_json::from_slice(&text)
            .with_context(|| format!("failed to understand {}", path.display()))
    }

    pub fn open_apps(&self) -> anyhow::Result<AppCatalog> {
        AppCatalog::open(self.apps.as_deref()).context("failed to open the applications")
    }

    pub fn proxy_config(&self) -> anyhow::Result<ProxyConfig> {
        let acme = if self.acme {
            if self.proxy_http.is_none() || self.proxy_https.is_none() {
                bail!("--acme needs --proxy-http and --proxy-https");
            }
            if self.air_gapped && self.acme_directory == LETS_ENCRYPT {
                bail!("--acme needs an --acme-directory in the local network with --air-gapped");
            }
            if !self.acme_directory.starts_with("https://") {
                bail!("--acme-directory must be an https:// URL");
            }
            Some(AcmeConfig {
                directory: self.acme_directory.clone(),
                contact: self.acme_contact.clone(),
                root: self.acme_root.clone(),
            })
        } else {
            None
        };
        Ok(ProxyConfig {
            http: self.proxy_http,
            https: self.proxy_https,
            acme,
        })
    }

    /// Addresses that only the networks of stacks may use.
    #[cfg(target_os = "linux")]
    pub fn stack_range(&self) -> whiter_core::IpPrefix {
        whiter_core::IpPrefix {
            address: self.stack_network.into(),
            length: 12,
        }
    }

    /// Where the pools are remembered that were made out of disks after the host was set up, one
    /// `name=location` per line.
    pub fn added_pools_file(&self) -> PathBuf {
        self.data_dir.join("storage-pools")
    }

    /// The pools of that file. What nobody can read is left out, because the host has to start.
    #[cfg(target_os = "linux")]
    pub fn added_pools(&self) -> Vec<StoragePool> {
        let file = self.added_pools_file();
        let lines = match std::fs::read_to_string(&file) {
            Ok(lines) => lines,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(err) => {
                tracing::warn!(file = %file.display(), error = %err, "cannot read the added storage pools");
                return Vec::new();
            }
        };
        let lines = lines.lines().map(str::trim);
        let lines = lines.filter(|line| !line.is_empty() && !line.starts_with('#'));
        let mut pools: Vec<StoragePool> = Vec::new();
        for line in lines {
            match line.parse::<StoragePool>() {
                Ok(pool) if pools.iter().all(|known| known.name != pool.name) => pools.push(pool),
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(file = %file.display(), line, error = %err, "skipping a storage pool");
                }
            }
        }
        pools
    }

    #[cfg(target_os = "linux")]
    pub fn pools(&self) -> anyhow::Result<std::collections::BTreeMap<String, PoolSpec>> {
        let mut pools = self.configured_pools()?;
        for pool in self.added_pools() {
            // What the options of the host say comes first.
            if !self.unusable_pools.contains_key(&pool.name) {
                pools.entry(pool.name).or_insert(pool.location);
            }
        }
        Ok(pools)
    }

    #[cfg(target_os = "linux")]
    fn configured_pools(&self) -> anyhow::Result<std::collections::BTreeMap<String, PoolSpec>> {
        let mut pools = std::collections::BTreeMap::new();
        for pool in &self.storage_pools {
            let location = match &pool.location {
                PoolSpec::Directory(path) => PoolSpec::Directory(absolute(path.clone())?),
                other => other.clone(),
            };
            if pools.insert(pool.name.clone(), location).is_some() {
                bail!("storage pool '{}' is defined twice", pool.name);
            }
        }
        if pools.is_empty() {
            let default = PoolSpec::Directory(self.directory(None, "disks")?);
            pools.insert("local".to_owned(), default);
        }
        Ok(pools)
    }

    #[cfg(target_os = "linux")]
    pub fn lxc_config(
        &self,
        bridges: std::sync::Arc<whiter_net::AllowedBridges>,
    ) -> anyhow::Result<whiter_lxc::LxcConfig> {
        Ok(whiter_lxc::LxcConfig {
            state_dir: self.directory(None, "containers")?,
            runtime_dir: absolute(self.runtime_dir.join("ct"))?,
            template_dir: self.template_dir()?,
            bridges,
        })
    }

    #[cfg(target_os = "linux")]
    pub fn share_config(&self) -> whiter_host::ShareConfig {
        whiter_host::ShareConfig {
            dir: self.share_dir.clone(),
            roots: self.share_roots.clone(),
            state_dir: self.data_dir.join("shares"),
            runtime_dir: self.runtime_dir.join("smb"),
        }
    }

    #[cfg(target_os = "linux")]
    pub fn oci_config(&self) -> anyhow::Result<whiter_oci::OciConfig> {
        let mut reserved_ports = self.reserved_ports.clone();
        let listeners = [
            Some(self.bind),
            self.proxy_http,
            self.proxy_https,
            self.cluster_bind,
        ];
        reserved_ports.extend(listeners.iter().flatten().map(SocketAddr::port));
        Ok(whiter_oci::OciConfig {
            state_dir: self.directory(None, "stacks")?,
            runtime_dir: absolute(self.runtime_dir.join("oci"))?,
            archive_dir: self.archive_dir()?,
            registries: self.registries.clone(),
            air_gapped: self.air_gapped,
            network_range: self.stack_network,
            reserved_ports,
            service_ports: self.stack_service_ports.clone(),
        })
    }

    #[cfg(target_os = "linux")]
    pub fn kvm_config(
        &self,
        bridges: std::sync::Arc<whiter_net::AllowedBridges>,
    ) -> anyhow::Result<whiter_kvm::KvmConfig> {
        Ok(whiter_kvm::KvmConfig {
            vm_dir: self.directory(None, "vms")?,
            image_dir: self.image_dir()?,
            iso_dir: self.iso_dir()?,
            import_dir: self.import_dir()?,
            pools: self.pools()?,
            bridges,
            firmware_dir: self.firmware_dir.clone(),
            qemu: self.qemu.clone(),
            qemu_img: self.qemu_img.clone(),
            qemu_nbd: self.qemu_nbd.clone(),
            swtpm: self.swtpm.clone(),
            virtiofsd: self.virtiofsd.clone(),
        })
    }

    /// Checks that the listen address is acceptable and returns the TLS files to use.
    pub fn check_exposure(&self) -> anyhow::Result<Option<TlsPaths>> {
        let tls = match (&self.tls_cert, &self.tls_key) {
            (Some(cert), Some(key)) => Some(TlsPaths {
                cert: cert.clone(),
                key: key.clone(),
            }),
            (None, None) => None,
            _ => bail!("--tls-cert and --tls-key must be set together"),
        };
        if !self.bind.ip().is_loopback() {
            if self.dev {
                bail!(
                    "--dev only allows loopback addresses, but --bind is {}",
                    self.bind
                );
            }
            if tls.is_none() {
                bail!(
                    "refusing to listen on {} without TLS: set --tls-cert and --tls-key",
                    self.bind
                );
            }
        }
        Ok(tls)
    }

    pub fn load_jwt_secret(&self) -> anyhow::Result<Zeroizing<String>> {
        match configured_secret(
            "WHITER_JWT_SECRET",
            self.jwt_secret.as_deref(),
            self.jwt_secret_file.as_deref(),
        )? {
            Some(secret) => Ok(secret),
            None => load_or_create_key_file(&self.data_dir.join("jwt.key")),
        }
    }

    pub fn load_vault_passphrase(&self) -> anyhow::Result<Zeroizing<String>> {
        match configured_secret(
            "WHITER_VAULT_PASSPHRASE",
            self.vault_passphrase.as_deref(),
            self.vault_passphrase_file.as_deref(),
        )? {
            Some(passphrase) => Ok(passphrase),
            None if self.dev => load_or_create_key_file(&self.data_dir.join("dev-vault.key")),
            None => bail!(
                "no vault passphrase: set WHITER_VAULT_PASSPHRASE_FILE or WHITER_VAULT_PASSPHRASE"
            ),
        }
    }

    /// Password for creating the administrator account. Only call this if it does not exist yet.
    pub fn load_admin_password(&self) -> anyhow::Result<Zeroizing<String>> {
        match configured_secret(
            "WHITER_ADMIN_PASSWORD",
            self.admin_password.as_deref(),
            self.admin_password_file.as_deref(),
        )? {
            Some(password) => Ok(password),
            None if self.dev => {
                let path = self.data_dir.join("dev-admin-password.key");
                let password = load_or_create_key_file(&path)?;
                tracing::info!(
                    user = %self.admin_user,
                    password_file = %path.display(),
                    "created development administrator"
                );
                Ok(password)
            }
            None => bail!(
                "administrator '{}' does not exist yet: set WHITER_ADMIN_PASSWORD_FILE or \
                 WHITER_ADMIN_PASSWORD to its one-time password",
                self.admin_user
            ),
        }
    }
}

/// Reads a secret given directly or as a file. Setting both, or an empty one, is an error rather
/// than a guess.
pub fn configured_secret(
    name: &str,
    value: Option<&str>,
    file: Option<&Path>,
) -> anyhow::Result<Option<Zeroizing<String>>> {
    let secret = match (value, file) {
        (Some(_), Some(_)) => bail!("{name} and {name}_FILE must not both be set"),
        (Some(value), None) => Zeroizing::new(value.to_owned()),
        (None, Some(path)) => read_secret_file(path)?,
        (None, None) => return Ok(None),
    };
    if secret.is_empty() {
        bail!("{name} is set but empty");
    }
    Ok(Some(secret))
}

/// Reads a text file without its trailing line break.
fn read_secret_file(path: &Path) -> anyhow::Result<Zeroizing<String>> {
    let content = std::fs::read_to_string(path)
        .map(Zeroizing::new)
        .with_context(|| format!("failed to read secret file {}", path.display()))?;
    Ok(Zeroizing::new(
        content.trim_end_matches(['\r', '\n']).to_owned(),
    ))
}

/// Loads a generated secret, or creates it from 32 random bytes (hex-encoded) on first use.
fn load_or_create_key_file(path: &Path) -> anyhow::Result<Zeroizing<String>> {
    let exists = path
        .try_exists()
        .with_context(|| format!("failed to inspect {}", path.display()))?;
    if !exists {
        return create_key_file(path);
    }
    ensure_private(path)?;
    let secret = read_secret_file(path)?;
    if secret.len() < MIN_JWT_SECRET_BYTES {
        bail!(
            "{} must contain at least {MIN_JWT_SECRET_BYTES} bytes",
            path.display()
        );
    }
    Ok(secret)
}

fn create_key_file(path: &Path) -> anyhow::Result<Zeroizing<String>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let mut bytes = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(bytes.as_mut());
    let mut secret = Zeroizing::new(String::with_capacity(64));
    for byte in bytes.iter() {
        write!(secret, "{byte:02x}")?;
    }

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_all = || -> std::io::Result<()> {
        let mut file = options.open(path)?;
        file.write_all(secret.as_bytes())?;
        file.sync_all()
    };
    write_all().with_context(|| format!("failed to create {}", path.display()))?;
    Ok(secret)
}

#[cfg(unix)]
fn ensure_private(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = std::fs::metadata(path)
        .with_context(|| format!("failed to inspect {}", path.display()))?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        bail!(
            "{} is accessible by other users (mode {:03o}), expected 600",
            path.display(),
            mode & 0o777
        );
    }
    Ok(())
}

/// Windows relies on the ACLs inherited from the data directory.
#[cfg(not(unix))]
fn ensure_private(_path: &Path) -> anyhow::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<DaemonArgs, clap::Error> {
        DaemonArgs::try_parse_from(std::iter::once("whiterd").chain(args.iter().copied()))
    }

    #[test]
    fn exposure_requires_tls_beyond_loopback() -> anyhow::Result<()> {
        assert!(parse(&[])?.check_exposure()?.is_none());
        assert!(
            parse(&["--dev", "--bind", "[::1]:8443"])?
                .check_exposure()?
                .is_none()
        );
        assert!(
            parse(&["--bind", "0.0.0.0:8443"])?
                .check_exposure()
                .is_err()
        );
        assert!(parse(&["--tls-cert", "c.pem"])?.check_exposure().is_err());

        let tls = ["--tls-cert", "c.pem", "--tls-key", "k.pem"];
        let public = ["--bind", "0.0.0.0:8443"];
        assert!(
            parse(&[&public[..], &tls[..]].concat())?
                .check_exposure()?
                .is_some()
        );
        assert!(
            parse(&[&["--dev"], &public[..], &tls[..]].concat())?
                .check_exposure()
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn webhooks_come_from_a_private_file() -> anyhow::Result<()> {
        assert!(parse(&[])?.read_webhooks()?.is_empty());
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("webhooks.json");
        let text =
            r#"[{"name": "me", "kind": "ntfy", "url": "https://ntfy.sh", "ntfy_topic": "t"}]"#;
        std::fs::write(&path, text)?;
        let args = parse(&["--webhooks", &path.to_string_lossy()])?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
            assert!(args.read_webhooks().is_err());
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        let targets = args.read_webhooks()?;
        assert!(matches!(&targets[..], [target] if target.name == "me"));
        std::fs::write(&path, "[{}]")?;
        assert!(args.read_webhooks().is_err());
        Ok(())
    }

    #[test]
    fn jit_is_required_unless_disabled() -> anyhow::Result<()> {
        assert!(parse(&[])?.jit_required());
        assert!(parse(&["--dev"])?.jit_required());
        assert!(parse(&["--require-jit-destructive"])?.jit_required());
        assert!(!parse(&["--require-jit-destructive=false"])?.jit_required());
        assert!(!parse(&["--disable-jit-destructive"])?.jit_required());
        Ok(())
    }

    #[test]
    fn hypervisor_defaults_to_kvm_only_in_production_on_linux() -> anyhow::Result<()> {
        let production = parse(&[])?.hypervisor_kind();
        assert_eq!(production == HypervisorKind::Kvm, cfg!(target_os = "linux"));
        assert_eq!(parse(&["--dev"])?.hypervisor_kind(), HypervisorKind::Stub);
        assert_eq!(
            parse(&["--hypervisor", "witness"])?.hypervisor_kind(),
            HypervisorKind::Witness
        );
        assert_eq!(
            parse(&["--dev", "--hypervisor", "kvm"])?.hypervisor_kind(),
            HypervisorKind::Kvm
        );
        Ok(())
    }

    #[test]
    fn storage_pools_are_parsed_and_checked() -> anyhow::Result<()> {
        let args = parse(&[
            "--storage-pool",
            "fast=/a,slow=/b",
            "--storage-pool",
            "x=zfs:tank/vms",
        ])?;
        let names: Vec<&str> = args.storage_pools.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["fast", "slow", "x"]);
        assert!(matches!(
            args.storage_pools.last(),
            Some(StoragePool { location: PoolSpec::Zfs { dataset }, .. }) if dataset == "tank/vms"
        ));
        for invalid in ["fast", "fast=", "../x=/a", "=/a", "x=zfs:-o"] {
            assert!(parse(&["--storage-pool", invalid]).is_err(), "{invalid}");
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pools_that_were_added_later_follow_the_configured_ones() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let data = dir.path().to_str().context("the path is not UTF-8")?;
        let mut args = parse(&[
            "--data-dir",
            data,
            "--storage-pool",
            "local=zfs:rpool/disks",
        ])?;
        assert_eq!(args.pools()?.len(), 1);
        std::fs::write(
            args.added_pools_file(),
            "ssd=zfs:ssd/disks\n\n# a note\nlocal=zfs:other/disks\nnot a pool\ngone=zfs:gone/disks\n",
        )?;
        args.unusable_pools
            .insert("gone".to_owned(), "the disk is missing".to_owned());
        let pools = args.pools()?;
        let names: Vec<&str> = pools.keys().map(String::as_str).collect();
        assert_eq!(names, ["local", "ssd"]);
        let dataset = |name: &str| match pools.get(name) {
            Some(PoolSpec::Zfs { dataset }) => dataset.clone(),
            _ => String::new(),
        };
        assert_eq!(dataset("local"), "rpool/disks");
        assert_eq!(dataset("ssd"), "ssd/disks");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kvm_paths_default_to_the_data_directory() -> anyhow::Result<()> {
        let config = parse(&["--data-dir", "/var/lib/whiterd"])?.kvm_config(Default::default())?;
        assert_eq!(config.vm_dir, Path::new("/var/lib/whiterd/vms"));
        assert_eq!(
            config.pools.get("local"),
            Some(&PoolSpec::Directory("/var/lib/whiterd/disks".into()))
        );
        assert!(
            parse(&["--data-dir", "data"])?
                .kvm_config(Default::default())?
                .iso_dir
                .is_absolute()
        );
        assert!(
            parse(&["--storage-pool", "a=/a,a=/b"])?
                .kvm_config(Default::default())
                .is_err()
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stacks_cannot_take_the_port_of_the_daemon() -> anyhow::Result<()> {
        let config =
            parse(&["--bind", "127.0.0.1:9999", "--registry", "a.io,b.io"])?.oci_config()?;
        assert_eq!(config.reserved_ports, [22, 9999]);
        let with_proxy = parse(&["--proxy-http", "0.0.0.0:80", "--bind", "127.0.0.1:9999"])?;
        assert_eq!(with_proxy.oci_config()?.reserved_ports, [22, 9999, 80]);
        assert_eq!(config.registries, ["a.io", "b.io"]);
        assert_eq!(config.runtime_dir, Path::new("/run/whiter/oci"));
        assert_eq!(parse(&[])?.oci_config()?.registries.len(), 8);
        assert!(parse(&["--stack-network", "10.0.0.0/12"]).is_err());
        Ok(())
    }

    #[test]
    fn certificates_need_a_proxy_that_can_be_reached() -> anyhow::Result<()> {
        let config = parse(&[])?.proxy_config()?;
        assert!(config.http.is_none() && config.https.is_none() && config.acme.is_none());
        let with = |more: &[&str]| {
            let listeners = ["--proxy-http", "0.0.0.0:80", "--proxy-https", "0.0.0.0:443"];
            parse(&[&listeners, more].concat())?.proxy_config()
        };
        assert!(with(&[])?.acme.is_none());
        let acme = with(&["--acme"])?.acme.context("no ACME")?;
        assert_eq!(acme.directory, LETS_ENCRYPT);
        assert!(parse(&["--acme"])?.proxy_config().is_err());
        assert!(with(&["--acme", "--air-gapped"]).is_err());
        assert!(with(&["--acme", "--acme-directory", "http://ca.lan/dir"]).is_err());
        with(&[
            "--acme",
            "--air-gapped",
            "--acme-directory",
            "https://ca.lan/dir",
        ])?;
        Ok(())
    }

    #[test]
    fn library_and_catalog_are_opened_from_the_arguments() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let data_dir = dir.path().join("data").to_string_lossy().into_owned();
        let args = parse(&["--data-dir", &data_dir, "--air-gapped"])?;
        args.open_library()?;
        assert!(dir.path().join("data").join("import").is_dir());
        assert!(args.open_catalog()?.ensure_reachable().is_err());
        let args = parse(&["--air-gapped", "--catalog-mirror", "https://mirror.lan/iso"])?;
        args.open_catalog()?.ensure_reachable()?;
        assert!(parse(&["--catalog-mirror", "ftp://mirror.lan/"]).is_err());
        assert!(parse(&["--apps", "missing.yaml"])?.open_apps().is_err());
        assert!(!args.open_apps()?.apps().is_empty());
        assert!(
            parse(&["--catalog", "missing.json"])?
                .open_catalog()
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn generated_key_is_stable_and_short_keys_are_rejected() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("nested").join("jwt.key");
        let created = load_or_create_key_file(&path)?;
        assert_eq!(created.len(), 64);
        assert_eq!(*load_or_create_key_file(&path)?, *created);

        std::fs::write(&path, "too-short\n")?;
        assert!(load_or_create_key_file(&path).is_err());
        Ok(())
    }

    #[test]
    fn secrets_come_from_exactly_one_source() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("secret");
        std::fs::write(&path, " spaced secret \r\n")?;
        let from_file = configured_secret("X", None, Some(&path))?;
        assert_eq!(
            from_file.as_deref().map(String::as_str),
            Some(" spaced secret ")
        );
        assert!(configured_secret("X", Some("a"), Some(&path)).is_err());
        assert!(configured_secret("X", Some(""), None).is_err());
        assert!(configured_secret("X", None, None)?.is_none());
        Ok(())
    }

    #[test]
    fn production_requires_vault_passphrase_and_admin_password() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let data_dir = dir.path().to_string_lossy().into_owned();
        let production = parse(&["--data-dir", &data_dir])?;
        assert!(production.load_vault_passphrase().is_err());
        assert!(production.load_admin_password().is_err());
        assert_eq!(production.load_jwt_secret()?.len(), 64);

        let dev = parse(&["--dev", "--data-dir", &data_dir])?;
        assert_eq!(dev.load_vault_passphrase()?.len(), 64);
        assert_eq!(dev.load_admin_password()?.len(), 64);
        Ok(())
    }
}
