//! Creates, joins, and repairs clusters while the daemon is not running.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use tracing::info;
use whiter_cluster::{Identity, JoinToken, join, recover};
use whiter_core::{HostOsAdapter, RedbStateStore, VaultCipher};

use crate::config::{DaemonArgs, configured_secret};
use crate::settings::{self, ConfigCommand};
use crate::{open_host, seed};

#[derive(Subcommand)]
pub enum Command {
    /// Set up a cluster of hosts. The daemon must not be running.
    #[command(subcommand)]
    Cluster(ClusterCommand),
    /// Look into archives with the settings of a host, or go on with what is in them.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Restart the host if it runs a new boot environment that nobody has kept. Meant for a timer
    /// that ends some minutes after the start.
    BootCheck,
    /// Give the boot loader the newest kernel of the running system. Meant for the package manager,
    /// which calls it after it has installed one.
    BootFiles,
}

#[derive(Args)]
pub struct HostAddress {
    /// Address and port where the other hosts can reach this one, such as 10.0.0.1:8444.
    #[arg(long)]
    address: String,
    /// Name of this host. Defaults to its host name.
    #[arg(long)]
    name: Option<String>,
}

#[derive(Subcommand)]
pub enum ClusterCommand {
    /// Turn this host into a cluster that others can join.
    Init(HostAddress),
    /// Join a cluster. The state of this host is replaced by that of the cluster.
    Join {
        #[command(flatten)]
        host: HostAddress,
        /// Token from an existing member.
        #[arg(long, env = "WHITER_JOIN_TOKEN", hide_env_values = true)]
        token: Option<String>,
        #[arg(long, env = "WHITER_JOIN_TOKEN_FILE")]
        token_file: Option<PathBuf>,
    },
    /// Go on with only this host after most of the others are lost for good.
    Recover {
        /// Confirms that the other hosts are off and will be set up again before they return.
        #[arg(long)]
        others_are_gone: bool,
    },
}

pub fn cluster_dir(args: &DaemonArgs) -> PathBuf {
    args.data_dir.join("cluster")
}

pub fn state_path(args: &DaemonArgs) -> PathBuf {
    args.data_dir.join("state.redb")
}

pub fn open_store(args: &DaemonArgs) -> anyhow::Result<Arc<RedbStateStore>> {
    let path = state_path(args);
    let vault = VaultCipher::new(args.load_vault_passphrase()?.as_str())
        .context("failed to initialize Secrets Vault cipher")?;
    let store = RedbStateStore::open(&path, vault)
        .with_context(|| format!("failed to open state store at {}", path.display()))?;
    Ok(Arc::new(store))
}

pub async fn run(args: &DaemonArgs, command: &Command) -> anyhow::Result<()> {
    match command {
        Command::Cluster(ClusterCommand::Init(host)) => init(args, host),
        Command::Cluster(ClusterCommand::Join {
            host,
            token,
            token_file,
        }) => {
            let token =
                configured_secret("WHITER_JOIN_TOKEN", token.as_deref(), token_file.as_deref())?
                    .context("set WHITER_JOIN_TOKEN_FILE, --token-file, or WHITER_JOIN_TOKEN")?;
            join_cluster(args, host, &token.parse()?).await
        }
        Command::Cluster(ClusterCommand::Recover { others_are_gone }) => {
            if !others_are_gone {
                bail!(
                    "changes that only the other hosts know about will be lost, and they must \
                     never return with their old data: confirm this with --others-are-gone"
                );
            }
            recover(&cluster_dir(args), open_store(args)?.as_ref())?;
            info!("this host is the only member now, start the daemon and invite others again");
            Ok(())
        }
        Command::Config(command) => settings::run(args, command),
        Command::BootCheck => check_boot_environment(args).await,
        Command::BootFiles => Ok(open_host(args).1.refresh_boot_environment().await?),
    }
}

fn node_name(host: &HostAddress, host_os: &dyn HostOsAdapter) -> anyhow::Result<String> {
    match &host.name {
        Some(name) => Ok(name.clone()),
        None => Ok(host_os.hostname()?),
    }
}

fn init(args: &DaemonArgs, host: &HostAddress) -> anyhow::Result<()> {
    let (host_os, _) = open_host(args);
    let store = open_store(args)?;
    seed(args, store.as_ref(), host_os.as_ref())?;
    let name = node_name(host, host_os.as_ref())?;
    let secret = args.load_jwt_secret()?;
    let identity = Identity::create(&cluster_dir(args), &store, &name, &host.address, secret)
        .context("failed to create the cluster")?;
    info!(
        node = identity.node_name(),
        address = identity.address(),
        "this host is the first member of a new cluster now, start the daemon and invite others"
    );
    Ok(())
}

async fn join_cluster(
    args: &DaemonArgs,
    host: &HostAddress,
    token: &JoinToken,
) -> anyhow::Result<()> {
    let (host_os, _) = open_host(args);
    let name = node_name(host, host_os.as_ref())?;
    let store = open_store(args)?;
    let identity = join(&cluster_dir(args), &store, &name, &host.address, token)
        .await
        .context("failed to join the cluster")?;
    // The cluster sends everything that belongs in the new one.
    drop(store);
    let old = set_aside(&state_path(args), "before-cluster")?;
    info!(
        node = identity.node_name(),
        address = identity.address(),
        old_state = %old.display(),
        "this host is a member of the cluster now, start the daemon"
    );
    Ok(())
}

/// Renames a file to a name that is still free.
pub fn set_aside(path: &Path, reason: &str) -> anyhow::Result<PathBuf> {
    for number in 1..1000 {
        let target = path.with_extension(format!("{reason}-{number}.redb"));
        if !target.exists() {
            std::fs::rename(path, &target)
                .with_context(|| format!("move {} away yourself", path.display()))?;
            return Ok(target);
        }
    }
    bail!("too many old copies of {}, delete some", path.display())
}

/// Going back is only a restart, because a new environment is used just once until it is kept.
async fn check_boot_environment(args: &DaemonArgs) -> anyhow::Result<()> {
    let (_, host) = open_host(args);
    let environments = host.boot_environments().await?;
    let on_trial = environments
        .iter()
        .find(|environment| environment.running && !environment.default);
    let Some(environment) = on_trial else {
        info!("this host runs the boot environment it always starts");
        return Ok(());
    };
    tracing::error!(
        name = environment.name,
        "the daemon has not kept the new boot environment, restarting with the old one"
    );
    Ok(host.reboot().await?)
}
