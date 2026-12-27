//! What the hosts and workloads used in the past.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use chrono::Utc;
use serde::Deserialize;
use tracing::warn;
use uuid::Uuid;
use whiter_core::history::condense;
use whiter_core::{CoreResult, HOST_SERIES, HistoryPoint, HistoryRange, HistoryView, NodeStatus};

use crate::AppState;
use crate::auth::AuthContext;
use crate::cluster::AskedAs;
use crate::error::ApiError;
use crate::handlers::workloads::not_found;

const TIDY_SECS: u64 = 3600;

fn now() -> u64 {
    u64::try_from(Utc::now().timestamp()).unwrap_or_default()
}

impl AppState {
    /// Writes in the background, so that a slow disk does not delay the caller.
    pub(crate) fn note_history(&self, status: &NodeStatus) -> CoreResult<()> {
        let Some(history) = &self.history else {
            return Ok(());
        };
        let at = now();
        let rate = self.host_os.traffic();
        let rate = rate.and_then(|traffic| self.runtime.host_rate(traffic));
        let node = &status.node;
        let host = HistoryPoint::new(
            at,
            node.cpu_usage_pct,
            node.memory_used_mib,
            rate,
            status.watts,
        );
        let mut is_over = history.note(HOST_SERIES, &host);
        let workloads = self.store.list_workloads()?;
        for usage in &status.usage {
            let workload = workloads.iter().find(|known| known.vmid == usage.vmid);
            let Some(workload) = workload else { continue };
            let point = HistoryPoint::new(
                at,
                usage.cpu_pct,
                usage.memory_mib,
                Some(usage.traffic),
                None,
            );
            is_over |= history.note(&workload.id.to_string(), &point);
        }
        if is_over {
            let is_due = self.runtime.is_history_untidy(at, TIDY_SECS);
            let known: Vec<Uuid> = workloads.iter().map(|workload| workload.id).collect();
            let history = Arc::clone(history);
            tokio::task::spawn_blocking(move || {
                let is_known = |series: &str| {
                    series == HOST_SERIES || known.iter().any(|id| series == id.to_string())
                };
                let result = history.save().and_then(|()| match is_due {
                    true => history.tidy(at, is_known),
                    false => Ok(()),
                });
                if let Err(err) = result {
                    warn!(error = %err, "the history is not complete");
                }
            });
        }
        Ok(())
    }

    async fn history_of(
        &self,
        series: String,
        range: HistoryRange,
    ) -> Result<HistoryView, ApiError> {
        let history = self
            .history
            .clone()
            .ok_or_else(|| ApiError::Unavailable("this host does not keep a history".to_owned()))?;
        tokio::task::spawn_blocking(move || history.view(&series, range, now()))
            .await
            .map_err(|err| ApiError::Internal(format!("blocking task failed: {err}")))?
            .map_err(ApiError::from)
    }
}

#[derive(Deserialize)]
pub(crate) struct HistoryQuery {
    #[serde(default)]
    range: HistoryRange,
}

/// Like the sensors, only for administrators. In a cluster the query parameter `node` chooses the
/// host.
pub(crate) async fn of_host(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<HistoryView>, ApiError> {
    auth.require_admin()?;
    let view = state.history_of(HOST_SERIES.to_owned(), query.range);
    Ok(Json(view.await?))
}

pub(crate) async fn of_workload(
    State(state): State<AppState>,
    auth: AuthContext,
    asked: AskedAs,
    Path(vmid): Path<u32>,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<HistoryView>, ApiError> {
    let workload = state
        .store
        .get_workload(vmid)?
        .filter(|workload| auth.can_access_project(&workload.project_id))
        .ok_or_else(|| not_found(vmid))?;
    let mut view = state
        .history_of(workload.id.to_string(), query.range)
        .await?;
    let path = format!(
        "/api/v1/workloads/{vmid}/history?range={}",
        query.range.as_str()
    );
    for (node, answer) in state.ask_others(&asked, &path).await {
        match serde_json::from_value::<HistoryView>(answer) {
            Ok(other) => view.points.extend(other.points),
            Err(err) => warn!(node, error = %err, "unexpected history"),
        }
    }
    view.points = condense(view.points, view.step_secs);
    // The clocks of the hosts differ a little.
    view.points.retain(|point| point.at < view.until);
    Ok(Json(view))
}
