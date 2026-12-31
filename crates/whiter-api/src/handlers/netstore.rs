//! Storage of other computers on a host: folders that it mounts over NFS or SMB, and disks that it
//! reaches over iSCSI. Administrators only. In a cluster the query parameter `node` chooses the
//! host.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use whiter_core::vm::validate_pool_name;
use whiter_host::{
    FolderKind, FolderSource, Iscsi, IscsiSession, IscsiTarget, NetworkFolder, NewFolder,
    portal_with_port, validate_chap, validate_portal, validate_target,
};
use zeroize::Zeroizing;

use crate::AppState;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::cluster::administer;
use crate::handlers::host::{NewPool, check_new_pool, remember_pool};

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<NetworkFolder>>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.require_host()?.network_folders().await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewFolderRequest {
    name: String,
    kind: FolderKind,
    server: String,
    path: String,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<Zeroizing<String>>,
    /// Also makes a storage pool with the name of the folder, for the disks of workloads.
    #[serde(default)]
    pool: bool,
    /// Every host of the cluster has this folder under the same name, so that workloads can
    /// move between them without their disks being copied.
    #[serde(default)]
    shared: bool,
}

#[derive(Serialize)]
pub(crate) struct AddedFolder {
    folder: NetworkFolder,
    #[serde(skip_serializing_if = "Option::is_none")]
    pool: Option<NewPool>,
}

/// Mounts a folder of another computer, now and after every restart. With `pool` the service
/// starts again afterwards, because it opens its pools once.
pub(crate) async fn create(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<NewFolderRequest>,
) -> Result<(StatusCode, Json<AddedFolder>), ApiError> {
    // The password of an account at another computer is for people.
    auth.require_person()?;
    let folder = NewFolder {
        source: FolderSource {
            name: req.name,
            kind: req.kind,
            server: req.server,
            path: req.path,
            username: req.username.filter(|name| !name.is_empty()),
        },
        password: req.password.filter(|password| !password.is_empty()),
    };
    folder.validate()?;
    if req.shared && !req.pool {
        return Err(ApiError::BadRequest(
            "only a storage pool can be shared by the hosts".to_owned(),
        ));
    }
    let name = folder.source.name.clone();
    let target = format!("node/{}/folder/{name}", state.node);
    let change = move |state: AppState| async move {
        let host = state.require_host()?.clone();
        if req.pool {
            check_new_pool(&state, &name).await?;
        }
        let folder = host.add_network_folder(folder).await?;
        let pool = match req.pool {
            true => {
                let prefix = if req.shared { "shared:" } else { "" };
                let location = format!("{prefix}{}/disks", folder.directory.display());
                Some(remember_pool(&state, name, location).await?)
            }
            false => None,
        };
        Ok((StatusCode::CREATED, Json(AddedFolder { folder, pool })))
    };
    administer(state, auth, "host.add_network_folder", target, change).await
}

/// Takes a folder away. A folder that is a storage pool stays.
pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    validate_pool_name(&name)?;
    let target = format!("node/{}/folder/{name}", state.node);
    let change = move |state: AppState| async move {
        let host = state.require_host()?.clone();
        let folders = host.network_folders().await?;
        let folder = folders.into_iter().find(|one| one.source.name == name);
        let folder =
            folder.ok_or_else(|| ApiError::NotFound(format!("there is no folder '{name}'")))?;
        if let Some(pool) = pool_in(&state, &folder.directory).await? {
            return Err(ApiError::Conflict(format!(
                "the storage pool '{pool}' is in this folder, and its disks would be gone"
            )));
        }
        host.remove_network_folder(&name).await?;
        Ok(StatusCode::NO_CONTENT)
    };
    administer(state, auth, "host.remove_network_folder", target, change).await
}

/// The storage pool that was added to this host and lies in a directory, if there is one.
async fn pool_in(
    state: &AppState,
    directory: &std::path::Path,
) -> Result<Option<String>, ApiError> {
    let Some(remembered) = state.added_pools.clone() else {
        return Ok(None);
    };
    let pools = match tokio::fs::read_to_string(&remembered).await {
        Ok(pools) => pools,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(ApiError::Internal(format!(
                "the added storage pools could not be read: {err}"
            )));
        }
    };
    let found = pools.lines().find_map(|line| {
        let (name, location) = line.trim().split_once('=')?;
        let location = location.strip_prefix("shared:").unwrap_or(location);
        let inside = std::path::Path::new(location).starts_with(directory);
        inside.then(|| name.to_owned())
    });
    Ok(found)
}

pub(crate) async fn iscsi(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Iscsi>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.require_host()?.iscsi().await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DiscoverRequest {
    /// Address of the server, with a port if it is not 3260.
    portal: String,
}

/// Asks a server which disks it offers to this host.
pub(crate) async fn discover(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<DiscoverRequest>,
) -> Result<Json<Vec<IscsiTarget>>, ApiError> {
    auth.require_admin()?;
    validate_portal(&req.portal)?;
    let portal = portal_with_port(&req.portal);
    Ok(Json(state.require_host()?.discover_iscsi(&portal).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoginRequest {
    portal: String,
    target: String,
    /// The account that the server asks of this host, if it asks for one.
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<Zeroizing<String>>,
}

/// Logs in to a target. Its disks are among the spare disks of the host afterwards, and become
/// storage pools like those.
pub(crate) async fn log_in(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<LoginRequest>,
) -> Result<(StatusCode, Json<IscsiSession>), ApiError> {
    auth.require_person()?;
    validate_portal(&req.portal)?;
    validate_target(&req.target)?;
    let username = req.username.filter(|name| !name.is_empty());
    let password = req.password.filter(|password| !password.is_empty());
    match (&username, &password) {
        (Some(username), Some(password)) => validate_chap(username, password)?,
        (None, None) => {}
        _ => {
            return Err(ApiError::BadRequest(
                "an account and its password belong together".to_owned(),
            ));
        }
    }
    let target = IscsiTarget {
        target: req.target,
        portal: portal_with_port(&req.portal),
    };
    let audited = format!("node/{}/iscsi/{}", state.node, target.target);
    let change = move |state: AppState| async move {
        let host = state.require_host()?;
        let account = username
            .as_deref()
            .zip(password.as_ref().map(|one| one.as_str()));
        let session = host.log_in_iscsi(&target, account).await?;
        Ok((StatusCode::CREATED, Json(session)))
    };
    administer(state, auth, "host.log_in_iscsi", audited, change).await
}

#[derive(Deserialize)]
pub(crate) struct SessionQuery {
    portal: String,
    target: String,
}

/// Logs out of a target and forgets it. Its disks are gone from the host then.
pub(crate) async fn log_out(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<SessionQuery>,
) -> Result<StatusCode, ApiError> {
    auth.require_person()?;
    validate_portal(&query.portal)?;
    validate_target(&query.target)?;
    let target = IscsiTarget {
        target: query.target,
        portal: portal_with_port(&query.portal),
    };
    let audited = format!("node/{}/iscsi/{}", state.node, target.target);
    let change = move |state: AppState| async move {
        state.require_host()?.log_out_iscsi(&target).await?;
        Ok(StatusCode::NO_CONTENT)
    };
    administer(state, auth, "host.log_out_iscsi", audited, change).await
}
