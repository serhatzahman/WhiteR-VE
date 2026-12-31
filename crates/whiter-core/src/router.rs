//! Backend that hands every workload to the backend for its kind.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use uuid::Uuid;

use crate::{
    BoxedDisk, BoxedStream, CloneSource, ContainerUsage, CoreError, CoreResult, CpuControl,
    DiskMoveProgress, DiskMoveStart, ExportMarks, GuestInterface, GuestProvisioning, HostFile,
    HostPciDevice, HypervisorBackend, HypervisorCapabilities, ImageUpdate, MigrationOffer,
    PoolBenchmark, Progress, RescueBootSpec, ServiceStatus, SharedLink, StackConfig, StackSecrets,
    StopMode, StoragePoolStatus, TakenSnapshot, TerminalRequest, TerminalSession, UsbPassthrough,
    VmDevice, Workload, WorkloadKind, WorkloadStatus,
};

/// Runs virtual machines, system containers, and Compose stacks on one host.
pub struct RoutingBackend {
    vms: Arc<dyn HypervisorBackend>,
    containers: Arc<dyn HypervisorBackend>,
    stacks: Arc<dyn HypervisorBackend>,
    /// Kind of every defined workload, because most calls only name its `vmid`.
    kinds: Mutex<HashMap<u32, WorkloadKind>>,
}

impl RoutingBackend {
    pub fn new(
        vms: Arc<dyn HypervisorBackend>,
        containers: Arc<dyn HypervisorBackend>,
        stacks: Arc<dyn HypervisorBackend>,
    ) -> Self {
        Self {
            vms,
            containers,
            stacks,
            kinds: Mutex::default(),
        }
    }

    fn kinds(&self) -> MutexGuard<'_, HashMap<u32, WorkloadKind>> {
        // Single insertions and removals cannot leave the map inconsistent.
        self.kinds.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn of_kind(&self, kind: WorkloadKind) -> &Arc<dyn HypervisorBackend> {
        match kind {
            WorkloadKind::KvmVm => &self.vms,
            WorkloadKind::LxcCt => &self.containers,
            WorkloadKind::OciCompose => &self.stacks,
        }
    }

    fn find(&self, vmid: u32) -> Option<&Arc<dyn HypervisorBackend>> {
        let kind = self.kinds().get(&vmid).copied();
        kind.map(|kind| self.of_kind(kind))
    }

    fn backend(&self, vmid: u32) -> CoreResult<&Arc<dyn HypervisorBackend>> {
        self.find(vmid).ok_or_else(|| {
            CoreError::NotFound(format!("workload {vmid} is not defined on the hypervisor"))
        })
    }
}

/// Methods whose first argument is the `vmid` that decides about the backend.
macro_rules! route {
    ($($name:ident(vmid $(, $arg:ident: $type:ty)*) -> $result:ty;)*) => {
        #[async_trait]
        impl HypervisorBackend for RoutingBackend {
            $(async fn $name(&self, vmid: u32 $(, $arg: $type)*) -> CoreResult<$result> {
                self.backend(vmid)?.$name(vmid $(, $arg)*).await
            })*

            fn backend_name(&self) -> &'static str {
                "kvm-lxc-oci"
            }

            fn capabilities(&self) -> HypervisorCapabilities {
                HypervisorCapabilities {
                    runs_containers: self.containers.capabilities().runs_containers,
                    ..self.vms.capabilities()
                }
            }

            async fn define_workload(&self, spec: &Workload) -> CoreResult<()> {
                {
                    let mut kinds = self.kinds();
                    if kinds.get(&spec.vmid).is_some_and(|kind| *kind != spec.kind) {
                        return Err(CoreError::Conflict(format!(
                            "vmid {} belongs to a different workload",
                            spec.vmid
                        )));
                    }
                    // Kept even if the backend refuses, so that partial definitions can be deleted.
                    kinds.insert(spec.vmid, spec.kind);
                }
                self.of_kind(spec.kind).define_workload(spec).await
            }

            async fn delete_workload(&self, vmid: u32, workload_id: Uuid) -> CoreResult<()> {
                let Some(backend) = self.find(vmid) else {
                    return Ok(());
                };
                backend.delete_workload(vmid, workload_id).await?;
                self.kinds().remove(&vmid);
                Ok(())
            }

            async fn runtime_state(&self, vmid: u32) -> CoreResult<Option<WorkloadStatus>> {
                match self.find(vmid) {
                    Some(backend) => backend.runtime_state(vmid).await,
                    None => Ok(None),
                }
            }

            async fn tailscale_name(&self, vmid: u32) -> CoreResult<Option<String>> {
                match self.find(vmid) {
                    Some(backend) => backend.tailscale_name(vmid).await,
                    None => Ok(None),
                }
            }

            async fn list_running(&self) -> CoreResult<Vec<u32>> {
                let mut running = Vec::new();
                for backend in [&self.vms, &self.containers, &self.stacks] {
                    running.extend(backend.list_running().await?);
                }
                running.sort_unstable();
                Ok(running)
            }

            async fn start_rescue(
                &self,
                workload_id: Uuid,
                spec: &RescueBootSpec,
            ) -> CoreResult<()> {
                self.backend(spec.vmid)?.start_rescue(workload_id, spec).await
            }

            async fn storage_pools(&self) -> CoreResult<Vec<StoragePoolStatus>> {
                match self.vms.storage_pools().await {
                    // All kinds of workloads share the pools.
                    Err(CoreError::Unsupported(_)) => self.containers.storage_pools().await,
                    pools => pools,
                }
            }

            async fn measure_pool(&self, pool: &str) -> CoreResult<PoolBenchmark> {
                match self.vms.measure_pool(pool).await {
                    Err(CoreError::Unsupported(_)) => self.containers.measure_pool(pool).await,
                    result => result,
                }
            }

            async fn adopt_workload(&self, spec: &Workload, files: &[HostFile]) -> CoreResult<()> {
                self.kinds().insert(spec.vmid, spec.kind);
                self.of_kind(spec.kind).adopt_workload(spec, files).await
            }

            async fn accept_migration(&self, offer: &MigrationOffer) -> CoreResult<()> {
                let spec = &offer.workload;
                self.of_kind(spec.kind).accept_migration(offer).await?;
                self.kinds().insert(spec.vmid, spec.kind);
                Ok(())
            }

            async fn send_migration(
                &self,
                offer: &MigrationOffer,
                link: SharedLink,
                progress: Arc<Progress>,
            ) -> CoreResult<()> {
                let backend = self.of_kind(offer.workload.kind);
                backend.send_migration(offer, link, progress).await
            }

            async fn finish_migration(&self, spec: &Workload) -> CoreResult<()> {
                self.kinds().insert(spec.vmid, spec.kind);
                self.of_kind(spec.kind).finish_migration(spec).await
            }

            async fn release_workload(&self, spec: &Workload) -> CoreResult<()> {
                self.of_kind(spec.kind).release_workload(spec).await?;
                self.kinds().remove(&spec.vmid);
                Ok(())
            }

            async fn traces(&self) -> CoreResult<Vec<(u32, Uuid)>> {
                let mut traces = Vec::new();
                for backend in [&self.vms, &self.containers, &self.stacks] {
                    traces.extend(backend.traces().await?);
                }
                Ok(traces)
            }

            async fn host_pci_devices(&self) -> CoreResult<Vec<HostPciDevice>> {
                self.vms.host_pci_devices().await
            }

            async fn set_sriov_vfs(&self, address: &str, count: u16) -> CoreResult<()> {
                self.vms.set_sriov_vfs(address, count).await
            }
        }
    };
}

route! {
    start_workload(vmid, id: Uuid) -> ();
    stop_workload(vmid, id: Uuid, mode: StopMode, timeout_secs: u64) -> ();
    isolate_workload(vmid, id: Uuid) -> ();
    unisolate_workload(vmid, id: Uuid) -> ();
    provision_workload(vmid, id: Uuid, provisioning: Option<&GuestProvisioning>) -> ();
    discard_provisioning(vmid, id: Uuid) -> ();
    attach_device(vmid, id: Uuid, device: &VmDevice) -> ();
    detach_device(vmid, id: Uuid, device_id: &str) -> ();
    update_device(vmid, id: Uuid, device: &VmDevice) -> ();
    grow_disk(vmid, id: Uuid, disk_id: &str, size_gib: u32) -> ();
    clone_workload(vmid, id: Uuid, source: &CloneSource, provisioning: Option<&GuestProvisioning>)
        -> ();
    convert_to_template(vmid, id: Uuid) -> ();
    take_snapshot(vmid, id: Uuid, name: &str) -> TakenSnapshot;
    restore_snapshot(vmid, id: Uuid, name: &str, disks: &[String], stack: Option<&StackConfig>)
        -> ();
    delete_snapshot(vmid, id: Uuid, name: &str) -> ();
    resize_memory(vmid, id: Uuid, target_mib: u64) -> ();
    begin_disk_move(vmid, id: Uuid, disk_id: &str, target_pool: &str) -> DiskMoveStart;
    disk_move_progress(vmid, id: Uuid, disk_id: &str) -> DiskMoveProgress;
    finish_disk_move(vmid, id: Uuid, disk_id: &str) -> ();
    cancel_disk_move(vmid, id: Uuid, disk_id: &str) -> ();
    freeze_guest(vmid, id: Uuid, max_secs: u64) -> u32;
    thaw_guest(vmid, id: Uuid) -> u32;
    guest_interfaces(vmid, id: Uuid) -> Vec<GuestInterface>;
    deploy_stack(vmid, id: Uuid, stack: &StackConfig, secrets: &StackSecrets) -> ();
    newer_images(vmid, id: Uuid, stack: &StackConfig, secrets: &StackSecrets) -> Vec<ImageUpdate>;
    interrupt_deployment(vmid, id: Uuid) -> ();
    service_status(vmid, id: Uuid) -> Vec<ServiceStatus>;
    logs(vmid, id: Uuid, service: Option<&str>, lines: u32) -> String;
    open_terminal(vmid, id: Uuid, request: &TerminalRequest) -> TerminalSession;
    open_display(vmid, id: Uuid) -> TerminalSession;
    set_limits(vmid, id: Uuid, vcpus: u16, memory_mib: u64) -> ();
    set_cpu_control(vmid, id: Uuid, control: &CpuControl) -> ();
    set_usb_devices(vmid, id: Uuid, devices: &[UsbPassthrough]) -> ();
    workload_usage(vmid, id: Uuid) -> ContainerUsage;
    host_files(vmid, id: Uuid) -> Vec<HostFile>;
    offer_migration(vmid, id: Uuid) -> MigrationOffer;
    open_migration_channel(vmid, id: Uuid, channel: &str) -> BoxedStream;
    resume_workload(vmid, id: Uuid) -> ();
    begin_export(vmid, id: Uuid) -> MigrationOffer;
    export_marks(vmid, id: Uuid) -> Vec<Uuid>;
    begin_marked_export(vmid, id: Uuid, marks: &ExportMarks) -> MigrationOffer;
    export_changes(vmid, id: Uuid, disk_id: &str) -> Option<Vec<Range<u64>>>;
    drop_export_marks(vmid, id: Uuid, marks: &[Uuid]) -> ();
    open_export(vmid, id: Uuid, disk_id: &str) -> BoxedDisk;
    end_export(vmid, id: Uuid) -> ();
    open_restore(vmid, id: Uuid, disk_id: &str) -> BoxedDisk;
    settle_restore(vmid, id: Uuid, progress: &Progress) -> ();
    disk_reads(vmid, id: Uuid) -> u64;
}

/// Stands in for a backend this host cannot provide. It refuses everything with the reason.
pub struct UnavailableBackend {
    reason: String,
    /// A witness has no storage pools, which is not an error.
    witness: bool,
}

impl UnavailableBackend {
    pub const NAME: &str = "unavailable";

    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            witness: false,
        }
    }

    /// For a host that runs nothing on purpose and only counts for the majority of its cluster.
    pub fn witness() -> Self {
        Self {
            reason: "this host is a witness: it runs nothing, and only counts for the majority \
                     of the cluster"
                .to_owned(),
            witness: true,
        }
    }

    fn refuse(&self) -> CoreResult<()> {
        Err(CoreError::Unsupported(self.reason.clone()))
    }
}

#[async_trait]
impl HypervisorBackend for UnavailableBackend {
    fn backend_name(&self) -> &'static str {
        Self::NAME
    }

    fn capabilities(&self) -> HypervisorCapabilities {
        HypervisorCapabilities {
            runs_vms: false,
            runs_containers: false,
            supports_live_migration: false,
            supports_hotplug: false,
            supports_vtpm: false,
            supports_isolation: false,
        }
    }

    async fn define_workload(&self, _spec: &Workload) -> CoreResult<()> {
        self.refuse()
    }

    async fn start_workload(&self, _vmid: u32, _id: Uuid) -> CoreResult<()> {
        self.refuse()
    }

    async fn stop_workload(
        &self,
        _vmid: u32,
        _id: Uuid,
        _mode: StopMode,
        _timeout_secs: u64,
    ) -> CoreResult<()> {
        self.refuse()
    }

    /// Its data may still exist, so it must not be forgotten.
    async fn delete_workload(&self, _vmid: u32, _id: Uuid) -> CoreResult<()> {
        self.refuse()
    }

    async fn isolate_workload(&self, _vmid: u32, _id: Uuid) -> CoreResult<()> {
        self.refuse()
    }

    async fn unisolate_workload(&self, _vmid: u32, _id: Uuid) -> CoreResult<()> {
        self.refuse()
    }

    async fn runtime_state(&self, _vmid: u32) -> CoreResult<Option<WorkloadStatus>> {
        Ok(None)
    }

    async fn list_running(&self) -> CoreResult<Vec<u32>> {
        Ok(Vec::new())
    }

    async fn adopt_workload(&self, _spec: &Workload, _files: &[HostFile]) -> CoreResult<()> {
        self.refuse()
    }

    async fn accept_migration(&self, _offer: &MigrationOffer) -> CoreResult<()> {
        self.refuse()
    }

    async fn release_workload(&self, _spec: &Workload) -> CoreResult<()> {
        self.refuse()
    }

    async fn storage_pools(&self) -> CoreResult<Vec<StoragePoolStatus>> {
        if self.witness {
            return Ok(Vec::new());
        }
        Err(CoreError::Unsupported(self.reason.clone()))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::{MemorySpec, MemoryUnit, StubHypervisorBackend};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn workload(vmid: u32, kind: WorkloadKind) -> CoreResult<Workload> {
        Ok(Workload {
            id: Uuid::new_v4(),
            vmid,
            project_id: "p".to_owned(),
            name: "w".to_owned(),
            kind,
            status: WorkloadStatus::Stopped,
            node: "n".to_owned(),
            vcpus: 1,
            memory: MemorySpec::new(256, MemoryUnit::Mb)?,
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
            revision: 0,
        })
    }

    #[test]
    fn workloads_reach_the_backend_of_their_kind() -> TestResult {
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        runtime.block_on(async {
            let backends: Vec<_> = (0..3)
                .map(|_| Arc::new(StubHypervisorBackend::new()))
                .collect();
            let [vms, containers, stacks] = backends.as_slice() else {
                return Err("three backends".into());
            };
            let router = RoutingBackend::new(vms.clone(), containers.clone(), stacks.clone());
            let vm = workload(100, WorkloadKind::KvmVm)?;
            let container = workload(101, WorkloadKind::LxcCt)?;
            let stack = workload(102, WorkloadKind::OciCompose)?;
            for (workload, backend) in [(&vm, vms), (&container, containers), (&stack, stacks)] {
                router.define_workload(workload).await?;
                router.start_workload(workload.vmid, workload.id).await?;
                assert_eq!(
                    backend.recorded_state(workload.vmid)?,
                    Some(WorkloadStatus::Running)
                );
            }
            assert_eq!(router.list_running().await?, [100, 101, 102]);
            assert_eq!(vms.recorded_state(101)?, None);

            // The kind of a defined workload cannot change.
            assert!(
                router
                    .define_workload(&workload(101, WorkloadKind::KvmVm)?)
                    .await
                    .is_err()
            );
            router.delete_workload(101, container.id).await?;
            router.delete_workload(101, container.id).await?;
            assert_eq!(router.runtime_state(101).await?, None);
            assert!(router.start_workload(101, container.id).await.is_err());
            router
                .define_workload(&workload(101, WorkloadKind::KvmVm)?)
                .await?;
            Ok(())
        })
    }

    /// The names of the functions in a piece of source. With `calls`, the lines of `route!`
    /// count as well.
    fn names(source: &str, calls: bool) -> BTreeSet<&str> {
        let found = source.lines().filter_map(|line| {
            let line = line.trim_start();
            let line = line.strip_prefix("async ").unwrap_or(line);
            let rest = match line.strip_prefix("fn ") {
                Some(rest) => rest,
                None if calls => line,
                None => return None,
            };
            let (name, _) = rest.split_once('(')?;
            let is_name = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
            (!name.is_empty() && name.bytes().all(is_name)).then_some(name)
        });
        found.collect()
    }

    /// A call that is forgotten here answers that the hypervisor cannot do it, and only on real
    /// hosts, which no test of the API runs on.
    #[test]
    fn every_call_of_a_backend_is_passed_on() -> TestResult {
        let all = include_str!("lib.rs");
        let (_, backend) = all
            .split_once("pub trait HypervisorBackend")
            .ok_or("the trait")?;
        let (backend, _) = backend.split_once("\n}\n").ok_or("the end of the trait")?;
        let own = include_str!("router.rs");
        let (router, _) = own
            .split_once("pub struct UnavailableBackend")
            .ok_or("the router")?;
        let passed_on = names(router, true);
        let known = names(backend, false);
        assert!(known.len() > 60, "the trait was not read");
        let forgotten: Vec<&str> = known.difference(&passed_on).copied().collect();
        assert_eq!(forgotten, Vec::<&str>::new());
        Ok(())
    }
}
