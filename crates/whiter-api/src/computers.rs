//! Backups of the computers of people. A small program on the computer cuts its files into
//! chunks, sends those that are not here yet, and then a list that says which file consists of
//! which chunks. What several files or several days have in common is kept once.

use std::collections::{HashMap, HashSet};
use std::path::{Component, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use chrono::{DateTime, Utc};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;
use whiter_backup::{CHUNK_BYTES, Digest, MAX_BATCH, PointStore};
use whiter_core::{CoreError, CoreResult, Record, Records};
use zeroize::Zeroizing;

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::copies::blocking;
use crate::error::ApiError;
use crate::handlers::cluster::administer;
use crate::runtime::detached;

/// Folder of the store that everything of computers is in.
const SOURCE: &str = "computers";
const SETTINGS_KEY: &str = "settings";
/// A list of this many files takes a few hundred megabytes of memory while it is checked.
const MAX_FILES: usize = 2_000_000;
const MAX_FOLDERS: usize = 64;
const MAX_PATH_BYTES: usize = 4096;
const MAX_NAME_BYTES: usize = 63;
/// What a list may be on its way here.
pub(crate) const MAX_LIST_BODY: usize = 256 * 1024 * 1024;
const DEFAULT_KEEP: u16 = 30;
const MAX_KEEP: u16 = 1000;
/// A computer that has sent something within this time may still be sending.
const SENDING_FOR: Duration = Duration::from_secs(6 * 3600);

/// A computer that sends its files here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Computer {
    pub(crate) name: String,
    /// Who has sent the first backup. Others do not see it, except administrators.
    pub(crate) owner: String,
    /// Names its files in the store.
    pub(crate) id: Uuid,
    pub(crate) created_utc: DateTime<Utc>,
}

impl Record for Computer {
    const KIND: &'static str = "computer";

    fn key(&self) -> String {
        self.name.clone()
    }
}

/// What a computer consisted of at some time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub(crate) computer: String,
    /// Begins with the time, so that the alphabet puts them in order.
    pub(crate) id: String,
    pub(crate) taken_utc: DateTime<Utc>,
    pub(crate) files: u64,
    /// Of all files together, not of what is new.
    pub(crate) bytes: u64,
    /// Files that the computer could not read.
    pub(crate) skipped: u64,
    pub(crate) folders: Vec<String>,
}

impl Record for Snapshot {
    const KIND: &'static str = "computer_snapshot";

    fn key(&self) -> String {
        format!("{}/{}", self.computer, self.id)
    }
}

fn default_keep() -> u16 {
    DEFAULT_KEEP
}

/// Where the backups of computers go, and how many of each computer stay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComputerSettings {
    /// A directory of the host. Without it, the one the host was started with.
    #[serde(default)]
    pub(crate) dir: Option<String>,
    #[serde(default = "default_keep")]
    pub(crate) keep: u16,
}

impl Default for ComputerSettings {
    fn default() -> Self {
        Self {
            dir: None,
            keep: DEFAULT_KEEP,
        }
    }
}

impl Record for ComputerSettings {
    const KIND: &'static str = "computer_settings";

    fn key(&self) -> String {
        SETTINGS_KEY.to_owned()
    }
}

impl ComputerSettings {
    fn validate(&self) -> CoreResult<()> {
        let invalid = |message: &str| Err(CoreError::Validation(message.to_owned()));
        if !(1..=MAX_KEEP).contains(&self.keep) {
            return invalid("between 1 and 1000 backups of a computer can be kept");
        }
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        let path = PathBuf::from(dir);
        let is_plain = |part: Component<'_>| !matches!(part, Component::ParentDir);
        let is_root = path.parent().is_none();
        if !path.is_absolute() || is_root || dir.len() > MAX_PATH_BYTES || dir.contains('\0') {
            return invalid("the directory must be a full path below the root of the host");
        }
        if !path.components().all(is_plain) {
            return invalid("the directory must not contain `..`");
        }
        Ok(())
    }
}

/// One file of a computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileEntry {
    /// Below one of the folders, with `/` between its parts.
    pub(crate) path: String,
    pub(crate) size: u64,
    /// Seconds since 1970.
    pub(crate) modified: i64,
    /// Permission bits, on computers that have them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mode: Option<u32>,
    /// In the order of the content. All but the last are as long as a chunk can be.
    pub(crate) chunks: Vec<Digest>,
}

/// The files of a computer at some time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileList {
    /// What was backed up, as the computer writes it.
    pub(crate) folders: Vec<String>,
    pub(crate) files: Vec<FileEntry>,
    #[serde(default)]
    pub(crate) skipped: u64,
}

/// Whether a path stays below where it is put.
fn is_relative(path: &str) -> bool {
    let is_part = |part: &str| !part.is_empty() && part != "." && part != "..";
    !path.is_empty()
        && path.len() <= MAX_PATH_BYTES
        && !path.contains(['\\', '\0'])
        && path.split('/').all(is_part)
}

impl FileList {
    pub(crate) fn validate(&self) -> CoreResult<()> {
        let invalid = |message: String| Err(CoreError::Validation(message));
        if self.files.len() > MAX_FILES {
            return invalid(format!("a backup can have {MAX_FILES} files at most"));
        }
        let is_folder = |folder: &String| !folder.is_empty() && folder.len() <= MAX_PATH_BYTES;
        let count = self.folders.len();
        if count == 0 || count > MAX_FOLDERS || !self.folders.iter().all(is_folder) {
            return invalid(format!("a backup names 1 to {MAX_FOLDERS} folders"));
        }
        let mut seen = HashSet::with_capacity(self.files.len());
        for file in &self.files {
            if !is_relative(&file.path) {
                return invalid(format!("{:?} is not a path below a folder", file.path));
            }
            if file.chunks.len() as u64 != file.size.div_ceil(CHUNK_BYTES as u64) {
                return invalid(format!("{} has the wrong number of chunks", file.path));
            }
            if !seen.insert(file.path.as_str()) {
                return invalid(format!("{} is named twice", file.path));
            }
        }
        Ok(())
    }

    fn digests(&self) -> impl Iterator<Item = Digest> + '_ {
        self.files
            .iter()
            .flat_map(|file| file.chunks.iter().copied())
    }

    fn bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }
}

/// Which chunks a stored list names.
fn named(content: &[u8]) -> CoreResult<Vec<Digest>> {
    let list: FileList = serde_json::from_slice(content)
        .map_err(|err| CoreError::Storage(format!("a list of files cannot be read: {err}")))?;
    Ok(list.digests().collect())
}

/// Names of computers become parts of addresses and of what people read.
fn validate_computer_name(name: &str) -> Result<String, ApiError> {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.');
    let starts_well = name
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric());
    let is_valid = starts_well && name.len() <= MAX_NAME_BYTES && name.bytes().all(is_plain);
    // `settings` is where the settings are.
    if !is_valid || name.eq_ignore_ascii_case(SETTINGS_KEY) {
        return Err(ApiError::BadRequest(
            "the name of a computer has 1 to 63 letters, digits, hyphens, dots, or underscores"
                .to_owned(),
        ));
    }
    Ok(name.to_ascii_lowercase())
}

/// What is only known while the server runs.
#[derive(Default)]
pub(crate) struct ComputerRuntime {
    /// The store that is open, and the directory it is in.
    store: Mutex<Option<(PathBuf, Arc<PointStore>)>>,
    /// When each computer has last sent something.
    sending: Mutex<HashMap<String, Instant>>,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

fn no_such_computer() -> ApiError {
    ApiError::NotFound("there is no such computer".to_owned())
}

fn snapshot_id(now: DateTime<Utc>) -> String {
    let mut random = [0u8; 2];
    OsRng.fill_bytes(&mut random);
    format!("{}-{}", now.format("%Y%m%dT%H%M%SZ"), hex::encode(random))
}

impl AppState {
    fn computer_settings(&self) -> CoreResult<ComputerSettings> {
        let stored = self.store.record::<ComputerSettings>(SETTINGS_KEY)?;
        Ok(stored.unwrap_or_default())
    }

    /// The copies are encrypted with a key that only this host uses.
    fn computer_key(&self) -> CoreResult<Zeroizing<[u8; 32]>> {
        let name = format!("computers/{}", self.node);
        let mut key = Zeroizing::new([0u8; 32]);
        match self.store.host_secret(&name)? {
            Some(stored) if stored.len() == key.len() => key.copy_from_slice(&stored),
            Some(_) => return Err(CoreError::Crypto("the stored key is not valid".to_owned())),
            None => {
                OsRng.fill_bytes(key.as_mut());
                self.store.put_host_secret(&name, key.as_ref())?;
            }
        }
        Ok(key)
    }

    fn computer_dir_now(&self) -> Result<PathBuf, ApiError> {
        let chosen = self.computer_settings()?.dir.map(PathBuf::from);
        chosen.or_else(|| self.computer_dir.clone()).ok_or_else(|| {
            ApiError::Unsupported("this host does not keep backups of computers".to_owned())
        })
    }

    /// Opens the store once, and again after it has been given another directory. Blocks.
    fn computer_store(&self) -> Result<Arc<PointStore>, ApiError> {
        let dir = self.computer_dir_now()?;
        let mut open = lock(&self.runtime.computers.store);
        if let Some((known, store)) = open.as_ref()
            && *known == dir
        {
            return Ok(Arc::clone(store));
        }
        let store = Arc::new(PointStore::open(dir.clone(), &*self.computer_key()?)?);
        *open = Some((dir, Arc::clone(&store)));
        Ok(store)
    }

    /// A computer that the caller may see.
    fn computer(&self, auth: &AuthContext, name: &str) -> Result<Computer, ApiError> {
        let name = validate_computer_name(name)?;
        let known = self.store.record::<Computer>(&name)?;
        known
            .filter(|computer| auth.require_admin().is_ok() || computer.owner == auth.username)
            .ok_or_else(no_such_computer)
    }

    /// The computer that the caller sends a backup of. The first backup makes it theirs.
    fn sending_computer(&self, auth: &AuthContext, name: &str) -> Result<Computer, ApiError> {
        auth.require_operator()?;
        let name = validate_computer_name(name)?;
        let computer = match self.store.record::<Computer>(&name)? {
            Some(computer) if computer.owner == auth.username => computer,
            Some(_) if auth.require_admin().is_ok() => {
                return Err(ApiError::Conflict(
                    "this computer sends its backups with another account".to_owned(),
                ));
            }
            Some(_) => {
                return Err(ApiError::Conflict(
                    "another computer has this name already".to_owned(),
                ));
            }
            None => {
                let computer = Computer {
                    name,
                    owner: auth.username.clone(),
                    id: Uuid::new_v4(),
                    created_utc: Utc::now(),
                };
                self.store.create_record(&computer)?;
                computer
            }
        };
        lock(&self.runtime.computers.sending).insert(computer.name.clone(), Instant::now());
        Ok(computer)
    }

    fn is_sending(&self, name: &str) -> bool {
        let sending = lock(&self.runtime.computers.sending);
        sending
            .get(name)
            .is_some_and(|since| since.elapsed() < SENDING_FOR)
    }

    fn computer_snapshots(&self, name: &str) -> CoreResult<Vec<Snapshot>> {
        let mut snapshots: Vec<Snapshot> = self.store.records()?;
        snapshots.retain(|snapshot| snapshot.computer == name);
        // Two of the same second are told apart by the time, not by the end of their ids.
        snapshots.sort_by(|a, b| (a.taken_utc, &a.id).cmp(&(b.taken_utc, &b.id)));
        Ok(snapshots)
    }

    /// Removes snapshots and the chunks that only they needed. Blocks.
    fn drop_snapshots(
        &self,
        store: &PointStore,
        computer: &Computer,
        unwanted: &[Snapshot],
    ) -> CoreResult<()> {
        if unwanted.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = unwanted.iter().map(|one| one.id.clone()).collect();
        store.remove_lists(SOURCE, computer.id, &ids, named)?;
        for snapshot in unwanted {
            self.store.delete_record::<Snapshot>(&snapshot.key())?;
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub(crate) struct ComputerView {
    #[serde(flatten)]
    computer: Computer,
    /// Oldest first.
    snapshots: Vec<Snapshot>,
    /// What its chunks take on the disks of the host. `None` if nobody could tell.
    stored_bytes: Option<u64>,
}

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<ComputerView>>, ApiError> {
    let mut computers: Vec<Computer> = state.store.records()?;
    let is_admin = auth.require_admin().is_ok();
    computers.retain(|computer| is_admin || computer.owner == auth.username);
    computers.sort_by(|a, b| a.name.cmp(&b.name));
    if computers.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let views = blocking(move || {
        let store = state.computer_store().ok();
        let view = |computer: Computer| -> CoreResult<ComputerView> {
            let stored = store
                .as_ref()
                .map(|store| store.stored_bytes(SOURCE, computer.id));
            Ok(ComputerView {
                snapshots: state.computer_snapshots(&computer.name)?,
                stored_bytes: stored.and_then(Result::ok),
                computer,
            })
        };
        computers.into_iter().map(view).collect()
    });
    views.await.map(Json)
}

/// Which of the chunks still have to be sent.
pub(crate) async fn missing(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(digests): Json<Vec<Digest>>,
) -> Result<Json<Vec<Digest>>, ApiError> {
    if digests.len() > MAX_BATCH {
        return Err(ApiError::BadRequest(format!(
            "only {MAX_BATCH} digests are accepted at a time"
        )));
    }
    let computer = state.sending_computer(&auth, &name)?;
    let missing = tokio::task::spawn_blocking(move || {
        let store = state.computer_store()?;
        Ok::<_, ApiError>(store.missing(SOURCE, computer.id, &digests)?)
    });
    missing.await.map_err(failed)?.map(Json)
}

fn failed(err: tokio::task::JoinError) -> ApiError {
    ApiError::Internal(format!("a task of the backups of computers failed: {err}"))
}

pub(crate) async fn put_chunk(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((name, digest)): Path<(String, Digest)>,
    content: Bytes,
) -> Result<StatusCode, ApiError> {
    let computer = state.sending_computer(&auth, &name)?;
    let stored = tokio::task::spawn_blocking(move || {
        let store = state.computer_store()?;
        Ok::<_, ApiError>(store.put_chunk(SOURCE, computer.id, digest, &content)?)
    });
    stored.await.map_err(failed)??;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn chunk(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((name, digest)): Path<(String, Digest)>,
) -> Result<impl IntoResponse, ApiError> {
    let computer = state.computer(&auth, &name)?;
    let content = tokio::task::spawn_blocking(move || {
        let store = state.computer_store()?;
        // A chunk that went away with its backup is not a damaged store.
        if !store.missing(SOURCE, computer.id, &[digest])?.is_empty() {
            return Err(ApiError::NotFound("there is no such chunk".to_owned()));
        }
        Ok::<_, ApiError>(store.chunk(SOURCE, computer.id, digest)?)
    });
    let content = content.await.map_err(failed)??;
    Ok((
        [(header::CONTENT_TYPE, "application/octet-stream")],
        content,
    ))
}

/// Takes the list of a backup whose chunks have all arrived, and lets old backups go.
pub(crate) async fn add_snapshot(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(list): Json<FileList>,
) -> Result<(StatusCode, Json<Snapshot>), ApiError> {
    let computer = state.sending_computer(&auth, &name)?;
    list.validate()?;
    detached(async move {
        let target = format!("computer/{}", computer.name);
        let scope = AuditScope::begin(&state, &auth, "*", "computer.backup", &target)?;
        let work = {
            let state = state.clone();
            move || -> Result<Snapshot, ApiError> {
                let store = state.computer_store()?;
                let now = Utc::now();
                let snapshot = Snapshot {
                    computer: computer.name.clone(),
                    id: snapshot_id(now),
                    taken_utc: now,
                    files: list.files.len() as u64,
                    bytes: list.bytes(),
                    skipped: list.skipped,
                    folders: list.folders.clone(),
                };
                let content = serde_json::to_vec(&list)
                    .map_err(|err| ApiError::Internal(format!("failed to encode a list: {err}")))?;
                store.put_list(SOURCE, computer.id, &snapshot.id, &content, list.digests())?;
                state.store.put_record(&snapshot)?;
                lock(&state.runtime.computers.sending).remove(&computer.name);
                // The new one is safe, whatever happens to the old ones.
                let keep = usize::from(state.computer_settings()?.keep);
                let known = state.computer_snapshots(&computer.name)?;
                let old = known.len().saturating_sub(keep);
                if let Err(err) = state.drop_snapshots(&store, &computer, &known[..old]) {
                    warn!(computer = computer.name, error = %err, "failed to remove old backups");
                }
                Ok(snapshot)
            }
        };
        let added = tokio::task::spawn_blocking(work).await.map_err(failed);
        let added = added.and_then(|added| added);
        scope.finish(added.map(|snapshot| (StatusCode::CREATED, Json(snapshot))))
    })
    .await
}

/// The list of a backup, as the computer has sent it.
pub(crate) async fn snapshot(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((name, id)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let computer = state.computer(&auth, &name)?;
    let content = tokio::task::spawn_blocking(move || {
        let store = state.computer_store()?;
        Ok::<_, ApiError>(store.read_list(SOURCE, computer.id, &id)?)
    });
    let content = content.await.map_err(failed)??;
    Ok(([(header::CONTENT_TYPE, "application/json")], content))
}

fn while_sending() -> ApiError {
    ApiError::Conflict("the computer is sending a backup right now".to_owned())
}

pub(crate) async fn delete_snapshot(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((name, id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    auth.require_operator()?;
    let computer = state.computer(&auth, &name)?;
    detached(async move {
        let target = format!("computer/{}/{id}", computer.name);
        let scope = AuditScope::begin(&state, &auth, "*", "computer.delete_backup", &target)?;
        let work = {
            let state = state.clone();
            move || -> Result<(), ApiError> {
                let known = state.computer_snapshots(&computer.name)?;
                let unwanted: Vec<Snapshot> =
                    known.into_iter().filter(|one| one.id == id).collect();
                if unwanted.is_empty() {
                    return Err(ApiError::NotFound("there is no such backup".to_owned()));
                }
                // Chunks that a new backup has sent already belong to no list yet.
                if state.is_sending(&computer.name) {
                    return Err(while_sending());
                }
                let store = state.computer_store()?;
                Ok(state.drop_snapshots(&store, &computer, &unwanted)?)
            }
        };
        let removed = tokio::task::spawn_blocking(work).await.map_err(failed);
        let removed = removed.and_then(|removed| removed);
        scope.finish(removed.map(|()| StatusCode::NO_CONTENT))
    })
    .await
}

/// Forgets a computer and everything it has sent.
pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    auth.require_operator()?;
    let computer = state.computer(&auth, &name)?;
    detached(async move {
        let target = format!("computer/{}", computer.name);
        let scope = AuditScope::begin(&state, &auth, "*", "computer.delete", &target)?;
        let work = {
            let state = state.clone();
            move || -> Result<(), ApiError> {
                if state.is_sending(&computer.name) {
                    return Err(while_sending());
                }
                let store = state.computer_store()?;
                store.remove_owner(SOURCE, computer.id)?;
                for snapshot in state.computer_snapshots(&computer.name)? {
                    state.store.delete_record::<Snapshot>(&snapshot.key())?;
                }
                state.store.delete_record::<Computer>(&computer.name)?;
                Ok(())
            }
        };
        let removed = tokio::task::spawn_blocking(work).await.map_err(failed);
        let removed = removed.and_then(|removed| removed);
        scope.finish(removed.map(|()| StatusCode::NO_CONTENT))
    })
    .await
}

#[derive(Serialize)]
pub(crate) struct SettingsView {
    #[serde(flatten)]
    settings: ComputerSettings,
    /// Where the backups are now. `None` on a host that keeps none.
    current_dir: Option<String>,
}

fn settings_view(state: &AppState) -> Result<SettingsView, ApiError> {
    let current = state.computer_dir_now().ok();
    Ok(SettingsView {
        settings: state.computer_settings()?,
        current_dir: current.map(|dir| dir.to_string_lossy().into_owned()),
    })
}

pub(crate) async fn get_settings(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<SettingsView>, ApiError> {
    auth.require_admin()?;
    settings_view(&state).map(Json)
}

/// Backups that are in the old directory stay there, and are not seen until somebody has moved
/// them to the new one.
pub(crate) async fn put_settings(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(settings): Json<ComputerSettings>,
) -> Result<Json<SettingsView>, ApiError> {
    settings.validate()?;
    let target = "computers/settings".to_owned();
    let change = move |state: AppState| async move {
        state.store.put_record(&settings)?;
        let opened = {
            let state = state.clone();
            tokio::task::spawn_blocking(move || state.computer_store().map(|_| ()))
        };
        // A directory that cannot be used is found out now, not at the next backup.
        opened.await.map_err(failed)??;
        settings_view(&state)
    };
    administer(state, auth, "computer.settings", target, change)
        .await
        .map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64, chunks: usize) -> FileEntry {
        FileEntry {
            path: path.to_owned(),
            size,
            modified: 0,
            mode: None,
            chunks: vec![Digest::of(b"x"); chunks],
        }
    }

    fn list(files: Vec<FileEntry>) -> FileList {
        FileList {
            folders: vec!["C:\\Users\\me\\Documents".to_owned()],
            files,
            skipped: 0,
        }
    }

    #[test]
    fn lists_of_files_are_checked() {
        let chunk = CHUNK_BYTES as u64;
        let good = vec![
            file("Documents/a.txt", 5, 1),
            file("Documents/empty", 0, 0),
            file("Documents/big.iso", chunk + 1, 2),
        ];
        assert!(list(good).validate().is_ok());
        for wrong in [
            file("/etc/passwd", 5, 1),
            file("Documents/../../etc/passwd", 5, 1),
            file("Documents\\a.txt", 5, 1),
            file("Documents//a.txt", 5, 1),
            file("", 5, 1),
            file("Documents/a.txt", 5, 2),
            file("Documents/a.txt", chunk + 1, 1),
        ] {
            assert!(list(vec![wrong.clone()]).validate().is_err(), "{wrong:?}");
        }
        let twice = vec![file("a", 1, 1), file("a", 1, 1)];
        assert!(list(twice).validate().is_err());
        let mut nowhere = list(Vec::new());
        nowhere.folders.clear();
        assert!(nowhere.validate().is_err());
    }

    #[test]
    fn settings_and_names_are_checked() {
        let settings = |dir: Option<&str>, keep| ComputerSettings {
            dir: dir.map(str::to_owned),
            keep,
        };
        assert!(settings(None, 30).validate().is_ok());
        assert!(settings(None, 0).validate().is_err());
        assert!(settings(None, 1001).validate().is_err());
        assert!(settings(Some("backups"), 30).validate().is_err());
        assert!(settings(Some("/"), 30).validate().is_err());
        let below = std::env::temp_dir().join("pc");
        assert!(settings(below.to_str(), 30).validate().is_ok());
        let above = std::env::temp_dir().join("..").join("pc");
        assert!(settings(above.to_str(), 30).validate().is_err());

        assert_eq!(
            validate_computer_name("DESKTOP-A1").ok().as_deref(),
            Some("desktop-a1")
        );
        for wrong in ["", "-pc", ".pc", "pc/one", "settings", &"a".repeat(64)] {
            assert!(validate_computer_name(wrong).is_err(), "{wrong}");
        }
    }
}
