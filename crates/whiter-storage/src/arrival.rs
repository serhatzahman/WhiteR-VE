//! What all kinds of workloads have in common when they come from another host.
//!
//! Every workload has a private state directory called `<vmid>-<id>`. While it is still arriving,
//! the directory contains a description of what is on its way. The volumes count as incomplete
//! for the same time.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use uuid::Uuid;
use whiter_core::{
    CoreError, CoreResult, HostFile, MigrationDisk, MigrationOffer, Progress, SharedLink,
    validate_migration_name,
};

use crate::pool::{Pool, VolumeState};
use crate::process::{create_private_dir, io_error, remove_file, sync_directory, write_private};
use crate::relay::Relay;
use crate::transfer::Receiver;

const MARKER: &str = "incoming.json";
const GIB: u64 = 1 << 30;

/// Files that belong to a workload rather than to its host: names, and directories ending in `/`
/// for everything directly in them.
pub type FileNames = [&'static str];

fn is_listed(names: &FileNames, name: &str) -> bool {
    names.iter().any(|known| match known.strip_suffix('/') {
        Some(dir) => name.split_once('/').is_some_and(|(first, _)| first == dir),
        None => *known == name,
    })
}

/// Reads the files of a workload that exist.
pub fn read_host_files(dir: &Path, names: &FileNames) -> CoreResult<Vec<HostFile>> {
    let mut paths = Vec::new();
    for name in names {
        let path = dir.join(name);
        if !name.ends_with('/') {
            paths.push(((*name).to_owned(), path));
        } else if path.is_dir() {
            for entry in std::fs::read_dir(&path).map_err(io_error("read", &path))? {
                let entry = entry.map_err(io_error("read", &path))?;
                let name = format!("{name}{}", entry.file_name().to_string_lossy());
                // Skips lock files.
                if validate_migration_name(&name).is_ok() && entry.path().is_file() {
                    paths.push((name, entry.path()));
                }
            }
        }
    }
    paths.sort();
    let mut files = Vec::new();
    for (name, path) in paths {
        match std::fs::read(&path) {
            Ok(content) => files.push(HostFile { name, content }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(io_error("read", &path)(err)),
        }
    }
    Ok(files)
}

/// Refuses files that are not listed.
pub fn write_host_files(dir: &Path, files: &[HostFile], names: &FileNames) -> CoreResult<()> {
    for file in files {
        validate_migration_name(&file.name)?;
        if !is_listed(names, &file.name) {
            return Err(CoreError::Validation(format!(
                "{} is not a file of this kind of workload",
                file.name
            )));
        }
        let path = dir.join(&file.name);
        if let Some(parent) = path.parent() {
            create_private_dir(parent)?;
        }
        write_private(&path, &file.content)?;
    }
    Ok(())
}

/// Creates the state directory of a workload whose host has failed. Nothing changes if there is
/// one already.
pub fn adopt_state(dir: &Path, files: &[HostFile], names: &FileNames) -> CoreResult<()> {
    if dir.exists() {
        return Ok(());
    }
    // Under another name until it is complete, because its presence means that nothing has to
    // be taken over any more.
    let mut draft = dir.as_os_str().to_owned();
    draft.push(".new");
    let draft = PathBuf::from(draft);
    if draft.exists() {
        std::fs::remove_dir_all(&draft).map_err(io_error("remove", &draft))?;
    }
    create_private_dir(&draft)?;
    write_host_files(&draft, files, names)?;
    std::fs::rename(&draft, dir).map_err(io_error("create", dir))?;
    sync_directory(dir)
}

/// Creates the state directory of a workload that is about to arrive.
pub fn begin_arrival(dir: &Path, offer: &MigrationOffer, names: &FileNames) -> CoreResult<()> {
    create_private_dir(dir)?;
    let marker = MigrationOffer {
        files: Vec::new(),
        ..offer.clone()
    };
    let marker = serde_json::to_vec(&marker)
        .map_err(|err| CoreError::Hypervisor(format!("failed to encode a migration: {err}")))?;
    write_private(&dir.join(MARKER), &marker)?;
    write_host_files(dir, &offer.files, names)
}

/// What a workload was announced with, if it is still arriving.
pub fn arrival(dir: &Path) -> CoreResult<Option<MigrationOffer>> {
    let path = dir.join(MARKER);
    let content = match std::fs::read(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_error("read", &path)(err)),
    };
    serde_json::from_slice(&content)
        .map(Some)
        .map_err(|err| CoreError::Hypervisor(format!("{} is damaged: {err}", path.display())))
}

pub fn end_arrival(dir: &Path) -> CoreResult<()> {
    remove_file(&dir.join(MARKER))
}

/// Workloads that have a directory in `root`.
pub fn state_traces(root: &Path) -> CoreResult<Vec<(u32, Uuid)>> {
    let mut traces = Vec::new();
    for entry in std::fs::read_dir(root).map_err(io_error("read", root))? {
        let name = entry.map_err(io_error("read", root))?.file_name();
        let parts = name.to_str().and_then(|name| name.split_once('-'));
        if let Some((vmid, id)) = parts
            && let (Ok(vmid), Ok(id)) = (vmid.parse(), id.parse())
        {
            traces.push((vmid, id));
        }
    }
    Ok(traces)
}

pub fn disk_bytes(disk: &MigrationDisk) -> u64 {
    u64::from(disk.size_gib) * GIB
}

impl Pool {
    /// Creates an incomplete volume for a disk of another host, or checks that both hosts share
    /// it. The disks of a `restored` workload are always created.
    pub async fn expect(
        &self,
        volume: &str,
        disk: &MigrationDisk,
        key: Option<&str>,
        restored: bool,
    ) -> CoreResult<()> {
        if restored && !disk.shared {
            return self.create_target(volume, disk.size_gib, key).await;
        }
        let is_there = self.state(volume).await? == VolumeState::Complete;
        if self.is_shared() != disk.shared || (disk.shared && !is_there) {
            return Err(CoreError::Conflict(format!(
                "storage pool '{}' is not the same on both hosts",
                disk.pool
            )));
        }
        if disk.shared {
            return Ok(());
        }
        self.create_target(volume, disk.size_gib, key).await
    }

    /// Sends a volume nobody writes to. `dir` is the state directory of the workload.
    pub async fn send_disk(
        &self,
        volume: &str,
        disk: &MigrationDisk,
        key: Option<&str>,
        dir: &Path,
        link: &SharedLink,
        progress: &Arc<Progress>,
    ) -> CoreResult<()> {
        let before = progress.done();
        let socket = dir.join(format!("{}.out", disk.id));
        let relay = Relay::start(socket, Arc::clone(link), &disk.id, Arc::clone(progress))?;
        self.send(volume, disk.size_gib, key, &relay).await?;
        // Empty parts are not sent.
        progress.set(before + disk_bytes(disk), progress.total());
        Ok(())
    }

    /// Makes a volume that has arrived usable.
    pub async fn complete(&self, volume: &str, disk: &MigrationDisk, dir: &Path) -> CoreResult<()> {
        if disk.shared {
            return Ok(());
        }
        Receiver::new(dir, &disk.id).finish().await?;
        self.set_complete(volume, true).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;
    const NAMES: [&str; 2] = ["vars.fd", "tpm/"];

    fn file(name: &str) -> HostFile {
        HostFile {
            name: name.to_owned(),
            content: name.as_bytes().to_vec(),
        }
    }

    #[test]
    fn only_known_files_travel() -> TestResult {
        let root = tempfile::tempdir()?;
        let dir = root.path().join(format!("7-{}", Uuid::nil()));
        let files = [file("tpm/state"), file("vars.fd")];
        adopt_state(&dir, &files, &NAMES)?;
        std::fs::write(dir.join("qemu.pid"), "1")?;
        std::fs::write(dir.join("tpm/.lock"), "")?;
        assert_eq!(read_host_files(&dir, &NAMES)?, files);
        // What is there is not replaced.
        adopt_state(&dir, &[file("other")], &NAMES)?;
        assert_eq!(state_traces(root.path())?, [(7, Uuid::nil())]);

        let other = root.path().join("8");
        for name in ["qemu.pid", "../x", "incoming.json", "tpm2/x", "vars.fd/x"] {
            assert!(
                adopt_state(&other, &[file(name)], &NAMES).is_err(),
                "{name}"
            );
        }
        assert!(!other.exists());
        assert_eq!(state_traces(root.path())?.len(), 1);
        Ok(())
    }
}
