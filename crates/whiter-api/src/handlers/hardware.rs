//! Changes to the hardware of a VM, most of which reach a running guest immediately.

use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use serde::Deserialize;
use tokio::sync::oneshot;
use tracing::error;
use whiter_core::vm::validate_pool_name;
use whiter_core::{
    CoreError, DiskBus, DiskMoveStart, DiskSource, DiskSpec, FolderDevice, NicModel, NicNetwork,
    NicSpec, PciPassthrough, UsbPassthrough, VmConfig, VmDevice, Workload, WorkloadChange,
    WorkloadStatus, generate_mac, validate_workload,
};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::jit::{ACTION_DETACH, jit_target};
use crate::handlers::workloads::{
    JitQuery, audit_target, ensure_changeable, load_operable, lock_operable, not_found,
};
use crate::runtime::{DiskMove, DiskMoveState, detached};

const ACTION_ATTACH: &str = "workload.attach";
const ACTION_MOVE_DISK: &str = "workload.move_disk";
const MOVE_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How long a request waits for errors that show up right when a move begins.
const MOVE_START_TIMEOUT: Duration = Duration::from_secs(5);

/// Device to attach. The server assigns its id and MAC address.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DeviceRequest {
    Disk {
        size_gib: u32,
        pool: String,
        /// Image in the library that the disk is copied from.
        #[serde(default)]
        source_image: Option<String>,
        #[serde(default)]
        bus: DiskBus,
    },
    Nic {
        network: NicNetwork,
        #[serde(default)]
        model: NicModel,
    },
    Pci {
        address: String,
        /// Kind of slice of a device that several guests share.
        #[serde(default)]
        vgpu: Option<String>,
    },
    Usb {
        vendor_id: u16,
        product_id: u16,
    },
    /// A shared folder of the project on the host of the VM.
    Folder {
        share: String,
        #[serde(default)]
        read_only: bool,
    },
}

impl DeviceRequest {
    /// Picks an id that is still free in `hardware`.
    pub(crate) fn into_device(self, hardware: &VmConfig) -> VmDevice {
        match self {
            Self::Disk {
                size_gib,
                pool,
                source_image,
                bus,
            } => VmDevice::Disk(DiskSpec {
                id: hardware.free_device_id("disk"),
                size_gib,
                pool,
                bus,
                source: source_image.map(|name| DiskSource::Image { name }),
            }),
            Self::Nic { network, model } => VmDevice::Nic(NicSpec {
                id: hardware.free_device_id("net"),
                mac: generate_mac(),
                model,
                network,
            }),
            Self::Pci { address, vgpu } => VmDevice::Pci(PciPassthrough {
                id: hardware.free_device_id("pci"),
                address,
                vgpu,
            }),
            Self::Usb {
                vendor_id,
                product_id,
            } => VmDevice::Usb(UsbPassthrough {
                id: hardware.free_device_id("usb"),
                vendor_id,
                product_id,
            }),
            // The place of the share is looked up before anything is stored.
            Self::Folder { share, read_only } => VmDevice::Folder(FolderDevice {
                id: hardware.free_device_id("fs"),
                share,
                path: Default::default(),
                read_only,
            }),
        }
    }
}

fn store_hardware(
    state: &AppState,
    workload: &Workload,
    hardware: &VmConfig,
) -> Result<Workload, ApiError> {
    Ok(state.store.update_workload(
        workload.vmid,
        workload.id,
        workload.revision,
        WorkloadChange::Vm(hardware.clone()),
    )?)
}

/// Stores `hardware`, which reserves its quota, and takes that back if `apply` fails.
async fn apply_hardware(
    state: &AppState,
    workload: &Workload,
    hardware: VmConfig,
    apply: impl Future<Output = Result<(), CoreError>>,
) -> Result<Workload, ApiError> {
    let mut changed = workload.clone();
    changed.vm = Some(hardware.clone());
    validate_workload(&changed)?;
    let stored = store_hardware(state, workload, &hardware)?;
    let applied = async {
        // Rules name every network card, and drop everything else.
        state.guard_workload(&stored).await?;
        apply.await.map_err(ApiError::from)
    };
    if let Err(err) = applied.await {
        if let Err(err) = store_hardware(state, &stored, &workload.vm_config()) {
            error!(vmid = workload.vmid, error = %err, "failed to take back a hardware change");
        }
        return Err(err);
    }
    state.refresh_traffic_or_log(&stored).await;
    Ok(stored)
}

pub(crate) async fn attach_device(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(req): Json<DeviceRequest>,
) -> Result<(StatusCode, Json<Workload>), ApiError> {
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION_ATTACH).await?;
        let mut hardware = workload.vm_config();
        let device = req.into_device(&hardware);
        let target = format!("{}/{}", audit_target(&workload), device.id());
        if device.is_host_device() {
            state.audit_denial(
                &auth,
                &workload.project_id,
                ACTION_ATTACH,
                &target,
                auth.require_admin(),
            )?;
        }
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION_ATTACH, &target)?;
        let result = async {
            ensure_changeable(&workload)?;
            let device = state.placed_device(&workload.project_id, device)?;
            hardware.add_device(device.clone());
            let attach = state.hypervisor.attach_device(vmid, workload.id, &device);
            apply_hardware(&state, &workload, hardware, attach).await
        }
        .await;
        scope
            .finish(result)
            .map(|workload| (StatusCode::CREATED, Json(workload)))
    })
    .await
}

/// Removes a device. For disks this destroys the content and therefore needs a JIT ticket.
pub(crate) async fn detach_device(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Path((vmid, device_id)): Path<(u32, String)>,
) -> Result<Json<Workload>, ApiError> {
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION_DETACH).await?;
        let mut hardware = workload.vm_config();
        // Also keeps unchecked input out of the audit log.
        let device = find_device(&workload, &device_id)?;
        let target = format!("{}/{device_id}", audit_target(&workload));
        let mut scope =
            AuditScope::begin(&state, &auth, &workload.project_id, ACTION_DETACH, &target)?;
        let result = async {
            ensure_changeable(&workload)?;
            if matches!(device, VmDevice::Disk(_)) {
                let ticket = state.required_jit_ticket(&auth, &headers, query.jit_approval_id)?;
                ensure_not_moving(&state, &workload, &device_id)?;
                state.ensure_disk_stays_free(&workload, &device_id)?;
                if let Some(ticket) = ticket {
                    let target = jit_target(workload.id, Some(&device_id));
                    let project = &workload.project_id;
                    state.consume_jit_ticket(ticket, &auth, project, ACTION_DETACH, &target)?;
                    scope.mark_jit_approved();
                }
            }
            let detached = state
                .hypervisor
                .detach_device(vmid, workload.id, &device_id)
                .await;
            match detached {
                // Already gone: an earlier attempt failed after this point.
                Ok(()) | Err(CoreError::NotFound(_)) => {}
                Err(err) => return Err(err.into()),
            }
            hardware.remove_device(&device_id);
            store_hardware(&state, &workload, &hardware)
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}

/// Settings that can be changed while the workload is stopped. `None` keeps the current one.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateDeviceRequest {
    /// For disks.
    #[serde(default)]
    bus: Option<DiskBus>,
    /// For network cards.
    #[serde(default)]
    model: Option<NicModel>,
    #[serde(default)]
    network: Option<NicNetwork>,
}

impl UpdateDeviceRequest {
    fn apply(self, device: VmDevice) -> Result<VmDevice, ApiError> {
        let is_empty = self.bus.is_none() && self.model.is_none() && self.network.is_none();
        match device {
            VmDevice::Disk(disk) if self.model.is_none() && self.network.is_none() => {
                Ok(VmDevice::Disk(DiskSpec {
                    bus: self.bus.unwrap_or(disk.bus),
                    ..disk
                }))
            }
            VmDevice::Nic(nic) if self.bus.is_none() => Ok(VmDevice::Nic(NicSpec {
                model: self.model.unwrap_or(nic.model),
                network: self.network.unwrap_or(nic.network),
                ..nic
            })),
            other if is_empty => Ok(other),
            other => Err(ApiError::BadRequest(format!(
                "{} does not have these settings",
                other.id()
            ))),
        }
    }
}

/// Changes a device of a stopped workload, for example once an imported guest has got virtio
/// drivers.
pub(crate) async fn update_device(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((vmid, device_id)): Path<(u32, String)>,
    Json(req): Json<UpdateDeviceRequest>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.update_device";
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let device = find_device(&workload, &device_id)?;
        let target = format!("{}/{device_id}", audit_target(&workload));
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let result = async {
            ensure_changeable(&workload)?;
            if workload.status != WorkloadStatus::Stopped {
                return Err(ApiError::Conflict(format!(
                    "workload {vmid} has to be stopped"
                )));
            }
            let device = req.apply(device)?;
            let mut hardware = workload.vm_config();
            hardware.replace_device(&device);
            let update = state.hypervisor.update_device(vmid, workload.id, &device);
            apply_hardware(&state, &workload, hardware, update).await
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}

fn find_device(workload: &Workload, device_id: &str) -> Result<VmDevice, ApiError> {
    workload
        .vm_config()
        .device(device_id)
        .ok_or_else(|| ApiError::NotFound(format!("workload {} has no such device", workload.vmid)))
}

fn ensure_not_moving(state: &AppState, workload: &Workload, disk: &str) -> Result<(), ApiError> {
    if state.runtime.disk_moves.is_active(workload.id, disk) {
        return Err(ApiError::Conflict(format!("{disk} is being moved")));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GrowDiskRequest {
    size_gib: u32,
}

/// Makes a disk larger. Repeating the current size completes an attempt that was interrupted.
pub(crate) async fn grow_disk(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((vmid, disk)): Path<(u32, String)>,
    Json(req): Json<GrowDiskRequest>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.grow_disk";
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        // Also keeps unchecked input out of the audit log.
        let size = workload.clone().disk_size_mut(&disk).map(|size| *size);
        let size =
            size.ok_or_else(|| ApiError::NotFound(format!("workload {vmid} has no such disk")))?;
        let target = format!("{}/{disk}", audit_target(&workload));
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let result = async {
            ensure_changeable(&workload)?;
            if req.size_gib < size {
                return Err(ApiError::BadRequest(format!(
                    "{disk} has {size} GiB already, and disks cannot become smaller"
                )));
            }
            if workload.vm_config().template {
                return Err(ApiError::Conflict(format!(
                    "workload {vmid} is a template, whose disks do not change"
                )));
            }
            ensure_not_moving(&state, &workload, &disk)?;
            let store = |workload: &Workload, size_gib| {
                let change = WorkloadChange::DiskSize {
                    disk: disk.clone(),
                    size_gib,
                };
                let store = &state.store;
                store.update_workload(vmid, workload.id, workload.revision, change)
            };
            // Reserves the quota first.
            let stored = store(&workload, req.size_gib)?;
            let grown = state
                .hypervisor
                .grow_disk(vmid, workload.id, &disk, req.size_gib)
                .await;
            if let Err(err) = grown {
                if let Err(err) = store(&stored, size) {
                    error!(vmid, error = %err, "failed to take back the new size of a disk");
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
pub(crate) struct ResizeMemoryRequest {
    target_mib: u64,
}

/// Changes the current size of a VM with dynamic memory, within the limits set at creation.
pub(crate) async fn resize_memory(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(req): Json<ResizeMemoryRequest>,
) -> Result<Json<Workload>, ApiError> {
    const ACTION: &str = "workload.resize_memory";
    detached(async move {
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let target = audit_target(&workload);
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let result = async {
            ensure_changeable(&workload)?;
            let mut hardware = workload.vm_config();
            let memory = hardware.dynamic_memory.as_mut().ok_or_else(|| {
                ApiError::Conflict(format!("workload {vmid} has no dynamic memory"))
            })?;
            memory.target_mib = req.target_mib;
            let resize = state
                .hypervisor
                .resize_memory(vmid, workload.id, req.target_mib);
            apply_hardware(&state, &workload, hardware, resize).await
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MoveDiskRequest {
    target_pool: String,
}

/// Moves a disk to another storage pool in the background, without stopping the workload.
pub(crate) async fn begin_disk_move(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((vmid, disk_id)): Path<(u32, String)>,
    Json(req): Json<MoveDiskRequest>,
) -> Result<(StatusCode, Json<DiskMove>), ApiError> {
    validate_pool_name(&req.target_pool)?;
    let (started_tx, started_rx) = oneshot::channel();
    let (workload_id, disk_move) = detached({
        let state = state.clone();
        async move {
            let (guard, workload) = lock_operable(&state, &auth, vmid, ACTION_MOVE_DISK).await?;
            find_disk(&workload, &disk_id)?;
            ensure_changeable(&workload)?;
            state.ensure_disk_stays_free(&workload, &disk_id)?;
            let target = format!("{}/{disk_id}", audit_target(&workload));
            let scope = AuditScope::begin(
                &state,
                &auth,
                &workload.project_id,
                ACTION_MOVE_DISK,
                &target,
            )?;
            let moves = &state.runtime.disk_moves;
            let begun = moves.begin(workload.id, &disk_id, &req.target_pool);
            let Some(disk_move) = begun else {
                return scope.finish(Err(ApiError::Conflict(format!(
                    "{disk_id} is already being moved"
                ))));
            };
            let result = (workload.id, disk_move.clone());
            tokio::spawn(run_disk_move(
                state, scope, workload, disk_move, guard, started_tx,
            ));
            Ok(result)
        }
    })
    .await?;
    // Copying the disk of a stopped workload takes longer, which is not an error.
    if let Ok(Ok(Err(err))) = tokio::time::timeout(MOVE_START_TIMEOUT, started_rx).await {
        return Err(err);
    }
    let current = state
        .runtime
        .disk_moves
        .get(workload_id, &disk_move.disk_id);
    Ok((StatusCode::ACCEPTED, Json(current.unwrap_or(disk_move))))
}

fn find_disk(workload: &Workload, disk_id: &str) -> Result<(), ApiError> {
    match find_device(workload, disk_id)? {
        VmDevice::Disk(_) => Ok(()),
        _ => Err(ApiError::BadRequest(format!("{disk_id} is not a disk"))),
    }
}

/// Carries a registered move to its end and records the outcome. `guard` is the workload lock,
/// which is only held while the move begins and ends.
async fn run_disk_move(
    state: AppState,
    scope: AuditScope,
    workload: Workload,
    disk_move: DiskMove,
    guard: tokio::sync::OwnedMutexGuard<()>,
    started: oneshot::Sender<Result<(), ApiError>>,
) {
    let moves = &state.runtime.disk_moves;
    let set_state = |next| moves.update(workload.id, &disk_move, |current| current.state = next);
    let begun = state
        .hypervisor
        .begin_disk_move(
            workload.vmid,
            workload.id,
            &disk_move.disk_id,
            &disk_move.target_pool,
        )
        .await;
    let result = match begun {
        Err(err) => {
            set_state(DiskMoveState::Failed);
            let _ = started.send(scope.finish(Err(err.into())));
            return;
        }
        Ok(DiskMoveStart::Completed) => {
            let result = store_new_pool(&state, &workload, &disk_move);
            drop(guard);
            result
        }
        Ok(DiskMoveStart::Mirroring) => {
            set_state(DiskMoveState::Mirroring);
            drop(guard);
            let _ = started.send(Ok(()));
            mirror_to_end(&state, &workload, &disk_move).await
        }
    };
    set_state(match result {
        Ok(()) => DiskMoveState::Completed,
        Err(_) => DiskMoveState::Failed,
    });
    if let Err(err) = scope.finish(result) {
        error!(vmid = workload.vmid, disk = %disk_move.disk_id, error = %err, "disk move failed");
    }
}

async fn mirror_to_end(
    state: &AppState,
    workload: &Workload,
    disk_move: &DiskMove,
) -> Result<(), ApiError> {
    let (vmid, id, disk) = (workload.vmid, workload.id, &disk_move.disk_id);
    let hypervisor = &state.hypervisor;
    let outcome = loop {
        tokio::time::sleep(MOVE_POLL_INTERVAL).await;
        let progress = hypervisor.disk_move_progress(vmid, id, disk).await;
        let still_wanted = state.runtime.disk_moves.update(id, disk_move, |current| {
            if let Ok(progress) = progress {
                current.done_bytes = progress.done_bytes;
                current.total_bytes = progress.total_bytes;
            }
        });
        if !still_wanted {
            return Err(cancelled());
        }
        match progress {
            Ok(progress) if !progress.ready => {}
            Ok(_) => break Ok(()),
            Err(err) => break Err(err),
        }
    };

    let _guard = state.runtime.lock_workload(vmid).await;
    // Whoever held the lock may have cancelled the move or deleted the workload.
    let still_wanted = state.runtime.disk_moves.update(id, disk_move, |_| {});
    let current = state.store.get_workload(vmid)?.filter(|w| w.id == id);
    let Some(current) = current.filter(|_| still_wanted) else {
        return Err(cancelled());
    };
    let finished = match outcome {
        Ok(()) => hypervisor.finish_disk_move(vmid, id, disk).await,
        Err(err) => Err(err),
    };
    if let Err(err) = finished {
        hypervisor.cancel_disk_move(vmid, id, disk).await?;
        return Err(err.into());
    }
    store_new_pool(state, &current, disk_move)
}

fn cancelled() -> ApiError {
    ApiError::Conflict("the disk move was cancelled".to_owned())
}

fn store_new_pool(
    state: &AppState,
    workload: &Workload,
    disk_move: &DiskMove,
) -> Result<(), ApiError> {
    let mut hardware = workload.vm_config();
    for disk in &mut hardware.disks {
        if disk.id == disk_move.disk_id {
            disk.moved_to(&disk_move.target_pool);
        }
    }
    store_hardware(state, workload, &hardware).map(|_| ())
}

/// Shows the running move of a disk, or the last one since the daemon was started.
pub(crate) async fn disk_move(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((vmid, disk_id)): Path<(u32, String)>,
) -> Result<Json<DiskMove>, ApiError> {
    let workload = state
        .store
        .get_workload(vmid)?
        .filter(|w| auth.can_access_project(&w.project_id))
        .ok_or_else(|| not_found(vmid))?;
    let last = state.runtime.disk_moves.get(workload.id, &disk_id);
    last.map(Json).ok_or_else(no_move)
}

fn no_move() -> ApiError {
    ApiError::NotFound("the disk is not being moved".to_owned())
}

pub(crate) async fn cancel_disk_move(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((vmid, disk_id)): Path<(u32, String)>,
) -> Result<Json<DiskMove>, ApiError> {
    const ACTION: &str = "workload.cancel_move";
    detached(async move {
        let workload = load_operable(&state, &auth, vmid, ACTION)?;
        let moves = &state.runtime.disk_moves;
        let last = moves.get(workload.id, &disk_id).ok_or_else(no_move)?;
        if last.state == DiskMoveState::Starting {
            // The lock is held until a stopped workload's disk is copied.
            return Err(ApiError::Conflict(format!(
                "{disk_id} is being copied, which cannot be interrupted"
            )));
        }
        let (_guard, workload) = lock_operable(&state, &auth, vmid, ACTION).await?;
        let target = format!("{}/{disk_id}", audit_target(&workload));
        let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
        let result = async {
            let current = moves
                .get(workload.id, &disk_id)
                .filter(|current| current.state == DiskMoveState::Mirroring)
                .ok_or_else(no_move)?;
            state
                .hypervisor
                .cancel_disk_move(vmid, workload.id, &disk_id)
                .await?;
            moves.update(workload.id, &current, |current| {
                current.state = DiskMoveState::Cancelled;
            });
            moves.get(workload.id, &disk_id).ok_or_else(no_move)
        }
        .await;
        scope.finish(result).map(Json)
    })
    .await
}
