//! Virtual machines of other hypervisors. Administrators only, because the files in the import
//! directory belong to no project.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;
use whiter_core::{
    CoreResult, DiskBus, DiskSource, DiskSpec, Firmware, GuestOs, ImageFormat, ImportedImage,
    MemorySpec, MemoryUnit, NicModel, NicNetwork, NicSpec, SecretKind, VmConfig, Workload,
    WorkloadKind, WorkloadStatus, generate_mac, validate_import_path, validate_project_id,
    validate_workload,
};
use whiter_migrate::{
    EsxiSource, ForeignMachine, Library, LibraryKind, Progress, extract_disks, inspect, verify,
};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::library::blocking;
use crate::handlers::provisioning::read_secret;
use crate::handlers::workloads::{Setup, announce_created, audit_target, create_and_define};
use crate::tasks::Task;

const GIB: u64 = 1024 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InspectRequest {
    /// Path in the import directory.
    source: String,
}

/// Shows what an import would bring, without changing anything.
pub(crate) async fn inspect_source(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<InspectRequest>,
) -> Result<Json<ForeignMachine>, ApiError> {
    auth.require_admin()?;
    let library = state.library()?;
    inspect_file(&library, req.source).await.map(Json)
}

async fn inspect_file(library: &Library, source: String) -> Result<ForeignMachine, ApiError> {
    let import_dir = library.dir(LibraryKind::Import).to_owned();
    blocking(move || Ok(inspect(&import_dir, &source)?)).await
}

fn default_true() -> bool {
    true
}

fn default_network() -> NicNetwork {
    NicNetwork::User
}

/// What `None` stands for is taken from the source.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImportRequest {
    /// Path in the import directory.
    source: String,
    vmid: u32,
    project_id: String,
    #[serde(default)]
    name: Option<String>,
    pool: String,
    /// Network for every network card that `networks` does not mention.
    #[serde(default = "default_network")]
    network: NicNetwork,
    /// Replacements by the name of the network in the source.
    #[serde(default)]
    networks: BTreeMap<String, NicNetwork>,
    /// Emulates hardware that needs no virtio drivers. The default for guests that did not use
    /// virtio before.
    #[serde(default)]
    compatibility: Option<bool>,
    #[serde(default)]
    firmware: Option<Firmware>,
    #[serde(default)]
    guest_os: Option<GuestOs>,
    #[serde(default)]
    vcpus: Option<u16>,
    #[serde(default)]
    memory: Option<MemorySpec>,
    /// Keeps the MAC addresses, which licenses and DHCP reservations can depend on.
    #[serde(default = "default_true")]
    keep_mac: bool,
    #[serde(default)]
    encrypt_disks: bool,
    /// For example the virtio drivers, to install them in the imported guest.
    #[serde(default)]
    driver_iso: Option<String>,
    #[serde(default)]
    auto_start: bool,
}

impl ImportRequest {
    fn workload(&self, machine: &ForeignMachine, node: String) -> Result<Workload, ApiError> {
        let unknown = |what: &str| {
            ApiError::BadRequest(format!(
                "the source does not specify '{what}', so it has to be set"
            ))
        };
        let memory = match (self.memory, machine.memory_mib) {
            (Some(memory), _) => memory,
            (None, Some(mib)) => MemorySpec::new(mib, MemoryUnit::Mb)?,
            (None, None) => return Err(unknown("memory")),
        };
        let firmware = self.firmware.or(machine.firmware);
        let needs_compatibility = self.compatibility.unwrap_or(!machine.uses_virtio);
        let (bus, model) = if needs_compatibility {
            (DiskBus::Sata, NicModel::E1000e)
        } else {
            (DiskBus::VirtioScsi, NicModel::Virtio)
        };
        let mut disks = Vec::new();
        for (index, disk) in machine.disks.iter().enumerate() {
            let size_gib = u32::try_from(disk.virtual_bytes.div_ceil(GIB))
                .map_err(|_| ApiError::BadRequest(format!("disk '{}' is too large", disk.label)))?;
            disks.push(DiskSpec {
                id: format!("disk{index}"),
                size_gib,
                pool: self.pool.clone(),
                bus,
                source: Some(DiskSource::Import(disk.image.clone().unwrap_or_else(
                    // Replaced once the backup has been extracted.
                    || ImportedImage {
                        file: "pending.raw".to_owned(),
                        format: ImageFormat::Raw,
                        range: None,
                    },
                ))),
            });
        }
        let nics = machine.nics.iter().enumerate().map(|(index, nic)| {
            let known = nic
                .network
                .as_ref()
                .and_then(|name| self.networks.get(name));
            let mac = nic.mac.clone().filter(|_| self.keep_mac);
            NicSpec {
                id: format!("net{index}"),
                mac: mac.unwrap_or_else(generate_mac),
                model,
                network: known.unwrap_or(&self.network).clone(),
            }
        });
        let workload = Workload {
            id: Uuid::new_v4(),
            vmid: self.vmid,
            project_id: self.project_id.clone(),
            name: self.name.clone().unwrap_or_else(|| machine.name.clone()),
            kind: WorkloadKind::KvmVm,
            status: WorkloadStatus::Stopped,
            node,
            vcpus: self
                .vcpus
                .or(machine.vcpus)
                .ok_or_else(|| unknown("vcpus"))?,
            memory,
            ip_address: None,
            tailscale_dns: None,
            shielded_vtpm: false,
            vm: Some(VmConfig {
                guest_os: self.guest_os.unwrap_or(machine.guest_os),
                firmware: Some(firmware.ok_or_else(|| unknown("firmware"))?),
                encrypt_disks: self.encrypt_disks,
                disks,
                nics: nics.collect(),
                driver_iso: self.driver_iso.clone(),
                ..VmConfig::default()
            }),
            container: None,
            stack: None,
            network_policy: Default::default(),
            cpu_control: Default::default(),
            migration: None,
            labels: Default::default(),
            revision: 0,
        };
        validate_workload(&workload)?;
        Ok(workload)
    }
}

/// The original can still exist here, for example after a second import of the same file.
fn ensure_unused_macs(state: &AppState, workload: &Workload) -> Result<(), ApiError> {
    let hardware = workload.vm_config();
    for other in state.store.list_workloads()? {
        for nic in other.vm.iter().flat_map(|vm| &vm.nics) {
            if hardware.nics.iter().any(|new| new.mac == nic.mac) {
                return Err(ApiError::Conflict(format!(
                    "workload {} already has the MAC address {}, set keep_mac to false",
                    other.vmid, nic.mac
                )));
            }
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct ImportResult {
    workload: Workload,
    /// Whether the source came with checksums, which then were correct.
    checksums_verified: bool,
    warnings: Vec<String>,
}

/// Converts a machine from the import directory in the background.
pub(crate) async fn import(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<ImportRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "workload.import";
    validate_project_id(&req.project_id)?;
    validate_import_path(&req.source)?;
    let subject = format!("vm/{}", req.vmid);
    let admin = auth.require_admin();
    state.audit_denial(&auth, &req.project_id, ACTION, &subject, admin)?;
    let library = state.library()?;
    let machine = inspect_file(&library, req.source.clone()).await?;
    let workload = req.workload(&machine, state.node.clone())?;
    ensure_unused_macs(&state, &workload)?;
    if state.store.get_workload(workload.vmid)?.is_some() {
        return Err(ApiError::Conflict(format!(
            "vmid {} is already in use",
            workload.vmid
        )));
    }

    let target = format!("import/{} -> {}", req.source, audit_target(&workload));
    let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION, &target)?;
    let operation_state = state.clone();
    Ok(state.runtime.tasks.spawn(scope, |progress| async move {
        let state = operation_state;
        let _guard = state.runtime.lock_workload(workload.vmid).await;
        let prepared = prepare(&library, &req.source, machine, progress).await?;
        let mut workload = workload;
        let disks = workload.vm.iter_mut().flat_map(|vm| &mut vm.disks);
        for (disk, foreign) in disks.zip(&prepared.machine.disks) {
            disk.source = foreign.image.clone().map(DiskSource::Import);
        }
        let created = create_and_define(&state, &workload, &Setup::default(), req.auto_start).await;
        if let Some(directory) = prepared.extracted {
            remove_extracted(&library, &directory);
        }
        let workload = created?;
        announce_created(&state, &workload);
        Ok(ImportResult {
            workload,
            checksums_verified: prepared.checksums_verified,
            warnings: prepared.machine.warnings,
        })
    }))
}

struct Prepared {
    machine: ForeignMachine,
    checksums_verified: bool,
    /// Directory to remove once the disks have been copied.
    extracted: Option<String>,
}

fn remove_extracted(library: &Library, directory: &str) {
    if let Err(err) = library.remove_extracted(directory) {
        warn!(directory, error = %err, "failed to remove an extracted backup");
    }
}

/// Verifies checksums and unpacks backups.
async fn prepare(
    library: &Arc<Library>,
    source: &str,
    mut machine: ForeignMachine,
    progress: Arc<Progress>,
) -> Result<Prepared, ApiError> {
    let (library, source) = (library.clone(), source.to_owned());
    blocking(move || {
        let import_dir = library.dir(LibraryKind::Import);
        let checksums_verified = verify(import_dir, &source, &progress)?;
        if machine.disks.iter().all(|disk| disk.image.is_some()) {
            return Ok(Prepared {
                machine,
                checksums_verified,
                extracted: None,
            });
        }
        let directory = library.create_extraction_dir()?;
        let result: CoreResult<()> =
            extract_disks(import_dir, &source, &mut machine, &directory, &progress);
        if let Err(err) = result {
            remove_extracted(&library, &directory);
            return Err(err.into());
        }
        Ok(Prepared {
            machine,
            checksums_verified,
            extracted: Some(directory),
        })
    })
    .await
}

fn default_datacenter() -> String {
    "ha-datacenter".to_owned()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EsxiRequest {
    /// Name or address of an ESXi host or vCenter, optionally with a port.
    host: String,
    username: String,
    /// Project of the vault entry of kind `hypervisor_password`.
    project_id: String,
    password_secret_id: Uuid,
    #[serde(default = "default_datacenter")]
    datacenter: String,
    datastore: String,
    /// Path on the datastore, such as `web/web.vmx`.
    vmx_path: String,
    #[serde(default)]
    certificate_sha256: Option<String>,
    /// New directory below the import directory.
    directory: String,
}

#[derive(Serialize)]
struct EsxiResult {
    /// What to import.
    source: String,
}

/// Copies a machine that is shut down from an ESXi host into the import directory.
pub(crate) async fn copy_from_esxi(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<EsxiRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "import.copy_from_esxi";
    validate_project_id(&req.project_id)?;
    validate_import_path(&req.directory)?;
    if req.directory.contains('/') {
        return Err(ApiError::BadRequest(
            "directory must be a single name".to_owned(),
        ));
    }
    let target = format!("import/{}", req.directory);
    state.audit_denial(&auth, "*", ACTION, &target, auth.require_admin())?;
    let library = state.library()?;
    let id = req.password_secret_id;
    let kind = SecretKind::HypervisorPassword;
    let source = EsxiSource {
        host: req.host,
        username: req.username,
        password: read_secret(&state, &req.project_id, id, kind).await?,
        datacenter: req.datacenter,
        datastore: req.datastore,
        vmx_path: req.vmx_path,
        certificate_sha256: req.certificate_sha256,
    };
    source.validate()?;
    let target = format!("import/{} <- esxi/{}", req.directory, source.host);
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    Ok(state.runtime.tasks.spawn(scope, |progress| async move {
        let source = source.pull(&library, &req.directory, &progress).await?;
        Ok(EsxiResult { source })
    }))
}
