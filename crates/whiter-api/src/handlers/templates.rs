//! Golden images and copies of workloads.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::Deserialize;
use uuid::Uuid;
use whiter_core::{
    DiskSource, MemorySpec, Workload, WorkloadChange, WorkloadKind, WorkloadStatus, generate_mac,
    validate_pool_name, validate_workload,
};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::provisioning::ProvisioningRequest;
use crate::handlers::workloads::{
    ACTION_CREATE, Setup, announce_created, audit_target, create_and_define, ensure_changeable,
    load_operable, lock_operable, not_found,
};
use crate::runtime::detached;
use crate::tasks::Task;

const ACTION_CLONE: &str = "workload.clone";

fn ensure_stopped(workload: &Workload) -> Result<(), ApiError> {
    if workload.status == WorkloadStatus::Stopped {
        return Ok(());
    }
    Err(ApiError::Conflict(format!(
        "workload {} has to be stopped",
        workload.vmid
    )))
}

/// Turns a stopped workload into a golden image, which cannot be undone.
pub(crate) async fn convert(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.convert_to_template";
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let target = audit_target(&workload);
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let result = async {
            ensure_changeable(&workload)?;
            ensure_stopped(&workload)?;
            let mut hardware = workload.vm_config();
            for disk in &hardware.disks {
                state.ensure_disk_stays_free(&workload, &disk.id)?;
            }
            hardware.template = true;
            // Repeating this after a failure to store it is harmless.
            state
                .hypervisor
                .convert_to_template(vmid, workload.id)
                .await?;
            Ok(state.store.update_workload(
                vmid,
                workload.id,
                workload.revision,
                WorkloadChange::Vm(hardware),
            )?)
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}

/// Differences between a clone and the original. The server assigns new MAC addresses.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloneRequest {
    vmid: u32,
    name: String,
    /// Defaults to the project of the original.
    #[serde(default)]
    project_id: Option<String>,
    /// Shares unchanged blocks with the original, which must be a template. The default for those.
    #[serde(default)]
    linked: Option<bool>,
    /// Pool for all disks. Defaults to where the original ones are.
    #[serde(default)]
    pool: Option<String>,
    #[serde(default)]
    vcpus: Option<u16>,
    #[serde(default)]
    memory: Option<MemorySpec>,
    #[serde(default)]
    encrypt_disks: bool,
    #[serde(default)]
    provisioning: Option<ProvisioningRequest>,
    #[serde(default)]
    auto_start: bool,
}

/// Describes the clone, or explains why `source` cannot be cloned like this.
fn clone_of(source: &Workload, req: &CloneRequest, id: Uuid) -> Result<Workload, ApiError> {
    if source.status == WorkloadStatus::Isolated {
        return Err(ApiError::Conflict(format!(
            "workload {} is isolated and must not be copied",
            source.vmid
        )));
    }
    if source.kind != WorkloadKind::KvmVm {
        return Err(ApiError::Conflict(
            "only virtual machines can be cloned".to_owned(),
        ));
    }
    ensure_stopped(source)?;
    if source.encrypts_disks() {
        return Err(ApiError::Conflict(
            "workloads with encrypted disks cannot be cloned".to_owned(),
        ));
    }
    let mut hardware = source.vm_config();
    let linked = req
        .linked
        .unwrap_or(hardware.template && req.pool.is_none() && !req.encrypt_disks);
    if linked && !hardware.template {
        return Err(ApiError::Conflict(format!(
            "workload {} is not a template, which linked clones need",
            source.vmid
        )));
    }
    if hardware.disks.is_empty() {
        return Err(ApiError::Conflict(format!(
            "workload {} has no disk to clone",
            source.vmid
        )));
    }
    if let Some(pool) = &req.pool {
        validate_pool_name(pool)?;
    }
    for disk in &mut hardware.disks {
        let pool = req.pool.clone().unwrap_or_else(|| disk.pool.clone());
        if linked && (pool != disk.pool || req.encrypt_disks) {
            return Err(ApiError::BadRequest(
                "linked clones stay in the pool of the template and cannot be encrypted".to_owned(),
            ));
        }
        disk.source = Some(DiskSource::Clone {
            vmid: source.vmid,
            workload_id: source.id,
            disk_id: disk.id.clone(),
            pool: std::mem::replace(&mut disk.pool, pool),
            linked,
        });
    }
    for nic in &mut hardware.nics {
        nic.mac = generate_mac();
    }
    // Host devices belong to one workload, and media were for the installation.
    hardware.pci_devices.clear();
    hardware.usb_devices.clear();
    hardware.install_iso = None;
    hardware.driver_iso = None;
    hardware.template = false;
    hardware.encrypt_disks = req.encrypt_disks;
    let project_id = req.project_id.as_ref().unwrap_or(&source.project_id);
    let clone = Workload {
        id,
        vmid: req.vmid,
        project_id: project_id.clone(),
        name: req.name.clone(),
        kind: source.kind,
        status: WorkloadStatus::Stopped,
        node: source.node.clone(),
        vcpus: req.vcpus.unwrap_or(source.vcpus),
        memory: req.memory.unwrap_or(source.memory),
        ip_address: None,
        tailscale_dns: None,
        shielded_vtpm: false,
        vm: Some(hardware),
        container: None,
        stack: None,
        network_policy: source.network_policy.for_clone(),
        migration: None,
        revision: 0,
    };
    validate_workload(&clone)?;
    Ok(clone)
}

/// Copies a stopped workload in the background.
pub(crate) async fn clone(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(mut req): Json<CloneRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    let source = load_operable(&state, &auth, vmid, ACTION_CLONE)?;
    // Both are checked again once nothing else can change them.
    let clone = clone_of(&source, &req, Uuid::new_v4())?;
    if clone.vmid == vmid || state.store.get_workload(clone.vmid)?.is_some() {
        return Err(ApiError::Conflict(format!(
            "vmid {} is already in use",
            clone.vmid
        )));
    }
    let target = audit_target(&clone);
    state.audit_denial(
        &auth,
        &clone.project_id,
        ACTION_CREATE,
        &target,
        auth.require_operator_for_project(&clone.project_id),
    )?;
    let setup = Setup {
        provisioning: match req.provisioning.take() {
            Some(request) => Some(request.resolve(&state, &clone).await?),
            None => None,
        },
        ..Setup::default()
    };
    let target = format!("{} -> {target}", audit_target(&source));
    let scope = AuditScope::begin(&state, &auth, &clone.project_id, ACTION_CLONE, &target)?;
    let operation = {
        let state = state.clone();
        async move {
            // Always in the same order, so that two clones cannot wait for each other.
            let _first = state.runtime.lock_workload(vmid.min(clone.vmid)).await;
            let _second = state.runtime.lock_workload(vmid.max(clone.vmid)).await;
            let current = state.store.get_workload(vmid)?;
            let source = current
                .filter(|current| current.id == source.id)
                .ok_or_else(|| not_found(vmid))?;
            let clone = clone_of(&source, &req, clone.id)?;
            let created = create_and_define(&state, &clone, &setup, req.auto_start).await?;
            announce_created(&state, &created);
            Ok(created)
        }
    };
    Ok(state.runtime.tasks.spawn(scope, |_| operation))
}
