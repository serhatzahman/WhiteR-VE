//! Workload lifecycle. Every mutation holds the lock of its `vmid` from the authoritative read
//! until the store write, and runs detached so a client disconnect cannot interrupt it.

use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use tokio::sync::OwnedMutexGuard;
use tracing::{error, warn};
use uuid::Uuid;
use whiter_core::{
    CloneSource, CoreError, CoreResult, CpuModel, DynamicMemory, Firewall, Firmware, GuestOs,
    GuestProvisioning, Labels, MemorySpec, NetworkPolicy, StackSecrets, StopMode, VmConfig,
    Workload, WorkloadChange, WorkloadKind, WorkloadStatus, validate_workload,
};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::containers::{
    ContainerRequest, StackRequest, ensure_has_settings, read_stack_secrets,
};
use crate::handlers::hardware::DeviceRequest;
use crate::handlers::jit::{ACTION_DELETE, ACTION_ISOLATE, ACTION_STOP, jit_target};
use crate::handlers::provisioning::ProvisioningRequest;
use crate::handlers::trash::validate_keep_days;
use crate::runtime::detached;
use crate::telemetry::TelemetryEvent;

pub(super) const ACTION_CREATE: &str = "workload.create";
const GRACEFUL_STOP_TIMEOUT_SECS: u64 = 30;
const FORCE_STOP_TIMEOUT_SECS: u64 = 10;

pub(crate) fn not_found(vmid: u32) -> ApiError {
    ApiError::NotFound(format!("workload {vmid} not found"))
}

/// Names both the reusable `vmid` and the unique id, so audit records stay unambiguous.
pub(crate) fn audit_target(workload: &Workload) -> String {
    format!("vm/{}/{}", workload.vmid, workload.id)
}

/// Loads a workload the caller may operate. Other projects' workloads look nonexistent.
pub(crate) fn load_operable(
    state: &AppState,
    auth: &AuthContext,
    vmid: u32,
    action: &str,
) -> Result<Workload, ApiError> {
    let workload = state
        .store
        .get_workload(vmid)?
        .ok_or_else(|| not_found(vmid))?;
    let permission = if auth.can_access_project(&workload.project_id) {
        auth.require_operator_for_project(&workload.project_id)
    } else {
        Err(not_found(vmid))
    };
    state.audit_denial(
        auth,
        &workload.project_id,
        action,
        &audit_target(&workload),
        permission,
    )?;
    // It was still here when the request was sent to this host.
    if !state.is_local(&workload) {
        return Err(ApiError::Conflict(format!(
            "workload {vmid} has just moved to node '{}', try again",
            workload.node
        )));
    }
    Ok(workload)
}

/// Checks permission first, so callers without it cannot queue for the lock, then re-reads the
/// workload under the lock.
pub(super) async fn lock_operable(
    state: &AppState,
    auth: &AuthContext,
    vmid: u32,
    action: &str,
) -> Result<(OwnedMutexGuard<()>, Workload), ApiError> {
    load_operable(state, auth, vmid, action)?;
    let guard = state.runtime.lock_workload(vmid).await;
    let workload = load_operable(state, auth, vmid, action)?;
    Ok((guard, workload))
}

/// Like [`lock_operable`] for operations that cannot wait until a stack has pulled its images.
async fn interrupt_and_lock(
    state: &AppState,
    auth: &AuthContext,
    vmid: u32,
    action: &str,
) -> Result<(OwnedMutexGuard<()>, Workload), ApiError> {
    const REPEAT_INTERVAL: Duration = Duration::from_secs(1);
    let workload = load_operable(state, auth, vmid, action)?;
    if workload.kind == WorkloadKind::OciCompose {
        let mut lock = std::pin::pin!(state.runtime.lock_workload(vmid));
        loop {
            // Fails if it is just being created, and then there is nothing to interrupt yet.
            let _ = state
                .hypervisor
                .interrupt_deployment(vmid, workload.id)
                .await;
            // Other deployments may have been waiting before this operation.
            if let Ok(guard) = tokio::time::timeout(REPEAT_INTERVAL, &mut lock).await {
                return Ok((guard, load_operable(state, auth, vmid, action)?));
            }
        }
    }
    lock_operable(state, auth, vmid, action).await
}

/// Evidence must stay as it is, and so must templates, which others may share blocks with.
pub(super) fn ensure_changeable(workload: &Workload) -> Result<(), ApiError> {
    let reason = if workload.status == WorkloadStatus::Isolated {
        "is isolated and must not be changed"
    } else if workload.vm.as_ref().is_some_and(|vm| vm.template) {
        "is a template, which can only be cloned"
    } else {
        return Ok(());
    };
    Err(ApiError::Conflict(format!(
        "workload {} {reason}",
        workload.vmid
    )))
}

pub(super) fn ensure_can_become(workload: &Workload, next: WorkloadStatus) -> Result<(), ApiError> {
    if transition_steps(workload.status, next).is_some() {
        return Ok(());
    }
    Err(ApiError::Conflict(format!(
        "workload {} cannot go from {:?} to {next:?}",
        workload.vmid, workload.status
    )))
}

/// Status writes needed to get from `current` to `next`. A workload in `Error` can only be started
/// by passing through `Starting`.
fn transition_steps(
    current: WorkloadStatus,
    next: WorkloadStatus,
) -> Option<&'static [WorkloadStatus]> {
    use WorkloadStatus::{Isolated, Running, Starting, Stopped};
    match next {
        Running if current.can_transition_to(Running) => Some(&[Running]),
        Running if current.can_transition_to(Starting) => Some(&[Starting, Running]),
        Stopped if current.can_transition_to(Stopped) => Some(&[Stopped]),
        Isolated if current.can_transition_to(Isolated) => Some(&[Isolated]),
        _ => None,
    }
}

/// Stores the status the hypervisor has just confirmed and announces it.
pub(crate) fn store_status(
    state: &AppState,
    workload: Workload,
    next: WorkloadStatus,
) -> Result<Workload, ApiError> {
    ensure_can_become(&workload, next)?;
    let mut current = workload;
    for step in transition_steps(current.status, next).unwrap_or_default() {
        current = state.store.update_workload_status(
            current.vmid,
            current.id,
            current.revision,
            *step,
        )?;
    }
    announce_status(state, &current);
    Ok(current)
}

/// Adopts a status the hypervisor reports on its own, such as a guest that shut itself down.
pub(crate) fn adopt_status(
    state: &AppState,
    workload: &Workload,
    observed: WorkloadStatus,
) -> CoreResult<()> {
    let mut current = workload.clone();
    if !current.status.can_transition_to(observed) {
        // Any state may become unknown, and from there every observation is acceptable.
        current = state.store.update_workload_status(
            current.vmid,
            current.id,
            current.revision,
            WorkloadStatus::Unknown,
        )?;
    }
    if current.status != observed {
        current = state.store.update_workload_status(
            current.vmid,
            current.id,
            current.revision,
            observed,
        )?;
    }
    announce_status(state, &current);
    if matches!(observed, WorkloadStatus::Stopped | WorkloadStatus::Error) {
        state.note_ended(&current);
    }
    Ok(())
}

fn announce_status(state: &AppState, workload: &Workload) {
    state.runtime.network.routes_changed.notify_one();
    if workload.status == WorkloadStatus::Running {
        state.note_up(workload);
    }
    let _ = state
        .telemetry_tx
        .send(TelemetryEvent::WorkloadStateChanged {
            vmid: workload.vmid,
            project_id: workload.project_id.clone(),
            status: workload.status,
        });
}

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<Workload>>, ApiError> {
    let mut items = state.store.list_workloads()?;
    items.retain(|w| auth.can_access_project(&w.project_id));
    state.without_deleted(&mut items)?;
    Ok(Json(items))
}

pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<Workload>, ApiError> {
    state
        .store
        .get_workload(vmid)?
        .filter(|w| auth.can_access_project(&w.project_id))
        .map(Json)
        .ok_or_else(|| not_found(vmid))
}

#[derive(Deserialize)]
pub(crate) struct CreateWorkloadRequest {
    vmid: u32,
    project_id: String,
    name: String,
    kind: WorkloadKind,
    #[serde(default)]
    node: Option<String>,
    vcpus: u16,
    memory: MemorySpec,
    #[serde(default)]
    ip_address: Option<String>,
    #[serde(default)]
    tailscale_dns: Option<String>,
    #[serde(default)]
    shielded_vtpm: bool,
    #[serde(default)]
    auto_start: bool,
    #[serde(default)]
    vm: Option<VmRequest>,
    #[serde(default)]
    container: Option<ContainerRequest>,
    #[serde(default)]
    stack: Option<StackRequest>,
    /// In effect before the workload can send anything.
    #[serde(default)]
    firewall: Option<Firewall>,
    /// First-boot configuration of the guest.
    #[serde(default)]
    provisioning: Option<ProvisioningRequest>,
    #[serde(default)]
    labels: Labels,
}

/// Hardware of a new VM. The server assigns device ids and MAC addresses.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VmRequest {
    #[serde(default)]
    guest_os: GuestOs,
    #[serde(default)]
    cpu: CpuModel,
    #[serde(default)]
    firmware: Option<Firmware>,
    #[serde(default)]
    encrypt_disks: bool,
    #[serde(default)]
    dynamic_memory: Option<DynamicMemory>,
    #[serde(default)]
    devices: Vec<DeviceRequest>,
    #[serde(default)]
    install_iso: Option<String>,
    #[serde(default)]
    driver_iso: Option<String>,
}

impl VmRequest {
    fn into_config(self) -> VmConfig {
        let mut config = VmConfig {
            guest_os: self.guest_os,
            cpu: self.cpu,
            firmware: self.firmware,
            encrypt_disks: self.encrypt_disks,
            dynamic_memory: self.dynamic_memory,
            install_iso: self.install_iso,
            driver_iso: self.driver_iso,
            ..VmConfig::default()
        };
        for device in self.devices {
            let device = device.into_device(&config);
            config.add_device(device);
        }
        config
    }
}

/// Creates a VM or container and returns it. Stacks are created in the background, because they
/// usually have to download images first.
pub(crate) async fn create(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<CreateWorkloadRequest>,
) -> Result<Response, ApiError> {
    let node = match req.node {
        Some(node) => node,
        None => state.node.clone(),
    };
    let joins_tailnet = req
        .provisioning
        .as_ref()
        .is_some_and(ProvisioningRequest::joins_tailnet);
    let mut workload = Workload {
        id: Uuid::new_v4(),
        vmid: req.vmid,
        project_id: req.project_id,
        name: req.name,
        kind: req.kind,
        status: WorkloadStatus::Stopped,
        node,
        vcpus: req.vcpus,
        memory: req.memory,
        ip_address: req.ip_address,
        tailscale_dns: req.tailscale_dns,
        shielded_vtpm: req.shielded_vtpm,
        vm: req.vm.map(VmRequest::into_config),
        container: req
            .container
            .map(|container| container.into_config(joins_tailnet)),
        stack: req.stack.map(|stack| stack.into_config(None)).transpose()?,
        network_policy: NetworkPolicy {
            firewall: req.firewall,
            traffic: None,
        },
        cpu_control: Default::default(),
        migration: None,
        labels: req.labels.tidied(),
        revision: 0,
    };
    // Validate first so that no unchecked input reaches the audit log.
    validate_workload(&workload)?;
    state.place_folders(&mut workload)?;
    let target = audit_target(&workload);
    state.audit_denial(
        &auth,
        &workload.project_id,
        ACTION_CREATE,
        &target,
        auth.require_operator_for_project(&workload.project_id)
            .and_then(|()| {
                let hardware = workload.vm_config();
                let container = workload.container.as_ref();
                if hardware.devices().any(|device| device.is_host_device())
                    || container.is_some_and(|container| !container.usb_devices.is_empty())
                {
                    auth.require_admin()?;
                }
                Ok(())
            }),
    )?;
    ensure_has_settings(&workload)?;

    let in_background = workload.kind == WorkloadKind::OciCompose;
    let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION_CREATE, &target)?;
    let tasks = state.runtime.tasks.clone();
    let operation = async move {
        let _guard = state.runtime.lock_workload(workload.vmid).await;
        let mut setup = Setup::default();
        if let Some(request) = req.provisioning {
            setup.provisioning = Some(request.resolve(&state, &workload).await?);
        }
        if let Some(stack) = &workload.stack {
            setup.stack_secrets = read_stack_secrets(&state, &workload.project_id, stack).await?;
        }
        let created = create_and_define(&state, &workload, &setup, req.auto_start).await?;
        announce_created(&state, &created);
        Ok(created)
    };
    if in_background {
        return Ok(tasks.spawn(scope, |_| operation).into_response());
    }
    detached(async move { scope.finish(operation.await) })
        .await
        .map(|created| (StatusCode::CREATED, Json(created)).into_response())
}

/// Secrets for the creation of a workload.
#[derive(Default)]
pub(super) struct Setup {
    pub(super) provisioning: Option<GuestProvisioning>,
    pub(super) stack_secrets: StackSecrets,
    /// For containers and stacks that begin with the disk of another one.
    pub(super) clone_of: Option<CloneSource>,
}

pub(crate) fn announce_created(state: &AppState, workload: &Workload) {
    let _ = state.telemetry_tx.send(TelemetryEvent::WorkloadCreated {
        workload: Box::new(workload.clone()),
    });
}

/// Creates the workload completely or not at all.
pub(super) async fn create_and_define(
    state: &AppState,
    workload: &Workload,
    setup: &Setup,
    auto_start: bool,
) -> Result<Workload, ApiError> {
    let stored = state.store.create_workload_checked(workload)?;
    let (vmid, id) = (stored.vmid, stored.id);
    if let Err(err) = state.hypervisor.define_workload(&stored).await {
        // It may have been defined in part. If it was not at all, there is nothing to delete.
        if let Err(err) = state.hypervisor.delete_workload(vmid, id).await {
            warn!(vmid, %id, error = %err, "failed to clean up after a refused definition");
        }
        discard_record(state, &stored).await;
        return Err(err.into());
    }
    if let Err(err) = state.guard_workload(&stored).await {
        roll_back_definition(state, &stored).await;
        return Err(err);
    }
    let provisioned = async {
        let provisioning = setup.provisioning.as_ref();
        let hypervisor = &state.hypervisor;
        match &setup.clone_of {
            Some(source) => {
                hypervisor
                    .clone_workload(vmid, id, source, provisioning)
                    .await?;
            }
            None => {
                hypervisor
                    .provision_workload(vmid, id, provisioning)
                    .await?;
            }
        }
        match &stored.stack {
            Some(stack) => {
                hypervisor
                    .deploy_stack(vmid, id, stack, &setup.stack_secrets)
                    .await
            }
            None => Ok(()),
        }
    };
    if let Err(err) = provisioned.await {
        roll_back_definition(state, &stored).await;
        return Err(err.into());
    }
    if !auto_start {
        return Ok(stored);
    }
    if let Err(err) = state.hypervisor.start_workload(vmid, id).await {
        roll_back_definition(state, &stored).await;
        return Err(err.into());
    }
    let started =
        state
            .store
            .update_workload_status(vmid, id, stored.revision, WorkloadStatus::Running)?;
    state.refresh_traffic_or_log(&started).await;
    Ok(started)
}

pub(crate) async fn roll_back_definition(state: &AppState, workload: &Workload) {
    match state
        .hypervisor
        .delete_workload(workload.vmid, workload.id)
        .await
    {
        Ok(()) => discard_record(state, workload).await,
        Err(err) => {
            // Keep the record, or nobody could find and delete what the hypervisor still holds.
            error!(vmid = workload.vmid, id = %workload.id, error = %err, "failed to roll back workload definition");
            if let Err(err) = state.store.update_workload_status(
                workload.vmid,
                workload.id,
                workload.revision,
                WorkloadStatus::Error,
            ) {
                error!(vmid = workload.vmid, error = %err, "failed to mark workload as failed");
            }
        }
    }
}

async fn discard_record(state: &AppState, workload: &Workload) {
    if let Err(err) =
        state
            .store
            .delete_workload_if(workload.vmid, workload.id, &workload.project_id)
    {
        error!(vmid = workload.vmid, id = %workload.id, error = %err, "failed to roll back workload record");
    }
    forget_rules(state, workload).await;
}

/// The number may be given to another workload, which must not get the rules of this one.
async fn forget_rules(state: &AppState, workload: &Workload) {
    if workload.network_policy.firewall.is_some() || workload.status == WorkloadStatus::Isolated {
        state.refresh_firewall_or_log().await;
    }
}

/// Replaces the tags and notes. They are not part of the machine, so also those of templates and
/// isolated workloads can change.
pub(crate) async fn put_labels(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(labels): Json<Labels>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.labels";
    let labels = labels.tidied();
    labels.validate()?;
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let target = audit_target(&workload);
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let change = WorkloadChange::Labels(labels);
        let stored = state
            .store
            .update_workload(vmid, workload.id, workload.revision, change);
        scope.finish(stored.map_err(ApiError::from)).map(Json)
    })
    .await
}

#[derive(Deserialize, Default)]
pub(crate) struct JitQuery {
    #[serde(default)]
    pub(crate) jit_approval_id: Option<Uuid>,
}

/// Takes the ticket out of the request, checks that the operation can happen at all, and only then
/// uses the ticket up.
fn authorize_destructive(
    state: &AppState,
    auth: &AuthContext,
    scope: &mut AuditScope,
    (headers, explicit_ticket): (&HeaderMap, Option<Uuid>),
    action: &str,
    workload: &Workload,
    next: Option<WorkloadStatus>,
) -> Result<(), ApiError> {
    let ticket = state.required_jit_ticket(auth, headers, explicit_ticket)?;
    if let Some(next) = next {
        ensure_can_become(workload, next)?;
    }
    if let Some(ticket) = ticket {
        let target = jit_target(workload.id, None);
        state.consume_jit_ticket(ticket, auth, &workload.project_id, action, &target)?;
        scope.mark_jit_approved();
    }
    Ok(())
}

#[derive(Deserialize, Default)]
pub(crate) struct DeleteQuery {
    #[serde(default)]
    jit_approval_id: Option<Uuid>,
    /// Keeps the workload in the recycle bin for so many days instead of removing it at once.
    #[serde(default)]
    keep_days: Option<u32>,
}

pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<DeleteQuery>,
    Path(vmid): Path<u32>,
) -> Result<Json<Workload>, ApiError> {
    if let Some(days) = query.keep_days {
        validate_keep_days(days)?;
    }
    detached(async move {
        let (_guard, workload) = interrupt_and_lock(&state, &auth, vmid, ACTION_DELETE).await?;
        let mut scope = AuditScope::begin(
            &state,
            &auth,
            &workload.project_id,
            ACTION_DELETE,
            &audit_target(&workload),
        )?;
        let result = async {
            ensure_no_linked_clones(&state, &workload)?;
            authorize_destructive(
                &state,
                &auth,
                &mut scope,
                (&headers, query.jit_approval_id),
                ACTION_DELETE,
                &workload,
                None,
            )?;
            match query.keep_days {
                Some(days) => stop_and_keep(&state, workload, &auth.username, days).await,
                None => stop_and_delete(&state, workload).await,
            }
        }
        .await;
        let removed = scope.finish(result)?;
        // To those who watch, it is gone in both cases.
        let _ = state.telemetry_tx.send(TelemetryEvent::WorkloadDeleted {
            vmid,
            project_id: removed.project_id.clone(),
        });
        Ok(Json(removed))
    })
    .await
}

fn ensure_no_linked_clones(state: &AppState, workload: &Workload) -> Result<(), ApiError> {
    if !workload.vm.as_ref().is_some_and(|vm| vm.template) {
        return Ok(());
    }
    let workloads = state.store.list_workloads()?;
    let disks = workloads
        .iter()
        .map(|other| other.vm.iter().flat_map(|vm| &vm.disks));
    let clones = disks
        .filter_map(|mut disks| disks.find(|disk| disk.is_linked_to(workload.id, None)))
        .count();
    if clones > 0 {
        // They can belong to other projects, so only their number is given.
        return Err(ApiError::Conflict(format!(
            "{clones} linked clones still depend on template {}",
            workload.vmid
        )));
    }
    Ok(())
}

/// Stops a workload and puts it into the recycle bin, where it waits to be removed or restored.
async fn stop_and_keep(
    state: &AppState,
    workload: Workload,
    by: &str,
    days: u32,
) -> Result<Workload, ApiError> {
    let (vmid, id) = (workload.vmid, workload.id);
    if workload.vm.as_ref().is_some_and(|vm| vm.template) {
        return Err(ApiError::Conflict(format!(
            "workload {vmid} is a template, which can only be removed at once"
        )));
    }
    state.ensure_not_deleted(&workload)?;
    let workload = match workload.status {
        WorkloadStatus::Stopped => workload,
        _ => {
            force_stop(state, vmid, id).await?;
            store_status(state, workload, WorkloadStatus::Stopped)?
        }
    };
    // Nothing shall start it again while it waits.
    state.note_wanted(id, false)?;
    state.put_into_bin(&workload, by, days)?;
    state.refresh_firewall_or_log().await;
    Ok(workload)
}

async fn stop_and_delete(state: &AppState, workload: Workload) -> Result<Workload, ApiError> {
    let (vmid, id) = (workload.vmid, workload.id);
    let workload = match workload.status {
        WorkloadStatus::Stopped => workload,
        // Transitional, failed, and unknown states may hide a running guest.
        _ => {
            force_stop(state, vmid, id).await?;
            store_status(state, workload, WorkloadStatus::Stopped)?
        }
    };
    state.hypervisor.delete_workload(vmid, id).await?;
    state.runtime.disk_moves.forget_workload(id);
    state.forget_policy(id)?;
    state.forget_app_updates(&workload)?;
    state.take_out_of_bin(id)?;
    let removed = state
        .store
        .delete_workload_if(vmid, id, &workload.project_id)?;
    if let Err(err) = state.forget_recovery(id).await {
        warn!(vmid, error = %err, "a backup is still marked as being in use, trying again later");
    }
    // Lifting an isolation has already been stored at this point, so this is always done.
    state.refresh_firewall_or_log().await;
    Ok(removed)
}

/// Force-stops a workload, accepting that it may already be down, so a delete that failed halfway
/// can be retried.
async fn force_stop(state: &AppState, vmid: u32, id: Uuid) -> CoreResult<()> {
    let stopped = state
        .hypervisor
        .stop_workload(vmid, id, StopMode::Force, FORCE_STOP_TIMEOUT_SECS)
        .await;
    match stopped {
        Err(err @ (CoreError::Conflict(_) | CoreError::NotFound(_))) => {
            match state.hypervisor.runtime_state(vmid).await? {
                None | Some(WorkloadStatus::Stopped) => Ok(()),
                Some(_) => Err(err),
            }
        }
        other => other,
    }
}

pub(crate) async fn start(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.start";
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let scope = AuditScope::begin(
            &state,
            &auth,
            &workload.project_id,
            ACTION,
            &audit_target(&workload),
        )?;
        let result = start_defined(&state, workload).await;
        scope.finish(result).map(Json)
    })
    .await
}

/// Starts a workload that the caller has locked.
pub(crate) async fn start_defined(
    state: &AppState,
    workload: Workload,
) -> Result<Workload, ApiError> {
    let (vmid, id) = (workload.vmid, workload.id);
    ensure_changeable(&workload)?;
    state.ensure_not_deleted(&workload)?;
    ensure_can_become(&workload, WorkloadStatus::Running)?;
    state.snapshots_of(id)?.ensure_not_restoring()?;
    state.guard_workload(&workload).await?;
    state.prepare_start(id).await?;
    state.hypervisor.start_workload(vmid, id).await?;
    let started = store_status(state, workload, WorkloadStatus::Running)?;
    state.note_wanted(id, true)?;
    state.refresh_traffic_or_log(&started).await;
    Ok(started)
}

#[derive(Deserialize, Default)]
pub(crate) struct StopWorkloadRequest {
    #[serde(default)]
    force: bool,
    #[serde(default)]
    jit_approval_id: Option<Uuid>,
}

pub(crate) async fn stop(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Path(vmid): Path<u32>,
    body: Option<Json<StopWorkloadRequest>>,
) -> Result<Json<Workload>, ApiError> {
    let req = body.map(|Json(value)| value).unwrap_or_default();
    let (mode, timeout_secs) = if req.force {
        (StopMode::Force, FORCE_STOP_TIMEOUT_SECS)
    } else {
        (StopMode::Graceful, GRACEFUL_STOP_TIMEOUT_SECS)
    };
    let ticket = req.jit_approval_id.or(query.jit_approval_id);
    detached(async move {
        let (_guard, workload) = interrupt_and_lock(&state, &auth, vmid, ACTION_STOP).await?;
        let mut scope = AuditScope::begin(
            &state,
            &auth,
            &workload.project_id,
            ACTION_STOP,
            &audit_target(&workload),
        )?;
        let result = async {
            authorize_destructive(
                &state,
                &auth,
                &mut scope,
                (&headers, ticket),
                ACTION_STOP,
                &workload,
                Some(WorkloadStatus::Stopped),
            )?;
            let id = workload.id;
            // First, or it would be restarted right away.
            let was_wanted = state.note_wanted(id, false)?;
            let hypervisor = &state.hypervisor;
            let stopped = hypervisor.stop_workload(vmid, id, mode, timeout_secs).await;
            if let Err(err) = stopped {
                state.note_wanted(id, was_wanted)?;
                return Err(err.into());
            }
            store_status(&state, workload, WorkloadStatus::Stopped)
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}

/// Cuts a workload off. It can only be started again after `unisolate`.
pub(crate) async fn isolate(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Path(vmid): Path<u32>,
) -> Result<Json<Workload>, ApiError> {
    detached(async move {
        let (_guard, workload) = interrupt_and_lock(&state, &auth, vmid, ACTION_ISOLATE).await?;
        let mut scope = AuditScope::begin(
            &state,
            &auth,
            &workload.project_id,
            ACTION_ISOLATE,
            &audit_target(&workload),
        )?;
        let result = async {
            authorize_destructive(
                &state,
                &auth,
                &mut scope,
                (&headers, query.jit_approval_id),
                ACTION_ISOLATE,
                &workload,
                Some(WorkloadStatus::Isolated),
            )?;
            state.note_wanted(workload.id, false)?;
            state.hypervisor.isolate_workload(vmid, workload.id).await?;
            let isolated = store_status(&state, workload, WorkloadStatus::Isolated)?;
            // A second barrier, in case the hypervisor misses something.
            state.refresh_firewall_or_log().await;
            Ok(isolated)
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}

/// Lifts isolation. The workload ends up stopped and must be started explicitly.
pub(crate) async fn unisolate(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.unisolate";
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let scope = AuditScope::begin(
            &state,
            &auth,
            &workload.project_id,
            ACTION,
            &audit_target(&workload),
        )?;
        let result = async {
            if workload.status != WorkloadStatus::Isolated {
                return Err(ApiError::Conflict(format!(
                    "workload {vmid} is not isolated"
                )));
            }
            state
                .hypervisor
                .unisolate_workload(vmid, workload.id)
                .await?;
            let stopped = store_status(&state, workload, WorkloadStatus::Stopped)?;
            state.refresh_firewall_or_log().await;
            Ok(stopped)
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}
