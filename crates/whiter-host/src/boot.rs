//! Boot environments: complete copies of the operating system that the host can start from.
//!
//! An update never touches the running system. It goes into a clone of the root dataset, which the
//! host then boots once. The boot loader goes back to the old system by itself unless the new one
//! has proven that it works.
//!
//! Needs a root file system on ZFS and `systemd-boot`. The kernel and the initial RAM disk of
//! every environment are kept in a directory of their own on the EFI system partition. Hosts with
//! several system disks have such a partition on each of them, mounted as `/boot/efi-2` and so on.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;
use tracing::{info, warn};
use whiter_core::{CoreError, CoreResult};

use crate::command::{run, run_command};

const QUICK: Duration = Duration::from_secs(60);
/// Updates download packages and build kernel modules.
const UPDATE: Duration = Duration::from_secs(2 * 3600);
const ENTRY_PREFIX: &str = "whiter-";
/// Where the installer mounts the partition of the first system disk.
const USUAL_ESP: &str = "/boot/efi";
const MOUNT_DIR: &str = "/run/whiter/boot-environment";
/// Marks the variables of the boot loader.
const LOADER_VENDOR: &str = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";
/// Exists in an environment until it has proven that it works. `whiter-boot-check.service` only
/// runs then, and restarts the host even if this program is what does not work.
const TRIAL_FILE: &str = "etc/whiter/boot-trial";
/// The host has to start again after a kernel panic, or nobody would ever see the old system.
const PANIC_OPTION: &str = "panic=30";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootEnvironment {
    pub name: String,
    /// Unix time.
    pub created: u64,
    /// Space that deleting it would free.
    pub used_bytes: u64,
    pub running: bool,
    /// Started unless something else was asked for.
    pub default: bool,
    /// Started next time, once.
    pub next: bool,
}

pub fn validate_boot_environment_name(name: &str) -> CoreResult<()> {
    let is_allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
    if (1..=60).contains(&name.len())
        && name.bytes().all(is_allowed)
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
    {
        return Ok(());
    }
    Err(CoreError::Validation(
        "names of boot environments have 1 to 60 letters, digits, dots, hyphens, and underscores"
            .to_owned(),
    ))
}

fn unexpected(what: &str) -> CoreError {
    CoreError::Hypervisor(format!("unexpected answer of {what}"))
}

/// The boot environments of the running host.
pub(crate) struct BootEnvironments {
    /// Dataset that contains one dataset per environment.
    parent: String,
    running: String,
    /// EFI system partitions. The first one is that of the running system.
    esps: Vec<PathBuf>,
}

struct Entry {
    environment: String,
    is_default: bool,
    is_next: bool,
}

impl BootEnvironments {
    pub(crate) async fn open() -> CoreResult<Self> {
        let unsupported = |reason: &str| {
            CoreError::Unsupported(format!("this host has no boot environments: {reason}"))
        };
        let args = ["--noheadings", "--output", "FSTYPE,SOURCE", "/"];
        let root = run("findmnt", &args, QUICK).await?;
        let dataset = root
            .split_ascii_whitespace()
            .collect::<Vec<_>>()
            .as_slice()
            .strip_prefix(&["zfs"])
            .and_then(|rest| rest.first().map(|text| (*text).to_owned()))
            .ok_or_else(|| unsupported("its root file system is not on ZFS"))?;
        let (parent, running) = dataset
            .rsplit_once('/')
            .ok_or_else(|| unsupported("its root file system is a whole pool"))?;
        validate_boot_environment_name(running)?;
        let esps = match run("bootctl", &["--print-esp-path"], QUICK).await {
            Ok(esp) => {
                let esp = PathBuf::from(esp.trim());
                let mut esps = other_partitions(&esp);
                esps.insert(0, esp);
                esps
            }
            // The first system disk has failed.
            Err(_) => other_partitions(Path::new(USUAL_ESP)),
        };
        if esps.is_empty() {
            return Err(unsupported("it does not start with systemd-boot"));
        }
        Ok(Self {
            parent: parent.to_owned(),
            running: running.to_owned(),
            esps,
        })
    }

    fn dataset(&self, name: &str) -> String {
        format!("{}/{name}", self.parent)
    }

    async fn bootctl(&self, args: &[&str]) -> CoreResult<String> {
        let esp = self.esps.first().ok_or_else(|| unexpected("bootctl"))?;
        let esp = format!("--esp-path={}", path_text(esp)?);
        let mut all = vec![esp.as_str()];
        all.extend(args);
        run("bootctl", &all, QUICK).await
    }

    fn is_known_to_loader(&self, name: &str) -> bool {
        let mut esps = self.esps.iter();
        esps.next()
            .is_some_and(|esp| entry_file(esp, name).exists())
    }

    async fn entries(&self) -> CoreResult<Vec<Entry>> {
        let text = self.bootctl(&["--json=short", "list"]).await?;
        let list: Value = serde_json::from_str(&text).map_err(|_| unexpected("bootctl"))?;
        // The variable is only there while a single start is planned.
        let next = loader_variable("LoaderEntryOneShot").await;
        let default = loader_variable("LoaderEntryDefault").await;
        Ok(parse_entries(&list, default.as_deref(), next.as_deref()))
    }

    pub(crate) async fn list(&self) -> CoreResult<Vec<BootEnvironment>> {
        let columns = "name,creation,used";
        let args = [
            "list",
            "-H",
            "-p",
            "-t",
            "filesystem",
            "-d",
            "1",
            "-o",
            columns,
            "-s",
            "creation",
            &self.parent,
        ];
        let datasets = run("zfs", &args, QUICK).await?;
        let entries = self.entries().await?;
        Ok(parse_datasets(&datasets, &self.parent)
            .into_iter()
            .map(|(name, created, used_bytes)| {
                let entry = entries.iter().find(|entry| entry.environment == name);
                BootEnvironment {
                    running: name == self.running,
                    default: entry.is_some_and(|entry| entry.is_default),
                    next: entry.is_some_and(|entry| entry.is_next),
                    name,
                    created,
                    used_bytes,
                }
            })
            .collect())
    }

    async fn find(&self, name: &str) -> CoreResult<BootEnvironment> {
        validate_boot_environment_name(name)?;
        let known = self.list().await?.into_iter();
        let mut found = known.filter(|known| known.name == name);
        found
            .next()
            .ok_or_else(|| CoreError::NotFound(format!("there is no boot environment '{name}'")))
    }

    /// Data that changes all the time must not go back in time together with the system.
    pub(crate) async fn ensure_separate(&self, data_dir: &Path) -> CoreResult<()> {
        let dir = data_dir.to_str().ok_or_else(|| unexpected("the data"))?;
        let args = ["--noheadings", "--output", "SOURCE", "--target", dir];
        let source = run("findmnt", &args, QUICK).await?;
        if source.trim() == self.dataset(&self.running) {
            return Err(CoreError::Conflict(format!(
                "{dir} belongs to the root file system, so it would be lost when an older boot \
                 environment is used: move it to a dataset of its own"
            )));
        }
        Ok(())
    }

    /// Clones the running system and, if asked for, installs all updates in the clone.
    pub(crate) async fn create(&self, name: &str, update: bool) -> CoreResult<()> {
        validate_boot_environment_name(name)?;
        if self.list().await?.iter().any(|known| known.name == name) {
            return Err(CoreError::Conflict(format!(
                "boot environment '{name}' already exists"
            )));
        }
        let snapshot = format!("{}@{name}", self.dataset(&self.running));
        run("zfs", &["snapshot", &snapshot], QUICK).await?;
        let filled = self.fill(name, &snapshot, update).await;
        if filled.is_err()
            && let Err(err) = self.remove(name).await
        {
            warn!(name, error = %err, "failed to remove an incomplete boot environment");
        }
        filled
    }

    async fn fill(&self, name: &str, snapshot: &str, update: bool) -> CoreResult<()> {
        let dataset = self.dataset(name);
        let args = [
            "clone",
            "-o",
            "canmount=noauto",
            "-o",
            "mountpoint=/",
            snapshot,
            &dataset,
        ];
        run("zfs", &args, QUICK).await?;
        self.mounted(name, async |dir| {
            if update {
                info!(name, "updating a new boot environment");
                update_system().await?;
            }
            self.install_kernel(name, dir).await
        })
        .await
    }

    /// Runs `work` with the directory where an environment that does not run is mounted.
    async fn mounted(
        &self,
        name: &str,
        work: impl AsyncFnOnce(&Path) -> CoreResult<()>,
    ) -> CoreResult<()> {
        let dir = Path::new(MOUNT_DIR);
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(io_failed(dir))?;
        let dataset = self.dataset(name);
        let args = ["-t", "zfs", "-o", "zfsutil", &dataset, MOUNT_DIR];
        run("mount", &args, QUICK).await?;
        let done = work(dir).await;
        let unmounted = run("umount", &[MOUNT_DIR], QUICK).await;
        done.and(unmounted.map(|_| ()))
    }

    /// Copies the newest kernel of a mounted environment to where the boot loader finds it.
    async fn install_kernel(&self, name: &str, root: &Path) -> CoreResult<()> {
        let command_line = tokio::fs::read_to_string("/proc/cmdline")
            .await
            .map_err(io_failed(Path::new("/proc/cmdline")))?;
        install_kernel(&self.esps, &self.dataset(name), root, &command_line).await
    }

    /// Has to happen after a kernel or its initial RAM disk was changed in the running system.
    pub(crate) async fn refresh_running(&self) -> CoreResult<()> {
        self.install_kernel(&self.running, Path::new("/")).await
    }

    /// Starts the environment next time, but only once.
    pub(crate) async fn try_next(&self, name: &str) -> CoreResult<()> {
        if self.find(name).await?.running {
            return Err(CoreError::Conflict(format!(
                "boot environment '{name}' is running already"
            )));
        }
        let id = format!("{ENTRY_PREFIX}{name}.conf");
        if !self.is_known_to_loader(name) {
            return Err(CoreError::Conflict(format!(
                "the boot loader does not know '{name}'"
            )));
        }
        // What runs now has to be what the host comes back to.
        self.keep_running().await?;
        self.mounted(name, async |dir| {
            let file = dir.join(TRIAL_FILE);
            if let Some(parent) = file.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(io_failed(parent))?;
            }
            tokio::fs::write(&file, name)
                .await
                .map_err(io_failed(&file))
        })
        .await?;
        self.bootctl(&["set-oneshot", &id]).await.map(|_| ())
    }

    /// Makes the running environment the one that is started from now on.
    pub(crate) async fn keep_running(&self) -> CoreResult<()> {
        if !self.is_known_to_loader(&self.running) {
            // The very first system was installed in another way.
            self.refresh_running().await?;
        }
        let id = format!("{ENTRY_PREFIX}{}.conf", self.running);
        self.bootctl(&["set-default", &id]).await?;
        let trial = Path::new("/").join(TRIAL_FILE);
        match tokio::fs::remove_file(&trial).await {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(io_failed(&trial)(err)),
            _ => Ok(()),
        }
    }

    pub(crate) async fn delete(&self, name: &str) -> CoreResult<()> {
        let known = self.find(name).await?;
        if known.running || known.default || known.next {
            return Err(CoreError::Conflict(format!(
                "boot environment '{name}' is in use"
            )));
        }
        self.remove(name).await
    }

    async fn remove(&self, name: &str) -> CoreResult<()> {
        let dataset = self.dataset(name);
        let files = |esp: &PathBuf| [entry_file(esp, name), kernel_dir(esp, name)];
        for path in self.esps.iter().flat_map(files) {
            let removed = if path.is_dir() {
                tokio::fs::remove_dir_all(&path).await
            } else {
                tokio::fs::remove_file(&path).await
            };
            match removed {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                    return Err(io_failed(&path)(err));
                }
                _ => {}
            }
        }
        // Younger environments are clones of this one and have to become independent.
        let args = [
            "list",
            "-H",
            "-t",
            "filesystem",
            "-d",
            "1",
            "-o",
            "name,origin",
            &self.parent,
        ];
        let list = run("zfs", &args, QUICK).await?;
        let own_snapshots = format!("{dataset}@");
        for line in list.lines() {
            if let Some((clone, origin)) = line.split_once('\t')
                && origin.starts_with(&own_snapshots)
            {
                run("zfs", &["promote", clone], QUICK).await?;
            }
        }
        let origin = run(
            "zfs",
            &["get", "-H", "-o", "value", "origin", &dataset],
            QUICK,
        )
        .await
        .unwrap_or_default();
        run("zfs", &["destroy", "-r", &dataset], QUICK).await?;
        // The snapshot it was made from is of no use without it.
        let origin = origin.trim();
        if origin.ends_with(&format!("@{name}")) && origin.starts_with(&self.parent) {
            run("zfs", &["destroy", origin], QUICK).await?;
        }
        Ok(())
    }
}

fn entry_file(esp: &Path, name: &str) -> PathBuf {
    esp.join("loader/entries")
        .join(format!("{ENTRY_PREFIX}{name}.conf"))
}

fn kernel_dir(esp: &Path, name: &str) -> PathBuf {
    esp.join("EFI/whiter").join(name)
}

/// Those of the other system disks. The directory of a disk that is missing is empty.
fn other_partitions(esp: &Path) -> Vec<PathBuf> {
    let (Some(parent), Some(name)) = (esp.parent(), esp.file_name().and_then(|n| n.to_str()))
    else {
        return Vec::new();
    };
    let prefix = format!("{name}-");
    let mut found: Vec<_> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            let name = path.file_name().and_then(|name| name.to_str());
            name.is_some_and(|name| name.starts_with(&prefix)) && path.join("EFI/whiter").is_dir()
        })
        .collect();
    found.sort();
    found
}

/// Newest kernel that has everything to start from ZFS. A module that could not be built for a
/// new kernel must not make a host unusable.
async fn newest_kernel(root: &Path) -> CoreResult<String> {
    let boot = root.join("boot");
    let mut versions = Vec::new();
    let mut files = tokio::fs::read_dir(&boot).await.map_err(io_failed(&boot))?;
    while let Some(file) = files.next_entry().await.map_err(io_failed(&boot))? {
        let file = file.file_name();
        let Some(version) = file.to_str().and_then(|name| name.strip_prefix("vmlinuz-")) else {
            continue;
        };
        let modules = root.join("lib/modules").join(version).join("modules.dep");
        let modules = tokio::fs::read_to_string(modules).await.unwrap_or_default();
        if !modules.contains("/zfs.ko") {
            warn!(version, "ignoring a kernel without a module for ZFS");
        } else if boot.join(format!("initrd.img-{version}")).exists() {
            versions.push(version.to_owned());
        }
    }
    versions.sort_by_key(|version| version_key(version));
    versions.pop().ok_or_else(|| {
        CoreError::Hypervisor("the boot environment contains no kernel for ZFS".to_owned())
    })
}

/// Copies the newest kernel of the system in `root` to EFI system partitions and describes it to
/// the boot loader. `command_line` has the options of the kernel, and `dataset` replaces the root
/// file system in them.
pub async fn install_kernel(
    esps: &[PathBuf],
    dataset: &str,
    root: &Path,
    command_line: &str,
) -> CoreResult<()> {
    let name = dataset.rsplit('/').next().unwrap_or(dataset);
    validate_boot_environment_name(name)?;
    let version = newest_kernel(root).await?;
    let options = boot_options(command_line, dataset);
    let entry = format!(
        "title WhiteR VE ({name}, Linux {version})\nlinux /EFI/whiter/{name}/linux\n\
         initrd /EFI/whiter/{name}/initrd\noptions {options}\n"
    );
    for esp in esps {
        let dir = kernel_dir(esp, name);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(io_failed(&dir))?;
        // Both are complete before one of them is replaced.
        let files = [
            (format!("vmlinuz-{version}"), "linux"),
            (format!("initrd.img-{version}"), "initrd"),
        ];
        for (from, to) in &files {
            let new = dir.join(format!("{to}.new"));
            let copied = tokio::fs::copy(root.join("boot").join(from), &new).await;
            if let Err(err) = copied {
                let _ = tokio::fs::remove_file(&new).await;
                return Err(io_failed(&new)(err));
            }
        }
        sync(esp).await?;
        for (_, to) in &files {
            let file = dir.join(to);
            tokio::fs::rename(dir.join(format!("{to}.new")), &file)
                .await
                .map_err(io_failed(&file))?;
        }
        let file = entry_file(esp, name);
        if let Some(entries) = file.parent() {
            tokio::fs::create_dir_all(entries)
                .await
                .map_err(io_failed(entries))?;
        }
        tokio::fs::write(&file, &entry)
            .await
            .map_err(io_failed(&file))?;
        sync(esp).await?;
    }
    Ok(())
}

async fn sync(esp: &Path) -> CoreResult<()> {
    if cfg!(unix) {
        run("sync", &["--file-system", path_text(esp)?], QUICK).await?;
    }
    Ok(())
}

fn io_failed(path: &Path) -> impl FnOnce(std::io::Error) -> CoreError {
    let path = path.display().to_string();
    move |err| CoreError::Hypervisor(format!("failed to use {path}: {err}"))
}

fn path_text(path: &Path) -> CoreResult<&str> {
    path.to_str().ok_or_else(|| unexpected("the file system"))
}

/// Installs all updates in the mounted environment. It runs there as a container, so that
/// maintainer scripts cannot restart or change anything of the running system.
async fn update_system() -> CoreResult<()> {
    for args in [
        ["update"].as_slice(),
        &[
            "--assume-yes",
            "--option",
            "Dpkg::Options::=--force-confold",
            "dist-upgrade",
        ],
        &["--assume-yes", "autoremove"],
    ] {
        let mut command = Command::new("systemd-nspawn");
        command
            .args(["--quiet", "--register=no", "--resolv-conf=replace-host"])
            .arg(format!("--directory={MOUNT_DIR}"))
            .args(["--setenv=DEBIAN_FRONTEND=noninteractive", "--", "apt-get"])
            .args(args);
        run_command(&mut command, UPDATE).await?;
    }
    Ok(())
}

/// Options of the running kernel with another root file system.
fn boot_options(command_line: &str, dataset: &str) -> String {
    let is_replaced = |option: &str| {
        let name = option.split('=').next().unwrap_or(option);
        matches!(name, "root" | "initrd" | "BOOT_IMAGE" | "panic" | "boot")
    };
    let kept = command_line
        .split_ascii_whitespace()
        .filter(|option| !is_replaced(option));
    let mut options = vec![format!("root=ZFS={dataset}"), "boot=zfs".to_owned()];
    options.extend(kept.map(str::to_owned));
    options.push(PANIC_OPTION.to_owned());
    options.join(" ")
}

/// Sorts `6.8.0-9` before `6.8.0-31`.
fn version_key(version: &str) -> Vec<(u64, String)> {
    let mut parts = Vec::new();
    for part in version.split(['.', '-', '+', '~']) {
        parts.push((part.parse().unwrap_or(0), part.to_owned()));
    }
    parts
}

/// What the firmware remembers for the boot loader.
async fn loader_variable(name: &str) -> Option<String> {
    let path = format!("/sys/firmware/efi/efivars/{name}-{LOADER_VENDOR}");
    parse_variable(&tokio::fs::read(path).await.ok()?)
}

/// Four bytes with attributes and UTF-16 that ends with a zero.
fn parse_variable(content: &[u8]) -> Option<String> {
    let units: Vec<u16> = content
        .get(4..)?
        .as_chunks()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|unit| *unit != 0)
        .collect();
    String::from_utf16(&units)
        .ok()
        .filter(|text| !text.is_empty())
}

/// For `bootctl`, the default is whatever starts next, so what the firmware knows goes first.
fn parse_entries(list: &Value, default: Option<&str>, next: Option<&str>) -> Vec<Entry> {
    let entries = list.as_array().into_iter().flatten();
    entries
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?;
            let environment = id.strip_prefix(ENTRY_PREFIX)?.strip_suffix(".conf")?;
            let starts_next = entry.get("isDefault").and_then(Value::as_bool);
            Some(Entry {
                environment: environment.to_owned(),
                is_default: match default {
                    Some(default) => default == id,
                    None => next.is_none() && starts_next.unwrap_or(false),
                },
                is_next: next == Some(id),
            })
        })
        .collect()
}

fn parse_datasets(text: &str, parent: &str) -> Vec<(String, u64, u64)> {
    text.lines()
        .filter_map(|line| {
            let mut columns = line.split('\t');
            let name = columns.next()?.strip_prefix(parent)?.strip_prefix('/')?;
            let created = columns.next()?.parse().ok()?;
            let used = columns.next()?.parse().ok()?;
            Some((name.to_owned(), created, used))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_is_adapted() {
        let running = "BOOT_IMAGE=/vmlinuz root=ZFS=rpool/ROOT/a boot=zfs quiet console=ttyS0 \
                       initrd=\\x panic=5\n";
        assert_eq!(
            boot_options(running, "rpool/ROOT/b"),
            "root=ZFS=rpool/ROOT/b boot=zfs quiet console=ttyS0 panic=30"
        );
    }

    #[test]
    fn answers_of_the_tools_are_understood() -> Result<(), serde_json::Error> {
        // This is what `bootctl` says while a single start of "b" is planned.
        let list = serde_json::from_str(
            r#"[{"id":"whiter-a.conf","isDefault":false},{"id":"auto-windows"},
                {"id":"whiter-b.conf","isDefault":true}]"#,
        )?;
        let seen = |default, next| -> Vec<_> {
            parse_entries(&list, default, next)
                .into_iter()
                .map(|entry| (entry.environment, entry.is_default, entry.is_next))
                .collect()
        };
        let (a, b) = ("a".to_owned(), "b".to_owned());
        assert_eq!(
            seen(Some("whiter-a.conf"), Some("whiter-b.conf")),
            [(a.clone(), true, false), (b.clone(), false, true)]
        );
        assert_eq!(
            seen(None, Some("whiter-b.conf")),
            [(a.clone(), false, false), (b.clone(), false, true)]
        );
        assert_eq!(seen(None, None), [(a, false, false), (b, true, false)]);

        assert_eq!(
            parse_variable(b"\x07\0\0\0a\0.\0c\0\0\0").as_deref(),
            Some("a.c")
        );
        assert_eq!(parse_variable(b"\x07\0\0\0\0\0"), None);
        assert_eq!(parse_variable(b"\x07"), None);

        let datasets = "rpool/ROOT\t1\t2\nrpool/ROOT/a\t100\t5\nrpool/ROOT/b\t200\t6\n";
        assert_eq!(
            parse_datasets(datasets, "rpool/ROOT"),
            [("a".to_owned(), 100, 5), ("b".to_owned(), 200, 6)]
        );
        Ok(())
    }

    #[test]
    fn every_system_disk_gets_the_newest_kernel_that_can_start() -> CoreResult<()> {
        let runtime = tokio::runtime::Runtime::new().map_err(io_failed(Path::new("tokio")))?;
        let dir = tempfile::tempdir().map_err(io_failed(Path::new("temp")))?;
        let write = |path: &str, text: &str| -> CoreResult<()> {
            let path = dir.path().join(path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(io_failed(parent))?;
            }
            std::fs::write(&path, text).map_err(io_failed(&path))
        };
        for (version, modules) in [
            ("6.12.9-amd64", "updates/dkms/zfs.ko.xz: x\n"),
            ("6.12.48-amd64", "updates/dkms/zfs.ko.xz: x\n"),
            ("6.12.57-amd64", "kernel/fs/ext4/ext4.ko.xz:\n"),
        ] {
            write(&format!("root/boot/vmlinuz-{version}"), version)?;
            write(&format!("root/boot/initrd.img-{version}"), "initrd")?;
            write(&format!("root/lib/modules/{version}/modules.dep"), modules)?;
        }
        write("boot/efi/EFI/whiter/a/linux", "old")?;
        write("boot/efi-2/EFI/whiter/a/linux", "old")?;
        std::fs::create_dir_all(dir.path().join("boot/efi-3")).map_err(io_failed(dir.path()))?;

        let first = dir.path().join("boot/efi");
        let mut esps = other_partitions(&first);
        assert_eq!(esps, [dir.path().join("boot/efi-2")]);
        esps.insert(0, first);
        let root = dir.path().join("root");
        let install = |dataset, root| {
            let work = install_kernel(&esps, dataset, root, "quiet root=ZFS=x");
            runtime.block_on(work)
        };
        install("rpool/ROOT/a", &root)?;
        for esp in &esps {
            let read = |path: PathBuf| std::fs::read_to_string(&path).map_err(io_failed(&path));
            assert_eq!(read(kernel_dir(esp, "a").join("linux"))?, "6.12.48-amd64");
            assert!(!kernel_dir(esp, "a").join("linux.new").exists());
            let entry = read(entry_file(esp, "a"))?;
            assert!(entry.contains("title WhiteR VE (a, Linux 6.12.48-amd64)\n"));
            assert!(entry.ends_with("options root=ZFS=rpool/ROOT/a boot=zfs quiet panic=30\n"));
        }
        assert!(install("rpool/ROOT/b", dir.path()).is_err());
        Ok(())
    }

    #[test]
    fn versions_and_names() {
        let mut versions = ["6.8.0-31-generic", "6.8.0-9-generic", "6.11.0-1-generic"];
        versions.sort_by_key(|version| version_key(version));
        assert_eq!(
            versions,
            ["6.8.0-9-generic", "6.8.0-31-generic", "6.11.0-1-generic"]
        );
        for bad in ["", "a/b", "-x", "a b", "a@b"] {
            assert!(validate_boot_environment_name(bad).is_err(), "{bad}");
        }
        assert!(validate_boot_environment_name("whiter-os-2026.12-b").is_ok());
    }
}
