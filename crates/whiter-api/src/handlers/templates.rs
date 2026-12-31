//! Golden images and copies of workloads.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::Deserialize;
use uuid::Uuid;
use whiter_core::{
    CloneSource, ContainerConfig, DiskSource, MemorySpec, RootDisk, Snapshot, SnapshotState,
    StackConfig, StackSecrets, VmConfig, Workload, WorkloadChange, WorkloadKind, WorkloadStatus,
    generate_mac, validate_pool_name, validate_workload,
};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::containers::{ContainerNicRequest, new_nics, read_stack_secrets};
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
    /// Begins with the content of a snapshot. The original can keep running then.
    #[serde(default)]
    snapshot: Option<String>,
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
    /// Network cards of a system container. Without them it gets the same ones, but asks for new
    /// addresses, because fixed ones belong to the original.
    #[serde(default)]
    nics: Option<Vec<ContainerNicRequest>>,
    /// For stacks whose ports have to differ from those of the original.
    #[serde(default)]
    compose: Option<String>,
    /// The same. Applications get free ports by themselves.
    #[serde(default)]
    variables: Option<BTreeMap<String, String>>,
    #[serde(default)]
    auto_start: bool,
}

impl CloneRequest {
    /// Refuses settings that `source` has no use for.
    fn ensure_fits(&self, source: &Workload) -> Result<(), ApiError> {
        let is_vm = source.kind == WorkloadKind::KvmVm;
        let is_stack = source.kind == WorkloadKind::OciCompose;
        let problem = if !is_vm && self.linked == Some(true) {
            "only virtual machines have linked clones"
        } else if self.linked == Some(true) && self.snapshot.is_some() {
            "a snapshot cannot be shared with a linked clone"
        } else if self.nics.is_some() && source.kind != WorkloadKind::LxcCt {
            "'nics' is only for system containers"
        } else if !is_stack && (self.compose.is_some() || self.variables.is_some()) {
            "'compose' and 'variables' are only for stacks"
        } else if is_stack && self.provisioning.is_some() {
            "stacks are described completely by their Compose file"
        } else {
            return Ok(());
        };
        Err(ApiError::BadRequest(problem.to_owned()))
    }

    fn root_disk(&self, disk: &RootDisk) -> RootDisk {
        RootDisk {
            size_gib: disk.size_gib,
            pool: self.pool.clone().unwrap_or_else(|| disk.pool.clone()),
            encrypted: self.encrypt_disks,
        }
    }

    fn hardware(
        &self,
        source: &Workload,
        snapshot: Option<&Snapshot>,
    ) -> Result<VmConfig, ApiError> {
        let mut hardware = source.vm_config();
        let linked = self.linked.unwrap_or(
            hardware.template
                && self.pool.is_none()
                && !self.encrypt_disks
                && self.snapshot.is_none(),
        );
        if linked && !hardware.template {
            return Err(ApiError::Conflict(format!(
                "workload {} is not a template, which linked clones need",
                source.vmid
            )));
        }
        if let Some(snapshot) = snapshot {
            // Those attached later are not part of it.
            hardware
                .disks
                .retain(|disk| snapshot.disks.contains(&disk.id));
        }
        if hardware.disks.is_empty() {
            return Err(ApiError::Conflict(format!(
                "workload {} has no disk to clone",
                source.vmid
            )));
        }
        for disk in &mut hardware.disks {
            let pool = self.pool.clone().unwrap_or_else(|| disk.pool.clone());
            if linked && (pool != disk.pool || self.encrypt_disks) {
                return Err(ApiError::BadRequest(
                    "linked clones stay in the pool of the template and cannot be encrypted"
                        .to_owned(),
                ));
            }
            disk.source = Some(DiskSource::Clone {
                vmid: source.vmid,
                workload_id: source.id,
                disk_id: disk.id.clone(),
                pool: std::mem::replace(&mut disk.pool, pool),
                linked,
                snapshot: self.snapshot.clone(),
            });
        }
        for nic in &mut hardware.nics {
            nic.mac = generate_mac();
        }
        // Host devices belong to one workload, and media were for the installation.
        hardware.pci_devices.clear();
        hardware.usb_devices.clear();
        hardware.folders.clear();
        hardware.install_iso = None;
        hardware.driver_iso = None;
        hardware.template = false;
        hardware.encrypt_disks = self.encrypt_disks;
        Ok(hardware)
    }

    fn container(&self, original: &ContainerConfig) -> ContainerConfig {
        let mut config = original.clone();
        config.disk = self.root_disk(&original.disk);
        // Devices of the host belong to one workload.
        config.usb_devices.clear();
        match &self.nics {
            Some(nics) => config.nics = new_nics(nics),
            None => {
                for nic in &mut config.nics {
                    nic.mac = generate_mac();
                    nic.address = None;
                }
            }
        }
        let joins_tailnet = self
            .provisioning
            .as_ref()
            .is_some_and(ProvisioningRequest::joins_tailnet);
        config.tun |= joins_tailnet;
        config
    }

    fn stack(&self, state: &AppState, original: &StackConfig) -> Result<StackConfig, ApiError> {
        let mut config = original.clone();
        config.disk = self.root_disk(&original.disk);
        if let Some(compose) = &self.compose {
            config.compose.clone_from(compose);
        }
        match &self.variables {
            Some(variables) => config.variables.clone_from(variables),
            None => state.choose_ports(&mut config)?,
        }
        Ok(config)
    }
}

/// Describes the clone, or explains why `source` cannot be cloned like this.
fn clone_of(
    state: &AppState,
    source: &Workload,
    req: &CloneRequest,
    id: Uuid,
) -> Result<Workload, ApiError> {
    if source.status == WorkloadStatus::Isolated {
        return Err(ApiError::Conflict(format!(
            "workload {} is isolated and must not be copied",
            source.vmid
        )));
    }
    req.ensure_fits(source)?;
    let snapshots = state.snapshots_of(source.id)?;
    snapshots.ensure_not_restoring()?;
    let snapshot = match &req.snapshot {
        Some(name) => {
            let snapshot = snapshots.find(name)?;
            if snapshot.state != SnapshotState::Ready {
                return Err(ApiError::Conflict(format!(
                    "snapshot {name} is not complete"
                )));
            }
            Some(snapshot)
        }
        None => {
            ensure_stopped(source)?;
            None
        }
    };
    if source.encrypts_disks() || source.root_disk().is_some_and(|disk| disk.encrypted) {
        return Err(ApiError::Conflict(
            "workloads with encrypted disks cannot be cloned".to_owned(),
        ));
    }
    if let Some(pool) = &req.pool {
        validate_pool_name(pool)?;
    }
    let is_vm = source.kind == WorkloadKind::KvmVm;
    let container = source.container.as_ref();
    // The services in a snapshot were deployed with the settings of that time.
    let stack = snapshot
        .and_then(|snapshot| snapshot.stack.as_ref())
        .or(source.stack.as_ref());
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
        vm: match is_vm {
            true => Some(req.hardware(source, snapshot)?),
            false => None,
        },
        container: container.map(|config| req.container(config)),
        stack: stack.map(|config| req.stack(state, config)).transpose()?,
        network_policy: source.network_policy.for_clone(),
        cpu_control: Default::default(),
        migration: None,
        labels: source.labels.clone(),
        revision: 0,
    };
    validate_workload(&clone)?;
    Ok(clone)
}

/// Copies a stopped workload, or a snapshot of any, in the background.
pub(crate) async fn clone(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(mut req): Json<CloneRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    let source = load_operable(&state, &auth, vmid, ACTION_CLONE)?;
    // Both are checked again once nothing else can change them.
    let clone = clone_of(&state, &source, &req, Uuid::new_v4())?;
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
    let stack_secrets = match &clone.stack {
        // Refuses those of another project, which the clone could otherwise read.
        Some(stack) => read_stack_secrets(&state, &clone.project_id, stack).await?,
        None => StackSecrets::default(),
    };
    let setup = Setup {
        provisioning: match req.provisioning.take() {
            Some(request) => Some(request.resolve(&state, &clone).await?),
            None => None,
        },
        stack_secrets,
        clone_of: (clone.kind != WorkloadKind::KvmVm).then(|| CloneSource {
            vmid,
            workload_id: source.id,
            snapshot: req.snapshot.clone(),
        }),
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
            let clone = clone_of(&state, &source, &req, clone.id)?;
            let created = create_and_define(&state, &clone, &setup, req.auto_start).await?;
            announce_created(&state, &created);
            Ok(created)
        }
    };
    Ok(state.runtime.tasks.spawn(scope, |_| operation))
}
