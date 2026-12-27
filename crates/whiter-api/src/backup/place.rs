//! Opens the folder of a repository, on this host or far away.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use whiter_backup::{
    FarAccess, FarPlace, Folder, LocalFolder, Repository, RepositoryKey, host_key_of,
};
use whiter_core::{CoreError, CoreResult};
use zeroize::Zeroizing;

use super::BackupRepository;
use crate::AppState;
use crate::auth::AuthContext;
use crate::copies::blocking;
use crate::error::ApiError;

/// A list of repositories does not wait longer for one that does not answer.
const LOOK_TIMEOUT: Duration = Duration::from_secs(8);

/// Repositories at far places that were used before. They know what is there, and have a
/// connection.
#[derive(Default)]
pub(crate) struct FarRepositories(Mutex<HashMap<String, Known>>);

struct Known {
    place: FarPlace,
    access: Zeroizing<Vec<u8>>,
    key: RepositoryKey,
    content: Repository,
}

impl FarRepositories {
    fn all(&self) -> std::sync::MutexGuard<'_, HashMap<String, Known>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn forget(&self, name: &str) {
        self.all().remove(name);
    }
}

pub(super) fn access_name(repository: &str) -> String {
    format!("repository-access/{repository}")
}

impl AppState {
    /// How to log in at the place of a repository, as it is stored.
    pub(super) fn stored_access(&self, name: &str) -> CoreResult<Zeroizing<Vec<u8>>> {
        self.store.host_secret(&access_name(name))?.ok_or_else(|| {
            CoreError::Crypto(format!("the login of repository '{name}' is missing"))
        })
    }

    /// Opens a repository whose disk is connected.
    pub(super) async fn open_content(
        &self,
        record: &BackupRepository,
        key: RepositoryKey,
    ) -> Result<Repository, ApiError> {
        let id = record.id;
        let Some(place) = record.remote.clone() else {
            let folder = Arc::new(LocalFolder::new(&record.path));
            return blocking(move || Repository::open(folder, Some(id), &key)).await;
        };
        let access = self.stored_access(&record.name)?;
        {
            let all = self.runtime.far_repositories.all();
            let known = all.get(&record.name).filter(|known| {
                known.place == place
                    && known.access == access
                    && known.key.as_bytes() == key.as_bytes()
                    && known.content.id == id
            });
            if let Some(known) = known {
                return Ok(known.content.clone());
            }
        }
        let folder = place.open(&parse_access(&access)?)?;
        let own_key = key.clone();
        let content = blocking(move || Repository::open(folder, Some(id), &own_key)).await?;
        let known = Known {
            place,
            access,
            key,
            content: content.clone(),
        };
        let repositories = &self.runtime.far_repositories;
        repositories.all().insert(record.name.clone(), known);
        Ok(content)
    }

    /// Opens a repository and looks how much space there is, if it can be used now.
    pub(super) async fn look_at(
        &self,
        record: &BackupRepository,
        key: RepositoryKey,
    ) -> Option<Option<(u64, u64)>> {
        let look = async {
            let content = self.open_content(record, key).await?;
            blocking(move || {
                content.check()?;
                Ok(content.space())
            })
            .await
        };
        tokio::time::timeout(LOOK_TIMEOUT, look).await.ok()?.ok()
    }
}

pub(super) fn parse_access(access: &[u8]) -> CoreResult<FarAccess> {
    serde_json::from_slice(access)
        .map_err(|_| CoreError::Crypto("the login of a repository is damaged".to_owned()))
}

/// Where a repository is to be, and how to get there.
pub(super) struct Target {
    pub(super) folder: Arc<dyn Folder>,
    /// To be stored once it has worked.
    pub(super) access: Option<Zeroizing<Vec<u8>>>,
}

impl AppState {
    /// The login may be left out if it has not changed.
    pub(super) fn target_of(
        &self,
        (path, remote): (&std::path::Path, Option<&FarPlace>),
        access: Option<&FarAccess>,
        known: Option<&BackupRepository>,
    ) -> Result<Target, ApiError> {
        let Some(place) = remote else {
            return Ok(Target {
                folder: Arc::new(LocalFolder::new(path)),
                access: None,
            });
        };
        let stored = match access.filter(|access| !access.is_empty()) {
            Some(access) => {
                let access = serde_json::to_vec(access).map_err(|err| {
                    ApiError::Internal(format!("failed to encode a login: {err}"))
                })?;
                Zeroizing::new(access)
            }
            None => {
                // It must not be sent to a server that somebody has put into its place.
                let is_same = |known: &&BackupRepository| {
                    let old = known.remote.as_ref();
                    old.is_some_and(|old| old.has_same_login(place))
                };
                let known = known.filter(is_same).ok_or_else(|| {
                    ApiError::BadRequest("the login for the place is needed".to_owned())
                })?;
                self.stored_access(&known.name)?
            }
        };
        Ok(Target {
            folder: place.open(&parse_access(&stored)?)?,
            access: Some(stored),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostKeyRequest {
    host: String,
    #[serde(default = "ssh_port")]
    port: u16,
}

fn ssh_port() -> u16 {
    22
}

#[derive(Serialize)]
pub(crate) struct HostKeyView {
    host_key: String,
}

/// Shows the key of an SSH server, so that a person can compare it before anything is sent there.
pub(crate) async fn host_key(
    State(_): State<AppState>,
    auth: AuthContext,
    Json(req): Json<HostKeyRequest>,
) -> Result<Json<HostKeyView>, ApiError> {
    auth.require_admin()?;
    let host_key = host_key_of(req.host.trim(), req.port).await?;
    Ok(Json(HostKeyView { host_key }))
}
