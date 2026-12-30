//! The recycle bin: workloads that someone has deleted and that are kept for some days, in case
//! that was a mistake.
//!
//! Such a workload is stopped and stays as it is, with its disks, its number, and its share of the
//! quota of its project. It cannot be started, and it is not listed with the others.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::Method;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{info, warn};
use uuid::Uuid;
use whiter_core::{CoreResult, Record, Records, Workload, WorkloadKind};

use super::workloads::{audit_target, lock_operable, not_found};
use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::runtime::detached;

/// Longer than this, and the disks of forgotten workloads fill the pools.
pub(crate) const MAX_KEEP_DAYS: u32 = 90;

const ACTION_RESTORE: &str = "workload.restore_deleted";
const PURGE_REASON: &str = "the recycle bin has kept it long enough";

/// A workload in the recycle bin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Deleted {
    pub(crate) workload: Uuid,
    pub(crate) vmid: u32,
    pub(crate) project_id: String,
    pub(crate) deleted_utc: DateTime<Utc>,
    pub(crate) deleted_by: String,
    /// When it is removed for good.
    pub(crate) purge_utc: DateTime<Utc>,
}

impl Record for Deleted {
    const KIND: &'static str = "deleted_workload";

    fn key(&self) -> String {
        self.workload.to_string()
    }
}

/// Checks for how long a deleted workload shall be kept.
pub(crate) fn validate_keep_days(days: u32) -> Result<(), ApiError> {
    if (1..=MAX_KEEP_DAYS).contains(&days) {
        return Ok(());
    }
    Err(ApiError::BadRequest(format!(
        "deleted workloads can be kept for 1 to {MAX_KEEP_DAYS} days"
    )))
}

impl AppState {
    /// Returns since when a workload is in the recycle bin, if it is.
    pub(crate) fn deleted(&self, workload: Uuid) -> CoreResult<Option<Deleted>> {
        self.store.record(&workload.to_string())
    }

    /// Fails for workloads in the recycle bin, which must stay as they were deleted.
    pub(crate) fn ensure_not_deleted(&self, workload: &Workload) -> Result<(), ApiError> {
        if self.deleted(workload.id)?.is_none() {
            return Ok(());
        }
        Err(ApiError::Conflict(format!(
            "workload {} is in the recycle bin, restore it first",
            workload.vmid
        )))
    }

    /// Puts a stopped workload into the recycle bin.
    pub(crate) fn put_into_bin(
        &self,
        workload: &Workload,
        by: &str,
        keep_days: u32,
    ) -> CoreResult<Deleted> {
        let now = Utc::now();
        let deleted = Deleted {
            workload: workload.id,
            vmid: workload.vmid,
            project_id: workload.project_id.clone(),
            deleted_utc: now,
            deleted_by: by.to_owned(),
            purge_utc: now + TimeDelta::days(i64::from(keep_days)),
        };
        self.store.put_record(&deleted)?;
        Ok(deleted)
    }

    /// Forgets that a workload was in the recycle bin.
    pub(crate) fn take_out_of_bin(&self, workload: Uuid) -> CoreResult<Option<Deleted>> {
        self.store.delete_record(&workload.to_string())
    }

    /// Leaves out what is in the recycle bin.
    pub(crate) fn without_deleted(&self, workloads: &mut Vec<Workload>) -> CoreResult<()> {
        let deleted: Vec<Deleted> = self.store.records()?;
        workloads.retain(|workload| !deleted.iter().any(|one| one.workload == workload.id));
        Ok(())
    }

    /// Removes for good what has been in the recycle bin for long enough. Call this regularly.
    pub async fn empty_bin(&self) -> CoreResult<()> {
        let now = Utc::now();
        let deleted: Vec<Deleted> = self.store.records()?;
        for one in deleted {
            let workload = self.store.get_workload(one.vmid)?;
            let Some(workload) = workload.filter(|workload| workload.id == one.workload) else {
                // Someone has removed it in another way.
                self.take_out_of_bin(one.workload)?;
                continue;
            };
            if one.purge_utc > now || !self.is_local(&workload) {
                continue;
            }
            info!(vmid = one.vmid, "removing a deleted workload for good");
            let path = format!("/api/v1/workloads/{}", one.vmid);
            let node = self.node.clone();
            let removed = self.call::<Value>(&node, Method::DELETE, &path, None, PURGE_REASON);
            if let Err(err) = removed.await {
                warn!(vmid = one.vmid, error = %err, "a deleted workload cannot be removed yet");
            }
        }
        Ok(())
    }
}

/// A workload in the recycle bin, with what is known about it.
#[derive(Serialize)]
pub(crate) struct DeletedView {
    #[serde(flatten)]
    deleted: Deleted,
    name: String,
    kind: WorkloadKind,
    node: String,
}

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<DeletedView>>, ApiError> {
    let mut deleted: Vec<Deleted> = state.store.records()?;
    deleted.retain(|one| auth.can_access_project(&one.project_id));
    deleted.sort_by_key(|one| one.purge_utc);
    let workloads = state.store.list_workloads()?;
    let views = deleted.into_iter().filter_map(|deleted| {
        let workload = workloads.iter().find(|one| one.id == deleted.workload)?;
        Some(DeletedView {
            name: workload.name.clone(),
            kind: workload.kind,
            node: workload.node.clone(),
            deleted,
        })
    });
    Ok(Json(views.collect()))
}

/// Takes a workload out of the recycle bin. It stays stopped.
pub(crate) async fn restore(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<Workload>, ApiError> {
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION_RESTORE).await?;
        let scope = AuditScope::begin(
            &state,
            &auth,
            &workload.project_id,
            ACTION_RESTORE,
            &audit_target(&workload),
        )?;
        let result = match state.take_out_of_bin(workload.id) {
            Ok(Some(_)) => Ok(workload),
            Ok(None) => Err(not_found(vmid)),
            Err(err) => Err(err.into()),
        };
        scope.finish(result).map(Json)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleted_workloads_are_kept_for_a_sensible_time() {
        assert!(validate_keep_days(0).is_err());
        assert!(validate_keep_days(1).is_ok());
        assert!(validate_keep_days(MAX_KEEP_DAYS).is_ok());
        assert!(validate_keep_days(MAX_KEEP_DAYS + 1).is_err());
    }
}
