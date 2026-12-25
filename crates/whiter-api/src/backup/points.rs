//! What is in a repository: checking it, bringing workloads or single files back, and deleting it.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Arc;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;
use uuid::Uuid;
use whiter_backup::files::{self, FileInfo, FileKind, VolumeInfo};
use whiter_backup::{Point, Replica, Shelf, StoredDisk};
use whiter_core::{CoreError, CoreResult, WorkloadKind};

use super::Opened;
use super::recovery::{TestResult, TestSettings};
use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::cluster::done;
use crate::copies::{NewIdentity, Placement, blocking};
use crate::error::ApiError;
use crate::handlers::cluster::administer_approved;
use crate::handlers::jit::{ACTION_DELETE_BACKUP, backup_target};
use crate::handlers::workloads::{JitQuery, start_defined};
use crate::tasks::Task;

/// Repository, workload, and point.
type PointPath = Path<(String, Uuid, Uuid)>;

fn audit_name(repository: &str, workload: Uuid, point: Uuid) -> String {
    format!("backup/{repository}/{workload}/{point}")
}

fn no_such_backup() -> ApiError {
    ApiError::NotFound("there is no such backup".to_owned())
}

#[derive(Serialize)]
pub(crate) struct BackupView {
    #[serde(flatten)]
    replica: Replica,
    last_test: Option<TestResult>,
}

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Vec<BackupView>>, ApiError> {
    let opened = state.open_repository(&name).await?;
    let shelf = opened.shelf();
    let replicas = blocking(move || shelf.store.list()).await;
    opened.close().await;
    let mut views = Vec::new();
    for replica in replicas? {
        if auth.can_access_project(&replica.project_id) {
            views.push(BackupView {
                last_test: state.last_test(&name, replica.workload_id)?,
                replica,
            });
        }
    }
    Ok(Json(views))
}

impl AppState {
    /// Loads a point of a workload the caller may operate. Others look nonexistent.
    async fn load_point(
        &self,
        auth: &AuthContext,
        opened: &Opened,
        action: &str,
        (workload, id): (Uuid, Uuid),
    ) -> Result<Point, ApiError> {
        let shelf = opened.shelf();
        let point = blocking(move || shelf.store.point(&shelf.source, workload, Some(id))).await?;
        let project = &point.workload.project_id;
        let permission = if auth.can_access_project(project) {
            auth.require_operator_for_project(project)
        } else {
            Err(no_such_backup())
        };
        let target = audit_name(&opened.record.name, workload, id);
        self.audit_denial(auth, project, action, &target, permission)?;
        Ok(point)
    }

    /// Like [`AppState::load_point`], but leaves the repository open only if that has worked.
    async fn open_point(
        &self,
        auth: &AuthContext,
        action: &str,
        (repository, workload, id): (&str, Uuid, Uuid),
    ) -> Result<(Opened, Point), ApiError> {
        auth.require_operator()?;
        let opened = self.open_repository(repository).await?;
        match self.load_point(auth, &opened, action, (workload, id)).await {
            Ok(point) => Ok((opened, point)),
            Err(err) => {
                opened.close().await;
                Err(err)
            }
        }
    }
}

/// Reads everything a backup consists of and compares it with its digests.
pub(crate) async fn check(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((name, workload, id)): PointPath,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "backup.check";
    let (opened, point) = state
        .open_point(&auth, ACTION, (&name, workload, id))
        .await?;
    let target = audit_name(&name, workload, id);
    let scope = AuditScope::begin(&state, &auth, &point.workload.project_id, ACTION, &target)?;
    let tasks = state.runtime.tasks.clone();
    Ok(tasks.spawn(scope, |progress| async move {
        let shelf = opened.shelf();
        let checked =
            blocking(move || shelf.store.check(&shelf.source, workload, id, &progress)).await;
        opened.close().await;
        checked.map(|()| Value::Null)
    }))
}

pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Path((name, workload, id)): PointPath,
) -> Result<Json<Value>, ApiError> {
    whiter_backup::validate_name(&name)?;
    let target = audit_name(&name, workload, id);
    let approved_target = backup_target(&name, workload, id);
    let change = move |state: AppState| async move {
        let opened = state.open_repository(&name).await?;
        let shelf = opened.shelf();
        let deleted = blocking(move || shelf.store.delete_point(&shelf.source, workload, id)).await;
        opened.close().await;
        deleted.map(|()| done())
    };
    let ticket = (&headers, &query, approved_target);
    administer_approved(state, auth, ACTION_DELETE_BACKUP, target, ticket, change).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestoreRequest {
    vmid: u32,
    /// That of the original if it is left out.
    #[serde(default)]
    project_id: Option<String>,
    /// Which storage pool to use instead of each one of the original. Others keep their name.
    #[serde(default)]
    pools: BTreeMap<String, String>,
    /// The same for bridges.
    #[serde(default)]
    networks: BTreeMap<String, String>,
    /// Gives it a new identity, so that the original can go on.
    #[serde(default)]
    as_copy: bool,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    start: bool,
    /// Starts at once and reads from the backup until everything has been copied. Only for VMs,
    /// and only into pools that are directories.
    #[serde(default)]
    instant: bool,
    /// Whether to copy everything right after an instant start.
    #[serde(default = "yes")]
    settle: bool,
}

fn yes() -> bool {
    true
}

pub(crate) async fn restore(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((name, original, id)): PointPath,
    Json(req): Json<RestoreRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "backup.restore";
    if req.name.is_some() && !req.as_copy {
        return Err(ApiError::BadRequest(
            "only copies can have another name".to_owned(),
        ));
    }
    let (opened, point) = state
        .open_point(&auth, ACTION, (&name, original, id))
        .await?;
    let prepared = state.prepare_restore(&auth, &point, &req, ACTION);
    let (offer, scope) = match prepared {
        Ok(prepared) => prepared,
        Err(err) => {
            opened.close().await;
            return Err(err);
        }
    };
    let tasks = state.runtime.tasks.clone();
    Ok(tasks.spawn(scope, |progress| async move {
        let restored = if req.instant {
            state
                .restore_instantly(offer, &point, &opened, req.settle)
                .await
        } else {
            state
                .restore(offer, &point, &opened.shelf(), &progress)
                .await
        };
        // An instant recovery opens it again for itself.
        opened.close().await;
        let restored = restored?;
        if !(req.start || req.instant) {
            return Ok(restored);
        }
        let _guard = state.runtime.lock_workload(restored.vmid).await;
        start_defined(&state, restored).await
    }))
}

impl AppState {
    fn prepare_restore(
        &self,
        auth: &AuthContext,
        point: &Point,
        req: &RestoreRequest,
        action: &str,
    ) -> Result<(whiter_core::MigrationOffer, AuditScope), ApiError> {
        let original = &point.workload;
        let project_id = req.project_id.as_ref().unwrap_or(&original.project_id);
        whiter_core::validate_project_id(project_id)?;
        let placement = Placement {
            vmid: req.vmid,
            project_id: project_id.clone(),
            pools: req.pools.clone(),
            networks: req.networks.clone(),
            copy_as: req.as_copy.then(|| NewIdentity {
                id: Uuid::new_v4(),
                name: req.name.clone(),
            }),
        };
        let offer = placement.offer(point, &self.node)?;
        let workload = &offer.workload;
        let target = format!(
            "vm/{}/{} <- backup/{}",
            workload.vmid, workload.id, point.id
        );
        let permission = auth.require_operator_for_project(project_id);
        self.audit_denial(auth, project_id, action, &target, permission)?;
        if req.instant && original.kind != WorkloadKind::KvmVm {
            return Err(ApiError::Unsupported(
                "only virtual machines can run from a backup".to_owned(),
            ));
        }
        let is_template = original.vm.as_ref().is_some_and(|vm| vm.template);
        if is_template && (req.start || req.instant) {
            return Err(ApiError::Conflict(
                "a template cannot be started".to_owned(),
            ));
        }
        let scope = AuditScope::begin(self, auth, project_id, action, &target)?;
        Ok((offer, scope))
    }
}

/// Starts a backup in a closed environment to see whether it works.
pub(crate) async fn test(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((name, workload, id)): PointPath,
    Json(settings): Json<TestSettings>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "backup.test";
    settings.validate()?;
    let (opened, point) = state
        .open_point(&auth, ACTION, (&name, workload, id))
        .await?;
    let target = audit_name(&name, workload, id);
    let scope = AuditScope::begin(&state, &auth, &point.workload.project_id, ACTION, &target)?;
    let tasks = state.runtime.tasks.clone();
    Ok(tasks.spawn(scope, |_| async move {
        let _turn = state.runtime.copies.turn.lock().await;
        let result = state.test_point(&opened, &point, &settings).await;
        opened.close().await;
        Ok(result)
    }))
}

// Single files.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileQuery {
    #[serde(default)]
    disk: Option<String>,
    #[serde(default)]
    volume: Option<String>,
    #[serde(default)]
    path: Option<String>,
    /// Chooses the host, which has already happened.
    #[serde(default, rename = "node")]
    _node: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct DiskContent {
    disk: String,
    volumes: Vec<VolumeInfo>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Listing {
    /// Answer to a question without a disk.
    Disks(Vec<DiskContent>),
    Files(Vec<FileInfo>),
}

const ACTION_READ_FILES: &str = "backup.read_files";

pub(super) fn stored_disk(shelf: &Shelf, point: &Point, disk: &str) -> CoreResult<Arc<StoredDisk>> {
    let image = point.disks.iter().find(|image| image.id == disk);
    let image =
        image.ok_or_else(|| CoreError::NotFound(format!("the backup has no disk '{disk}'")))?;
    let store = Arc::clone(&shelf.store);
    let disk = StoredDisk::new(store, &shelf.source, point.workload.id, image.clone());
    Ok(Arc::new(disk))
}

/// Shows what is on the disks of a backup.
pub(crate) async fn list_files(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((name, workload, id)): PointPath,
    Query(query): Query<FileQuery>,
) -> Result<Json<Listing>, ApiError> {
    let (opened, point) = state
        .open_point(&auth, ACTION_READ_FILES, (&name, workload, id))
        .await?;
    let shelf = opened.shelf();
    let listed = blocking(move || {
        let Some(disk) = &query.disk else {
            let mut disks = Vec::new();
            for image in &point.disks {
                disks.push(DiskContent {
                    disk: image.id.clone(),
                    volumes: files::volumes(&stored_disk(&shelf, &point, &image.id)?)?,
                });
            }
            return Ok(Listing::Disks(disks));
        };
        let disk = stored_disk(&shelf, &point, disk)?;
        let volume = query.volume.as_deref().unwrap_or("disk");
        let path = query.path.as_deref().unwrap_or("/");
        files::list(&disk, volume, path).map(Listing::Files)
    });
    let listed = listed.await;
    opened.close().await;
    listed.map(Json)
}

/// Passes on what is written to it, a piece at a time.
struct Pipe {
    pieces: mpsc::Sender<std::io::Result<Bytes>>,
    buffer: Vec<u8>,
}

impl Pipe {
    const PIECE_BYTES: usize = 64 * 1024;
}

impl Write for Pipe {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() >= Self::PIECE_BYTES {
            self.flush()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let piece = Bytes::from(std::mem::take(&mut self.buffer));
        self.pieces
            .blocking_send(Ok(piece))
            .map_err(|_| std::io::Error::other("the client has gone"))
    }
}

/// Sends a file of a backup, or a tar archive with a whole directory.
pub(crate) async fn read_file(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((name, workload, id)): PointPath,
    Query(query): Query<FileQuery>,
) -> Result<Response, ApiError> {
    let (Some(disk), Some(path)) = (query.disk, query.path) else {
        return Err(ApiError::BadRequest(
            "the disk and the path of the file are needed".to_owned(),
        ));
    };
    let volume = query.volume.unwrap_or_else(|| "disk".to_owned());
    let (opened, point) = state
        .open_point(&auth, ACTION_READ_FILES, (&name, workload, id))
        .await?;
    let project = point.workload.project_id.clone();
    let shelf = opened.shelf();
    let found = {
        let (volume, path) = (volume.clone(), path.clone());
        blocking(move || {
            let disk = stored_disk(&shelf, &point, &disk)?;
            let info = files::info(&disk, &volume, &path)?;
            Ok((disk, info))
        })
    };
    let target = format!("{} {volume}:{path}", audit_name(&name, workload, id));
    let begun = match found.await {
        Ok(found) => AuditScope::begin(&state, &auth, &project, ACTION_READ_FILES, &target)
            .map(|scope| (found, scope)),
        Err(err) => Err(err),
    };
    let ((disk, info), scope) = match begun {
        Ok(begun) => begun,
        Err(err) => {
            opened.close().await;
            return Err(err);
        }
    };
    let (pieces, received) = mpsc::channel(8);
    let ending = pieces.clone();
    tokio::spawn(async move {
        let mut pipe = Pipe {
            pieces,
            buffer: Vec::new(),
        };
        let sent = blocking(move || {
            files::read(&disk, &volume, &path, &mut pipe)?;
            pipe.flush()
                .map_err(|err| CoreError::Storage(err.to_string()))
        });
        let sent = sent.await;
        if let Err(err) = &sent {
            // Breaks the transfer off, so that nobody takes a part for the whole.
            let _ = ending
                .send(Err(std::io::Error::other(err.public_message().to_owned())))
                .await;
        }
        let _ = scope.finish(sent);
        opened.close().await;
    });
    let pieces = futures_util::stream::unfold(received, |mut received| async move {
        received.recv().await.map(|piece| (piece, received))
    });
    let is_directory = info.kind == FileKind::Directory;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                if is_directory {
                    "application/x-tar"
                } else {
                    "application/octet-stream"
                },
            ),
            (header::CONTENT_DISPOSITION, "attachment"),
        ],
        Body::from_stream(pieces),
    )
        .into_response())
}
