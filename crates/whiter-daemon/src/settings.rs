//! Archives with the settings of this host: what goes into them, and how they come back.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use tracing::{info, warn};
use whiter_api::ConfigSource;
use whiter_backup::HostConfig;
use whiter_cluster::Identity;
use whiter_core::{CoreError, CoreResult, HostFile, RedbStateStore, StateStore, VaultCipher};
use zeroize::Zeroizing;

use crate::config::{DaemonArgs, configured_secret};
use crate::membership::{cluster_dir, set_aside, state_path};

/// Files, and directories whose files are meant. None of them holds a secret of the daemon.
const SYSTEM_FILES: [&str; 15] = [
    "etc/fstab",
    "etc/hostname",
    "etc/hosts",
    "etc/iscsi/initiatorname.iscsi",
    "etc/modprobe.d",
    "etc/modules-load.d",
    "etc/netplan",
    "etc/network/interfaces",
    "etc/network/interfaces.d",
    "etc/resolv.conf",
    "etc/sysctl.d",
    "etc/systemd/network",
    "etc/systemd/system/whiterd.service",
    "etc/systemd/system/whiterd.service.d",
    "etc/whiter/whiterd.env",
];
/// Settings that name a secret directly instead of a file.
const SECRET_VARIABLES: [&str; 5] = [
    "WHITER_JWT_SECRET",
    "WHITER_VAULT_PASSPHRASE",
    "WHITER_ADMIN_PASSWORD",
    "WHITER_METRICS_TOKEN",
    "WHITER_JOIN_TOKEN",
];
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Returns what collects the settings of a running daemon.
pub fn source(node: String, cluster_name: String, store: Arc<RedbStateStore>) -> Arc<ConfigSource> {
    Arc::new(move || {
        Ok(HostConfig {
            node: node.clone(),
            cluster_name: cluster_name.clone(),
            created_utc: chrono::Utc::now().to_rfc3339(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            state: store.dump()?.0,
            files: system_files(Path::new("/"))?,
        })
    })
}

fn system_files(root: &Path) -> CoreResult<Vec<HostFile>> {
    let mut files = Vec::new();
    for name in SYSTEM_FILES {
        let path = root.join(name);
        // Also skips what does not exist.
        let entries = std::fs::read_dir(&path).map(|entries| {
            let names = entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
            names
                .map(|entry| format!("{name}/{entry}"))
                .collect::<Vec<_>>()
        });
        for name in entries.unwrap_or_else(|_| vec![name.to_owned()]) {
            let path = root.join(&name);
            let is_file = path.metadata().is_ok_and(|known| known.is_file());
            if !is_file {
                continue;
            }
            if path
                .metadata()
                .is_ok_and(|known| known.len() > MAX_FILE_BYTES)
            {
                warn!(file = name, "too large for the archive with the settings");
                continue;
            }
            let content = std::fs::read(&path)
                .map_err(|err| CoreError::Storage(format!("failed to read /{name}: {err}")))?;
            let content = match name.ends_with(".env") {
                true => without_secrets(&content),
                false => content,
            };
            files.push(HostFile { name, content });
        }
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

/// The passphrase of the vault must not be in the same archive as the vault.
fn without_secrets(content: &[u8]) -> Vec<u8> {
    let is_secret = |line: &&[u8]| {
        let name = line.trim_ascii_start();
        let name = name.split(|byte| *byte == b'=').next().unwrap_or_default();
        let name = name.trim_ascii_end();
        SECRET_VARIABLES
            .iter()
            .any(|secret| secret.as_bytes() == name)
    };
    let lines = content.split_inclusive(|byte| *byte == b'\n');
    lines
        .filter(|line| !is_secret(line))
        .flatten()
        .copied()
        .collect()
}

#[derive(Args)]
pub struct Archive {
    /// The archive, as downloaded or as found in the directory `configs` of a repository.
    #[arg(long)]
    archive: PathBuf,
    /// What the archive was encrypted with. For those from a repository, that is its recovery
    /// key.
    #[arg(long, env = "WHITER_ARCHIVE_PASSPHRASE", hide_env_values = true)]
    passphrase: Option<String>,
    #[arg(long, env = "WHITER_ARCHIVE_PASSPHRASE_FILE")]
    passphrase_file: Option<PathBuf>,
}

impl Archive {
    fn open(&self) -> anyhow::Result<HostConfig> {
        let passphrase: Zeroizing<String> = configured_secret(
            "WHITER_ARCHIVE_PASSPHRASE",
            self.passphrase.as_deref(),
            self.passphrase_file.as_deref(),
        )?
        .context("set --passphrase-file or WHITER_ARCHIVE_PASSPHRASE")?;
        let content = std::fs::read(&self.archive)
            .with_context(|| format!("failed to read {}", self.archive.display()))?;
        Ok(HostConfig::open(&content, passphrase.trim())?)
    }
}

#[derive(Subcommand)]
pub enum ConfigCommand {
    /// Show what is in an archive.
    Show(Archive),
    /// Go on with the state in an archive, as a host without a cluster. The daemon must not be
    /// running, and needs the same vault passphrase as before.
    Restore {
        #[command(flatten)]
        archive: Archive,
        /// Replaces the current state of this host, which is kept in another file.
        #[arg(long)]
        replace: bool,
        /// Also writes the settings of the operating system into this empty directory, so that
        /// they can be compared and copied by hand.
        #[arg(long)]
        system_files: Option<PathBuf>,
    },
}

pub fn run(args: &DaemonArgs, command: &ConfigCommand) -> anyhow::Result<()> {
    match command {
        ConfigCommand::Show(archive) => show(&archive.open()?),
        ConfigCommand::Restore {
            archive,
            replace,
            system_files,
        } => restore(args, &archive.open()?, *replace, system_files.as_deref()),
    }
}

fn show(config: &HostConfig) -> anyhow::Result<()> {
    use std::io::Write;

    let count = |table: &str| {
        let records = config.state.records.iter();
        records.filter(|record| record.table == table).count()
    };
    let mut out = std::io::stdout().lock();
    writeln!(out, "Host:      {}", config.node)?;
    writeln!(out, "Cluster:   {}", config.cluster_name)?;
    writeln!(out, "Created:   {}", config.created_utc)?;
    writeln!(out, "Version:   {}", config.version)?;
    writeln!(out, "Workloads: {}", count("workloads"))?;
    writeln!(out, "Records:   {}", config.state.records.len())?;
    writeln!(out, "Files:")?;
    for file in &config.files {
        writeln!(out, "  /{} ({} bytes)", file.name, file.content.len())?;
    }
    Ok(())
}

fn restore(
    args: &DaemonArgs,
    config: &HostConfig,
    replace: bool,
    system_files: Option<&Path>,
) -> anyhow::Result<()> {
    if Identity::load(&cluster_dir(args))?.is_some() {
        bail!(
            "this host is a member of a cluster, which has a newer state: remove it from the \
             cluster and join again instead, or use `whiterd cluster recover`"
        );
    }
    let path = state_path(args);
    if path.exists() && !replace {
        bail!(
            "{} exists already: confirm with --replace that the archive shall be used instead",
            path.display()
        );
    }
    if let Some(dir) = system_files {
        write_files(dir, &config.files)?;
        info!(dir = %dir.display(), "the settings of the operating system are there");
    }
    let prepared = path.with_extension("restored.redb");
    if prepared.exists() {
        // Left over from an attempt that was broken off.
        std::fs::remove_file(&prepared)
            .with_context(|| format!("failed to remove {}", prepared.display()))?;
    }
    let filled = fill(args, &prepared, config);
    if filled.is_err() {
        let _ = std::fs::remove_file(&prepared);
    }
    filled?;
    if path.exists() {
        let old = set_aside(&path, "before-restore")?;
        info!(old_state = %old.display(), "the old state is kept");
    }
    std::fs::rename(&prepared, &path)
        .with_context(|| format!("failed to create {}", path.display()))?;
    info!(
        node = config.node,
        created = config.created_utc,
        "the state is restored, start the daemon and restore workloads whose disks are lost"
    );
    Ok(())
}

fn fill(args: &DaemonArgs, path: &Path, config: &HostConfig) -> anyhow::Result<()> {
    let vault = VaultCipher::new(args.load_vault_passphrase()?.as_str())?;
    let store = RedbStateStore::open(path, vault)
        .with_context(|| format!("failed to create {}", path.display()))?;
    store
        .restore(&config.state, None)
        .context("failed to use the archive")?;
    // Without the cluster, nobody else can say what became of these.
    for workload in store.list_workloads()? {
        if workload.node != config.node {
            warn!(
                vmid = workload.vmid,
                name = workload.name,
                node = workload.node,
                "leaving out a workload of another host"
            );
            store.delete_workload_if(workload.vmid, workload.id, &workload.project_id)?;
        }
    }
    for node in store.list_nodes()? {
        if node.name != config.node {
            store.delete_node(&node.name)?;
        }
    }
    Ok(())
}

fn write_files(dir: &Path, files: &[HostFile]) -> anyhow::Result<()> {
    use std::path::Component;

    std::fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    if std::fs::read_dir(dir)?.next().is_some() {
        bail!("{} is not empty", dir.display());
    }
    for file in files {
        let name = Path::new(&file.name);
        let is_inside = name
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        if !is_inside {
            bail!("the archive contains the strange path '{}'", file.name);
        }
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, &file.content)
            .with_context(|| format!("failed to write {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use whiter_core::{ClusterNode, HostOsAdapter, LocalHostOsAdapter, NetworkStore};

    use super::*;

    #[test]
    fn files_are_collected_without_secrets() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        for dir in ["etc/netplan", "etc/whiter"] {
            std::fs::create_dir_all(root.path().join(dir))?;
        }
        std::fs::write(root.path().join("etc/hosts"), "127.0.0.1 localhost\n")?;
        std::fs::write(root.path().join("etc/netplan/01.yaml"), "network: {}\n")?;
        std::fs::write(root.path().join("etc/shadow"), "root:x\n")?;
        std::fs::write(
            root.path().join("etc/whiter/whiterd.env"),
            "WHITER_BIND=10.0.0.1:8443\nWHITER_VAULT_PASSPHRASE=secret\n\
             WHITER_VAULT_PASSPHRASE_FILE=/etc/whiter/key\n",
        )?;
        let files = system_files(root.path())?;
        let names: Vec<_> = files.iter().map(|file| file.name.as_str()).collect();
        assert_eq!(
            names,
            ["etc/hosts", "etc/netplan/01.yaml", "etc/whiter/whiterd.env"]
        );
        let settings = files.last().map(|file| file.content.clone());
        assert_eq!(
            settings.as_deref(),
            Some(&b"WHITER_BIND=10.0.0.1:8443\nWHITER_VAULT_PASSPHRASE_FILE=/etc/whiter/key\n"[..])
        );
        let copy = root.path().join("copy");
        write_files(&copy, &files)?;
        assert!(copy.join("etc/netplan/01.yaml").is_file());
        assert!(write_files(&copy, &files).is_err());
        let outside = HostFile {
            name: "../outside".to_owned(),
            content: Vec::new(),
        };
        assert!(write_files(&root.path().join("other"), &[outside]).is_err());
        Ok(())
    }

    #[test]
    fn an_archive_replaces_the_state_of_a_host() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let args = |name: &str, passphrase: &str| {
            let data_dir = dir.path().join(name);
            std::fs::create_dir_all(&data_dir)?;
            let mut args = DaemonArgs::try_parse_from(["whiterd"])?;
            args.data_dir = data_dir;
            args.vault_passphrase = Some(passphrase.to_owned());
            anyhow::Ok(args)
        };
        let passphrase = "correct horse battery";
        let old = args("old", passphrase)?;
        let store = crate::membership::open_store(&old)?;
        let node = LocalHostOsAdapter::default().sample_local_node()?;
        for name in ["n1", "n2"] {
            store.put_node(&ClusterNode {
                name: name.to_owned(),
                ..node.clone()
            })?;
        }
        store.put_host_secret("s", b"known")?;
        let config = source("n2".to_owned(), "c".to_owned(), store)()?;

        let wrong = args("wrong", "another passphrase")?;
        assert!(restore(&wrong, &config, false, None).is_err());
        assert!(!state_path(&wrong).exists());

        let new = args("new", passphrase)?;
        restore(&new, &config, false, None)?;
        // Needs a confirmation from now on.
        assert!(restore(&new, &config, false, None).is_err());
        restore(&new, &config, true, None)?;
        let restored = crate::membership::open_store(&new)?;
        let nodes: Vec<_> = restored.list_nodes()?;
        assert_eq!(nodes.len(), 1);
        assert!(nodes.iter().all(|node| node.name == "n2"));
        let secret = restored.host_secret("s")?;
        assert_eq!(secret.as_deref().map(Vec::as_slice), Some(&b"known"[..]));
        Ok(())
    }
}
