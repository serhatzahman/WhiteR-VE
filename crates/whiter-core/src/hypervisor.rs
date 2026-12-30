//! Simulated hypervisor backend and local host OS adapter.
//! Keeps all virtualization and OS inspection behind `HypervisorBackend` and `HostOsAdapter`.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::validate::{validate_node_name, validate_workload};
use crate::{
    BlockAccess, BoxedDisk, BoxedStream, CloneSource, ClusterNode, ContainerUsage, CoreError,
    CoreResult, CpuControl, DiskMoveStart, ExportMarks, GuestProvisioning, HostOsAdapter,
    HypervisorBackend, HypervisorCapabilities, ImageUpdate, MachineLayout, MigrationDisk,
    MigrationOffer, PoolBenchmark, Progress, ROOT_DISK, RescueBootSpec, ServiceStatus, SharedLink,
    SnapshotContent, StackConfig, StackSecrets, StopMode, StorageKind, StoragePoolStatus,
    TakenSnapshot, TerminalInput, TerminalRequest, TerminalSession, VmDevice, Workload,
    WorkloadStatus,
};

#[derive(Debug, Clone, Copy)]
struct StubWorkload {
    id: Uuid,
    status: WorkloadStatus,
    /// What a simulated guest would lose if it was not moved properly.
    memory: Uuid,
    is_incoming: bool,
}

type StubDisks = HashMap<(Uuid, String), Vec<u8>>;
/// Disks of a workload by the name of the snapshot.
type StubSnapshots = HashMap<(Uuid, String), HashMap<String, Vec<u8>>>;

/// What the services of every stack do.
#[derive(Debug, Default)]
struct StubServices {
    now: Vec<ServiceStatus>,
    newer: Vec<ImageUpdate>,
    after_update: Vec<ServiceStatus>,
    before_update: Option<(Vec<ServiceStatus>, Vec<ImageUpdate>)>,
}

/// What a workload is copied since.
#[derive(Debug, Default)]
struct StubExports {
    /// Disks by their id, as they were at each mark. The latest one is the last.
    marks: Vec<(Uuid, HashMap<String, Vec<u8>>)>,
    since: Option<Uuid>,
}

/// Much smaller than its settings say.
struct StubDisk {
    disks: Arc<Mutex<StubDisks>>,
    key: (Uuid, String),
}

impl StubDisk {
    fn with<T>(
        &self,
        offset: u64,
        length: usize,
        act: impl FnOnce(&mut [u8]) -> T,
    ) -> CoreResult<T> {
        let mut disks = self.disks.lock().map_err(|_| lock_poisoned())?;
        let disk = disks
            .entry(self.key.clone())
            .or_insert_with(|| vec![0; StubHypervisorBackend::DISK_BYTES]);
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let end = start.saturating_add(length);
        let part = disk.get_mut(start..end);
        part.map(act)
            .ok_or_else(|| CoreError::Validation("beyond the end of the disk".to_owned()))
    }
}

#[async_trait]
impl BlockAccess for StubDisk {
    fn size(&self) -> u64 {
        StubHypervisorBackend::DISK_BYTES as u64
    }

    async fn read(&mut self, offset: u64, buffer: &mut [u8]) -> CoreResult<()> {
        self.with(offset, buffer.len(), |part| buffer.copy_from_slice(part))
    }

    async fn write(&mut self, offset: u64, data: &[u8]) -> CoreResult<()> {
        self.with(offset, data.len(), |part| part.copy_from_slice(data))
    }

    async fn write_zeroes(&mut self, offset: u64, length: usize) -> CoreResult<()> {
        self.with(offset, length, |part| part.fill(0))
    }

    async fn finish(&mut self) -> CoreResult<()> {
        Ok(())
    }
}

type StubStates = HashMap<u32, StubWorkload>;

/// In-memory hypervisor backend that only simulates workloads, for tests and development without
/// KVM. Nothing it "runs" exists.
///
/// State is lost on restart, so callers must `define_workload` stored workloads again.
#[derive(Debug, Default)]
pub struct StubHypervisorBackend {
    states: Arc<RwLock<StubStates>>,
    specs: Mutex<HashMap<u32, Workload>>,
    shared_pool: Option<String>,
    disks: Arc<Mutex<StubDisks>>,
    snapshots: Mutex<StubSnapshots>,
    exports: Mutex<HashMap<Uuid, StubExports>>,
    services: Mutex<StubServices>,
}

impl StubHypervisorBackend {
    /// Size of every disk.
    pub const DISK_BYTES: usize = 9 * 1024 * 1024;

    pub fn new() -> Self {
        Self::default()
    }

    /// Makes up services, and what they do after an update of `newer`.
    pub fn plan_update(
        &self,
        now: Vec<ServiceStatus>,
        newer: Vec<ImageUpdate>,
        after_update: Vec<ServiceStatus>,
    ) -> CoreResult<()> {
        *self.services()? = StubServices {
            now,
            newer,
            after_update,
            before_update: None,
        };
        Ok(())
    }

    /// Gives access to a disk, like the guest has it.
    pub fn disk(&self, workload_id: Uuid, disk_id: &str) -> BoxedDisk {
        Box::new(StubDisk {
            disks: Arc::clone(&self.disks),
            key: (workload_id, disk_id.to_owned()),
        })
    }

    /// Adds a pool that looks the same on every host with it.
    pub fn with_shared_pool(name: &str) -> Self {
        Self {
            shared_pool: Some(name.to_owned()),
            ..Self::default()
        }
    }

    pub fn recorded_state(&self, vmid: u32) -> CoreResult<Option<WorkloadStatus>> {
        Ok(self.read_states()?.get(&vmid).map(|entry| entry.status))
    }

    /// Stands for everything a running guest keeps in its memory.
    pub fn memory(&self, vmid: u32) -> CoreResult<Option<Uuid>> {
        Ok(self.read_states()?.get(&vmid).map(|entry| entry.memory))
    }

    fn specs(&self) -> CoreResult<MutexGuard<'_, HashMap<u32, Workload>>> {
        self.specs.lock().map_err(|_| lock_poisoned())
    }

    fn snapshots(&self) -> CoreResult<MutexGuard<'_, StubSnapshots>> {
        self.snapshots.lock().map_err(|_| lock_poisoned())
    }

    fn services(&self) -> CoreResult<MutexGuard<'_, StubServices>> {
        self.services.lock().map_err(|_| lock_poisoned())
    }

    fn exports(&self) -> CoreResult<MutexGuard<'_, HashMap<Uuid, StubExports>>> {
        self.exports.lock().map_err(|_| lock_poisoned())
    }

    fn read_states(&self) -> CoreResult<RwLockReadGuard<'_, StubStates>> {
        self.states.read().map_err(|_| lock_poisoned())
    }

    fn write_states(&self) -> CoreResult<RwLockWriteGuard<'_, StubStates>> {
        self.states.write().map_err(|_| lock_poisoned())
    }

    /// Applies `next` under a single write lock after checking identity and the state machine.
    fn transition(&self, vmid: u32, workload_id: Uuid, next: WorkloadStatus) -> CoreResult<()> {
        self.transition_if(vmid, workload_id, next, |current| {
            current.can_transition_to(next)
        })
    }

    fn transition_if(
        &self,
        vmid: u32,
        workload_id: Uuid,
        next: WorkloadStatus,
        allowed: impl FnOnce(WorkloadStatus) -> bool,
    ) -> CoreResult<()> {
        let mut states = self.write_states()?;
        let entry = states.get_mut(&vmid).ok_or_else(|| {
            CoreError::NotFound(format!("workload {vmid} is not defined on the hypervisor"))
        })?;
        ensure_same_workload(vmid, entry.id, workload_id)?;
        if !allowed(entry.status) {
            return Err(CoreError::Conflict(format!(
                "workload {vmid} cannot go from {:?} to {next:?}",
                entry.status
            )));
        }
        entry.status = next;
        Ok(())
    }

    fn expect_defined(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        let states = self.read_states()?;
        let entry = states.get(&vmid).ok_or_else(|| {
            CoreError::NotFound(format!("workload {vmid} is not defined on the hypervisor"))
        })?;
        ensure_same_workload(vmid, entry.id, workload_id)
    }
}

fn lock_poisoned() -> CoreError {
    CoreError::Hypervisor("stub hypervisor state lock poisoned".to_owned())
}

fn ensure_same_workload(vmid: u32, actual: Uuid, expected: Uuid) -> CoreResult<()> {
    if actual == expected {
        return Ok(());
    }
    Err(CoreError::Conflict(format!(
        "vmid {vmid} belongs to a different workload"
    )))
}

#[async_trait]
impl HypervisorBackend for StubHypervisorBackend {
    fn backend_name(&self) -> &'static str {
        "stub-phase1"
    }

    fn capabilities(&self) -> HypervisorCapabilities {
        HypervisorCapabilities {
            runs_vms: true,
            runs_containers: true,
            supports_live_migration: true,
            supports_hotplug: true,
            supports_vtpm: false,
            supports_isolation: true,
        }
    }

    /// Adopts the settled status in `spec` so a restarted daemon can restore simulated state.
    /// Redefining the same workload keeps the state already tracked here.
    async fn define_workload(&self, spec: &Workload) -> CoreResult<()> {
        validate_workload(spec)?;
        self.specs()?.insert(spec.vmid, spec.clone());
        match self.write_states()?.entry(spec.vmid) {
            Entry::Occupied(existing) => {
                ensure_same_workload(spec.vmid, existing.get().id, spec.id)
            }
            Entry::Vacant(slot) => {
                let status = match spec.status {
                    WorkloadStatus::Starting
                    | WorkloadStatus::Stopping
                    | WorkloadStatus::Migrating => WorkloadStatus::Unknown,
                    settled => settled,
                };
                slot.insert(StubWorkload {
                    id: spec.id,
                    status,
                    memory: Uuid::new_v4(),
                    is_incoming: false,
                });
                Ok(())
            }
        }
    }

    async fn start_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        // The simulated start is instantaneous, so it covers `Starting` and `Running` in one step.
        self.transition_if(vmid, workload_id, WorkloadStatus::Running, |current| {
            current.can_transition_to(WorkloadStatus::Starting)
                || current.can_transition_to(WorkloadStatus::Running)
        })
    }

    async fn stop_workload(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _mode: StopMode,
        _timeout_secs: u64,
    ) -> CoreResult<()> {
        self.transition(vmid, workload_id, WorkloadStatus::Stopped)
    }

    async fn delete_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        if let Entry::Occupied(existing) = self.write_states()?.entry(vmid) {
            ensure_same_workload(vmid, existing.get().id, workload_id)?;
            existing.remove();
        }
        self.snapshots()?.retain(|(id, _), _| *id != workload_id);
        Ok(())
    }

    async fn isolate_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        self.transition(vmid, workload_id, WorkloadStatus::Isolated)
    }

    async fn unisolate_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        self.transition_if(vmid, workload_id, WorkloadStatus::Stopped, |current| {
            current == WorkloadStatus::Isolated
        })
    }

    async fn runtime_state(&self, vmid: u32) -> CoreResult<Option<WorkloadStatus>> {
        self.recorded_state(vmid)
    }

    async fn list_running(&self) -> CoreResult<Vec<u32>> {
        let mut vmids: Vec<u32> = self
            .read_states()?
            .iter()
            .filter(|(_, entry)| entry.status == WorkloadStatus::Running)
            .map(|(vmid, _)| *vmid)
            .collect();
        vmids.sort_unstable();
        Ok(vmids)
    }

    async fn provision_workload(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)
    }

    async fn discard_provisioning(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)
    }

    async fn attach_device(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _device: &VmDevice,
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)
    }

    async fn detach_device(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _device_id: &str,
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)
    }

    async fn update_device(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _device: &VmDevice,
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)
    }

    async fn convert_to_template(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)
    }

    async fn grow_disk(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
        size_gib: u32,
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)?;
        let mut specs = self.specs()?;
        let spec = specs.get_mut(&vmid);
        let is_vm = spec.as_ref().is_some_and(|spec| spec.vm.is_some());
        if !is_vm && self.recorded_state(vmid)? != Some(WorkloadStatus::Stopped) {
            return Err(CoreError::Conflict(format!(
                "workload {vmid} has to be stopped"
            )));
        }
        if let Some(size) = spec.and_then(|spec| spec.disk_size_mut(disk_id)) {
            *size = size_gib.max(*size);
        }
        Ok(())
    }

    async fn clone_workload(
        &self,
        vmid: u32,
        workload_id: Uuid,
        source: &CloneSource,
        _provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)?;
        self.expect_defined(source.vmid, source.workload_id)?;
        let mut disks = self.disks.lock().map_err(|_| lock_poisoned())?;
        let content = match &source.snapshot {
            None => disks
                .get(&(source.workload_id, ROOT_DISK.to_owned()))
                .cloned(),
            Some(name) => {
                let snapshots = self.snapshots()?;
                let snapshot = snapshots
                    .get(&(source.workload_id, name.clone()))
                    .ok_or_else(|| CoreError::NotFound(format!("there is no snapshot {name}")))?;
                snapshot.get(ROOT_DISK).cloned()
            }
        };
        if let Some(content) = content {
            disks.insert((workload_id, ROOT_DISK.to_owned()), content);
        }
        Ok(())
    }

    async fn take_snapshot(
        &self,
        vmid: u32,
        workload_id: Uuid,
        name: &str,
    ) -> CoreResult<TakenSnapshot> {
        self.expect_defined(vmid, workload_id)?;
        let spec = self.specs()?.get(&vmid).cloned();
        let ids: Vec<String> = match spec.as_ref().and_then(|spec| spec.vm.as_ref()) {
            Some(vm) => vm.disks.iter().map(|disk| disk.id.clone()).collect(),
            None => vec![ROOT_DISK.to_owned()],
        };
        let disks = self.disks.lock().map_err(|_| lock_poisoned())?;
        let content = ids.iter().map(|id| {
            let content = disks.get(&(workload_id, id.clone())).cloned();
            (
                id.clone(),
                content.unwrap_or_else(|| vec![0; Self::DISK_BYTES]),
            )
        });
        self.snapshots()?
            .insert((workload_id, name.to_owned()), content.collect());
        let is_running = self.recorded_state(vmid)? == Some(WorkloadStatus::Running);
        Ok(TakenSnapshot {
            disks: ids,
            content: if is_running {
                SnapshotContent::PowerLoss
            } else {
                SnapshotContent::Stopped
            },
        })
    }

    async fn restore_snapshot(
        &self,
        vmid: u32,
        workload_id: Uuid,
        name: &str,
        disks: &[String],
        _stack: Option<&StackConfig>,
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)?;
        let snapshots = self.snapshots()?;
        let snapshot = snapshots
            .get(&(workload_id, name.to_owned()))
            .ok_or_else(|| CoreError::NotFound(format!("there is no snapshot {name}")))?;
        let mut current = self.disks.lock().map_err(|_| lock_poisoned())?;
        for (id, content) in snapshot.iter().filter(|(id, _)| disks.contains(id)) {
            current.insert((workload_id, id.clone()), content.clone());
        }
        let mut services = self.services()?;
        if let Some((now, newer)) = services.before_update.take() {
            (services.now, services.newer) = (now, newer);
        }
        Ok(())
    }

    async fn delete_snapshot(&self, vmid: u32, workload_id: Uuid, name: &str) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)?;
        self.snapshots()?.remove(&(workload_id, name.to_owned()));
        Ok(())
    }

    async fn storage_pools(&self) -> CoreResult<Vec<StoragePoolStatus>> {
        let pool = |name: &str, shared| StoragePoolStatus {
            name: name.to_owned(),
            kind: StorageKind::Directory,
            online: true,
            total_bytes: 1 << 40,
            available_bytes: 1 << 39,
            shared,
            forecast: None,
        };
        let shared = self.shared_pool.iter().map(|name| pool(name, true));
        Ok(std::iter::once(pool("local", false))
            .chain(shared)
            .collect())
    }

    /// Made up.
    async fn measure_pool(&self, pool: &str) -> CoreResult<PoolBenchmark> {
        if !self.storage_pools().await?.iter().any(|p| p.name == pool) {
            return Err(CoreError::NotFound(format!("there is no pool '{pool}'")));
        }
        Ok(PoolBenchmark {
            sequential_read_mib_per_sec: 2000.0,
            sequential_write_mib_per_sec: 1000.0,
            random_read_iops: 100_000.0,
            random_write_iops: 50_000.0,
            random_read_p99_ms: 0.2,
            random_write_p99_ms: 0.4,
        })
    }

    async fn resize_memory(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _target_mib: u64,
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)
    }

    async fn start_rescue(&self, workload_id: Uuid, spec: &RescueBootSpec) -> CoreResult<()> {
        self.start_workload(spec.vmid, workload_id).await
    }

    async fn begin_disk_move(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _disk_id: &str,
        _target_pool: &str,
    ) -> CoreResult<DiskMoveStart> {
        self.expect_defined(vmid, workload_id)?;
        Ok(DiskMoveStart::Completed)
    }

    async fn deploy_stack(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _stack: &StackConfig,
        secrets: &StackSecrets,
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)?;
        let mut services = self.services()?;
        if secrets.refresh_images && !services.newer.is_empty() {
            let after = services.after_update.clone();
            let before = std::mem::replace(&mut services.now, after);
            let newer = std::mem::take(&mut services.newer);
            services.before_update = Some((before, newer));
        }
        Ok(())
    }

    async fn newer_images(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _stack: &StackConfig,
        _secrets: &StackSecrets,
    ) -> CoreResult<Vec<ImageUpdate>> {
        self.expect_defined(vmid, workload_id)?;
        Ok(self.services()?.newer.clone())
    }

    async fn service_status(&self, vmid: u32, workload_id: Uuid) -> CoreResult<Vec<ServiceStatus>> {
        self.expect_defined(vmid, workload_id)?;
        Ok(self.services()?.now.clone())
    }

    async fn logs(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _service: Option<&str>,
        _lines: u32,
    ) -> CoreResult<String> {
        self.expect_defined(vmid, workload_id)?;
        Ok(String::new())
    }

    /// Returns whatever is typed instead of running a shell.
    async fn open_terminal(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _request: &TerminalRequest,
    ) -> CoreResult<TerminalSession> {
        self.expect_defined(vmid, workload_id)?;
        let (input, mut typed) = mpsc::channel(16);
        let (echo, output) = mpsc::channel(16);
        tokio::spawn(async move {
            while let Some(input) = typed.recv().await {
                if let TerminalInput::Data(data) = input
                    && echo.send(data).await.is_err()
                {
                    break;
                }
            }
        });
        Ok(TerminalSession { input, output })
    }

    /// Returns whatever it is sent, like [`Self::open_terminal`].
    async fn open_display(&self, vmid: u32, workload_id: Uuid) -> CoreResult<TerminalSession> {
        let request = TerminalRequest {
            service: None,
            cols: 80,
            rows: 24,
        };
        self.open_terminal(vmid, workload_id, &request).await
    }

    async fn set_limits(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _vcpus: u16,
        _memory_mib: u64,
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)
    }

    async fn set_cpu_control(
        &self,
        vmid: u32,
        workload_id: Uuid,
        control: &CpuControl,
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)?;
        if let Some(spec) = self.specs()?.get_mut(&vmid) {
            spec.cpu_control = control.clone();
        }
        Ok(())
    }

    async fn workload_usage(&self, vmid: u32, workload_id: Uuid) -> CoreResult<ContainerUsage> {
        self.expect_defined(vmid, workload_id)?;
        Ok(ContainerUsage::default())
    }

    async fn offer_migration(&self, vmid: u32, workload_id: Uuid) -> CoreResult<MigrationOffer> {
        self.expect_defined(vmid, workload_id)?;
        let workload = self.specs()?.get(&vmid).cloned();
        let is_running = self.recorded_state(vmid)? == Some(WorkloadStatus::Running);
        Ok(MigrationOffer {
            workload: workload
                .ok_or_else(|| CoreError::NotFound(format!("workload {vmid} is not defined")))?,
            machine: is_running.then(MachineLayout::default),
            disks: Vec::new(),
            files: Vec::new(),
            restored: false,
            backing: None,
        })
    }

    async fn begin_export(&self, vmid: u32, workload_id: Uuid) -> CoreResult<MigrationOffer> {
        let mut offer = self.offer_migration(vmid, workload_id).await?;
        offer.machine = None;
        let disks = offer.workload.vm_config().disks.into_iter();
        offer.disks = disks
            .map(|disk| MigrationDisk {
                id: disk.id,
                pool: disk.pool,
                size_gib: disk.size_gib,
                shared: false,
            })
            .collect();
        Ok(offer)
    }

    async fn export_marks(&self, vmid: u32, workload_id: Uuid) -> CoreResult<Vec<Uuid>> {
        self.expect_defined(vmid, workload_id)?;
        let exports = self.exports()?;
        let marks = exports.get(&workload_id).map(|known| known.marks.iter());
        Ok(marks
            .into_iter()
            .flatten()
            .rev()
            .map(|(mark, _)| *mark)
            .collect())
    }

    /// Only while it runs, like with QEMU.
    async fn begin_marked_export(
        &self,
        vmid: u32,
        workload_id: Uuid,
        marks: &ExportMarks,
    ) -> CoreResult<MigrationOffer> {
        let offer = self.begin_export(vmid, workload_id).await?;
        if self.recorded_state(vmid)? != Some(WorkloadStatus::Running) {
            self.exports()?.remove(&workload_id);
            return Ok(offer);
        }
        let mut content = HashMap::new();
        for disk in &offer.disks {
            let mut bytes = vec![0; Self::DISK_BYTES];
            self.disk(workload_id, &disk.id).read(0, &mut bytes).await?;
            content.insert(disk.id.clone(), bytes);
        }
        let mut exports = self.exports()?;
        let known = exports.entry(workload_id).or_default();
        known.since = marks.since;
        known.marks.extend(marks.mark.map(|mark| (mark, content)));
        Ok(offer)
    }

    async fn export_changes(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
    ) -> CoreResult<Option<Vec<Range<u64>>>> {
        const STEP: usize = 1024 * 1024;
        self.expect_defined(vmid, workload_id)?;
        let mut now = vec![0; Self::DISK_BYTES];
        self.disk(workload_id, disk_id).read(0, &mut now).await?;
        let exports = self.exports()?;
        let then = exports.get(&workload_id).and_then(|known| {
            let mut marks = known.marks.iter();
            let (_, disks) = marks.find(|(mark, _)| Some(*mark) == known.since)?;
            disks.get(disk_id)
        });
        let Some(then) = then else {
            return Ok(None);
        };
        let parts = now.chunks(STEP).zip(then.chunks(STEP)).enumerate();
        let changed = parts.filter(|(_, (now, then))| now != then);
        let range = |index: usize| {
            let start = index * STEP;
            start as u64..(start + STEP).min(Self::DISK_BYTES) as u64
        };
        Ok(Some(changed.map(|(index, _)| range(index)).collect()))
    }

    async fn drop_export_marks(
        &self,
        vmid: u32,
        workload_id: Uuid,
        marks: &[Uuid],
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)?;
        if let Some(known) = self.exports()?.get_mut(&workload_id) {
            known.marks.retain(|(mark, _)| !marks.contains(mark));
        }
        Ok(())
    }

    async fn open_export(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
    ) -> CoreResult<BoxedDisk> {
        self.expect_defined(vmid, workload_id)?;
        Ok(self.disk(workload_id, disk_id))
    }

    async fn open_restore(
        &self,
        vmid: u32,
        workload_id: Uuid,
        disk_id: &str,
    ) -> CoreResult<BoxedDisk> {
        self.open_export(vmid, workload_id, disk_id).await
    }

    /// Simulated disks have no content behind them.
    async fn settle_restore(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _progress: &Progress,
    ) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)
    }

    async fn disk_reads(&self, vmid: u32, workload_id: Uuid) -> CoreResult<u64> {
        self.expect_defined(vmid, workload_id)?;
        Ok(0)
    }

    async fn accept_migration(&self, offer: &MigrationOffer) -> CoreResult<()> {
        let spec = &offer.workload;
        match self.write_states()?.entry(spec.vmid) {
            Entry::Occupied(_) => {
                return Err(CoreError::Conflict(format!(
                    "workload {} is already on this host",
                    spec.vmid
                )));
            }
            Entry::Vacant(slot) => slot.insert(StubWorkload {
                id: spec.id,
                status: WorkloadStatus::Stopped,
                memory: Uuid::nil(),
                is_incoming: true,
            }),
        };
        self.specs()?.insert(spec.vmid, spec.clone());
        Ok(())
    }

    /// Takes the memory over and says so.
    async fn open_migration_channel(
        &self,
        vmid: u32,
        workload_id: Uuid,
        _channel: &str,
    ) -> CoreResult<BoxedStream> {
        self.expect_defined(vmid, workload_id)?;
        let (near, mut far) = tokio::io::duplex(64);
        let states = Arc::clone(&self.states);
        tokio::spawn(async move {
            let mut memory = [0u8; 16];
            if far.read_exact(&mut memory).await.is_err() {
                return;
            }
            if let Ok(mut states) = states.write()
                && let Some(entry) = states.get_mut(&vmid)
            {
                entry.memory = Uuid::from_bytes(memory);
            }
            let _ = far.write_all(b"ok").await;
        });
        Ok(Box::pin(near))
    }

    async fn send_migration(
        &self,
        offer: &MigrationOffer,
        link: SharedLink,
        progress: Arc<Progress>,
    ) -> CoreResult<()> {
        let (vmid, id) = (offer.workload.vmid, offer.workload.id);
        self.expect_defined(vmid, id)?;
        progress.restart(16);
        let memory = self.memory(vmid)?.unwrap_or_default();
        let mut stream = link.connect("memory").await?;
        let mut answer = [0u8; 2];
        let sent = async {
            stream.write_all(memory.as_bytes()).await?;
            stream.read_exact(&mut answer).await
        };
        sent.await
            .map_err(|err| CoreError::Unavailable(format!("the transfer broke off: {err}")))?;
        progress.advance(16);
        if let Some(entry) = self.write_states()?.get_mut(&vmid) {
            entry.status = WorkloadStatus::Paused;
        }
        Ok(())
    }

    async fn resume_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
        self.expect_defined(vmid, workload_id)?;
        if let Some(entry) = self.write_states()?.get_mut(&vmid)
            && entry.status == WorkloadStatus::Paused
        {
            entry.status = WorkloadStatus::Running;
        }
        Ok(())
    }

    async fn finish_migration(&self, spec: &Workload) -> CoreResult<()> {
        self.define_workload(spec).await?;
        if let Some(entry) = self.write_states()?.get_mut(&spec.vmid)
            && std::mem::take(&mut entry.is_incoming)
        {
            entry.status = spec.status;
        }
        self.specs()?.insert(spec.vmid, spec.clone());
        Ok(())
    }

    async fn release_workload(&self, spec: &Workload) -> CoreResult<()> {
        self.delete_workload(spec.vmid, spec.id).await
    }

    async fn traces(&self) -> CoreResult<Vec<(u32, Uuid)>> {
        let states = self.read_states()?;
        Ok(states
            .iter()
            .map(|(vmid, entry)| (*vmid, entry.id))
            .collect())
    }
}

/// Cross-platform Phase 1 host OS adapter using safe std/procfs inspection (zero `unsafe`).
#[derive(Debug, Clone)]
pub struct LocalHostOsAdapter {
    default_hostname: String,
    active_boot_env: String,
}

impl Default for LocalHostOsAdapter {
    fn default() -> Self {
        Self {
            default_hostname: "whiter-node-01".to_owned(),
            active_boot_env: "whiter-os-2026.12-a".to_owned(),
        }
    }
}

impl LocalHostOsAdapter {
    pub fn new(default_hostname: impl Into<String>, active_boot_env: impl Into<String>) -> Self {
        Self {
            default_hostname: default_hostname.into(),
            active_boot_env: active_boot_env.into(),
        }
    }

    #[cfg(target_os = "linux")]
    fn sample_memory_mib() -> (u64, u64) {
        let Ok(content) = std::fs::read_to_string("/proc/meminfo") else {
            return (4096, 16384);
        };
        let mut total_kib = None;
        let mut available_kib = None;
        for line in content.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kib = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok());
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                available_kib = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok());
            }
        }
        match (total_kib, available_kib) {
            (Some(total), Some(avail)) if total > 0 => {
                let total_mib = total / 1024;
                let used_mib = total.saturating_sub(avail) / 1024;
                (used_mib, total_mib.max(1))
            }
            _ => (4096, 16384),
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn sample_memory_mib() -> (u64, u64) {
        (4096, 16384)
    }
}

impl HostOsAdapter for LocalHostOsAdapter {
    fn adapter_name(&self) -> &'static str {
        "local-os-phase1"
    }

    fn hostname(&self) -> CoreResult<String> {
        // Names the store would reject (for example non-ASCII Windows names) use the fallback.
        let from_env = ["HOSTNAME", "COMPUTERNAME"].into_iter().find_map(|key| {
            std::env::var(key)
                .ok()
                .filter(|value| validate_node_name(value).is_ok())
        });
        Ok(from_env.unwrap_or_else(|| self.default_hostname.clone()))
    }

    fn sample_local_node(&self) -> CoreResult<ClusterNode> {
        let name = self.hostname()?;
        let (memory_used_mib, memory_total_mib) = Self::sample_memory_mib();
        Ok(ClusterNode {
            name,
            cpu_usage_pct: 12.5,
            memory_used_mib,
            memory_total_mib,
            maintenance_mode: false,
            active_zfs_boot_env: self.active_boot_env.clone(),
            smart_health_pct: 100,
            disk_iops: 0.0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemorySpec, MemoryUnit, WorkloadKind};

    fn spec(vmid: u32, status: WorkloadStatus) -> Workload {
        Workload {
            id: Uuid::new_v4(),
            vmid,
            project_id: "prod-core".to_owned(),
            name: format!("vm-{vmid}"),
            kind: WorkloadKind::KvmVm,
            status,
            node: "node-01".to_owned(),
            vcpus: 1,
            memory: MemorySpec {
                value: 1,
                unit: MemoryUnit::Gb,
            },
            ip_address: None,
            tailscale_dns: None,
            shielded_vtpm: false,
            vm: None,
            container: None,
            stack: None,
            network_policy: Default::default(),
            cpu_control: Default::default(),
            migration: None,
            labels: Default::default(),
            revision: 1,
        }
    }

    fn block_on<T>(
        future: impl Future<Output = CoreResult<T>>,
    ) -> Result<T, Box<dyn std::error::Error>> {
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        Ok(runtime.block_on(future)?)
    }

    #[test]
    fn stub_hypervisor_tracks_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
        block_on(async {
            let backend = StubHypervisorBackend::new();
            assert_eq!(backend.backend_name(), "stub-phase1");
            assert!(backend.capabilities().supports_isolation);
            assert_eq!(backend.runtime_state(100).await?, None);

            let vm = spec(100, WorkloadStatus::Stopped);
            assert!(matches!(
                backend.start_workload(100, vm.id).await,
                Err(CoreError::NotFound(_))
            ));
            backend.define_workload(&vm).await?;
            backend.start_workload(100, vm.id).await?;
            assert_eq!(backend.recorded_state(100)?, Some(WorkloadStatus::Running));
            assert_eq!(backend.list_running().await?, vec![100]);
            assert!(matches!(
                backend.unisolate_workload(100, vm.id).await,
                Err(CoreError::Conflict(_))
            ));

            backend.isolate_workload(100, vm.id).await?;
            assert!(matches!(
                backend.start_workload(100, vm.id).await,
                Err(CoreError::Conflict(_))
            ));
            assert_eq!(backend.recorded_state(100)?, Some(WorkloadStatus::Isolated));
            assert!(backend.list_running().await?.is_empty());

            backend.unisolate_workload(100, vm.id).await?;
            backend.start_workload(100, vm.id).await?;
            backend
                .stop_workload(100, vm.id, StopMode::Graceful, 30)
                .await?;
            assert_eq!(backend.recorded_state(100)?, Some(WorkloadStatus::Stopped));

            backend.delete_workload(100, vm.id).await?;
            backend.delete_workload(100, vm.id).await?;
            assert_eq!(backend.recorded_state(100)?, None);
            Ok(())
        })
    }

    #[test]
    fn stub_hypervisor_refuses_reused_vmid() -> Result<(), Box<dyn std::error::Error>> {
        block_on(async {
            let backend = StubHypervisorBackend::new();
            let vm = spec(100, WorkloadStatus::Running);
            let stale = Uuid::new_v4();
            backend.define_workload(&vm).await?;
            backend.define_workload(&vm).await?;

            let attempts = [
                backend
                    .define_workload(&spec(100, WorkloadStatus::Stopped))
                    .await,
                backend.start_workload(100, stale).await,
                backend.stop_workload(100, stale, StopMode::Force, 0).await,
                backend.isolate_workload(100, stale).await,
                backend.unisolate_workload(100, stale).await,
                backend.delete_workload(100, stale).await,
            ];
            for attempt in attempts {
                assert!(matches!(attempt, Err(CoreError::Conflict(_))));
            }
            assert_eq!(
                backend.runtime_state(100).await?,
                Some(WorkloadStatus::Running)
            );
            Ok(())
        })
    }

    #[test]
    fn local_host_os_adapter_samples_valid_node() -> CoreResult<()> {
        let adapter = LocalHostOsAdapter::new("node-fallback", "whiter-os-a");
        assert_eq!(adapter.adapter_name(), "local-os-phase1");
        let node = adapter.sample_local_node()?;
        assert!(!node.name.is_empty());
        assert!(node.memory_total_mib > 0);
        assert!(node.smart_health_pct <= 100);
        Ok(())
    }
}
