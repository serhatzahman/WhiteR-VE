//! Backups of workloads: where they are kept, when they are made, and how they come back.
//!
//! A *repository* is a folder with backups: a directory of one host, one that all of them see, or
//! a place far away such as S3 or an SSH server. Each has its own key, so that it can be read elsewhere after a disaster. *Plans* say which
//! workloads are backed up when.

pub(crate) mod config;
pub(crate) mod place;
pub(crate) mod plans;
pub(crate) mod points;
pub(crate) mod protection;
pub(crate) mod recovery;

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use futures_util::future::try_join_all;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;
use uuid::Uuid;
use whiter_backup::{
    BACKUPS, FarAccess, FarPlace, Protection, Repository, RepositoryKey, Retention, Shelf,
    can_be_immutable, copy_point, validate_name,
};
use whiter_core::{CoreError, CoreResult, Record, Records};
use whiter_host::{HostControl, validate_disk_id};
use zeroize::Zeroizing;

use self::place::access_name;
use self::plans::BackupPlan;
use self::recovery::Recovery;
use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::cluster::done;
use crate::copies::{blocking, days, now_text};
use crate::error::ApiError;
use crate::handlers::cluster::{administer, administer_approved};
use crate::handlers::jit::{ACTION_FORGET_REPOSITORY, repository_target};
use crate::handlers::workloads::JitQuery;
use crate::tasks::Task;

const MAX_PROTECT_DAYS: u16 = 3650;
/// A person waits for it.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct BackupRepository {
    pub(crate) name: String,
    /// Tells it apart from others that may be mounted at the same place.
    id: Uuid,
    /// Only for people if it is not a directory.
    path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote: Option<FarPlace>,
    /// Host the directory belongs to. Without one, all hosts see the same directory.
    pub(crate) node: Option<String>,
    retention: Retention,
    /// Nobody can delete a backup earlier, whatever the rules for keeping them say.
    protect_days: u16,
    /// The file system protects them as well.
    immutable: bool,
    /// Id of the file system of a disk that is only connected at times. The path is where it is
    /// mounted then.
    removable: Option<String>,
    created_utc: String,
}

impl Record for BackupRepository {
    const KIND: &'static str = "backup_repository";

    fn key(&self) -> String {
        self.name.clone()
    }
}

impl BackupRepository {
    pub(crate) fn protection(&self) -> Protection {
        Protection {
            time: days(self.protect_days),
            immutable: self.immutable,
        }
    }
}

fn key_name(repository: &str) -> String {
    format!("repository/{repository}")
}

/// A repository that can be used now.
pub(crate) struct Opened {
    pub(crate) record: BackupRepository,
    pub(crate) content: Repository,
    /// Set if its disk was only connected for this.
    connected_by: Option<Arc<dyn HostControl>>,
}

impl Opened {
    pub(crate) fn shelf(&self) -> Shelf {
        Shelf {
            store: Arc::clone(&self.content.store),
            source: BACKUPS.to_owned(),
        }
    }

    /// Call this at the end, so that a disk that carries backups elsewhere can be taken away.
    pub(crate) async fn close(self) {
        if let Some(host) = self.connected_by
            && let Err(err) = host.eject_disk(&self.record.path).await
        {
            warn!(repository = self.record.name, error = %err, "a disk could not be ejected");
        }
    }
}

impl AppState {
    pub(crate) fn repository(&self, name: &str) -> Result<BackupRepository, ApiError> {
        validate_name(name)?;
        self.store
            .record(name)?
            .ok_or_else(|| ApiError::NotFound(format!("there is no repository '{name}'")))
    }

    fn repository_key(&self, name: &str) -> CoreResult<Option<RepositoryKey>> {
        let secret = self.store.host_secret(&key_name(name))?;
        secret
            .map(|key| RepositoryKey::from_bytes(&key))
            .transpose()
    }

    /// Connects the disk of a repository and returns the host control if that was necessary.
    async fn connect(
        &self,
        path: &FsPath,
        removable: Option<&str>,
    ) -> Result<Option<Arc<dyn HostControl>>, ApiError> {
        let Some(disk) = removable else {
            return Ok(None);
        };
        let host = Arc::clone(self.require_host()?);
        if host.is_disk_connected(path).await? {
            return Ok(None);
        }
        host.connect_disk(disk, path).await?;
        Ok(Some(host))
    }

    pub(crate) async fn open_repository(&self, name: &str) -> Result<Opened, ApiError> {
        let record = self.repository(name)?;
        if let Some(node) = record.node.as_ref().filter(|node| **node != self.node) {
            return Err(ApiError::Conflict(format!(
                "repository '{name}' is only available on node '{node}'"
            )));
        }
        let key = self.repository_key(name)?.ok_or_else(|| {
            CoreError::Crypto(format!("the key of repository '{name}' is missing"))
        })?;
        let connected_by = self
            .connect(&record.path, record.removable.as_deref())
            .await?;
        match self.open_content(&record, key).await {
            Ok(content) => Ok(Opened {
                record,
                content,
                connected_by,
            }),
            Err(err) => {
                if let Some(host) = connected_by {
                    let _ = host.eject_disk(&record.path).await;
                }
                Err(err)
            }
        }
    }

    /// Runs something with a repository and closes it in any case.
    pub(crate) async fn with_repository<T, F>(
        &self,
        name: &str,
        act: impl FnOnce(BackupRepository, Repository) -> F,
    ) -> Result<T, ApiError>
    where
        F: Future<Output = Result<T, ApiError>>,
    {
        let opened = self.open_repository(name).await?;
        let result = act(opened.record.clone(), opened.content.clone()).await;
        opened.close().await;
        result
    }
}

#[derive(Serialize)]
pub(crate) struct RepositoryView {
    #[serde(flatten)]
    repository: BackupRepository,
    /// Unknown if it belongs to another host.
    available: Option<bool>,
    total_bytes: Option<u64>,
    free_bytes: Option<u64>,
}

impl AppState {
    async fn view(&self, repository: BackupRepository) -> Result<RepositoryView, ApiError> {
        let is_here = repository
            .node
            .as_ref()
            .is_none_or(|node| *node == self.node);
        let space = match self.repository_key(&repository.name)? {
            Some(key) if is_here => self.look_at(&repository, key).await,
            _ => None,
        };
        let is_available = space.is_some();
        let space = space.flatten();
        Ok(RepositoryView {
            repository,
            available: is_here.then_some(is_available),
            total_bytes: space.map(|(total, _)| total),
            free_bytes: space.map(|(_, free)| free),
        })
    }
}

pub(crate) async fn list_repositories(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<RepositoryView>>, ApiError> {
    auth.require_operator()?;
    let repositories: Vec<BackupRepository> = state.store.records()?;
    let views = repositories.into_iter().map(|known| state.view(known));
    try_join_all(views).await.map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RepositoryRequest {
    /// Directory on the host. Either this or `remote` is needed.
    #[serde(default)]
    path: Option<PathBuf>,
    /// Place outside of the host. All hosts use it directly.
    #[serde(default)]
    remote: Option<FarPlace>,
    /// Login for `remote`. The known one is kept if this is left out.
    #[serde(default)]
    access: Option<FarAccess>,
    /// All hosts see the same directory there, such as an NFS export.
    #[serde(default)]
    shared: bool,
    retention: Retention,
    #[serde(default)]
    protect_days: u16,
    #[serde(default)]
    immutable: bool,
    #[serde(default)]
    removable: Option<String>,
    /// Needed for a repository that another cluster has made.
    #[serde(default)]
    recovery_key: Option<Zeroizing<String>>,
}

#[derive(Serialize)]
pub(crate) struct RepositoryCreated {
    #[serde(flatten)]
    view: RepositoryView,
    /// Opens the repository without this cluster. Only shown when it is new.
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery_key: Option<Zeroizing<String>>,
}

fn validate_directory(path: &FsPath) -> Result<(), ApiError> {
    use std::path::Component;

    let is_plain = |part| !matches!(part, Component::ParentDir | Component::CurDir);
    if !path.is_absolute() || !path.components().all(is_plain) {
        return Err(ApiError::BadRequest(
            "the path of a repository has to be complete".to_owned(),
        ));
    }
    if path.components().count() < 2 {
        return Err(ApiError::BadRequest(
            "a repository needs a directory of its own".to_owned(),
        ));
    }
    Ok(())
}

/// Returns the path, or the address of a far place.
fn validate_request(req: &RepositoryRequest) -> Result<PathBuf, ApiError> {
    let path = match (&req.path, &req.remote) {
        (Some(path), None) => {
            validate_directory(path)?;
            path.clone()
        }
        (None, Some(place)) => {
            place.validate()?;
            if req.immutable || req.removable.is_some() {
                return Err(ApiError::BadRequest(
                    "only a directory of a host can be immutable or on a removable disk".to_owned(),
                ));
            }
            PathBuf::from(place.address())
        }
        _ => {
            return Err(ApiError::BadRequest(
                "a repository is either a directory of the host or a remote place".to_owned(),
            ));
        }
    };
    req.retention.validate()?;
    if req.protect_days > MAX_PROTECT_DAYS {
        return Err(ApiError::BadRequest(format!(
            "backups can be protected for up to {MAX_PROTECT_DAYS} days"
        )));
    }
    if req.immutable && req.protect_days == 0 {
        return Err(ApiError::BadRequest(
            "immutable backups need a number of days for which they are protected".to_owned(),
        ));
    }
    if let Some(disk) = &req.removable {
        validate_disk_id(disk)?;
        if req.shared {
            return Err(ApiError::BadRequest(
                "a disk is connected to one host, so it cannot be shared".to_owned(),
            ));
        }
    }
    Ok(path)
}

/// Creates a repository, attaches one that exists, or changes the settings of a known one.
pub(crate) async fn put_repository(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(req): Json<RepositoryRequest>,
) -> Result<Json<RepositoryCreated>, ApiError> {
    validate_name(&name)?;
    let path = validate_request(&req)?;
    let target = format!("repository/{name}");
    let change = move |state: AppState| async move {
        let connected_by = state.connect(&path, req.removable.as_deref()).await?;
        let settle = state.settle_repository(name, path.clone(), req);
        let settled = tokio::time::timeout(SETTLE_TIMEOUT, settle).await;
        let result = settled.unwrap_or_else(|_| {
            Err(ApiError::from(CoreError::Unavailable(
                "the place of the repository does not answer".to_owned(),
            )))
        });
        if let Some(host) = connected_by
            && let Err(err) = host.eject_disk(&path).await
        {
            warn!(error = %err, "a disk could not be ejected");
        }
        result
    };
    administer(state, auth, "backup.put_repository", target, change).await
}

impl AppState {
    async fn settle_repository(
        &self,
        name: String,
        path: PathBuf,
        req: RepositoryRequest,
    ) -> Result<Json<RepositoryCreated>, ApiError> {
        let known: Option<BackupRepository> = self.store.record(&name)?;
        let given = req.recovery_key.as_ref();
        let given = given
            .map(|text| RepositoryKey::from_text(text))
            .transpose()?;
        let (key, is_known_key) = match given {
            Some(key) => (Some(key), false),
            None if known.is_some() => (self.repository_key(&name)?, true),
            None => (None, false),
        };
        let known_id = known.as_ref().map(|known| known.id);
        let place = (path.as_path(), req.remote.as_ref());
        let target = self.target_of(place, req.access.as_ref(), known.as_ref())?;
        let folder = target.folder;
        let (content, key, is_new) = blocking(move || {
            if Repository::exists(folder.as_ref())? {
                let key = key.ok_or_else(|| {
                    CoreError::Validation(
                        "there is a repository already, its recovery key is needed".to_owned(),
                    )
                })?;
                return Ok((Repository::open(folder, known_id, &key)?, key, false));
            }
            if known_id.is_some() || (key.is_some() && !is_known_key) {
                return Err(CoreError::Unavailable(format!(
                    "there is no repository at {}, its disk may not be connected",
                    folder.address()
                )));
            }
            let key = RepositoryKey::random();
            Ok((Repository::create(folder, &key)?, key, true))
        })
        .await?;
        if req.immutable {
            let path = path.clone();
            if !blocking(move || Ok(can_be_immutable(&path))).await? {
                return Err(ApiError::Unsupported(
                    "the file system of the repository cannot make files immutable, ext4 and XFS \
                     can"
                    .to_owned(),
                ));
            }
        }
        let repository = BackupRepository {
            id: content.id,
            path,
            node: (!req.shared && req.remote.is_none()).then(|| self.node.clone()),
            remote: req.remote,
            retention: req.retention,
            protect_days: req.protect_days,
            immutable: req.immutable,
            removable: req.removable,
            created_utc: known.map_or_else(now_text, |known| known.created_utc),
            name,
        };
        self.store
            .put_host_secret(&key_name(&repository.name), key.as_bytes())?;
        let access = access_name(&repository.name);
        match target.access {
            Some(login) => self.store.put_host_secret(&access, &login)?,
            None => self.store.delete_host_secret(&access)?,
        }
        self.runtime.far_repositories.forget(&repository.name);
        self.store.put_record(&repository)?;
        Ok(Json(RepositoryCreated {
            view: self.view(repository).await?,
            recovery_key: is_new.then(|| key.to_text()),
        }))
    }
}

/// The backups stay where they are, but this cluster forgets how to read them.
pub(crate) async fn forget_repository(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    validate_name(&name)?;
    let target = format!("repository/{name}");
    let approved_target = repository_target(&name);
    let change = move |state: AppState| async move {
        let plans: Vec<BackupPlan> = state.store.records()?;
        if let Some(plan) = plans.iter().find(|plan| plan.uses(&name)) {
            return Err(ApiError::Conflict(format!(
                "plan '{}' still uses the repository",
                plan.name
            )));
        }
        state.ensure_not_recovering(&name)?;
        let deleted = state.store.delete_record::<BackupRepository>(&name)?;
        state.store.delete_host_secret(&key_name(&name))?;
        state.store.delete_host_secret(&access_name(&name))?;
        state.runtime.far_repositories.forget(&name);
        deleted
            .map(|_| done())
            .ok_or_else(|| ApiError::NotFound(format!("there is no repository '{name}'")))
    };
    let ticket = (&headers, &query, approved_target);
    administer_approved(
        state,
        auth,
        ACTION_FORGET_REPOSITORY,
        target,
        ticket,
        change,
    )
    .await
}

impl AppState {
    fn ensure_not_recovering(&self, repository: &str) -> Result<(), ApiError> {
        let recoveries: Vec<Recovery> = self.store.records()?;
        let is_used = recoveries
            .iter()
            .any(|known| known.repository == repository);
        if is_used {
            return Err(ApiError::Conflict(
                "a workload still runs from a backup in this repository".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Connects the disk of a repository until it is ejected.
pub(crate) async fn connect_repository(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<RepositoryView>, ApiError> {
    let target = format!("repository/{name}");
    let change = move |state: AppState| async move {
        // Checks that it is the right one, and stays connected because it is not closed.
        let opened = state.open_repository(&name).await?;
        if opened.record.removable.is_none() {
            return Err(not_removable());
        }
        state.view(opened.record).await.map(Json)
    };
    administer(state, auth, "backup.connect_repository", target, change).await
}

fn not_removable() -> ApiError {
    ApiError::Conflict("the repository is not on a disk that can be taken away".to_owned())
}

pub(crate) async fn eject_repository(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let target = format!("repository/{name}");
    let change = move |state: AppState| async move {
        let repository = state.repository(&name)?;
        if repository.removable.is_none() {
            return Err(not_removable());
        }
        state.ensure_not_recovering(&name)?;
        state.require_host()?.eject_disk(&repository.path).await?;
        Ok(done())
    };
    administer(state, auth, "backup.eject_repository", target, change).await
}

/// What to copy to another repository.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CopyRequest {
    to: String,
    /// Only this workload.
    #[serde(default)]
    workload: Option<Uuid>,
    /// Not only the newest backup of each workload.
    #[serde(default)]
    all_points: bool,
}

#[derive(Serialize)]
struct Copied {
    points: usize,
}

pub(crate) async fn copy_repository(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(req): Json<CopyRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "backup.copy";
    let target = format!("repository/{name} -> repository/{}", req.to);
    state.audit_denial(&auth, "*", ACTION, &target, auth.require_admin())?;
    let (from, to) = (state.repository(&name)?, state.repository(&req.to)?);
    if from.id == to.id {
        return Err(ApiError::BadRequest(
            "the target has to be another repository".to_owned(),
        ));
    }
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    let tasks = state.runtime.tasks.clone();
    Ok(tasks.spawn(scope, |progress| async move {
        let from = state.open_repository(&from.name).await?;
        let to = match state.open_repository(&to.name).await {
            Ok(to) => to,
            Err(err) => {
                from.close().await;
                return Err(err);
            }
        };
        let copied = async {
            let (source, target) = (from.shelf(), to.shelf());
            let rules = (to.record.retention, to.record.protection());
            let (reader, present) = (source.clone(), target.clone());
            let (known, present) =
                blocking(move || Ok((reader.store.list()?, present.store.list()?))).await?;
            let mut points = 0;
            for replica in known {
                if req.workload.is_some_and(|id| id != replica.workload_id) {
                    continue;
                }
                let there = present
                    .iter()
                    .find(|r| r.workload_id == replica.workload_id);
                let is_there = |id| there.is_some_and(|r| r.points.iter().any(|p| p.id == id));
                // Oldest first.
                let skipped = match req.all_points {
                    true => 0,
                    false => replica.points.len().saturating_sub(1),
                };
                for point in replica.points.iter().skip(skipped) {
                    if is_there(point.id) {
                        continue;
                    }
                    let (reader, workload, id) = (source.clone(), replica.workload_id, point.id);
                    let point =
                        blocking(move || reader.store.point(&reader.source, workload, Some(id)));
                    copy_point(&source, &target, point.await?, rules, &progress).await?;
                    points += 1;
                }
            }
            Ok(Copied { points })
        };
        let copied = copied.await;
        from.close().await;
        to.close().await;
        copied
    }))
}
