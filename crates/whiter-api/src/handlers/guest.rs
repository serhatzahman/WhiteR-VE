//! Rescue boot and cooperation with the guest agent.

use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use whiter_core::{
    GuestInterface, RescueBootSpec, Workload, WorkloadStatus, vm::validate_iso_name,
};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::workloads::{
    audit_target, ensure_changeable, load_operable, lock_operable, not_found, store_status,
};
use crate::runtime::detached;

const DEFAULT_FREEZE_SECS: u64 = 60;
const MAX_FREEZE_SECS: u64 = 300;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RescueRequest {
    /// File name in the ISO library.
    iso: String,
}

/// Starts a stopped workload from a rescue medium. The next start is a normal one.
pub(crate) async fn start_rescue(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(req): Json<RescueRequest>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.rescue";
    validate_iso_name(&req.iso)?;
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let target = audit_target(&workload);
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let result = async {
            ensure_changeable(&workload)?;
            if !matches!(
                workload.status,
                WorkloadStatus::Stopped | WorkloadStatus::Error
            ) {
                return Err(ApiError::Conflict(format!(
                    "workload {vmid} must be stopped before a rescue boot"
                )));
            }
            let known = state.snapshots_of(workload.id)?;
            known.ensure_not_restoring()?;
            let spec = RescueBootSpec {
                vmid,
                rescue_iso_id: req.iso,
            };
            state.hypervisor.start_rescue(workload.id, &spec).await?;
            store_status(&state, workload, WorkloadStatus::Running)
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}

/// Destroys the first-boot configuration with its secrets once the guest has applied it.
pub(crate) async fn discard_provisioning(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.discard_provisioning";
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let target = audit_target(&workload);
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let result = state
            .hypervisor
            .discard_provisioning(vmid, workload.id)
            .await;
        scope.finish(result.map(|()| Json(workload)).map_err(ApiError::from))
    })
    .await
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct FreezeRequest {
    /// The file systems are thawed after this time even if nobody asks for it.
    #[serde(default)]
    max_secs: Option<u64>,
}

#[derive(Serialize)]
pub(crate) struct FreezeResponse {
    file_systems: u32,
}

pub(crate) async fn freeze(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    body: Option<Json<FreezeRequest>>,
) -> Result<Json<FreezeResponse>, ApiError> {
    const ACTION: &str = "workload.freeze";
    let max_secs = body
        .and_then(|Json(req)| req.max_secs)
        .unwrap_or(DEFAULT_FREEZE_SECS);
    if !(1..=MAX_FREEZE_SECS).contains(&max_secs) {
        return Err(ApiError::BadRequest(format!(
            "max_secs must be between 1 and {MAX_FREEZE_SECS}"
        )));
    }
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let target = audit_target(&workload);
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let result = state
            .hypervisor
            .freeze_guest(vmid, workload.id, max_secs)
            .await;
        scope.finish(freeze_response(result))
    })
    .await
}

/// Does not wait for the workload lock: whatever holds it may be waiting for the frozen guest.
pub(crate) async fn thaw(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<FreezeResponse>, ApiError> {
    const ACTION: &str = "workload.thaw";
    detached(async move {
        let workload = load_operable(&state, &auth, vmid, ACTION)?;
        let target = audit_target(&workload);
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let result = state.hypervisor.thaw_guest(vmid, workload.id).await;
        scope.finish(freeze_response(result))
    })
    .await
}

fn freeze_response(result: whiter_core::CoreResult<u32>) -> Result<Json<FreezeResponse>, ApiError> {
    Ok(Json(FreezeResponse {
        file_systems: result?,
    }))
}

/// Addresses that the running workloads of this host were last seen with, by their number.
/// Those of virtual machines are what the guest says.
pub(crate) async fn observed_addresses(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<std::collections::BTreeMap<u32, Vec<String>>>, ApiError> {
    let mut observed = state.observed_addresses();
    let workloads = state.store.list_workloads()?;
    observed.retain(|vmid, _| {
        let known = workloads.iter().find(|workload| workload.vmid == *vmid);
        known.is_some_and(|workload| auth.can_access_project(&workload.project_id))
    });
    Ok(Json(observed))
}

/// Addresses as reported by the guest, which may claim anything.
pub(crate) async fn interfaces(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<Vec<GuestInterface>>, ApiError> {
    let workload = state
        .store
        .get_workload(vmid)?
        .filter(|w| auth.can_access_project(&w.project_id))
        .ok_or_else(|| not_found(vmid))?;
    let interfaces = state.hypervisor.guest_interfaces(vmid, workload.id).await?;
    Ok(Json(interfaces))
}
