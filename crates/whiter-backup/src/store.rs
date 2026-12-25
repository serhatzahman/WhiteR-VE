//! Where copies are kept, those of other sites as well as backups.
//!
//! ```text
//! <source>/<workload>/chunks/<first byte>/<name>
//! <source>/<workload>/points/<arrived>-<protected until>-<id>
//! <source>/<workload>/holds/<id>_<holder>
//! ```
//!
//! Chunks are shared by the points of one workload only, so that nobody can find out what others
//! store. Their names are derived with the key as well, because a plain digest would tell whether
//! a known file is among them.
//!
//! How long a point is protected is decided once, when it arrives. Nothing in this module removes
//! it earlier, whatever the settings say by then.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use chrono::{DateTime, SecondsFormat, Utc};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tracing::warn;
use uuid::Uuid;
use whiter_core::{CoreError, CoreResult, Progress, WorkloadKind};
use zeroize::Zeroizing;

use crate::chunk::{CHUNK_BYTES, Digest, pack, unpack};
use crate::point::Point;
use crate::retention::Retention;
use crate::{immutable, validate_name};

const NONCE_BYTES: usize = 12;
/// Enough for the description of 12 TiB.
const MAX_POINT_BYTES: usize = 512 * 1024 * 1024;
const MAX_SUMMARY_BYTES: u32 = 1024 * 1024;
/// Part of the file system that is left free, because other things on it need space as well.
#[cfg(target_os = "linux")]
const RESERVED_PERCENT: u64 = 5;

/// How a new point is protected from being deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Protection {
    pub time: Duration,
    /// Also makes the file system refuse it. Only possible if [`crate::can_be_immutable`].
    pub immutable: bool,
}

/// A workload that has copies here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Replica {
    pub source: String,
    pub workload_id: Uuid,
    /// From the newest point.
    pub name: String,
    pub vmid: u32,
    pub kind: WorkloadKind,
    pub project_id: String,
    /// Space it takes here.
    pub stored_bytes: u64,
    /// Oldest first.
    pub points: Vec<ReplicaPoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplicaPoint {
    pub id: Uuid,
    pub taken_utc: String,
    pub disk_bytes: u64,
    /// Cannot be deleted earlier.
    pub protected_until_utc: Option<String>,
}

/// What can be told about a point without reading all of it.
#[derive(Clone, Serialize, Deserialize)]
struct Summary {
    taken_utc: String,
    name: String,
    vmid: u32,
    kind: WorkloadKind,
    project_id: String,
    disk_bytes: u64,
}

/// Name of the file of a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    /// In milliseconds, like `until`.
    arrived: u64,
    until: u64,
    id: Uuid,
}

impl Entry {
    fn of(path: &Path) -> Option<Self> {
        let (arrived, rest) = name_of(path).split_once('-')?;
        let (until, id) = rest.split_once('-')?;
        Some(Self {
            arrived: arrived.parse().ok()?,
            until: until.parse().ok()?,
            id: id.parse().ok()?,
        })
    }

    fn file_name(&self) -> String {
        format!("{:015}-{:015}-{}", self.arrived, self.until, self.id)
    }

    fn is_protected(&self, now: u64) -> bool {
        self.until > now
    }
}

fn time_of(millis: u64) -> DateTime<Utc> {
    let millis = i64::try_from(millis).unwrap_or(i64::MAX);
    DateTime::from_timestamp_millis(millis).unwrap_or(DateTime::<Utc>::MAX_UTC)
}

fn now_millis() -> u64 {
    u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0)
}

pub struct PointStore {
    root: PathBuf,
    cipher: Aes256Gcm,
    name_key: Zeroizing<[u8; 32]>,
}

pub(crate) fn failed(action: &str, path: &Path) -> impl FnOnce(io::Error) -> CoreError {
    let context = format!("failed to {action} {}", path.display());
    move |err| CoreError::Storage(format!("{context}: {err}"))
}

pub(crate) fn entries(dir: &Path) -> CoreResult<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.map_err(failed("read", dir))?,
    };
    let mut paths = Vec::new();
    for entry in entries {
        paths.push(entry.map_err(failed("read", dir))?.path());
    }
    paths.sort();
    Ok(paths)
}

fn name_of(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
}

fn no_such_copy() -> CoreError {
    CoreError::NotFound("there is no such copy".to_owned())
}

pub(crate) fn create_dir(path: &Path) -> CoreResult<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path).map_err(failed("create", path))
}

/// Either the whole file appears or nothing.
pub(crate) fn write_file(path: &Path, content: &[u8]) -> CoreResult<()> {
    if let Some(dir) = path.parent() {
        create_dir(dir)?;
    }
    let draft = path.with_extension("new");
    let write = || -> io::Result<()> {
        let mut file = File::create(&draft)?;
        file.write_all(content)?;
        file.sync_all()?;
        std::fs::rename(&draft, path)?;
        #[cfg(unix)]
        if let Some(dir) = path.parent() {
            File::open(dir)?.sync_all()?;
        }
        Ok(())
    };
    write().map_err(failed("write", path))
}

fn remove_file(path: &Path) -> CoreResult<()> {
    immutable::set(path, false)?;
    std::fs::remove_file(path).map_err(failed("remove", path))
}

fn summary_purpose(workload: Uuid) -> Vec<u8> {
    [b"summary", &workload.as_bytes()[..]].concat()
}

impl PointStore {
    /// `key` must be random and must not be lost.
    pub fn open(root: PathBuf, key: &[u8; 32]) -> CoreResult<Self> {
        create_dir(&root)?;
        let derive = |purpose: &[u8]| -> [u8; 32] {
            let hash = Sha256::new().chain_update(purpose).chain_update(key);
            hash.finalize().into()
        };
        let content_key = Zeroizing::new(derive(b"whiter-replica-content-v2"));
        Ok(Self {
            root,
            cipher: Aes256Gcm::new(content_key.as_ref().into()),
            name_key: Zeroizing::new(derive(b"whiter-replica-names-v2")),
        })
    }

    /// Chunks must not disappear while a point that needs them is being added. Other hosts can
    /// use the same directory.
    fn lock(dir: &Path) -> CoreResult<File> {
        create_dir(dir)?;
        let path = dir.join("lock");
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(failed("open", &path))?;
        match file.lock() {
            // Some network file systems cannot. A workload is only copied by one host at a time.
            Err(err) if err.kind() == ErrorKind::Unsupported => {}
            result => result.map_err(failed("lock", &path))?,
        }
        Ok(file)
    }

    fn dir(&self, source: &str, workload: Uuid) -> CoreResult<PathBuf> {
        validate_name(source)?;
        Ok(self.root.join(source).join(workload.to_string()))
    }

    fn chunk_name(&self, digest: &Digest) -> String {
        let hash = Sha256::new()
            .chain_update(self.name_key.as_ref())
            .chain_update(digest.as_ref());
        hex::encode(hash.finalize())
    }

    fn chunk_path(&self, dir: &Path, digest: &Digest) -> PathBuf {
        let name = self.chunk_name(digest);
        let group = name.get(..2).unwrap_or_default().to_owned();
        dir.join("chunks").join(group).join(name)
    }

    fn encrypt(&self, purpose: &[u8], content: &[u8]) -> CoreResult<Vec<u8>> {
        let mut nonce = [0; NONCE_BYTES];
        OsRng.fill_bytes(&mut nonce);
        let packed = Zeroizing::new(pack(content));
        let payload = Payload {
            msg: &packed,
            aad: purpose,
        };
        let encrypted = self.cipher.encrypt(Nonce::from_slice(&nonce), payload);
        let encrypted = encrypted
            .map_err(|_| CoreError::Crypto("failed to encrypt a stored copy".to_owned()))?;
        Ok([&nonce[..], &encrypted].concat())
    }

    fn decrypt(&self, purpose: &[u8], content: &[u8], limit: usize) -> Option<Vec<u8>> {
        let (nonce, encrypted) = content.split_at_checked(NONCE_BYTES)?;
        let payload = Payload {
            msg: encrypted,
            aad: purpose,
        };
        let decrypted = self.cipher.decrypt(Nonce::from_slice(nonce), payload);
        unpack(&Zeroizing::new(decrypted.ok()?), limit)
    }

    /// Which of the chunks still have to be sent.
    pub fn missing(
        &self,
        source: &str,
        workload: Uuid,
        digests: &[Digest],
    ) -> CoreResult<Vec<Digest>> {
        let dir = self.dir(source, workload)?;
        let is_missing = |digest: &&Digest| !self.chunk_path(&dir, digest).is_file();
        Ok(digests.iter().filter(is_missing).copied().collect())
    }

    pub fn put_chunk(
        &self,
        source: &str,
        workload: Uuid,
        digest: Digest,
        content: &[u8],
    ) -> CoreResult<()> {
        if content.is_empty() || content.len() > CHUNK_BYTES || Digest::of(content) != digest {
            return Err(CoreError::Validation(
                "the content does not match its digest".to_owned(),
            ));
        }
        let dir = self.dir(source, workload)?;
        let path = self.chunk_path(&dir, &digest);
        if path.is_file() {
            return Ok(());
        }
        self.ensure_space()?;
        let encrypted = self.encrypt(digest.as_ref(), content)?;
        let _lock = Self::lock(&dir)?;
        if path.is_file() {
            return Ok(());
        }
        write_file(&path, &encrypted)
    }

    pub fn chunk(&self, source: &str, workload: Uuid, digest: Digest) -> CoreResult<Vec<u8>> {
        let path = self.chunk_path(&self.dir(source, workload)?, &digest);
        let content = std::fs::read(&path).map_err(failed("read", &path))?;
        self.decrypt(digest.as_ref(), &content, CHUNK_BYTES)
            .filter(|content| Digest::of(content) == digest)
            .ok_or_else(|| CoreError::Crypto(format!("{} is damaged", path.display())))
    }

    #[cfg(target_os = "linux")]
    fn ensure_space(&self) -> CoreResult<()> {
        let usage = nix::sys::statvfs::statvfs(&self.root)
            .map_err(|err| CoreError::Storage(format!("failed to look for free space: {err}")))?;
        if usage.blocks_available() * 100 < usage.blocks() * RESERVED_PERCENT {
            return Err(CoreError::Conflict(
                "there is no space for more copies".to_owned(),
            ));
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)]
    fn ensure_space(&self) -> CoreResult<()> {
        Ok(())
    }

    /// Adds a point whose chunks are all here, and removes those that `retention` does not want
    /// any more.
    pub fn add_point(
        &self,
        source: &str,
        point: &Point,
        retention: &Retention,
        protection: Protection,
    ) -> CoreResult<()> {
        point.validate()?;
        retention.validate()?;
        let workload = point.workload.id;
        let dir = self.dir(source, workload)?;
        let encode = |err| CoreError::Storage(format!("failed to encode a copy: {err}"));
        let content = Zeroizing::new(serde_json::to_vec(point).map_err(encode)?);
        let summary = Summary {
            taken_utc: point.taken_utc.clone(),
            name: point.workload.name.clone(),
            vmid: point.workload.vmid,
            kind: point.workload.kind,
            project_id: point.workload.project_id.clone(),
            disk_bytes: point.bytes(),
        };
        let summary = serde_json::to_vec(&summary).map_err(encode)?;
        let summary = self.encrypt(&summary_purpose(workload), &summary)?;
        let content = self.encrypt(workload.as_bytes(), &content)?;
        // At most a few kilobytes.
        let length = (summary.len() as u32).to_be_bytes();
        let content = [&length[..], &summary, &content].concat();

        let _lock = Self::lock(&dir)?;
        let known = self.point_files(&dir)?;
        if known.iter().any(|(entry, _)| entry.id == point.id) {
            // Sent again because the first answer got lost.
            return Ok(());
        }
        for digest in point.digests() {
            if !self.chunk_path(&dir, &digest).is_file() {
                return Err(CoreError::Conflict(format!("chunk {digest} is missing")));
            }
        }
        // Named after the time of this host, because the source could say anything. The clock can
        // have been set back, but the newest point must be the last one.
        let last = known.last().map_or(0, |(entry, _)| entry.arrived + 1);
        let arrived = now_millis().max(last);
        let time = u64::try_from(protection.time.as_millis()).unwrap_or(u64::MAX);
        let entry = Entry {
            arrived,
            until: arrived.saturating_add(time).min(999_999_999_999_999),
            id: point.id,
        };
        let path = dir.join("points").join(entry.file_name());
        write_file(&path, &content)?;
        if protection.immutable && !protection.time.is_zero() {
            immutable::set(&path, true)?;
            for digest in point.digests() {
                immutable::set(&self.chunk_path(&dir, &digest), true)?;
            }
        }
        // The new one is safe, whatever happens to the old ones.
        if let Err(err) = self.prune(&dir, workload, retention) {
            warn!(source, %workload, error = %err, "failed to remove old copies");
        }
        Ok(())
    }

    fn prune(&self, dir: &Path, workload: Uuid, retention: &Retention) -> CoreResult<()> {
        let points = self.point_files(dir)?;
        let times: Vec<_> = points.iter().map(|(p, _)| time_of(p.arrived)).collect();
        let wanted = retention.keeps(&times);
        let unwanted = points.iter().zip(wanted).filter(|(_, wanted)| !wanted);
        let unwanted: Vec<Uuid> = unwanted.map(|((entry, _), _)| entry.id).collect();
        self.remove_points(dir, workload, &points, &unwanted)
            .map(|_| ())
    }

    /// Removes those that are neither protected nor in use, and what only they needed.
    fn remove_points(
        &self,
        dir: &Path,
        workload: Uuid,
        points: &[(Entry, PathBuf)],
        unwanted: &[Uuid],
    ) -> CoreResult<usize> {
        let now = now_millis();
        let held = held_points(dir)?;
        let (old, kept): (Vec<_>, Vec<_>) = points.iter().partition(|(entry, _)| {
            unwanted.contains(&entry.id) && !entry.is_protected(now) && !held.contains(&entry.id)
        });
        if old.is_empty() {
            return Ok(0);
        }
        let mut needed = HashSet::new();
        // Before anything is deleted, because a point that cannot be read may need anything.
        for (_, path) in kept {
            let point = self.read_point(path, workload)?;
            needed.extend(point.digests().map(|digest| self.chunk_name(&digest)));
        }
        for (_, path) in &old {
            remove_file(path)?;
        }
        for group in entries(&dir.join("chunks"))? {
            for path in entries(&group)? {
                if !needed.contains(name_of(&path)) {
                    remove_file(&path)?;
                }
            }
        }
        Ok(old.len())
    }

    /// Oldest first.
    fn point_files(&self, dir: &Path) -> CoreResult<Vec<(Entry, PathBuf)>> {
        let files = entries(&dir.join("points"))?;
        let files = files.into_iter().filter(|path| path.extension().is_none());
        Ok(files
            .filter_map(|path| Some((Entry::of(&path)?, path)))
            .collect())
    }

    fn read_point(&self, path: &Path, workload: Uuid) -> CoreResult<Point> {
        let content = std::fs::read(path).map_err(failed("read", path))?;
        let point = content.split_at_checked(4).and_then(|(length, rest)| {
            let length = u32::from_be_bytes(length.try_into().ok()?);
            let content = rest.get(usize::try_from(length).ok()?..)?;
            let content = self.decrypt(workload.as_bytes(), content, MAX_POINT_BYTES);
            serde_json::from_slice(&Zeroizing::new(content?)).ok()
        });
        point.ok_or_else(|| CoreError::Crypto(format!("{} is damaged", path.display())))
    }

    fn read_summary(&self, path: &Path, workload: Uuid) -> CoreResult<Summary> {
        let read = || -> io::Result<Vec<u8>> {
            let mut file = File::open(path)?;
            let mut length = [0; 4];
            file.read_exact(&mut length)?;
            let length = u32::from_be_bytes(length).min(MAX_SUMMARY_BYTES);
            let mut summary = Vec::new();
            file.take(length.into()).read_to_end(&mut summary)?;
            Ok(summary)
        };
        let content = read().map_err(failed("read", path))?;
        let limit = MAX_SUMMARY_BYTES as usize;
        self.decrypt(&summary_purpose(workload), &content, limit)
            .and_then(|content| serde_json::from_slice(&content).ok())
            .ok_or_else(|| CoreError::Crypto(format!("{} is damaged", path.display())))
    }

    fn find_point(&self, dir: &Path, id: Option<Uuid>) -> CoreResult<(Entry, PathBuf)> {
        let files = self.point_files(dir)?;
        let mut newest_first = files.into_iter().rev();
        newest_first
            .find(|(entry, _)| id.is_none_or(|id| entry.id == id))
            .ok_or_else(no_such_copy)
    }

    /// The newest point if no id is given.
    pub fn point(&self, source: &str, workload: Uuid, id: Option<Uuid>) -> CoreResult<Point> {
        let (_, path) = self.find_point(&self.dir(source, workload)?, id)?;
        self.read_point(&path, workload)
    }

    pub fn list(&self) -> CoreResult<Vec<Replica>> {
        let mut replicas = Vec::new();
        for source in entries(&self.root)? {
            if !source.is_dir() {
                continue;
            }
            for dir in entries(&source)? {
                let Ok(workload) = name_of(&dir).parse::<Uuid>() else {
                    continue;
                };
                match self.describe(name_of(&source), workload) {
                    Ok(replica) => replicas.push(replica),
                    // The first copy may still be on its way.
                    Err(CoreError::NotFound(_)) => {}
                    Err(err) => warn!(dir = %dir.display(), error = %err, "unreadable copy"),
                }
            }
        }
        Ok(replicas)
    }

    pub fn describe(&self, source: &str, workload: Uuid) -> CoreResult<Replica> {
        let dir = self.dir(source, workload)?;
        let mut points = Vec::new();
        let mut newest = None;
        for (entry, path) in self.point_files(&dir)? {
            let summary = self.read_summary(&path, workload)?;
            let until = (entry.until > entry.arrived)
                .then(|| time_of(entry.until).to_rfc3339_opts(SecondsFormat::Secs, true));
            points.push(ReplicaPoint {
                id: entry.id,
                taken_utc: summary.taken_utc.clone(),
                disk_bytes: summary.disk_bytes,
                protected_until_utc: until,
            });
            newest = Some(summary);
        }
        let newest = newest.ok_or_else(no_such_copy)?;
        let mut stored_bytes = 0;
        for group in entries(&dir.join("chunks"))? {
            for path in entries(&group)? {
                stored_bytes += std::fs::metadata(&path).map_or(0, |data| data.len());
            }
        }
        Ok(Replica {
            source: source.to_owned(),
            workload_id: workload,
            name: newest.name,
            vmid: newest.vmid,
            kind: newest.kind,
            project_id: newest.project_id,
            stored_bytes,
            points,
        })
    }

    /// Reads everything a point consists of.
    pub fn check(
        &self,
        source: &str,
        workload: Uuid,
        id: Uuid,
        progress: &Progress,
    ) -> CoreResult<()> {
        let point = self.point(source, workload, Some(id))?;
        let digests: HashSet<Digest> = point.digests().collect();
        progress.restart(digests.len() as u64 * CHUNK_BYTES as u64);
        for digest in digests {
            self.chunk(source, workload, digest)?;
            progress.advance(CHUNK_BYTES as u64);
        }
        Ok(())
    }

    /// Keeps a point from being removed while something uses it. Holding it twice is fine.
    pub fn hold(&self, source: &str, workload: Uuid, id: Uuid, holder: Uuid) -> CoreResult<()> {
        let dir = self.dir(source, workload)?;
        let _lock = Self::lock(&dir)?;
        self.find_point(&dir, Some(id))?;
        write_file(&hold_path(&dir, id, holder), b"")
    }

    pub fn release(&self, source: &str, workload: Uuid, id: Uuid, holder: Uuid) -> CoreResult<()> {
        let path = hold_path(&self.dir(source, workload)?, id, holder);
        match std::fs::remove_file(&path) {
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            result => result.map_err(failed("remove", &path)),
        }
    }

    pub fn delete_point(&self, source: &str, workload: Uuid, id: Uuid) -> CoreResult<()> {
        let dir = self.dir(source, workload)?;
        let _lock = Self::lock(&dir)?;
        let (entry, _) = self.find_point(&dir, Some(id))?;
        if entry.is_protected(now_millis()) {
            return Err(protected(&entry));
        }
        let points = self.point_files(&dir)?;
        match self.remove_points(&dir, workload, &points, &[id])? {
            0 => Err(in_use()),
            _ => Ok(()),
        }
    }

    /// Deletes all copies of a workload.
    pub fn delete(&self, source: &str, workload: Uuid) -> CoreResult<()> {
        let dir = self.dir(source, workload)?;
        if !dir.exists() {
            return Err(no_such_copy());
        }
        {
            let _lock = Self::lock(&dir)?;
            let now = now_millis();
            let points = self.point_files(&dir)?;
            if let Some((entry, _)) = points.iter().find(|(entry, _)| entry.is_protected(now)) {
                return Err(protected(entry));
            }
            if !held_points(&dir)?.is_empty() {
                return Err(in_use());
            }
            for (_, path) in &points {
                remove_file(path)?;
            }
            for group in entries(&dir.join("chunks"))? {
                for path in entries(&group)? {
                    remove_file(&path)?;
                }
            }
        }
        std::fs::remove_dir_all(&dir).map_err(failed("remove", &dir))
    }
}

fn hold_path(dir: &Path, id: Uuid, holder: Uuid) -> PathBuf {
    // Without a real extension, which would be replaced while the file is written.
    dir.join("holds").join(format!("{id}_{holder}"))
}

fn held_points(dir: &Path) -> CoreResult<HashSet<Uuid>> {
    let holds = entries(&dir.join("holds"))?;
    let holds = holds.iter().filter_map(|path| {
        let (id, _) = name_of(path).split_once('_')?;
        id.parse().ok()
    });
    Ok(holds.collect())
}

fn protected(entry: &Entry) -> CoreError {
    let until = time_of(entry.until).to_rfc3339_opts(SecondsFormat::Secs, true);
    CoreError::Conflict(format!(
        "the copy {} is protected until {until} and cannot be deleted by anyone",
        entry.id
    ))
}

fn in_use() -> CoreError {
    CoreError::Conflict("a workload is running from this copy or it is being tested".to_owned())
}

#[cfg(test)]
mod tests {
    use whiter_core::{MemorySpec, MemoryUnit, Workload, WorkloadKind, WorkloadStatus};

    use super::*;
    use crate::point::DiskImage;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn point(id: Uuid, minute: u32, chunks: &[&[u8]]) -> CoreResult<Point> {
        let digests = chunks.iter().map(|chunk| Some(Digest::of(chunk)));
        Ok(Point {
            id: Uuid::new_v4(),
            taken_utc: format!("2027-01-01T00:{minute:02}:00Z"),
            keep: 1,
            workload: Workload {
                id,
                vmid: 100,
                project_id: "p".to_owned(),
                name: "web".to_owned(),
                kind: WorkloadKind::KvmVm,
                status: WorkloadStatus::Running,
                node: "n".to_owned(),
                vcpus: 1,
                memory: MemorySpec::new(256, MemoryUnit::Mb)?,
                ip_address: None,
                tailscale_dns: None,
                shielded_vtpm: false,
                vm: None,
                container: None,
                stack: None,
                network_policy: Default::default(),
                migration: None,
                revision: 1,
            },
            files: Vec::new(),
            key: Some(Zeroizing::new("0123".to_owned())),
            disks: vec![DiskImage {
                id: "disk0".to_owned(),
                size_gib: 1,
                bytes: (chunks.len() as u64 * CHUNK_BYTES as u64) + 1,
                chunks: digests.chain([None]).collect(),
            }],
        })
    }

    #[test]
    fn copies_are_complete_encrypted_and_pruned() -> TestResult {
        let dir = tempfile::tempdir()?;
        let store = PointStore::open(dir.path().to_owned(), &[7; 32])?;
        let id = Uuid::new_v4();
        let (old, both, new) = (&b"only at first"[..], &b"always"[..], &b"later"[..]);
        let one = Retention::last(1);
        let open = Protection::default();
        let first = point(id, 1, &[old, both])?;
        let digests: Vec<Digest> = first.digests().collect();
        assert_eq!(store.missing("home", id, &digests)?, digests);
        store.put_chunk("home", id, Digest::of(old), old)?;
        // Not everything is here yet.
        assert!(store.add_point("home", &first, &one, open).is_err());
        assert!(store.list()?.is_empty());
        assert!(store.put_chunk("home", id, Digest::of(both), old).is_err());
        store.put_chunk("home", id, Digest::of(both), both)?;
        store.add_point("home", &first, &one, open)?;
        store.add_point("home", &first, &one, open)?;
        assert_eq!(store.list()?[0].points.len(), 1);
        assert_eq!(store.point("home", id, None)?.id, first.id);
        assert_eq!(store.chunk("home", id, Digest::of(old))?, old);
        store.check("home", id, first.id, &Progress::default())?;

        // Nobody else sees them, and nothing can be read without the key.
        assert_eq!(store.missing("other", id, &digests)?, digests);
        let other = PointStore::open(dir.path().to_owned(), &[8; 32])?;
        assert!(other.point("home", id, None).is_err());
        assert!(other.list()?.is_empty());

        store.put_chunk("home", id, Digest::of(new), new)?;
        let second = point(id, 2, &[both, new])?;
        store.add_point("home", &second, &one, open)?;
        let replicas = store.list()?;
        assert_eq!(replicas.len(), 1);
        assert_eq!(replicas[0].points.len(), 1);
        assert_eq!(replicas[0].points[0].id, second.id);
        assert!(store.point("home", id, Some(first.id)).is_err());
        assert_eq!(store.missing("home", id, &digests)?, [Digest::of(old)]);

        let mut wrong = point(id, 3, &[both])?;
        wrong.disks[0].chunks.pop();
        assert!(store.add_point("home", &wrong, &one, open).is_err());
        assert!(store.missing("../x", id, &digests).is_err());
        store.delete("home", id)?;
        assert!(store.delete("home", id).is_err());
        assert!(store.list()?.is_empty());
        Ok(())
    }

    #[test]
    fn protected_and_used_points_stay() -> TestResult {
        let dir = tempfile::tempdir()?;
        let store = PointStore::open(dir.path().to_owned(), &[7; 32])?;
        let (id, holder) = (Uuid::new_v4(), Uuid::new_v4());
        let one = Retention::last(1);
        let content = b"content";
        store.put_chunk("home", id, Digest::of(content), content)?;
        let hour = Protection {
            time: Duration::from_secs(3600),
            immutable: false,
        };
        let points = [1, 2, 3, 4].map(|minute| point(id, minute, &[content]));
        let [protected, used, plain, last] = points;
        let (protected, used, plain, last) = (protected?, used?, plain?, last?);
        let ids = |store: &PointStore| -> CoreResult<Vec<Uuid>> {
            let known = store.describe("home", id)?;
            Ok(known.points.iter().map(|point| point.id).collect())
        };
        store.add_point("home", &protected, &one, hour)?;
        store.add_point("home", &used, &one, Protection::default())?;
        store.hold("home", id, used.id, holder)?;
        store.add_point("home", &plain, &one, Protection::default())?;
        store.add_point("home", &last, &one, Protection::default())?;
        assert_eq!(ids(&store)?, [protected.id, used.id, last.id]);
        let known = store.describe("home", id)?;
        assert!(known.points[0].protected_until_utc.is_some());
        assert!(known.points[1].protected_until_utc.is_none());

        assert!(store.delete_point("home", id, protected.id).is_err());
        assert!(store.delete_point("home", id, used.id).is_err());
        assert!(store.delete("home", id).is_err());
        store.release("home", id, used.id, holder)?;
        store.release("home", id, used.id, holder)?;
        store.delete_point("home", id, used.id)?;
        store.delete_point("home", id, last.id)?;
        assert!(store.hold("home", id, last.id, holder).is_err());
        assert_eq!(ids(&store)?, [protected.id]);
        assert!(store.delete("home", id).is_err());
        store.check("home", id, protected.id, &Progress::default())?;

        // Something happens to the disk of the repository.
        let chunk = store.chunk_path(&store.dir("home", id)?, &Digest::of(content));
        let mut damaged = std::fs::read(&chunk)?;
        damaged[20] ^= 1;
        std::fs::write(&chunk, damaged)?;
        let check = store.check("home", id, protected.id, &Progress::default());
        assert!(check.is_err());
        Ok(())
    }
}
