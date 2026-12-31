//! Settings, deployment, and observation of system containers and Compose stacks.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use tracing::error;
use uuid::Uuid;
use whiter_core::{
    ContainerConfig, ContainerNic, ContainerUsage, CpuControl, MemorySpec, RegistryLogin, RootDisk,
    SecretKind, ServiceStatus, StackConfig, StackSecrets, StaticNetwork, UsbPassthrough, Workload,
    WorkloadChange, WorkloadKind, WorkloadStatus, generate_mac, validate_workload,
};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::provisioning::read_secret;
use crate::handlers::workloads::{
    audit_target, ensure_changeable, load_operable, lock_operable, not_found,
};
use crate::runtime::detached;
use crate::tasks::Task;

const DEFAULT_LOG_LINES: u32 = 200;
const MAX_LOG_LINES: u32 = 5000;

/// New system container. The server assigns ids and MAC addresses.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ContainerRequest {
    template: String,
    disk: RootDisk,
    #[serde(default)]
    nics: Vec<ContainerNicRequest>,
    /// Current distributions need it for the sandboxes of their own services.
    #[serde(default = "default_nesting")]
    nesting: bool,
    #[serde(default)]
    tun: bool,
    /// USB devices of the host, which only administrators can give away.
    #[serde(default)]
    usb_devices: Vec<UsbRequest>,
}

/// Vendor and product of a USB device, as `lsusb` shows them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UsbRequest {
    vendor_id: u16,
    product_id: u16,
}

/// Numbers the devices in the order they were named.
fn new_usb_devices(devices: &[UsbRequest]) -> Vec<UsbPassthrough> {
    let devices = devices.iter().enumerate();
    devices
        .map(|(index, usb)| UsbPassthrough {
            id: format!("usb{index}"),
            vendor_id: usb.vendor_id,
            product_id: usb.product_id,
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ContainerNicRequest {
    bridge: String,
    #[serde(default)]
    vlan: Option<u16>,
    /// Without it, the container asks a DHCP server.
    #[serde(default)]
    address: Option<StaticNetwork>,
}

fn default_nesting() -> bool {
    true
}

impl ContainerRequest {
    /// `needs_tun` is set for containers that will join a tailnet.
    pub(super) fn into_config(self, needs_tun: bool) -> ContainerConfig {
        ContainerConfig {
            template: self.template,
            disk: self.disk,
            nics: new_nics(&self.nics),
            nesting: self.nesting,
            tun: self.tun || needs_tun,
            usb_devices: new_usb_devices(&self.usb_devices),
        }
    }
}

pub(super) fn new_nics(nics: &[ContainerNicRequest]) -> Vec<ContainerNic> {
    let nics = nics.iter().enumerate();
    nics.map(|(index, nic)| ContainerNic {
        id: format!("net{index}"),
        mac: generate_mac(),
        bridge: nic.bridge.clone(),
        vlan: nic.vlan,
        address: nic.address.clone(),
    })
    .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StackRequest {
    compose: String,
    #[serde(default)]
    variables: BTreeMap<String, String>,
    /// Vault entries of kind `stack_secret` by the name the Compose file uses.
    #[serde(default)]
    secrets: BTreeMap<String, Uuid>,
    #[serde(default)]
    registry_logins: Vec<RegistryLogin>,
    #[serde(default)]
    image_archives: Vec<String>,
    /// Only for new stacks.
    #[serde(default)]
    disk: Option<RootDisk>,
}

impl StackRequest {
    /// Settings of a new stack, or with the `existing` disk.
    pub(super) fn into_config(self, existing: Option<RootDisk>) -> Result<StackConfig, ApiError> {
        let disk = match (self.disk, existing) {
            (Some(disk), None) | (None, Some(disk)) => disk,
            (None, None) => {
                return Err(ApiError::BadRequest("a new stack needs a disk".to_owned()));
            }
            (Some(_), Some(_)) => {
                return Err(ApiError::BadRequest(
                    "the disk of a stack cannot be changed".to_owned(),
                ));
            }
        };
        Ok(StackConfig {
            compose: self.compose,
            variables: self.variables,
            secrets: self.secrets,
            registry_logins: self.registry_logins,
            image_archives: self.image_archives,
            disk,
        })
    }
}

/// Every kind of workload has settings of its own, and containers cannot do without them.
pub(super) fn ensure_has_settings(workload: &Workload) -> Result<(), ApiError> {
    let missing = match workload.kind {
        WorkloadKind::LxcCt if workload.container.is_none() => "container",
        WorkloadKind::OciCompose if workload.stack.is_none() => "stack",
        _ => return Ok(()),
    };
    Err(ApiError::BadRequest(format!(
        "this kind of workload needs '{missing}' settings"
    )))
}

/// Reads the vault entries a stack names, which must belong to the same project.
pub(crate) async fn read_stack_secrets(
    state: &AppState,
    project_id: &str,
    stack: &StackConfig,
) -> Result<StackSecrets, ApiError> {
    let mut resolved = StackSecrets::default();
    for (name, id) in &stack.secrets {
        let content = read_secret(state, project_id, *id, SecretKind::StackSecret).await?;
        resolved.secrets.insert(name.clone(), content);
    }
    for login in &stack.registry_logins {
        let id = login.password_secret_id;
        let password = read_secret(state, project_id, id, SecretKind::RegistryPassword).await?;
        resolved.registry_passwords.insert(id, password);
    }
    resolved.folders = state.stack_folders(project_id, stack)?;
    Ok(resolved)
}

/// Deploys a new version of a stack in the background. Services that stay the same keep running,
/// and nothing changes if the new images are not available.
pub(crate) async fn deploy(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(req): Json<StackRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "workload.deploy";
    let workload = load_operable(&state, &auth, vmid, ACTION)?;
    let Some(existing) = &workload.stack else {
        return Err(not_a_stack(vmid));
    };
    let stack = req.into_config(Some(existing.disk.clone()))?;
    let mut changed = workload.clone();
    changed.stack = Some(stack.clone());
    validate_workload(&changed)?;
    redeploy(&state, &auth, workload, stack, false, ACTION)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateRequest {
    /// Go back to how it was if it does not work afterwards.
    #[serde(default = "yes")]
    safe: bool,
}

fn yes() -> bool {
    true
}

/// Gets the newest images of a stack in the background, and replaces the services that have one.
pub(crate) async fn update(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    body: Option<Json<UpdateRequest>>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "workload.update";
    let is_safe = body.is_none_or(|Json(body)| body.safe);
    let workload = load_operable(&state, &auth, vmid, ACTION)?;
    let Some(stack) = workload.stack.clone() else {
        return Err(not_a_stack(vmid));
    };
    if !is_safe {
        return redeploy(&state, &auth, workload, stack, true, ACTION);
    }
    let target = audit_target(&workload);
    let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
    let tasks = state.runtime.tasks.clone();
    Ok(tasks.spawn(scope, |_| async move {
        let _guard = state.runtime.lock_workload(vmid).await;
        let current = state.store.get_workload(vmid)?;
        let current = current
            .filter(|current| current.id == workload.id)
            .ok_or_else(|| not_found(vmid))?;
        ensure_changeable(&current)?;
        state.update_safely(current, stack, &auth.username).await
    }))
}

fn not_a_stack(vmid: u32) -> ApiError {
    ApiError::Conflict(format!("workload {vmid} is not a stack of services"))
}

fn redeploy(
    state: &AppState,
    auth: &AuthContext,
    workload: Workload,
    stack: StackConfig,
    refresh_images: bool,
    action: &str,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    let vmid = workload.vmid;
    let (project, target) = (&workload.project_id, audit_target(&workload));
    let scope = AuditScope::begin(state, auth, project, action, &target)?;
    let operation_state = state.clone();
    Ok(state.runtime.tasks.spawn(scope, |_| async move {
        let state = operation_state;
        let _guard = state.runtime.lock_workload(vmid).await;
        let current = state
            .store
            .get_workload(vmid)?
            .filter(|current| current.id == workload.id)
            .ok_or_else(|| not_found(vmid))?;
        ensure_changeable(&current)?;
        let mut secrets = read_stack_secrets(&state, &current.project_id, &stack).await?;
        secrets.refresh_images = refresh_images;
        state
            .hypervisor
            .deploy_stack(vmid, current.id, &stack, &secrets)
            .await?;
        let change = WorkloadChange::Stack(stack);
        Ok(state
            .store
            .update_workload(vmid, current.id, current.revision, change)?)
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LimitsRequest {
    vcpus: u16,
    memory: MemorySpec,
}

/// Changes CPU and memory limits, immediately if the workload is running.
pub(crate) async fn set_limits(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(req): Json<LimitsRequest>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.set_limits";
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let target = audit_target(&workload);
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let result = async {
            ensure_changeable(&workload)?;
            if workload.kind == WorkloadKind::KvmVm {
                return Err(ApiError::Conflict(
                    "virtual machines cannot change their limits".to_owned(),
                ));
            }
            let mut changed = workload.clone();
            (changed.vcpus, changed.memory) = (req.vcpus, req.memory);
            validate_workload(&changed)?;
            // Reserves the quota first.
            let store = |workload: &Workload, vcpus, memory| {
                let change = WorkloadChange::Limits { vcpus, memory };
                let revision = workload.revision;
                state
                    .store
                    .update_workload(vmid, workload.id, revision, change)
            };
            let stored = store(&workload, req.vcpus, req.memory)?;
            let memory_mib = req.memory.to_mib();
            let applied = state
                .hypervisor
                .set_limits(vmid, workload.id, req.vcpus, memory_mib)
                .await;
            if let Err(err) = applied {
                if let Err(err) = store(&stored, workload.vcpus, workload.memory) {
                    error!(vmid, error = %err, "failed to take back a change of limits");
                }
                return Err(err.into());
            }
            Ok(stored)
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UsbDevicesRequest {
    devices: Vec<UsbRequest>,
}

/// Says which USB devices of the host a stopped system container gets at its next start. Only
/// administrators can give devices of the host away.
pub(crate) async fn set_usb_devices(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(req): Json<UsbDevicesRequest>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.set_usb_devices";
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let target = audit_target(&workload);
        let project = &workload.project_id;
        state.audit_denial(&auth, project, ACTION, &target, auth.require_admin())?;
        let scope = AuditScope::begin(&state, &auth, project, ACTION, &target)?;
        let result = async {
            ensure_changeable(&workload)?;
            let Some(container) = &workload.container else {
                return Err(ApiError::Conflict(
                    "only system containers get USB devices this way, a virtual machine gets \
                     them as devices"
                        .to_owned(),
                ));
            };
            let devices = new_usb_devices(&req.devices);
            let mut changed = workload.clone();
            changed.container = Some(ContainerConfig {
                usb_devices: devices.clone(),
                ..container.clone()
            });
            validate_workload(&changed)?;
            let store = |workload: &Workload, devices: Vec<UsbPassthrough>| {
                let change = WorkloadChange::UsbDevices(devices);
                let revision = workload.revision;
                state
                    .store
                    .update_workload(vmid, workload.id, revision, change)
            };
            let stored = store(&workload, devices.clone())?;
            let applied = state
                .hypervisor
                .set_usb_devices(vmid, workload.id, &devices)
                .await;
            if let Err(err) = applied {
                if let Err(err) = store(&stored, container.usb_devices.clone()) {
                    error!(vmid, error = %err, "failed to take back a change of USB devices");
                }
                return Err(err.into());
            }
            Ok(stored)
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}

/// Changes limit, weight, and cores, immediately if the workload is running.
pub(crate) async fn set_cpu_control(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(control): Json<CpuControl>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.set_cpu_control";
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let target = audit_target(&workload);
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let result = async {
            ensure_changeable(&workload)?;
            let current = &workload.cpu_control;
            // A limit only takes from the workload itself. Weight and cores take from the other
            // projects of the host.
            if control.weight != current.weight || control.cores != current.cores {
                auth.require_admin()?;
            }
            control.validate(workload.vcpus)?;
            let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
            control.ensure_fits(cores)?;
            let store = |workload: &Workload, control: CpuControl| {
                let change = WorkloadChange::CpuControl(control);
                let revision = workload.revision;
                state
                    .store
                    .update_workload(vmid, workload.id, revision, change)
            };
            let stored = store(&workload, control.clone())?;
            let applied = state
                .hypervisor
                .set_cpu_control(vmid, workload.id, &control)
                .await;
            if let Err(err) = applied {
                if let Err(err) = store(&stored, workload.cpu_control.clone()) {
                    error!(vmid, error = %err, "failed to take back a change of processor limits");
                }
                return Err(err.into());
            }
            Ok(stored)
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}

fn load_visible(state: &AppState, auth: &AuthContext, vmid: u32) -> Result<Workload, ApiError> {
    state
        .store
        .get_workload(vmid)?
        .filter(|workload| auth.can_access_project(&workload.project_id))
        .ok_or_else(|| not_found(vmid))
}

pub(crate) async fn services(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<Vec<ServiceStatus>>, ApiError> {
    let workload = load_visible(&state, &auth, vmid)?;
    let services = state.hypervisor.service_status(vmid, workload.id).await?;
    Ok(Json(services))
}

pub(crate) async fn usage(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<ContainerUsage>, ApiError> {
    let workload = load_visible(&state, &auth, vmid)?;
    if !matches!(
        workload.status,
        WorkloadStatus::Running | WorkloadStatus::Isolated
    ) {
        return Ok(Json(ContainerUsage::default()));
    }
    let usage = state.hypervisor.workload_usage(vmid, workload.id).await?;
    Ok(Json(usage))
}

#[derive(Deserialize)]
pub(crate) struct LogQuery {
    #[serde(default)]
    service: Option<String>,
    #[serde(default)]
    lines: Option<u32>,
}

#[derive(Serialize)]
pub(crate) struct LogResponse {
    /// Written by the guest, so it can contain anything, including control characters.
    log: String,
}

/// Only for operators, because programs often log more than they should.
pub(crate) async fn logs(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Query(query): Query<LogQuery>,
) -> Result<Json<LogResponse>, ApiError> {
    let workload = load_operable(&state, &auth, vmid, "workload.logs")?;
    let lines = query.lines.unwrap_or(DEFAULT_LOG_LINES);
    if !(1..=MAX_LOG_LINES).contains(&lines) {
        return Err(ApiError::BadRequest(format!(
            "lines must be between 1 and {MAX_LOG_LINES}"
        )));
    }
    let service = query.service.as_deref();
    let log = state
        .hypervisor
        .logs(vmid, workload.id, service, lines)
        .await?;
    Ok(Json(LogResponse { log }))
}
