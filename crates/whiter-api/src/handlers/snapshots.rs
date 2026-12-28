//! Snapshots of the disks of a workload.
//!
//! What exists is written down before anything happens in the storage, so that nothing is left
//! there that nobody knows of.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use chrono::Utc;
use serde::Deserialize;
use tracing::warn;
use uuid::Uuid;
use whiter_core::{
    CoreError, CoreResult, Records, Snapshot, SnapshotContent, SnapshotState, Workload,
    WorkloadChange, WorkloadSnapshots, WorkloadStatus, validate_snapshot_description,
    validate_snapshot_name,
};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::jit::{ACTION_DELETE_SNAPSHOT, ACTION_RESTORE_SNAPSHOT, jit_target};
use crate::handlers::workloads::{
    JitQuery, audit_target, ensure_changeable, lock_operable, not_found,
};
use crate::runtime::detached;
use crate::tasks::Task;

impl AppState {
    pub(crate) fn snapshots_of(&self, workload: Uuid) -> CoreResult<WorkloadSnapshots> {
        let stored = self.store.record(&workload.to_string())?;
        Ok(stored.unwrap_or_else(|| WorkloadSnapshots::new(workload)))
    }

    fn change_snapshots(
        &self,
        workload: Uuid,
        change: impl Fn(&mut WorkloadSnapshots) -> CoreResult<()>,
    ) -> CoreResult<WorkloadSnapshots> {
        self.store
            .upsert_record(WorkloadSnapshots::new(workload), change)
    }

    /// Snapshots stay in the pool of the disk they belong to.
    pub(crate) fn ensure_disk_stays_free(
        &self,
        workload: &Workload,
        disk: &str,
    ) -> Result<(), ApiError> {
        if self.snapshots_of(workload.id)?.contain(disk) {
            return Err(ApiError::Conflict(format!(
                "{disk} has snapshots, which have to be deleted first"
            )));
        }
        Ok(())
    }
}

pub(crate) fn disks_of(workload: &Workload) -> Vec<String> {
    match &workload.vm {
        Some(vm) => vm.disks.iter().map(|disk| disk.id.clone()).collect(),
        None => vec!["rootfs".to_owned()],
    }
}

fn snapshot_target(workload: &Workload, name: &str) -> String {
    format!("{}/{name}", audit_target(workload))
}

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<WorkloadSnapshots>, ApiError> {
    let workload = state
        .store
        .get_workload(vmid)?
        .filter(|workload| auth.can_access_project(&workload.project_id))
        .ok_or_else(|| not_found(vmid))?;
    Ok(Json(state.snapshots_of(workload.id)?))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct SnapshotRequest {
    /// Named after the current time if there is none.
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: String,
}

pub(crate) async fn take(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(req): Json<SnapshotRequest>,
) -> Result<(StatusCode, Json<Snapshot>), ApiError> {
    const ACTION: &str = "workload.take_snapshot";
    let now = Utc::now();
    let name = req
        .name
        .unwrap_or_else(|| now.format("%Y%m%d-%H%M%S").to_string());
    validate_snapshot_name(&name)?;
    validate_snapshot_description(&req.description)?;
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let target = snapshot_target(&workload, &name);
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let snapshot = Snapshot {
            name,
            description: req.description,
            created_at: now,
            created_by: auth.username.clone(),
            state: SnapshotState::Incomplete,
            content: SnapshotContent::PowerLoss,
            disks: disks_of(&workload),
            stack: workload.stack.clone(),
        };
        let result = take_locked(&state, &workload, snapshot).await;
        scope
            .finish(result)
            .map(|snapshot| (StatusCode::CREATED, Json(snapshot)))
    })
    .await
}

pub(crate) async fn take_locked(
    state: &AppState,
    workload: &Workload,
    snapshot: Snapshot,
) -> Result<Snapshot, ApiError> {
    let (vmid, id) = (workload.vmid, workload.id);
    ensure_changeable(workload)?;
    if workload.migration.is_some() {
        return Err(ApiError::Conflict(format!("workload {vmid} is moving")));
    }
    let moves = &state.runtime.disk_moves;
    if let Some(disk) = snapshot.disks.iter().find(|disk| moves.is_active(id, disk)) {
        return Err(ApiError::Conflict(format!("{disk} is being moved")));
    }
    state.change_snapshots(id, |known| known.begin(snapshot.clone()))?;
    let name = &snapshot.name;
    match state.hypervisor.take_snapshot(vmid, id, name).await {
        Ok(taken) => {
            let known = state.change_snapshots(id, |known| {
                known.change(name, |snapshot| {
                    snapshot.state = SnapshotState::Ready;
                    snapshot.content = taken.content;
                    snapshot.disks.clone_from(&taken.disks);
                })
            })?;
            Ok(known.find(name)?.clone())
        }
        Err(err) => {
            if let Err(err) = drop_locked(state, workload, name).await {
                // It stays in the list, where it can be deleted later.
                warn!(vmid, name, error = %err, "failed to clean up after a snapshot");
            }
            Err(err.into())
        }
    }
}

pub(crate) async fn drop_locked(
    state: &AppState,
    workload: &Workload,
    name: &str,
) -> CoreResult<()> {
    let hypervisor = &state.hypervisor;
    hypervisor
        .delete_snapshot(workload.vmid, workload.id, name)
        .await?;
    state.change_snapshots(workload.id, |known| {
        known.remove(name);
        Ok(())
    })?;
    Ok(())
}

pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Path((vmid, name)): Path<(u32, String)>,
) -> Result<Json<WorkloadSnapshots>, ApiError> {
    const ACTION: &str = ACTION_DELETE_SNAPSHOT;
    validate_snapshot_name(&name)?;
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let target = snapshot_target(&workload, &name);
        let mut scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let result = async {
            ensure_changeable(&workload)?;
            let ticket = state.required_jit_ticket(&auth, &headers, query.jit_approval_id)?;
            let known = state.snapshots_of(workload.id)?;
            known.find(&name)?;
            if known.restoring.as_ref() == Some(&name) {
                known.ensure_not_restoring()?;
            }
            if let Some(ticket) = ticket {
                let target = jit_target(workload.id, Some(&name));
                state.consume_jit_ticket(ticket, &auth, &workload.project_id, ACTION, &target)?;
                scope.mark_jit_approved();
            }
            state.change_snapshots(workload.id, |known| {
                known.change(&name, |snapshot| snapshot.state = SnapshotState::Deleting)
            })?;
            drop_locked(&state, &workload, &name).await?;
            Ok(state.snapshots_of(workload.id)?)
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}

/// Gives a stopped workload the disks it had. What it has written since then is lost.
pub(crate) async fn restore(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Path((vmid, name)): Path<(u32, String)>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = ACTION_RESTORE_SNAPSHOT;
    validate_snapshot_name(&name)?;
    let (guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
    let target = snapshot_target(&workload, &name);
    let mut scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
    let checked = async {
        ensure_changeable(&workload)?;
        if workload.migration.is_some() {
            return Err(ApiError::Conflict(format!("workload {vmid} is moving")));
        }
        // A failed start leaves this behind.
        if !matches!(
            workload.status,
            WorkloadStatus::Stopped | WorkloadStatus::Error
        ) {
            return Err(ApiError::Conflict(format!(
                "workload {vmid} has to be stopped"
            )));
        }
        let ticket = state.required_jit_ticket(&auth, &headers, query.jit_approval_id)?;
        let known = state.snapshots_of(workload.id)?;
        let snapshot = known.find(&name)?.clone();
        if snapshot.state != SnapshotState::Ready {
            return Err(ApiError::Conflict(format!(
                "snapshot {name} is not complete"
            )));
        }
        let present = disks_of(&workload);
        if let Some(disk) = snapshot.disks.iter().find(|disk| !present.contains(disk)) {
            return Err(ApiError::Conflict(format!(
                "workload {vmid} no longer has {disk}"
            )));
        }
        if let Some(ticket) = ticket {
            let target = jit_target(workload.id, Some(&name));
            state.consume_jit_ticket(ticket, &auth, &workload.project_id, ACTION, &target)?;
            scope.mark_jit_approved();
        }
        Ok(snapshot)
    }
    .await;
    let snapshot = match checked {
        Ok(snapshot) => snapshot,
        Err(err) => return scope.finish(Err(err)),
    };
    let tasks = state.runtime.tasks.clone();
    Ok(tasks.spawn(scope, |_| async move {
        let _guard = guard;
        restore_locked(&state, workload, &snapshot).await
    }))
}

pub(crate) async fn restore_locked(
    state: &AppState,
    workload: Workload,
    snapshot: &Snapshot,
) -> Result<Workload, ApiError> {
    let (vmid, id, name) = (workload.vmid, workload.id, &snapshot.name);
    let set_restoring = |restoring: Option<String>| {
        state.change_snapshots(id, |known| {
            known.restoring.clone_from(&restoring);
            Ok(())
        })
    };
    let before = state.snapshots_of(id)?.restoring;
    set_restoring(Some(name.clone()))?;
    let restored = state
        .hypervisor
        .restore_snapshot(vmid, id, name, &snapshot.disks, snapshot.stack.as_ref())
        .await;
    if let Err(err) = restored {
        // Anything else is found out before the disks change.
        if !matches!(err, CoreError::Hypervisor(_)) {
            set_restoring(before)?;
        }
        return Err(err.into());
    }
    let workload = match &snapshot.stack {
        Some(stack) if workload.stack.as_ref() != Some(stack) => {
            let change = WorkloadChange::Stack(stack.clone());
            state
                .store
                .update_workload(vmid, id, workload.revision, change)?
        }
        _ => workload,
    };
    set_restoring(None)?;
    Ok(workload)
}
