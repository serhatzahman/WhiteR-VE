//! The network cards behind the bridge of the workloads: one card, or several as a bond.
//! Administrators only. In a cluster the query parameter `node` chooses the host.

use axum::Json;
use axum::extract::State;
use serde::Deserialize;
use whiter_host::{BondMode, Uplink};

use crate::AppState;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::cluster::administer;

pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Uplink>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.require_host()?.uplink().await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UplinkRequest {
    /// Names of the cards. More than one become a bond.
    cards: Vec<String>,
    #[serde(default)]
    mode: BondMode,
}

/// Connects the bridge through other cards. The host takes the change back by itself if it has
/// no connection afterwards.
pub(crate) async fn put(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(request): Json<UplinkRequest>,
) -> Result<Json<Uplink>, ApiError> {
    let target = format!("node/{}/uplink", state.node);
    let change = move |state: AppState| async move {
        let host = state.require_host()?;
        host.set_uplink(&request.cards, request.mode).await?;
        Ok(Json(host.uplink().await?))
    };
    administer(state, auth, "host.set_uplink", target, change).await
}
