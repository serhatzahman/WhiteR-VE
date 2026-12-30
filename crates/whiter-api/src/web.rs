//! Who may open the web interface. The pages themselves are not part of this crate.

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use whiter_core::{WebAccess, WebSettings};

use crate::AppState;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::cluster::administer;

#[derive(Debug, Serialize)]
pub(crate) struct WebAccessView {
    access: WebAccess,
    /// The options of the host have switched the pages off, and nothing here changes that.
    fixed: bool,
}

impl AppState {
    fn web_access_view(&self) -> Result<WebAccessView, ApiError> {
        let configured = self.web_access.unwrap_or(WebAccess::Off);
        Ok(WebAccessView {
            access: WebAccess::in_effect(configured, &*self.store)?,
            fixed: configured == WebAccess::Off,
        })
    }
}

pub(crate) async fn get(
    State(state): State<AppState>,
    _auth: AuthContext,
) -> Result<Json<WebAccessView>, ApiError> {
    Ok(Json(state.web_access_view()?))
}

/// Opens the pages for the network that the host is in, or only for its VPNs again.
pub(crate) async fn put(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(wanted): Json<WebSettings>,
) -> Result<Json<WebAccessView>, ApiError> {
    // A token of a program must not open a door for people.
    auth.require_person()?;
    if wanted.access == WebAccess::Off {
        return Err(ApiError::BadRequest(
            "only WHITER_WEB_ACCESS=off on the host switches the web interface off".to_owned(),
        ));
    }
    if state.web_access_view()?.fixed {
        return Err(ApiError::Conflict(
            "the web interface is switched off on this host".to_owned(),
        ));
    }
    let target = format!("web/{}", wanted.access.name());
    let change = move |state: AppState| async move {
        wanted.access.choose(&*state.store)?;
        Ok(Json(state.web_access_view()?))
    };
    administer(state, auth, "web.access", target, change).await
}
