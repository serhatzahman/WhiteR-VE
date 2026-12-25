//! Encrypted copies of the settings of hosts.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use whiter_backup::{StoredConfig, validate_passphrase};
use zeroize::Zeroizing;

use crate::AppState;
use crate::auth::AuthContext;
use crate::copies::blocking;
use crate::error::ApiError;
use crate::handlers::cluster::administer;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConfigRequest {
    passphrase: Zeroizing<String>,
}

impl AppState {
    async fn seal_config(&self, passphrase: Zeroizing<String>) -> Result<Vec<u8>, ApiError> {
        let source = self.config_source.clone().ok_or_else(|| {
            ApiError::Unsupported("the settings of this host cannot be exported".to_owned())
        })?;
        blocking(move || source()?.seal(&passphrase)).await
    }

    /// Adds the settings of this host to a repository, whose recovery key opens them.
    pub(super) async fn store_config(&self, repository: &str) -> Result<StoredConfig, ApiError> {
        let key = self
            .repository_key(repository)?
            .ok_or_else(|| ApiError::NotFound(format!("there is no repository '{repository}'")))?;
        let archive = self.seal_config(key.to_text()).await?;
        let node = self.node.clone();
        self.with_repository(repository, |record, content| {
            blocking(move || content.add_config(&node, &archive, &record.retention))
        })
        .await
    }
}

/// Sends the settings of this host in a file that the passphrase opens.
pub(crate) async fn export(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<ConfigRequest>,
) -> Result<Response, ApiError> {
    validate_passphrase(&req.passphrase)?;
    let target = format!("node/{}", state.node);
    let change = |state: AppState| async move { state.seal_config(req.passphrase).await };
    let archive = administer(state, auth, "host.export_config", target, change).await?;
    Ok(download(archive))
}

fn download(archive: Vec<u8>) -> Response {
    let headers = [
        (header::CONTENT_TYPE, "application/octet-stream"),
        (header::CONTENT_DISPOSITION, "attachment"),
    ];
    (headers, archive).into_response()
}

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Vec<StoredConfig>>, ApiError> {
    auth.require_admin()?;
    let configs = state.with_repository(&name, |_, content| blocking(move || content.configs()));
    configs.await.map(Json)
}

pub(crate) async fn store(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<StoredConfig>, ApiError> {
    let target = format!("node/{} -> repository/{name}", state.node);
    let change = move |state: AppState| async move { state.store_config(&name).await.map(Json) };
    administer(state, auth, "backup.store_config", target, change).await
}

pub(crate) async fn read(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((name, node, taken)): Path<(String, String, i64)>,
) -> Result<Response, ApiError> {
    let target = format!("repository/{name}/configs/{node}/{taken}");
    let change = move |state: AppState| async move {
        let read =
            |_, content: whiter_backup::Repository| blocking(move || content.config(&node, taken));
        state.with_repository(&name, read).await
    };
    let archive = administer(state, auth, "backup.read_config", target, change).await?;
    Ok(download(archive))
}
