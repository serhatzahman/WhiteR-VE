//! Storage pools, installation media, disk images, and the catalog that provides them.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use futures_util::StreamExt;
use futures_util::stream;
use serde::{Deserialize, Serialize};
use whiter_core::{StoragePoolStatus, Workload};
use whiter_migrate::{
    Catalog, CatalogEntry, Library, LibraryFile, LibraryKind, Progress, StoredFile,
};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::runtime::detached;
use crate::tasks::Task;

/// Longest pause within an upload.
const UPLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

impl AppState {
    pub(crate) fn library(&self) -> Result<Arc<Library>, ApiError> {
        self.library
            .clone()
            .ok_or_else(|| ApiError::Unsupported("this server has no library".to_owned()))
    }

    fn catalog(&self) -> Result<Arc<Catalog>, ApiError> {
        self.catalog
            .clone()
            .ok_or_else(|| ApiError::Unsupported("this server has no catalog".to_owned()))
    }
}

/// Runs file system work outside the async threads.
pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| ApiError::Internal(format!("blocking task failed: {err}")))?
}

pub(crate) async fn storage_pools(
    State(state): State<AppState>,
    _auth: AuthContext,
) -> Result<Json<Vec<StoragePoolStatus>>, ApiError> {
    let mut pools = state.hypervisor.storage_pools().await?;
    state.add_forecasts(&mut pools);
    Ok(Json(pools))
}

#[derive(Serialize)]
pub(crate) struct LibraryItem {
    kind: LibraryKind,
    #[serde(flatten)]
    file: LibraryFile,
}

/// Lists the files. Only administrators see imports, because they belong to no project yet.
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<LibraryItem>>, ApiError> {
    let library = state.library()?;
    let sees_imports = auth.require_admin().is_ok();
    blocking(move || {
        let mut items = Vec::new();
        for kind in LibraryKind::ALL {
            if kind != LibraryKind::Import || sees_imports {
                let files = library.list(kind)?;
                items.extend(files.into_iter().map(|file| LibraryItem { kind, file }));
            }
        }
        Ok(Json(items))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UploadQuery {
    #[serde(default)]
    sha256: Option<String>,
}

/// Stores the request body as a file.
pub(crate) async fn upload(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((kind, name)): Path<(LibraryKind, String)>,
    Query(query): Query<UploadQuery>,
    body: Body,
) -> Result<(StatusCode, Json<StoredFile>), ApiError> {
    const ACTION: &str = "library.upload";
    let library = state.library()?;
    kind.validate_name(&name)?;
    let target = file_target(kind, &name);
    state.audit_denial(&auth, "*", ACTION, &target, auth.require_admin())?;
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    let content = stream::unfold(Some(body.into_data_stream()), |body| async {
        let mut body = body?;
        match tokio::time::timeout(UPLOAD_IDLE_TIMEOUT, body.next()).await {
            Ok(chunk) => {
                let chunk = chunk?.map_err(|err| err.to_string());
                Some((chunk, Some(body)))
            }
            Err(_) => Some((Err("no data for too long".to_owned()), None)),
        }
    });
    // If the client disconnects, the stream ends with an error and the partial file is removed.
    detached(async move {
        let progress = Progress::default();
        let content = Box::pin(content);
        let stored = library
            .store(kind, &name, content, query.sha256.as_deref(), &progress)
            .await;
        scope
            .finish(stored.map_err(ApiError::from))
            .map(|stored| (StatusCode::CREATED, Json(stored)))
    })
    .await
}

fn file_target(kind: LibraryKind, name: &str) -> String {
    format!("library/{}/{name}", kind.as_str())
}

/// Removes a file, or an import with all its files.
pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((kind, name)): Path<(LibraryKind, String)>,
) -> Result<StatusCode, ApiError> {
    const ACTION: &str = "library.delete";
    let library = state.library()?;
    kind.validate_name(&name)?;
    let target = file_target(kind, &name);
    state.audit_denial(&auth, "*", ACTION, &target, auth.require_admin())?;
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    detached(async move {
        let result = blocking(move || {
            // Disks are copies, but media stay connected.
            let workloads = state.store.list_workloads()?;
            let users = workloads
                .iter()
                .filter(|workload| uses_iso(workload, &name));
            let vmids: Vec<u32> = users.map(|workload| workload.vmid).collect();
            if kind == LibraryKind::Iso && !vmids.is_empty() {
                return Err(ApiError::Conflict(format!(
                    "'{name}' is connected to the workloads {vmids:?}"
                )));
            }
            Ok(library.delete(kind, &name)?)
        })
        .await;
        scope.finish(result).map(|()| StatusCode::NO_CONTENT)
    })
    .await
}

fn uses_iso(workload: &Workload, name: &str) -> bool {
    let hardware = workload.vm.iter();
    hardware
        .flat_map(|vm| [&vm.install_iso, &vm.driver_iso])
        .flatten()
        .any(|iso| iso == name)
}

#[derive(Serialize)]
pub(crate) struct CatalogItem {
    #[serde(flatten)]
    entry: CatalogEntry,
    in_library: bool,
}

pub(crate) async fn list_catalog(
    State(state): State<AppState>,
    _auth: AuthContext,
) -> Result<Json<Vec<CatalogItem>>, ApiError> {
    let (catalog, library) = (state.catalog()?, state.library()?);
    blocking(move || {
        let items = catalog.entries().iter().map(|entry| CatalogItem {
            entry: entry.clone(),
            in_library: library.path(entry.kind, &entry.file_name).is_ok(),
        });
        Ok(Json(items.collect()))
    })
    .await
}

/// Downloads a file of the catalog in the background and verifies its checksum.
pub(crate) async fn download(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "catalog.download";
    let (catalog, library) = (state.catalog()?, state.library()?);
    let entry = catalog
        .entry(&id)
        .ok_or_else(|| ApiError::NotFound("the catalog has no such entry".to_owned()))?
        .clone();
    let target = format!("catalog/{id}");
    state.audit_denial(&auth, "*", ACTION, &target, auth.require_admin())?;
    catalog.ensure_reachable()?;
    if library.path(entry.kind, &entry.file_name).is_ok() {
        return Err(ApiError::Conflict(format!(
            "'{}' already exists in the library",
            entry.file_name
        )));
    }
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    Ok(state.runtime.tasks.spawn(scope, |progress| async move {
        Ok(catalog.download(&entry, &library, &progress).await?)
    }))
}
