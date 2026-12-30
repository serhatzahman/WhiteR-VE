//! Backups of this computer. Its folders are cut into chunks, and only the chunks that the
//! cluster does not have yet are sent. A file that looks like last time is not read again.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use whiter_client::{ApiRequest, ClientError, Method};

use crate::Session;
use crate::output::{Format, confirm, note, size};

/// The cluster cuts everything into pieces of this size.
const CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// The cluster takes this many digests in one question.
const MAX_BATCH: usize = 1024;
/// Content that waits in memory until the cluster has said what it needs.
const BATCH_BYTES: usize = 64 * 1024 * 1024;
const UPLOADS: usize = 4;
/// Longer paths are refused by the cluster.
const MAX_PATH_BYTES: usize = 4096;
const MAX_NAME_BYTES: usize = 63;
/// Files that could not be read are named up to here, and counted after that.
const NAMED_PROBLEMS: u64 = 20;

#[derive(Args)]
pub struct BackupArgs {
    /// Folders or files of this computer.
    #[arg(required = true)]
    paths: Vec<PathBuf>,
    /// What the cluster calls this computer. Its own name if this is left out.
    #[arg(long)]
    name: Option<String>,
    /// Leave out files and folders with this name or path. `*` stands for anything.
    #[arg(long = "exclude", value_name = "PATTERN")]
    excludes: Vec<String>,
    /// Read every file, also those that look like last time.
    #[arg(long)]
    reread: bool,
}

/// Which files of which backup are meant.
#[derive(Args)]
pub struct Which {
    /// What the cluster calls the computer.
    name: String,
    /// Id of the backup. The newest one if this is left out.
    #[arg(long)]
    snapshot: Option<String>,
    /// Only this file, or what is below this folder of the backup.
    #[arg(long)]
    under: Option<String>,
}

#[derive(Subcommand)]
pub enum PcCommand {
    /// Back folders of this computer up to the cluster.
    Backup(BackupArgs),
    /// Show the computers and their backups.
    List,
    /// Show the files of a backup.
    Files(Which),
    /// Write files of a backup to a folder of this computer.
    Restore {
        #[command(flatten)]
        which: Which,
        /// The folder that the files go to.
        #[arg(long)]
        to: PathBuf,
        /// Replace files that are there already.
        #[arg(long)]
        overwrite: bool,
    },
    /// Delete one backup of a computer, or the computer with all of its backups.
    Delete {
        name: String,
        /// Only this backup.
        #[arg(long)]
        snapshot: Option<String>,
        #[arg(long)]
        yes: bool,
    },
    /// Show or change where the cluster keeps the backups of computers.
    Settings {
        /// Directory of the host. An empty one means the directory the host was started with.
        #[arg(long)]
        dir: Option<String>,
        /// How many backups of each computer stay.
        #[arg(long)]
        keep: Option<u16>,
    },
}

/// One file as the cluster keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FileEntry {
    path: String,
    size: u64,
    modified: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<u32>,
    chunks: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct FileList {
    folders: Vec<String>,
    files: Vec<FileEntry>,
    #[serde(default)]
    skipped: u64,
}

/// A file that was found on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    /// In the backup.
    path: String,
    /// On this computer.
    at: PathBuf,
    size: u64,
    modified: i64,
    mode: Option<u32>,
}

/// Whether `text` is what `pattern` describes. `*` stands for anything, `?` for one character.
fn matches(pattern: &str, text: &str) -> bool {
    let (pattern, text): (Vec<char>, Vec<char>) = if cfg!(windows) {
        let lower = |text: &str| text.to_lowercase().chars().collect();
        (lower(pattern), lower(text))
    } else {
        (pattern.chars().collect(), text.chars().collect())
    };
    // Where the pattern can be after so many characters of the text.
    let mut reached = vec![false; pattern.len() + 1];
    reached[0] = true;
    let spread = |reached: &mut [bool]| {
        for (at, sign) in pattern.iter().enumerate() {
            reached[at + 1] |= reached[at] && *sign == '*';
        }
    };
    spread(&mut reached);
    for seen in text {
        let mut next = vec![false; pattern.len() + 1];
        for (at, sign) in pattern.iter().enumerate() {
            next[at] |= reached[at] && *sign == '*';
            next[at + 1] |= reached[at] && (*sign == '*' || *sign == '?' || *sign == seen);
        }
        spread(&mut next);
        reached = next;
    }
    reached[pattern.len()]
}

fn seconds(time: std::io::Result<std::time::SystemTime>) -> i64 {
    let Ok(time) = time else {
        return 0;
    };
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_secs()).unwrap_or(i64::MAX),
    }
}

#[cfg(unix)]
fn mode_of(metadata: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt as _;
    Some(metadata.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn mode_of(_metadata: &std::fs::Metadata) -> Option<u32> {
    None
}

/// What is found below the folders that somebody wants to back up.
#[derive(Default)]
struct Walk {
    excludes: Vec<String>,
    files: Vec<Found>,
    /// What could not be read or named.
    skipped: u64,
}

impl Walk {
    fn skip(&mut self, at: &Path, why: &dyn std::fmt::Display) {
        self.skipped += 1;
        if self.skipped <= NAMED_PROBLEMS {
            note(&format!("left out {}: {why}", at.display()));
        }
    }

    fn is_excluded(&self, name: &str, path: &str) -> bool {
        let fits = |pattern: &String| matches(pattern, name) || matches(pattern, path);
        self.excludes.iter().any(fits)
    }

    /// Looks at everything below `at`, which is `path` in the backup. Links are not followed.
    fn visit(&mut self, at: PathBuf, path: String) {
        let mut waiting = vec![(at, path)];
        while let Some((at, path)) = waiting.pop() {
            let metadata = match std::fs::symlink_metadata(&at) {
                Ok(metadata) => metadata,
                Err(err) => {
                    self.skip(&at, &err);
                    continue;
                }
            };
            if metadata.is_file() {
                self.files.push(Found {
                    path,
                    size: metadata.len(),
                    modified: seconds(metadata.modified()),
                    mode: mode_of(&metadata),
                    at,
                });
                continue;
            }
            if !metadata.is_dir() {
                continue;
            }
            let entries = match std::fs::read_dir(&at) {
                Ok(entries) => entries,
                Err(err) => {
                    self.skip(&at, &err);
                    continue;
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(err) => {
                        self.skip(&at, &err);
                        continue;
                    }
                };
                let below = entry.path();
                let name = entry.file_name();
                let Some(name) = name.to_str().filter(|name| !name.contains(['\\', '/'])) else {
                    self.skip(&below, &"its name cannot be written down");
                    continue;
                };
                let path = format!("{path}/{name}");
                if self.is_excluded(name, &path) {
                    continue;
                }
                if path.len() > MAX_PATH_BYTES {
                    self.skip(&below, &"its path is too long");
                    continue;
                }
                waiting.push((below, path));
            }
        }
    }
}

/// What a folder is called in the backup: its own name, or its drive.
fn name_in_backup(folder: &Path, taken: &[String]) -> String {
    let own = folder.file_name().and_then(|name| name.to_str());
    let drive = folder.components().find_map(|part| match part {
        Component::Prefix(prefix) => prefix.as_os_str().to_str(),
        _ => None,
    });
    let plain = |name: &str| -> String {
        let keep = |c: char| !matches!(c, '\\' | '/' | ':' | '\0');
        name.chars().filter(|c| keep(*c)).collect()
    };
    let name = own.or(drive).map(plain).filter(|name| !name.is_empty());
    let name = name.unwrap_or_else(|| "root".to_owned());
    let mut chosen = name.clone();
    let mut number = 2;
    while taken.contains(&chosen) {
        chosen = format!("{name}-{number}");
        number += 1;
    }
    chosen
}

/// Finds the files below `paths`. Blocks.
fn walk(paths: &[PathBuf], excludes: Vec<String>) -> Result<(Vec<String>, Walk)> {
    let mut found = Walk {
        excludes,
        ..Walk::default()
    };
    let mut folders = Vec::new();
    let mut names = Vec::new();
    for path in paths {
        let full = std::path::absolute(path)
            .with_context(|| format!("{} is not a path", path.display()))?;
        if !full.exists() {
            bail!("{} does not exist", full.display());
        }
        let name = name_in_backup(&full, &names);
        folders.push(full.to_string_lossy().into_owned());
        names.push(name.clone());
        found.visit(full, name);
    }
    found.files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((folders, found))
}

/// The name of this computer, as far as it can be found without asking anybody.
fn own_name() -> Option<String> {
    let said = ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|name| std::env::var(name).ok());
    let written = || {
        let files = ["/proc/sys/kernel/hostname", "/etc/hostname"];
        files
            .iter()
            .find_map(|file| std::fs::read_to_string(file).ok())
    };
    let name = said.or_else(written)?;
    let plain = |c: char| match c {
        c if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') => c.to_ascii_lowercase(),
        _ => '-',
    };
    let name: String = name.trim().chars().map(plain).collect();
    let name = name.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
    let name: String = name.chars().take(MAX_NAME_BYTES).collect();
    Some(name).filter(|name| !name.is_empty())
}

fn computer_name(given: Option<&str>) -> Result<String> {
    let Some(given) = given else {
        return own_name().context("the name of this computer is not known. Add --name.");
    };
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let starts_well = given
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    if !starts_well || given.len() > MAX_NAME_BYTES || !given.chars().all(is_plain) {
        bail!("the name of a computer has 1 to 63 letters, digits, hyphens, dots, or underscores");
    }
    Ok(given.to_ascii_lowercase())
}

fn digest_of(content: &[u8]) -> String {
    hex::encode(Sha256::digest(content))
}

/// Why a file is not in the backup.
enum Problem {
    /// The file cannot be read. The others still can.
    File(std::io::Error),
    Cluster(anyhow::Error),
}

/// Sends the chunks that the cluster does not have.
struct Sender<'a> {
    session: &'a Session,
    name: &'a str,
    waiting: Vec<(String, Vec<u8>)>,
    waiting_bytes: usize,
    sent_chunks: u64,
    sent_bytes: u64,
}

impl Sender<'_> {
    async fn add(&mut self, digest: String, content: Vec<u8>) -> Result<()> {
        self.waiting_bytes += content.len();
        self.waiting.push((digest, content));
        if self.waiting.len() >= MAX_BATCH || self.waiting_bytes >= BATCH_BYTES {
            self.flush().await?;
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<()> {
        let mut waiting: HashMap<String, Vec<u8>> = self.waiting.drain(..).collect();
        self.waiting_bytes = 0;
        if waiting.is_empty() {
            return Ok(());
        }
        let digests: Vec<String> = waiting.keys().cloned().collect();
        let path = ["computers", self.name, "missing"];
        let request = ApiRequest::new(Method::POST, &path).body(Value::from(digests));
        let missing: Vec<String> = self.session.client.read(&request).await?;
        let wanted = missing
            .into_iter()
            .filter_map(|digest| waiting.remove(&digest).map(|content| (digest, content)));
        let (client, name) = (&self.session.client, self.name);
        let send = |(digest, content): (String, Vec<u8>)| async move {
            let bytes = content.len() as u64;
            let path = ["computers", name, "chunks", digest.as_str()];
            let request = ApiRequest::new(Method::PUT, &path);
            client.upload(&request, content.into()).await.map(|_| bytes)
        };
        let sent = stream::iter(wanted).map(send).buffer_unordered(UPLOADS);
        let sent: Vec<u64> = sent.try_collect().await?;
        self.sent_chunks += sent.len() as u64;
        self.sent_bytes += sent.iter().sum::<u64>();
        Ok(())
    }

    /// Reads a file to its end, which may be somewhere else than it was a moment ago.
    async fn read(&mut self, found: &Found) -> Result<FileEntry, Problem> {
        let mut file = tokio::fs::File::open(&found.at)
            .await
            .map_err(Problem::File)?;
        let mut chunks = Vec::new();
        let mut size = 0u64;
        loop {
            let mut content = Vec::new();
            let mut part = (&mut file).take(CHUNK_BYTES as u64);
            part.read_to_end(&mut content)
                .await
                .map_err(Problem::File)?;
            if content.is_empty() {
                break;
            }
            let is_last = content.len() < CHUNK_BYTES;
            size += content.len() as u64;
            let digest = digest_of(&content);
            chunks.push(digest.clone());
            self.add(digest, content).await.map_err(Problem::Cluster)?;
            if is_last {
                break;
            }
        }
        Ok(FileEntry {
            path: found.path.clone(),
            size,
            modified: found.modified,
            mode: found.mode,
            chunks,
        })
    }
}

/// The backups of a computer, oldest first. None if the cluster does not know it.
async fn snapshots_of(session: &Session, name: &str) -> Result<Vec<String>> {
    let computers = session
        .client
        .call(&ApiRequest::get(&["computers"]))
        .await?;
    let computers = computers.as_array().map(Vec::as_slice).unwrap_or_default();
    let is_it = |computer: &&Value| computer.get("name").and_then(Value::as_str) == Some(name);
    let snapshots = computers
        .iter()
        .find(is_it)
        .and_then(|computer| computer.get("snapshots"))
        .and_then(Value::as_array);
    let id = |snapshot: &Value| {
        snapshot
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    Ok(snapshots
        .map(|all| all.iter().filter_map(id).collect())
        .unwrap_or_default())
}

async fn list_of(session: &Session, name: &str, id: &str) -> Result<FileList> {
    let request = ApiRequest::get(&["computers", name, "snapshots", id]);
    Ok(session.client.read(&request).await?)
}

/// What the newest backup says about each file.
async fn last_time(session: &Session, name: &str) -> Result<HashMap<String, FileEntry>> {
    let Some(newest) = snapshots_of(session, name).await?.pop() else {
        return Ok(HashMap::new());
    };
    let list = list_of(session, name, &newest).await?;
    let known = list.files.into_iter().map(|file| (file.path.clone(), file));
    Ok(known.collect())
}

/// What a backup has done.
struct Sent {
    /// What the cluster says about the new backup.
    snapshot: Value,
    files: u64,
    bytes: u64,
    unchanged: u64,
    sent_chunks: u64,
    sent_bytes: u64,
    skipped: u64,
}

async fn send(
    session: &Session,
    name: &str,
    folders: &[String],
    found: &Walk,
    reread: bool,
) -> Result<Sent> {
    let known = match reread {
        true => HashMap::new(),
        false => last_time(session, name).await?,
    };
    let mut sender = Sender {
        session,
        name,
        waiting: Vec::new(),
        waiting_bytes: 0,
        sent_chunks: 0,
        sent_bytes: 0,
    };
    let mut files = Vec::with_capacity(found.files.len());
    let (mut skipped, mut unchanged) = (found.skipped, 0);
    for file in &found.files {
        let same =
            |earlier: &&FileEntry| earlier.size == file.size && earlier.modified == file.modified;
        if let Some(earlier) = known.get(&file.path).filter(same) {
            unchanged += 1;
            files.push(FileEntry {
                mode: file.mode,
                ..earlier.clone()
            });
            continue;
        }
        match sender.read(file).await {
            Ok(entry) => files.push(entry),
            Err(Problem::Cluster(err)) => return Err(err),
            Err(Problem::File(err)) => {
                skipped += 1;
                if skipped <= NAMED_PROBLEMS {
                    note(&format!("left out {}: {err}", file.at.display()));
                }
            }
        }
    }
    sender.flush().await?;
    let bytes = files.iter().map(|file| file.size).sum();
    let list = FileList {
        folders: folders.to_vec(),
        files,
        skipped,
    };
    let request = ApiRequest::new(Method::POST, &["computers", name, "snapshots"])
        .body(serde_json::to_value(&list)?);
    let snapshot = session.client.call(&request).await?;
    Ok(Sent {
        snapshot,
        files: list.files.len() as u64,
        bytes,
        unchanged,
        sent_chunks: sender.sent_chunks,
        sent_bytes: sender.sent_bytes,
        skipped,
    })
}

/// A chunk that an unchanged file was made of is gone, for example with a deleted backup.
fn lacks_a_chunk(err: &anyhow::Error) -> bool {
    let lacks = |err: &ClientError| matches!(err, ClientError::Rejected { status: 409, message } if message.contains("is missing"));
    err.downcast_ref::<ClientError>().is_some_and(lacks)
}

async fn back_up(session: &Session, args: BackupArgs) -> Result<()> {
    let name = computer_name(args.name.as_deref())?;
    let BackupArgs {
        paths,
        excludes,
        reread,
        ..
    } = args;
    let found = tokio::task::spawn_blocking(move || walk(&paths, excludes));
    let (folders, found) = found.await??;
    if found.files.is_empty() {
        bail!("there are no files to back up");
    }
    let sent = match send(session, &name, &folders, &found, reread).await {
        Err(err) if !reread && lacks_a_chunk(&err) => {
            note("A file of the last backup is not complete any more. Reading everything again.");
            send(session, &name, &folders, &found, true).await?
        }
        other => other?,
    };
    if sent.skipped > NAMED_PROBLEMS {
        note(&format!(
            "{} more could not be read.",
            sent.skipped - NAMED_PROBLEMS
        ));
    }
    let id = sent.snapshot.get("id").and_then(Value::as_str);
    let sentence = format!(
        "Backed up {} files ({}) of {name} as {}. {} were unchanged, {} in {} chunks were new, {} \
         were left out.",
        sent.files,
        size(sent.bytes),
        id.unwrap_or("?"),
        sent.unchanged,
        size(sent.sent_bytes),
        sent.sent_chunks,
        sent.skipped,
    );
    let answer = Value::from_iter([
        ("snapshot", sent.snapshot.clone()),
        ("unchanged", Value::from(sent.unchanged)),
        ("sent_chunks", Value::from(sent.sent_chunks)),
        ("sent_bytes", Value::from(sent.sent_bytes)),
        ("skipped", Value::from(sent.skipped)),
    ]);
    session.format.done(&sentence, &answer)
}

fn time_of(seconds: i64) -> String {
    let time = chrono::DateTime::from_timestamp(seconds, 0);
    time.map(|time| time.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "-".to_owned())
}

async fn show_computers(session: &Session) -> Result<()> {
    let computers = session
        .client
        .call(&ApiRequest::get(&["computers"]))
        .await?;
    if session.format == Format::Json {
        return session.format.show(&computers);
    }
    let row = |computer: &Value| {
        let snapshots = computer.get("snapshots").and_then(Value::as_array);
        let newest = snapshots.and_then(|all| all.last());
        let number = |of: Option<&Value>, key: &str| of.and_then(|of| of.get(key)?.as_u64());
        let sized = |bytes: Option<u64>| bytes.map(size).map_or(Value::Null, Value::from);
        Value::from_iter([
            ("name", computer.get("name").cloned().unwrap_or_default()),
            ("owner", computer.get("owner").cloned().unwrap_or_default()),
            ("backups", Value::from(snapshots.map_or(0, Vec::len))),
            (
                "newest",
                newest
                    .and_then(|newest| newest.get("id").cloned())
                    .unwrap_or_default(),
            ),
            ("files", Value::from(number(newest, "files"))),
            ("size", sized(number(newest, "bytes"))),
            ("stored", sized(number(Some(computer), "stored_bytes"))),
        ])
    };
    let rows: Vec<Value> = computers
        .as_array()
        .map(|all| all.iter().map(row).collect())
        .unwrap_or_default();
    let columns = [
        ("NAME", "/name"),
        ("OWNER", "/owner"),
        ("BACKUPS", "/backups"),
        ("NEWEST", "/newest"),
        ("FILES", "/files"),
        ("SIZE", "/size"),
        ("ON THE HOST", "/stored"),
    ];
    session.format.list(&columns, &Value::from(rows))
}

/// Whether a path of a backup is `under`, or below it.
fn is_under(path: &str, under: Option<&str>) -> bool {
    let Some(under) = under else {
        return true;
    };
    let under = under.replace('\\', "/");
    let under = under.trim_matches('/');
    let below = path.strip_prefix(under);
    under.is_empty() || below.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The backup that is meant, and those of its files that are meant.
async fn chosen(session: &Session, which: &Which) -> Result<(String, Vec<FileEntry>)> {
    let name = which.name.to_ascii_lowercase();
    let id = match &which.snapshot {
        Some(id) => id.clone(),
        None => {
            let newest = snapshots_of(session, &name).await?.pop();
            newest.with_context(|| format!("there is no backup of {name}"))?
        }
    };
    let list = list_of(session, &name, &id).await?;
    let wanted = |file: &FileEntry| is_under(&file.path, which.under.as_deref());
    Ok((id, list.files.into_iter().filter(wanted).collect()))
}

async fn show_files(session: &Session, which: &Which) -> Result<()> {
    let (_, files) = chosen(session, which).await?;
    if session.format == Format::Json {
        return session.format.show(&serde_json::to_value(&files)?);
    }
    let row = |file: &FileEntry| {
        Value::from_iter([
            ("path", Value::from(file.path.as_str())),
            ("size", Value::from(size(file.size))),
            ("modified", Value::from(time_of(file.modified))),
        ])
    };
    let rows: Vec<Value> = files.iter().map(row).collect();
    let columns = [
        ("PATH", "/path"),
        ("SIZE", "/size"),
        ("CHANGED (UTC)", "/modified"),
    ];
    session.format.list(&columns, &Value::from(rows))
}

/// Where a file of a backup goes below `to`. None for a path that would leave it, or that
/// this computer cannot have.
fn place_of(to: &Path, path: &str) -> Option<PathBuf> {
    let is_part = |part: &str| {
        let is_plain = !part.is_empty() && part != "." && part != "..";
        let fits_here = !cfg!(windows) || !part.contains(':');
        is_plain && fits_here && !part.contains(['\\', '\0'])
    };
    let parts: Vec<&str> = path.split('/').collect();
    parts.iter().all(|part| is_part(part)).then(|| {
        parts
            .iter()
            .fold(to.to_owned(), |place, part| place.join(part))
    })
}

#[cfg(unix)]
fn set_mode(place: &Path, mode: Option<u32>) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    match mode {
        Some(mode) => std::fs::set_permissions(place, std::fs::Permissions::from_mode(mode)),
        None => Ok(()),
    }
}

#[cfg(not(unix))]
fn set_mode(_place: &Path, _mode: Option<u32>) -> std::io::Result<()> {
    Ok(())
}

/// Writes one file. An error of this computer is `Problem::File`.
async fn write_file(
    session: &Session,
    name: &str,
    file: &FileEntry,
    place: &Path,
) -> Result<(), Problem> {
    if let Some(folder) = place.parent() {
        tokio::fs::create_dir_all(folder)
            .await
            .map_err(Problem::File)?;
    }
    let mut out = tokio::fs::File::create(place)
        .await
        .map_err(Problem::File)?;
    for digest in &file.chunks {
        let request = ApiRequest::get(&["computers", name, "chunks", digest.as_str()]);
        let answer = session.client.download(&request).await;
        let answer = answer.map_err(|err| Problem::Cluster(err.into()))?;
        let content = answer.bytes().await;
        let content = content.map_err(|err| Problem::Cluster(err.into()))?;
        if digest_of(&content) != *digest {
            let damaged = anyhow::anyhow!("{} has arrived damaged", file.path);
            return Err(Problem::Cluster(damaged));
        }
        out.write_all(&content).await.map_err(Problem::File)?;
    }
    out.flush().await.map_err(Problem::File)?;
    let out = out.into_std().await;
    let changed = match u64::try_from(file.modified) {
        Ok(after) => UNIX_EPOCH + Duration::from_secs(after),
        Err(_) => UNIX_EPOCH,
    };
    out.set_modified(changed).map_err(Problem::File)?;
    drop(out);
    set_mode(place, file.mode).map_err(Problem::File)
}

async fn restore(session: &Session, which: &Which, to: &Path, overwrite: bool) -> Result<()> {
    let name = which.name.to_ascii_lowercase();
    let (id, files) = chosen(session, which).await?;
    if files.is_empty() {
        bail!("the backup has no such files");
    }
    let (mut written, mut bytes, mut kept, mut failed) = (0u64, 0u64, 0u64, 0u64);
    for file in &files {
        let Some(place) = place_of(to, &file.path) else {
            note(&format!(
                "left out {}: this computer cannot have such a name",
                file.path
            ));
            failed += 1;
            continue;
        };
        if !overwrite && tokio::fs::try_exists(&place).await.unwrap_or(true) {
            kept += 1;
            continue;
        }
        match write_file(session, &name, file, &place).await {
            Ok(()) => {
                written += 1;
                bytes += file.size;
            }
            Err(Problem::Cluster(err)) => {
                // Half a file could be mistaken for a whole one.
                let _ = tokio::fs::remove_file(&place).await;
                return Err(err);
            }
            Err(Problem::File(err)) => {
                let _ = tokio::fs::remove_file(&place).await;
                note(&format!("failed to write {}: {err}", place.display()));
                failed += 1;
            }
        }
    }
    let sentence = format!(
        "Wrote {written} files ({}) of backup {id} to {}. {kept} were there already and were not \
         touched.",
        size(bytes),
        to.display(),
    );
    let answer = Value::from_iter([
        ("snapshot", Value::from(id.as_str())),
        ("written", Value::from(written)),
        ("bytes", Value::from(bytes)),
        ("kept", Value::from(kept)),
        ("failed", Value::from(failed)),
    ]);
    session.format.done(&sentence, &answer)?;
    if failed > 0 {
        bail!("{failed} files could not be written");
    }
    Ok(())
}

async fn delete(session: &Session, name: &str, snapshot: Option<&str>, yes: bool) -> Result<()> {
    let name = name.to_ascii_lowercase();
    let (question, path, done) = match snapshot {
        Some(id) => (
            format!("Delete backup {id} of {name}?"),
            vec!["computers", name.as_str(), "snapshots", id],
            format!("Backup {id} of {name} is deleted."),
        ),
        None => (
            format!("Delete {name} and all of its backups?"),
            vec!["computers", name.as_str()],
            format!("{name} and its backups are deleted."),
        ),
    };
    confirm(&question, yes)?;
    let request = ApiRequest::new(Method::DELETE, &path);
    let answer = session.client.call(&request).await?;
    session.format.done(&done, &answer)
}

async fn settings(session: &Session, dir: Option<String>, keep: Option<u16>) -> Result<()> {
    let path = ["computers", "settings"];
    let known = session.client.call(&ApiRequest::get(&path)).await?;
    if dir.is_none() && keep.is_none() {
        return session.format.show(&known);
    }
    let dir = match dir {
        Some(dir) if dir.is_empty() => Value::Null,
        Some(dir) => Value::from(dir),
        None => known.get("dir").cloned().unwrap_or_default(),
    };
    let keep = match keep {
        Some(keep) => Value::from(keep),
        None => known.get("keep").cloned().unwrap_or_default(),
    };
    let wanted = Value::from_iter([("dir", dir), ("keep", keep)]);
    let request = ApiRequest::new(Method::PUT, &path).body(wanted);
    let answer = session.run(&request).await?;
    session.format.done("The settings are changed.", &answer)
}

pub async fn run(session: &Session, command: PcCommand) -> Result<()> {
    match command {
        PcCommand::Backup(args) => back_up(session, args).await,
        PcCommand::List => show_computers(session).await,
        PcCommand::Files(which) => show_files(session, &which).await,
        PcCommand::Restore {
            which,
            to,
            overwrite,
        } => restore(session, &which, &to, overwrite).await,
        PcCommand::Delete {
            name,
            snapshot,
            yes,
        } => delete(session, &name, snapshot.as_deref(), yes).await,
        PcCommand::Settings { dir, keep } => settings(session, dir, keep).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn patterns_stand_for_names_and_paths() {
        for (pattern, text) in [
            ("*.tmp", "report.tmp"),
            ("node_modules", "node_modules"),
            ("*", "anything"),
            ("Documents/*/cache", "Documents/app/cache"),
            ("a?c", "abc"),
            ("*cache*", "my-cache-dir"),
            ("", ""),
        ] {
            assert!(matches(pattern, text), "{pattern} {text}");
        }
        for (pattern, text) in [
            ("*.tmp", "report.txt"),
            ("node_modules", "node_modules2"),
            ("a?c", "ac"),
            ("", "a"),
            ("abc", ""),
        ] {
            assert!(!matches(pattern, text), "{pattern} {text}");
        }
    }

    #[test]
    fn folders_are_walked_without_what_is_excluded() -> TestResult {
        let dir = tempfile::tempdir()?;
        let documents = dir.path().join("Documents");
        std::fs::create_dir_all(documents.join("letters"))?;
        std::fs::create_dir_all(documents.join("cache"))?;
        std::fs::write(documents.join("letters").join("one.txt"), b"one")?;
        std::fs::write(documents.join("cache").join("big.bin"), b"cached")?;
        std::fs::write(documents.join("notes.tmp"), b"temporary")?;
        std::fs::write(documents.join("plan.txt"), b"plan")?;
        let single = dir.path().join("single.txt");
        std::fs::write(&single, b"alone")?;

        let excludes = vec!["*.tmp".to_owned(), "Documents/cache".to_owned()];
        let (folders, found) = walk(&[documents.clone(), single, documents], excludes)?;
        assert_eq!(folders.len(), 3);
        let paths: Vec<&str> = found.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "Documents-2/cache/big.bin",
                "Documents-2/letters/one.txt",
                "Documents-2/plan.txt",
                "Documents/letters/one.txt",
                "Documents/plan.txt",
                "single.txt",
            ]
        );
        assert_eq!(found.skipped, 0);
        assert_eq!(found.files.last().map(|file| file.size), Some(5));
        assert!(walk(&[dir.path().join("nowhere")], Vec::new()).is_err());
        Ok(())
    }

    #[test]
    fn restored_files_stay_below_their_folder() {
        let to = Path::new("restore");
        let place = place_of(to, "Documents/letters/one.txt");
        let expected = to.join("Documents").join("letters").join("one.txt");
        assert_eq!(place, Some(expected));
        for wrong in [
            "../outside",
            "Documents/../../outside",
            "/etc/passwd",
            "Documents//one.txt",
            "Documents\\one.txt",
            "",
        ] {
            assert_eq!(place_of(to, wrong), None, "{wrong}");
        }
        assert!(is_under("Documents/a.txt", None));
        assert!(is_under("Documents/a.txt", Some("Documents")));
        assert!(is_under("Documents/a.txt", Some("/Documents/")));
        assert!(is_under("Documents/a.txt", Some("Documents\\a.txt")));
        assert!(!is_under("Documents2/a.txt", Some("Documents")));
        assert!(!is_under("Documents/a.txt", Some("Documents/b.txt")));
    }

    #[test]
    fn names_of_computers_are_checked() {
        assert_eq!(
            computer_name(Some("Laptop-1")).ok().as_deref(),
            Some("laptop-1")
        );
        for wrong in ["", "-x", "a b", "ä", &"x".repeat(64)] {
            assert!(computer_name(Some(wrong)).is_err(), "{wrong}");
        }
    }
}
