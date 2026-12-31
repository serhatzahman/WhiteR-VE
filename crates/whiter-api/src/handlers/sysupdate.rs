//! Updates of the operating system of a host that wait to be installed. Installing them is a
//! matter of the boot environments: they go into a copy of the system, which is tried once.

use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use whiter_core::{CoreError, CoreResult};
use whiter_host::SystemUpdates;

use crate::AppState;
use crate::auth::AuthContext;
use crate::error::ApiError;

/// Counting takes a second or two, so the answer is kept for a while.
const LOOK_AGAIN: Duration = Duration::from_secs(6 * 3600);
const FETCH_AGAIN: Duration = Duration::from_secs(24 * 3600);

/// What was found last.
#[derive(Default)]
pub(crate) struct SystemLook {
    found: Option<SystemUpdates>,
    looked: Option<Instant>,
    fetched: Option<Instant>,
    problem: Option<String>,
}

impl SystemLook {
    pub(crate) fn found(&self) -> Option<&SystemUpdates> {
        self.found.as_ref()
    }
}

/// Whether the archives are asked what is new, which needs the network and takes a while.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fetch {
    Never,
    /// Once a day, on hosts that look for new versions at all.
    WhenDue,
    Now,
}

impl AppState {
    /// Counts the updates that wait, unless that was done a short while ago.
    pub(crate) async fn look_for_system_updates(&self, fetch: Fetch) -> CoreResult<()> {
        let Some(host) = &self.host else {
            return Ok(());
        };
        let is_due = |at: Option<Instant>, pause| at.is_none_or(|at| at.elapsed() >= pause);
        let (looks, fetches) = {
            let look = self.runtime.system_look();
            let fetches = match fetch {
                Fetch::Never => false,
                Fetch::WhenDue => self.updates.is_some() && is_due(look.fetched, FETCH_AGAIN),
                Fetch::Now => true,
            };
            (fetches || is_due(look.looked, LOOK_AGAIN), fetches)
        };
        if !looks {
            return Ok(());
        }
        let mut problem = None;
        if fetches {
            match host.refresh_system_updates().await {
                Ok(()) | Err(CoreError::Unsupported(_)) => {}
                Err(err) => problem = Some(err.to_string()),
            }
        }
        let found = host.system_updates().await;
        let mut look = self.runtime.system_look();
        look.looked = Some(Instant::now());
        if fetches {
            look.fetched = look.looked;
        }
        match found {
            Ok(found) => {
                look.found = Some(found);
                look.problem = problem;
            }
            // Not a system that this is known for.
            Err(CoreError::Unsupported(_)) => {
                look.found = None;
                look.problem = None;
            }
            Err(err) => look.problem = Some(err.to_string()),
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub(crate) struct SystemUpdatesView {
    #[serde(flatten)]
    updates: SystemUpdates,
    /// Why the answer may be old.
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct LookQuery {
    /// Asks the archives now instead of telling what was found last.
    #[serde(default)]
    refresh: bool,
}

pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<LookQuery>,
) -> Result<Json<SystemUpdatesView>, ApiError> {
    auth.require_admin()?;
    state.require_host()?;
    let fetch = if query.refresh {
        Fetch::Now
    } else {
        Fetch::Never
    };
    state.look_for_system_updates(fetch).await?;
    let look = state.runtime.system_look();
    let Some(updates) = look.found.clone() else {
        let reason = look.problem.clone().unwrap_or_else(|| {
            "this host cannot count the updates of its operating system".to_owned()
        });
        return Err(ApiError::Unsupported(reason));
    };
    Ok(Json(SystemUpdatesView {
        updates,
        problem: look.problem.clone(),
    }))
}
