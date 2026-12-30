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

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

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
use crate::folder::{Folder, LocalFolder, Turn, join};
use crate::point::{Point, Unusual};
use crate::retention::Retention;
use crate::validate_name;

mod lists;

const NONCE_BYTES: usize = 12;
/// Enough for the description of 12 TiB.
const MAX_POINT_BYTES: usize = 512 * 1024 * 1024;
const MAX_SUMMARY_BYTES: u32 = 1024 * 1024;
/// Enough for the summary of every point with an ordinary name.
const START_BYTES: usize = 4096;
/// How long an answer about the chunks at a far place is good for. Nobody else changes them,
/// unless another host deletes a backup, and before a point is added they are looked up again.
const KNOWN_FOR: Duration = Duration::from_secs(600);
/// For work that nobody waits for, after an upload that took hours.
const LONG_PATIENCE: Duration = Duration::from_secs(1800);
const SHORT_PATIENCE: Duration = Duration::from_secs(60);
/// Workloads that are looked at side by side at a far place.
const PARALLEL_WORKLOADS: usize = 8;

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
    /// Set if its content looked as if someone had encrypted the disks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unusual: Option<Unusual>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unusual: Option<Unusual>,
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
    fn of(name: &str) -> Option<Self> {
        let (arrived, rest) = name.split_once('-')?;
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

    /// A point without protection has the time of its arrival as its end, and that time can lie
    /// ahead of the clock.
    fn is_protected(&self, now: u64) -> bool {
        self.until > self.arrived && self.until > now
    }
}

fn time_of(millis: u64) -> DateTime<Utc> {
    let millis = i64::try_from(millis).unwrap_or(i64::MAX);
    DateTime::from_timestamp_millis(millis).unwrap_or(DateTime::<Utc>::MAX_UTC)
}

fn now_millis() -> u64 {
    u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0)
}

/// Chunks of one workload at a far place, by the bytes of their names, with their sizes.
struct Known {
    chunks: HashMap<[u8; 32], u64>,
    since: Instant,
}

type KnownChunks = Arc<Mutex<Option<Known>>>;

pub struct PointStore {
    folder: Arc<dyn Folder>,
    cipher: Aes256Gcm,
    name_key: Zeroizing<[u8; 32]>,
    known: Mutex<HashMap<String, KnownChunks>>,
    /// Of points at far places. They never change.
    summaries: Mutex<HashMap<(Uuid, Uuid), Summary>>,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

fn no_such_copy() -> CoreError {
    CoreError::NotFound("there is no such copy".to_owned())
}

fn is_damaged(path: &str) -> CoreError {
    CoreError::Crypto(format!("{path} is damaged"))
}

fn chunk_path(dir: &str, name: &str) -> String {
    let group = name.get(..2).unwrap_or_default();
    format!("{dir}/chunks/{group}/{name}")
}

fn name_bytes(name: &str) -> Option<[u8; 32]> {
    let mut bytes = [0; 32];
    hex::decode_to_slice(name, &mut bytes).ok()?;
    Some(bytes)
}

fn summary_purpose(workload: Uuid) -> Vec<u8> {
    [b"summary", &workload.as_bytes()[..]].concat()
}

impl PointStore {
    /// Uses a directory of this host. `key` must be random and must not be lost.
    pub fn open(root: PathBuf, key: &[u8; 32]) -> CoreResult<Self> {
        Self::over(Arc::new(LocalFolder::new(root)), key)
    }

    pub fn over(folder: Arc<dyn Folder>, key: &[u8; 32]) -> CoreResult<Self> {
        folder.prepare()?;
        let derive = |purpose: &[u8]| -> [u8; 32] {
            let hash = Sha256::new().chain_update(purpose).chain_update(key);
            hash.finalize().into()
        };
        let content_key = Zeroizing::new(derive(b"whiter-replica-content-v2"));
        Ok(Self {
            folder,
            cipher: Aes256Gcm::new(content_key.as_ref().into()),
            name_key: Zeroizing::new(derive(b"whiter-replica-names-v2")),
            known: Mutex::default(),
            summaries: Mutex::default(),
        })
    }

    /// Chunks must not disappear while a point that needs them is being added. Other hosts can
    /// use the same directory.
    fn lock(&self, dir: &str, patience: Duration) -> CoreResult<Box<dyn Turn>> {
        self.folder.lock(dir, patience)
    }

    #[allow(clippy::unused_self)]
    fn dir(&self, source: &str, workload: Uuid) -> CoreResult<String> {
        validate_name(source)?;
        Ok(format!("{source}/{workload}"))
    }

    fn chunk_name(&self, digest: &Digest) -> String {
        let hash = Sha256::new()
            .chain_update(self.name_key.as_ref())
            .chain_update(digest.as_ref());
        hex::encode(hash.finalize())
    }

    /// Asks a far place which chunks it has, unless that is known.
    fn known_chunks<T>(
        &self,
        dir: &str,
        is_fresh: bool,
        with: impl FnOnce(&mut HashMap<[u8; 32], u64>) -> T,
    ) -> CoreResult<T> {
        let known = {
            let mut all = lock(&self.known);
            // Whoever still uses one of them has it.
            all.retain(|_, known| {
                let is_new = |known: &Known| known.since.elapsed() < KNOWN_FOR;
                known
                    .try_lock()
                    .map_or(true, |known| known.as_ref().is_none_or(is_new))
            });
            Arc::clone(all.entry(dir.to_owned()).or_default())
        };
        let mut known = lock(&known);
        let old = known.take();
        let old = old.filter(|known| !is_fresh && known.since.elapsed() < KNOWN_FOR);
        let current = match old {
            Some(known) => known,
            None => {
                let since = Instant::now();
                let files = self.folder.tree(&join(dir, "chunks"))?;
                let chunks = files.into_iter().filter_map(|file| {
                    let (_, name) = file.path.rsplit_once('/')?;
                    Some((name_bytes(name)?, file.bytes))
                });
                Known {
                    chunks: chunks.collect(),
                    since,
                }
            }
        };
        Ok(with(&mut known.insert(current).chunks))
    }

    /// Those of `digests` that are not here.
    fn without_chunk(
        &self,
        dir: &str,
        digests: impl Iterator<Item = Digest>,
        is_fresh: bool,
    ) -> CoreResult<Vec<Digest>> {
        if self.folder.is_far() {
            return self.known_chunks(dir, is_fresh, |known| {
                let is_missing = |digest: &Digest| {
                    let name = name_bytes(&self.chunk_name(digest));
                    !name.is_some_and(|name| known.contains_key(&name))
                };
                digests.filter(is_missing).collect()
            });
        }
        let mut missing = Vec::new();
        for digest in digests {
            if !self
                .folder
                .has(&chunk_path(dir, &self.chunk_name(&digest)))?
            {
                missing.push(digest);
            }
        }
        Ok(missing)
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
        self.without_chunk(&dir, digests.iter().copied(), false)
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
        let name = self.chunk_name(&digest);
        let path = chunk_path(&dir, &name);
        if self.folder.is_far() {
            // Whoever else sends it sends the same, and it appears as a whole or not at all.
            if self
                .without_chunk(&dir, [digest].into_iter(), false)?
                .is_empty()
            {
                return Ok(());
            }
            let encrypted = self.encrypt(digest.as_ref(), content)?;
            self.folder.write(&path, &encrypted)?;
            return self.known_chunks(&dir, false, |known| {
                if let Some(name) = name_bytes(&name) {
                    known.insert(name, encrypted.len() as u64);
                }
            });
        }
        if self.folder.has(&path)? {
            return Ok(());
        }
        self.folder.ensure_space()?;
        let encrypted = self.encrypt(digest.as_ref(), content)?;
        let _turn = self.lock(&dir, SHORT_PATIENCE)?;
        if self.folder.has(&path)? {
            return Ok(());
        }
        self.folder.write(&path, &encrypted)
    }

    fn read(&self, path: &str) -> CoreResult<Vec<u8>> {
        self.folder
            .read(path)?
            .ok_or_else(|| CoreError::Storage(format!("{path} is missing")))
    }

    pub fn chunk(&self, source: &str, workload: Uuid, digest: Digest) -> CoreResult<Vec<u8>> {
        let path = chunk_path(&self.dir(source, workload)?, &self.chunk_name(&digest));
        let content = self.read(&path)?;
        self.decrypt(digest.as_ref(), &content, CHUNK_BYTES)
            .filter(|content| Digest::of(content) == digest)
            .ok_or_else(|| is_damaged(&path))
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
            unusual: point.unusual,
        };
        let summary = serde_json::to_vec(&summary).map_err(encode)?;
        let summary = self.encrypt(&summary_purpose(workload), &summary)?;
        let content = self.encrypt(workload.as_bytes(), &content)?;
        // At most a few kilobytes.
        let length = (summary.len() as u32).to_be_bytes();
        let content = [&length[..], &summary, &content].concat();

        let turn = self.lock(&dir, LONG_PATIENCE)?;
        let known = self.point_files(&dir)?;
        if known.iter().any(|(entry, _)| entry.id == point.id) {
            // Sent again because the first answer got lost.
            return Ok(());
        }
        if let Some(digest) = self.without_chunk(&dir, point.digests(), true)?.first() {
            return Err(CoreError::Conflict(format!("chunk {digest} is missing")));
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
        let path = format!("{dir}/points/{}", entry.file_name());
        self.folder.write(&path, &content)?;
        if protection.immutable && !protection.time.is_zero() {
            self.folder.protect(&path)?;
            for digest in point.digests() {
                let chunk = chunk_path(&dir, &self.chunk_name(&digest));
                self.folder.protect(&chunk)?;
            }
        }
        // The new one is safe, whatever happens to the old ones.
        if let Err(err) = self.prune(&dir, workload, retention, turn.as_ref()) {
            warn!(source, %workload, error = %err, "failed to remove old copies");
        }
        Ok(())
    }

    fn prune(
        &self,
        dir: &str,
        workload: Uuid,
        retention: &Retention,
        turn: &dyn Turn,
    ) -> CoreResult<()> {
        let points = self.point_files(dir)?;
        let times: Vec<_> = points.iter().map(|(p, _)| time_of(p.arrived)).collect();
        let wanted = retention.keeps(&times);
        let unwanted = points.iter().zip(wanted).filter(|(_, wanted)| !wanted);
        let unwanted: Vec<Uuid> = unwanted.map(|((entry, _), _)| entry.id).collect();
        self.remove_points((dir, turn), workload, &points, &unwanted)
            .map(|_| ())
    }

    /// Removes those that are neither protected nor in use, and what only they needed.
    fn remove_points(
        &self,
        (dir, turn): (&str, &dyn Turn),
        workload: Uuid,
        points: &[(Entry, String)],
        unwanted: &[Uuid],
    ) -> CoreResult<usize> {
        let now = now_millis();
        let held = self.held_points(dir)?;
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
        turn.check()?;
        let old: Vec<String> = old.iter().map(|(_, path)| path.clone()).collect();
        self.folder.remove(&old)?;
        for group in self.folder.names(&join(dir, "chunks"))? {
            let unused = self.folder.names(&format!("{dir}/chunks/{group}"))?;
            let unused = unused.into_iter().filter(|name| !needed.contains(name));
            let unused: Vec<String> = unused
                .map(|name| format!("{dir}/chunks/{group}/{name}"))
                .collect();
            if !unused.is_empty() {
                self.remove_chunks(dir, &unused, turn)?;
            }
        }
        Ok(old.len())
    }

    fn remove_chunks(&self, dir: &str, paths: &[String], turn: &dyn Turn) -> CoreResult<()> {
        turn.check()?;
        if self.folder.is_far() {
            // First, because the chunks may be gone even if there is no answer.
            self.known_chunks(dir, false, |known| {
                for path in paths {
                    let name = path.rsplit('/').next().and_then(name_bytes);
                    name.and_then(|name| known.remove(&name));
                }
            })?;
        }
        self.folder.remove(paths)
    }

    /// Oldest first.
    fn point_files(&self, dir: &str) -> CoreResult<Vec<(Entry, String)>> {
        let names = self.folder.names(&join(dir, "points"))?;
        let entries = names.into_iter().filter_map(|name| {
            let entry = Entry::of(&name)?;
            Some((entry, format!("{dir}/points/{name}")))
        });
        Ok(entries.collect())
    }

    fn read_point(&self, path: &str, workload: Uuid) -> CoreResult<Point> {
        let content = self.read(path)?;
        let point = content.split_at_checked(4).and_then(|(length, rest)| {
            let length = u32::from_be_bytes(length.try_into().ok()?);
            let content = rest.get(usize::try_from(length).ok()?..)?;
            let content = self.decrypt(workload.as_bytes(), content, MAX_POINT_BYTES);
            serde_json::from_slice(&Zeroizing::new(content?)).ok()
        });
        point.ok_or_else(|| is_damaged(path))
    }

    /// `start` is the beginning of the file at `path`.
    fn summary_of(&self, path: &str, start: Vec<u8>, workload: Uuid) -> CoreResult<Summary> {
        let length = start.get(..4).and_then(|length| length.try_into().ok());
        let length = u32::from_be_bytes(length.ok_or_else(|| is_damaged(path))?);
        let end = 4 + length.min(MAX_SUMMARY_BYTES) as usize;
        let start = if start.len() < end {
            let more = self.folder.starts(&[path.to_owned()], end)?;
            more.into_iter().next().unwrap_or_default()
        } else {
            start
        };
        let content = start.get(4..end).ok_or_else(|| is_damaged(path))?;
        let limit = MAX_SUMMARY_BYTES as usize;
        self.decrypt(&summary_purpose(workload), content, limit)
            .and_then(|content| serde_json::from_slice(&content).ok())
            .ok_or_else(|| is_damaged(path))
    }

    /// In the order of `files`.
    fn summaries(&self, files: &[(Entry, String)], workload: Uuid) -> CoreResult<Vec<Summary>> {
        let is_far = self.folder.is_far();
        let mut known: HashMap<Uuid, Summary> = HashMap::new();
        if is_far {
            let all = lock(&self.summaries);
            for (entry, _) in files {
                if let Some(summary) = all.get(&(workload, entry.id)) {
                    known.insert(entry.id, summary.clone());
                }
            }
        }
        let new: Vec<&(Entry, String)> = files
            .iter()
            .filter(|(entry, _)| !known.contains_key(&entry.id))
            .collect();
        let paths: Vec<String> = new.iter().map(|(_, path)| path.clone()).collect();
        let starts = self.folder.starts(&paths, START_BYTES)?;
        for ((entry, path), start) in new.into_iter().zip(starts) {
            let summary = self.summary_of(path, start, workload)?;
            if is_far {
                lock(&self.summaries).insert((workload, entry.id), summary.clone());
            }
            known.insert(entry.id, summary);
        }
        let find = |(entry, path): &(Entry, String)| {
            known
                .get(&entry.id)
                .cloned()
                .ok_or_else(|| is_damaged(path))
        };
        files.iter().map(find).collect()
    }

    fn find_point(&self, dir: &str, id: Option<Uuid>) -> CoreResult<(Entry, String)> {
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

    /// `None` if it cannot be read.
    fn try_describe(&self, source: &str, workload: Uuid) -> Option<Replica> {
        match self.describe(source, workload) {
            Ok(replica) => Some(replica),
            // The first copy may still be on its way.
            Err(CoreError::NotFound(_)) => None,
            Err(err) => {
                warn!(source, %workload, error = %err, "unreadable copy");
                None
            }
        }
    }

    pub fn list(&self) -> CoreResult<Vec<Replica>> {
        let mut workloads: Vec<(String, Uuid)> = Vec::new();
        for source in self.folder.names("")? {
            if validate_name(&source).is_err() {
                continue;
            }
            let names = self.folder.names(&source)?;
            let ids = names.iter().filter_map(|name| name.parse().ok());
            workloads.extend(ids.map(|id| (source.clone(), id)));
        }
        let describe = |(source, id): &(String, Uuid)| self.try_describe(source, *id);
        if !self.folder.is_far() {
            return Ok(workloads.iter().filter_map(describe).collect());
        }
        let mut replicas = Vec::new();
        for some in workloads.chunks(PARALLEL_WORKLOADS) {
            let found: Vec<Option<Replica>> = std::thread::scope(|scope| {
                let threads: Vec<_> = some
                    .iter()
                    .map(|one| scope.spawn(|| describe(one)))
                    .collect();
                let results = threads
                    .into_iter()
                    .map(|thread| thread.join().ok().flatten());
                results.collect()
            });
            replicas.extend(found.into_iter().flatten());
        }
        Ok(replicas)
    }

    pub fn describe(&self, source: &str, workload: Uuid) -> CoreResult<Replica> {
        let dir = self.dir(source, workload)?;
        let mut points = Vec::new();
        let mut newest = None;
        let files = self.point_files(&dir)?;
        let summaries = self.summaries(&files, workload)?;
        for ((entry, _), summary) in files.iter().zip(summaries) {
            let until = (entry.until > entry.arrived)
                .then(|| time_of(entry.until).to_rfc3339_opts(SecondsFormat::Secs, true));
            points.push(ReplicaPoint {
                id: entry.id,
                taken_utc: summary.taken_utc.clone(),
                disk_bytes: summary.disk_bytes,
                protected_until_utc: until,
                unusual: summary.unusual,
            });
            newest = Some(summary);
        }
        let newest = newest.ok_or_else(no_such_copy)?;
        let stored_bytes = if self.folder.is_far() {
            self.known_chunks(&dir, false, |known| known.values().sum())?
        } else {
            let files = self.folder.tree(&join(&dir, "chunks"))?;
            files.iter().map(|file| file.bytes).sum()
        };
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
        let _turn = self.lock(&dir, SHORT_PATIENCE)?;
        self.find_point(&dir, Some(id))?;
        // Not empty, because some places do not like that.
        self.folder.write(&hold_path(&dir, id, holder), b"held")
    }

    pub fn release(&self, source: &str, workload: Uuid, id: Uuid, holder: Uuid) -> CoreResult<()> {
        let path = hold_path(&self.dir(source, workload)?, id, holder);
        self.folder.remove(&[path])
    }

    pub fn delete_point(&self, source: &str, workload: Uuid, id: Uuid) -> CoreResult<()> {
        let dir = self.dir(source, workload)?;
        let turn = self.lock(&dir, SHORT_PATIENCE)?;
        let (entry, _) = self.find_point(&dir, Some(id))?;
        if entry.is_protected(now_millis()) {
            return Err(protected(&entry));
        }
        let points = self.point_files(&dir)?;
        match self.remove_points((&dir, turn.as_ref()), workload, &points, &[id])? {
            0 => Err(in_use()),
            _ => Ok(()),
        }
    }

    /// Deletes all copies of a workload.
    pub fn delete(&self, source: &str, workload: Uuid) -> CoreResult<()> {
        let dir = self.dir(source, workload)?;
        if self.folder.names(&dir)?.is_empty() {
            return Err(no_such_copy());
        }
        {
            let turn = self.lock(&dir, SHORT_PATIENCE)?;
            let now = now_millis();
            let points = self.point_files(&dir)?;
            if let Some((entry, _)) = points.iter().find(|(entry, _)| entry.is_protected(now)) {
                return Err(protected(entry));
            }
            if !self.held_points(&dir)?.is_empty() {
                return Err(in_use());
            }
            turn.check()?;
            let points: Vec<String> = points.into_iter().map(|(_, path)| path).collect();
            self.folder.remove(&points)?;
            for group in self.folder.names(&join(&dir, "chunks"))? {
                let group = format!("{dir}/chunks/{group}");
                let chunks = self.folder.names(&group)?;
                let chunks: Vec<String> = chunks.iter().map(|name| join(&group, name)).collect();
                self.remove_chunks(&dir, &chunks, turn.as_ref())?;
            }
        }
        lock(&self.known).remove(&dir);
        self.folder.remove_dir(&dir)
    }

    fn held_points(&self, dir: &str) -> CoreResult<HashSet<Uuid>> {
        let holds = self.folder.names(&join(dir, "holds"))?;
        let holds = holds.iter().filter_map(|name| {
            let (id, _) = name.split_once('_')?;
            id.parse().ok()
        });
        Ok(holds.collect())
    }
}

fn hold_path(dir: &str, id: Uuid, holder: Uuid) -> String {
    // Without a real extension, which would be replaced while the file is written.
    format!("{dir}/holds/{id}_{holder}")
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
pub(crate) mod tests {
    use whiter_core::{MemorySpec, MemoryUnit, Workload, WorkloadKind, WorkloadStatus};

    use super::*;
    use crate::point::DiskImage;

    pub(crate) type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

    fn point(id: Uuid, minute: u32, chunks: &[&[u8]]) -> CoreResult<Point> {
        let digests = chunks.iter().map(|chunk| Some(Digest::of(chunk)));
        Ok(Point {
            id: Uuid::new_v4(),
            taken_utc: format!("2027-01-01T00:{minute:02}:00Z"),
            complete_utc: None,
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
                cpu_control: Default::default(),
                migration: None,
                labels: Default::default(),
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
            unusual: None,
        })
    }

    #[test]
    fn copies_are_complete_encrypted_and_pruned() -> TestResult {
        let dir = tempfile::tempdir()?;
        copies_work_in(Arc::new(LocalFolder::new(dir.path())))
    }

    /// The same everywhere.
    pub(crate) fn copies_work_in(folder: Arc<dyn Folder>) -> TestResult {
        let store = PointStore::over(Arc::clone(&folder), &[7; 32])?;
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
        let other = PointStore::over(folder, &[8; 32])?;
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
        points_stay_in(Arc::new(LocalFolder::new(dir.path())))
    }

    #[test]
    fn only_points_with_a_protection_are_protected() {
        let entry = |arrived, until| Entry {
            arrived,
            until,
            id: Uuid::nil(),
        };
        // Arrived ahead of the clock, as after the clock was set back.
        assert!(!entry(2_000, 2_000).is_protected(1_000));
        assert!(entry(2_000, 5_000).is_protected(1_000));
        assert!(entry(2_000, 5_000).is_protected(4_999));
        assert!(!entry(2_000, 5_000).is_protected(5_000));
    }

    pub(crate) fn points_stay_in(folder: Arc<dyn Folder>) -> TestResult {
        let store = PointStore::over(Arc::clone(&folder), &[7; 32])?;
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
        let name = store.chunk_name(&Digest::of(content));
        let chunk = chunk_path(&store.dir("home", id)?, &name);
        let mut damaged = store.read(&chunk)?;
        damaged[20] ^= 1;
        folder.write(&chunk, &damaged)?;
        let check = store.check("home", id, protected.id, &Progress::default());
        assert!(check.is_err());
        Ok(())
    }
}
