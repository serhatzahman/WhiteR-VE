//! VMs that run from a backup: right after a disaster, or to see whether the backup works.
//!
//! The daemon serves the disks of the backup, and the VM writes to new ones. After an instant
//! recovery the rest is copied while the VM runs. A test runs without any connection to the
//! outside and is removed afterwards.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, info, warn};
use uuid::Uuid;
use whiter_backup::{BACKUPS, Point, nbd};
use whiter_core::{
    CoreResult, MigrationOffer, NetworkPolicy, NicNetwork, Record, Records, StorageKind,
    StoragePoolStatus, Workload, WorkloadKind, WorkloadStatus,
};

use super::Opened;
use super::points::stored_disk;
use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::copies::{NewIdentity, Placement, blocking, now_text};
use crate::error::ApiError;
use crate::handlers::workloads::{audit_target, load_operable};
use crate::request::RequestMeta;
use crate::tasks::Task;

const ACTION_SETTLE: &str = "backup.settle";
const TEST_POLL: Duration = Duration::from_secs(3);
/// A firmware that finds nothing to boot reads much less.
const BOOT_BYTES: u64 = 16 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Purpose {
    Instant,
    Test,
}

/// A VM that still needs a backup to run.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Recovery {
    /// As it was in the beginning.
    workload: Workload,
    pub(super) repository: String,
    /// Workload the backup was made of.
    original: Uuid,
    point: Uuid,
    purpose: Purpose,
    /// Whether everything is copied without being asked.
    settle: bool,
    node: String,
    #[serde(default)]
    last_error: Option<String>,
}

impl Record for Recovery {
    const KIND: &'static str = "backup_recovery";

    fn key(&self) -> String {
        self.workload.id.to_string()
    }
}

#[cfg(unix)]
type Server = nbd::Server;
/// Never created, because there is no hypervisor that could use it either.
#[cfg(not(unix))]
struct Server;

/// What this host does for such VMs.
#[derive(Default)]
pub(crate) struct Recoveries {
    servers: Mutex<HashMap<Uuid, Server>>,
    /// Those that are being copied or tested.
    active: Mutex<HashSet<Uuid>>,
}

impl Recoveries {
    fn servers(&self) -> MutexGuard<'_, HashMap<Uuid, Server>> {
        self.servers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn active(&self) -> MutexGuard<'_, HashSet<Uuid>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Keeps a recovery in [`Recoveries::active`].
struct Active {
    state: AppState,
    id: Uuid,
}

impl Active {
    fn begin(state: &AppState, id: Uuid) -> Option<Self> {
        let is_new = state.runtime.recoveries.active().insert(id);
        is_new.then(|| Self {
            state: state.clone(),
            id,
        })
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.state.runtime.recoveries.active().remove(&self.id);
    }
}

impl AppState {
    fn recovery_socket(&self, id: Uuid) -> Result<PathBuf, ApiError> {
        let dir = self.recovery_dir.as_ref().ok_or_else(|| {
            ApiError::Unsupported("this host cannot run workloads from backups".to_owned())
        })?;
        Ok(dir.join(format!("{id}.sock")))
    }

    /// Makes the backup of a recovery available to its VM. Nothing happens if it is already.
    async fn serve(&self, recovery: &Recovery) -> Result<(), ApiError> {
        let id = recovery.workload.id;
        if self.runtime.recoveries.servers().contains_key(&id) {
            return Ok(());
        }
        let socket = self.recovery_socket(id)?;
        let opened = self.open_repository(&recovery.repository).await?;
        if opened.connected_by.is_some() {
            opened.close().await;
            return Err(ApiError::Conflict(format!(
                "connect repository '{}' first, because its disk has to stay",
                recovery.repository
            )));
        }
        let shelf = opened.shelf();
        let (original, point) = (recovery.original, recovery.point);
        let exports = blocking(move || {
            let store = &shelf.store;
            store.hold(&shelf.source, original, point, id)?;
            let point = store.point(&shelf.source, original, Some(point))?;
            let exports = nbd::Exports::default();
            for image in &point.disks {
                exports.insert(image.id.clone(), stored_disk(&shelf, &point, &image.id)?);
            }
            Ok(exports)
        });
        let server = start_server(&socket, exports.await?)?;
        self.runtime.recoveries.servers().insert(id, server);
        Ok(())
    }

    /// Forgets a recovery that is not needed any more.
    async fn end_recovery(&self, recovery: &Recovery) -> Result<(), ApiError> {
        let id = recovery.workload.id;
        self.runtime.recoveries.servers().remove(&id);
        match self.open_repository(&recovery.repository).await {
            Ok(opened) => {
                let shelf = opened.shelf();
                let (original, point) = (recovery.original, recovery.point);
                let released =
                    blocking(move || shelf.store.release(BACKUPS, original, point, id)).await;
                opened.close().await;
                released?;
            }
            // The backup can only be deleted after its protection has ended anyway.
            Err(err) => warn!(error = %err, "a backup stays marked as being in use"),
        }
        self.store.delete_record::<Recovery>(&id.to_string())?;
        Ok(())
    }

    fn recovery_of(&self, id: Uuid) -> CoreResult<Option<Recovery>> {
        self.store.record(&id.to_string())
    }

    /// Has to come before every start.
    pub(crate) async fn prepare_start(&self, id: Uuid) -> Result<(), ApiError> {
        match self.recovery_of(id)? {
            Some(recovery) => self.serve(&recovery).await,
            None => Ok(()),
        }
    }

    /// Call this after a workload was deleted.
    pub(crate) async fn forget_recovery(&self, id: Uuid) -> Result<(), ApiError> {
        match self.recovery_of(id)? {
            Some(recovery) => self.end_recovery(&recovery).await,
            None => Ok(()),
        }
    }

    /// Creates a VM whose disks show the content of the backup. It still has to be started.
    pub(super) async fn restore_instantly(
        &self,
        mut offer: MigrationOffer,
        point: &Point,
        opened: &Opened,
        settle: bool,
    ) -> Result<Workload, ApiError> {
        let id = offer.workload.id;
        let recovery = Recovery {
            workload: offer.workload.clone(),
            repository: opened.record.name.clone(),
            original: point.workload.id,
            point: point.id,
            purpose: Purpose::Instant,
            settle,
            node: self.node.clone(),
            last_error: None,
        };
        let pools = self.hypervisor.storage_pools().await?;
        let disks = offer.workload.vm.iter().flat_map(|vm| &vm.disks);
        for disk in disks {
            let pool = pools.iter().find(|pool| pool.name == disk.pool);
            if pool.is_some_and(|pool| pool.kind != StorageKind::Directory) {
                return Err(ApiError::Unsupported(format!(
                    "storage pool '{}' is not a directory, so a VM cannot run there while its \
                     backup is still being copied. Restore it without that",
                    disk.pool
                )));
            }
        }
        // Until the workload exists, it looks as if it had been deleted.
        if opened.connected_by.is_some() {
            return Err(ApiError::Conflict(
                "connect the repository first, because its disk has to stay".to_owned(),
            ));
        }
        let _active = Active::begin(self, id);
        offer.backing = Some(self.backing(&recovery)?);
        self.store.create_record(&recovery)?;
        let restored = async {
            self.serve(&recovery).await?;
            let progress = whiter_core::Progress::default();
            self.restore(offer, point, &opened.shelf(), &progress).await
        };
        let restored = restored.await;
        if restored.is_err()
            && let Err(err) = self.end_recovery(&recovery).await
        {
            warn!(error = %err, "failed to clean up after an instant recovery");
        }
        restored
    }

    fn backing(&self, recovery: &Recovery) -> Result<String, ApiError> {
        let socket = self.recovery_socket(recovery.workload.id)?;
        let socket = socket.to_str().map(str::to_owned);
        socket.ok_or_else(|| ApiError::Internal("the path of a socket is not UTF-8".to_owned()))
    }

    /// Serves the backups of VMs that may still be running. Call this at startup, before anything
    /// else happens to workloads.
    pub async fn resume_recoveries(&self) -> CoreResult<()> {
        let recoveries: Vec<Recovery> = self.store.records()?;
        for recovery in recoveries {
            if !self.is_mine(&recovery)? || recovery.purpose == Purpose::Test {
                continue;
            }
            if let Err(err) = self.serve(&recovery).await {
                let vmid = recovery.workload.vmid;
                warn!(vmid, error = %err, "the backup a VM runs from is not available");
            }
        }
        Ok(())
    }

    /// Whether this host has to take care of a recovery.
    fn is_mine(&self, recovery: &Recovery) -> CoreResult<bool> {
        let workloads = self.store.list_workloads()?;
        let known = workloads.iter().find(|w| w.id == recovery.workload.id);
        Ok(match known {
            Some(workload) => self.is_local(workload),
            None => recovery.node == self.node,
        })
    }

    /// Goes on with recoveries, and removes what is left of those that were broken off. Call this
    /// regularly.
    pub async fn care_for_recoveries(&self) -> CoreResult<()> {
        let recoveries: Vec<Recovery> = self.store.records()?;
        for recovery in recoveries {
            let id = recovery.workload.id;
            if !self.is_mine(&recovery)? || self.runtime.recoveries.active().contains(&id) {
                continue;
            }
            let vmid = recovery.workload.vmid;
            let result = match recovery.purpose {
                Purpose::Test => {
                    info!(vmid, "removing a test that was broken off");
                    self.remove_test(&recovery).await
                }
                Purpose::Instant => self.care_for(&recovery).await,
            };
            if let Err(err) = result {
                warn!(vmid, error = %err, "a recovery cannot go on");
            }
        }
        Ok(())
    }

    async fn care_for(&self, recovery: &Recovery) -> Result<(), ApiError> {
        let id = recovery.workload.id;
        let workloads = self.store.list_workloads()?;
        let Some(workload) = workloads.into_iter().find(|w| w.id == id) else {
            return self.end_recovery(recovery).await;
        };
        self.serve(recovery).await?;
        // While it is stopped, copying would keep it from being started.
        if recovery.settle && workload.status == WorkloadStatus::Running {
            let auth = AuthContext::system("recovery", RequestMeta::internal());
            let _task = self.begin_settle(&auth, &workload)?;
        }
        Ok(())
    }

    fn begin_settle(
        &self,
        auth: &AuthContext,
        workload: &Workload,
    ) -> Result<(StatusCode, Json<Task>), ApiError> {
        let (vmid, id) = (workload.vmid, workload.id);
        let recovery = self.recovery_of(id)?.ok_or_else(|| {
            ApiError::Conflict(format!("workload {vmid} does not run from a backup"))
        })?;
        let active = Active::begin(self, id)
            .ok_or_else(|| ApiError::Conflict("the backup is already being copied".to_owned()))?;
        let target = audit_target(workload);
        let scope = AuditScope::begin(self, auth, &workload.project_id, ACTION_SETTLE, &target)?;
        let state = self.clone();
        Ok(self.runtime.tasks.spawn(scope, |progress| async move {
            let _active = active;
            state.serve(&recovery).await?;
            let guard = state.runtime.lock_workload(vmid).await;
            let current = state.store.get_workload(vmid)?;
            let current = current.filter(|current| current.id == id);
            let current =
                current.ok_or_else(|| ApiError::Conflict("the workload is gone".to_owned()))?;
            // Others may use a running VM meanwhile, but not start a stopped one.
            let _guard = (current.status != WorkloadStatus::Running).then_some(guard);
            let settled = state.hypervisor.settle_restore(vmid, id, &progress).await;
            if let Err(err) = settled {
                let reason = err.to_string();
                let noted = state
                    .store
                    .change_record::<Recovery>(&id.to_string(), |recovery| {
                        recovery.last_error = Some(reason.clone());
                        Ok(())
                    });
                if let Err(err) = noted {
                    debug!(vmid, error = %err, "the recovery is gone");
                }
                return Err(err.into());
            }
            state.end_recovery(&recovery).await?;
            Ok(Value::Null)
        }))
    }
}

#[cfg(unix)]
fn start_server(socket: &std::path::Path, exports: nbd::Exports) -> Result<Server, ApiError> {
    use std::os::unix::fs::DirBuilderExt;

    if let Some(dir) = socket.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|err| ApiError::Internal(format!("failed to create {dir:?}: {err}")))?;
    }
    Ok(nbd::Server::start(socket, exports)?)
}

#[cfg(not(unix))]
fn start_server(_socket: &std::path::Path, _exports: nbd::Exports) -> Result<Server, ApiError> {
    Err(ApiError::Unsupported(
        "workloads can only run from backups on Linux".to_owned(),
    ))
}

/// Copies everything a VM still reads from its backup.
pub(crate) async fn settle(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    let workload = load_operable(&state, &auth, vmid, ACTION_SETTLE)?;
    state.begin_settle(&auth, &workload)
}

#[derive(Serialize)]
pub(crate) struct RecoveryView {
    vmid: u32,
    workload_id: Uuid,
    name: String,
    project_id: String,
    repository: String,
    point: Uuid,
    purpose: Purpose,
    settles_on_its_own: bool,
    last_error: Option<String>,
}

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<RecoveryView>>, ApiError> {
    let mut recoveries: Vec<Recovery> = state.store.records()?;
    recoveries.retain(|recovery| auth.can_access_project(&recovery.workload.project_id));
    let view = |recovery: Recovery| RecoveryView {
        vmid: recovery.workload.vmid,
        workload_id: recovery.workload.id,
        name: recovery.workload.name,
        project_id: recovery.workload.project_id,
        repository: recovery.repository,
        point: recovery.point,
        purpose: recovery.purpose,
        settles_on_its_own: recovery.settle,
        last_error: recovery.last_error,
    };
    Ok(Json(recoveries.into_iter().map(view).collect()))
}

// Tests.

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestSettings {
    /// How long the guest agent may take to answer.
    #[serde(default = "default_wait")]
    wait_secs: u32,
}

fn default_wait() -> u32 {
    180
}

impl TestSettings {
    pub(crate) fn validate(&self) -> Result<(), ApiError> {
        if (1..=3600).contains(&self.wait_secs) {
            return Ok(());
        }
        Err(ApiError::BadRequest(
            "a test can wait for up to 3600 seconds".to_owned(),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TestOutcome {
    /// The system in the backup has started, and its guest agent has answered.
    Answered,
    /// Something has started, but there is no guest agent that could say more.
    Started,
    /// The content is complete. Containers and templates are not started.
    Readable,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct TestResult {
    point: Uuid,
    tested_utc: String,
    outcome: TestOutcome,
    detail: String,
}

impl TestResult {
    pub(crate) fn failure(&self) -> Option<String> {
        (self.outcome == TestOutcome::Failed).then(|| self.detail.clone())
    }
}

/// The last test of a workload in a repository.
#[derive(Serialize, Deserialize)]
struct LastTest {
    repository: String,
    workload: Uuid,
    result: TestResult,
}

impl Record for LastTest {
    const KIND: &'static str = "backup_test";

    fn key(&self) -> String {
        test_key(&self.repository, self.workload)
    }
}

fn test_key(repository: &str, workload: Uuid) -> String {
    format!("{repository}/{workload}")
}

impl AppState {
    pub(super) fn last_test(
        &self,
        repository: &str,
        workload: Uuid,
    ) -> CoreResult<Option<TestResult>> {
        let test: Option<LastTest> = self.store.record(&test_key(repository, workload))?;
        Ok(test.map(|test| test.result))
    }

    /// Finds out whether a backup works. That it does not is a result as well.
    pub(super) async fn test_point(
        &self,
        opened: &Opened,
        point: &Point,
        settings: &TestSettings,
    ) -> TestResult {
        let workload = &point.workload;
        let is_template = workload.vm.as_ref().is_some_and(|vm| vm.template);
        let tested = if workload.kind == WorkloadKind::KvmVm && !is_template {
            self.run_test(opened, point, settings).await
        } else {
            let (shelf, original, id) = (opened.shelf(), workload.id, point.id);
            let progress = whiter_core::Progress::default();
            blocking(move || shelf.store.check(&shelf.source, original, id, &progress))
                .await
                .map(|()| (TestOutcome::Readable, "everything can be read".to_owned()))
        };
        let (outcome, detail) =
            tested.unwrap_or_else(|err| (TestOutcome::Failed, err.public_message().to_owned()));
        if outcome == TestOutcome::Failed {
            warn!(
                vmid = workload.vmid,
                detail, "a backup did not pass its test"
            );
        }
        let result = TestResult {
            point: point.id,
            tested_utc: now_text(),
            outcome,
            detail,
        };
        let noted = self.store.put_record(&LastTest {
            repository: opened.record.name.clone(),
            workload: workload.id,
            result: result.clone(),
        });
        if let Err(err) = noted {
            warn!(error = %err, "the result of a test could not be stored");
        }
        result
    }

    /// A number that nobody would choose.
    async fn free_vmid(&self) -> Result<u32, ApiError> {
        let traces = self.hypervisor.traces().await?;
        let workloads = self.store.list_workloads()?;
        let recoveries: Vec<Recovery> = self.store.records()?;
        let is_used = |vmid: u32| {
            traces.iter().any(|(known, _)| *known == vmid)
                || workloads.iter().any(|known| known.vmid == vmid)
                || recoveries.iter().any(|known| known.workload.vmid == vmid)
        };
        let mut candidates = whiter_core::validate::VMID_RANGE.rev();
        candidates
            .find(|vmid| !is_used(*vmid))
            .ok_or_else(|| ApiError::Conflict("there is no free number for a VM".to_owned()))
    }

    async fn run_test(
        &self,
        opened: &Opened,
        point: &Point,
        settings: &TestSettings,
    ) -> Result<(TestOutcome, String), ApiError> {
        let pools = self.hypervisor.storage_pools().await?;
        let scratch = scratch_pool(&pools).ok_or_else(|| {
            ApiError::Unsupported("tests need a storage pool that is available".to_owned())
        })?;
        let original = &point.workload;
        let disks = original.vm.iter().flat_map(|vm| &vm.disks);
        let id = Uuid::new_v4();
        let placement = Placement {
            vmid: self.free_vmid().await?,
            project_id: original.project_id.clone(),
            pools: disks
                .map(|disk| (disk.pool.clone(), scratch.name.clone()))
                .collect(),
            networks: BTreeMap::new(),
            copy_as: Some(NewIdentity { id, name: None }),
        };
        let mut offer = placement.offer(point, &self.node)?;
        // Two of the same must not meet, and nobody shall notice the test.
        offer.workload.network_policy = NetworkPolicy::default();
        for nic in offer.workload.vm.iter_mut().flat_map(|vm| &mut vm.nics) {
            nic.network = NicNetwork::Isolated;
        }
        let recovery = Recovery {
            workload: offer.workload.clone(),
            repository: opened.record.name.clone(),
            original: original.id,
            point: point.id,
            purpose: Purpose::Test,
            settle: false,
            node: self.node.clone(),
            last_error: None,
        };
        let _active = Active::begin(self, id);
        offer.backing = Some(self.backing(&recovery)?);
        self.store.create_record(&recovery)?;
        let result = self.watch_test(&recovery, &offer, point, settings).await;
        if let Err(err) = self.remove_test(&recovery).await {
            warn!(error = %err, "failed to remove a test, trying again later");
        }
        result
    }

    async fn watch_test(
        &self,
        recovery: &Recovery,
        offer: &MigrationOffer,
        point: &Point,
        settings: &TestSettings,
    ) -> Result<(TestOutcome, String), ApiError> {
        let workload = &recovery.workload;
        let (vmid, id) = (workload.vmid, workload.id);
        if let Some(key) = &point.key {
            self.store.restore_workload_key(id, key)?;
        }
        self.serve(recovery).await?;
        self.hypervisor.accept_migration(offer).await?;
        self.receive(workload).await?;
        self.hypervisor.start_workload(vmid, id).await?;
        let begun = Instant::now();
        let wait = Duration::from_secs(settings.wait_secs.into());
        loop {
            let elapsed = begun.elapsed().as_secs();
            if self.hypervisor.runtime_state(vmid).await? != Some(WorkloadStatus::Running) {
                let detail = format!("the VM has switched itself off after {elapsed} seconds");
                return Ok((TestOutcome::Failed, detail));
            }
            if self.hypervisor.guest_interfaces(vmid, id).await.is_ok() {
                let detail = format!("the guest agent has answered after {elapsed} seconds");
                return Ok((TestOutcome::Answered, detail));
            }
            if begun.elapsed() >= wait {
                break;
            }
            tokio::time::sleep(TEST_POLL.min(wait)).await;
        }
        let read = self.hypervisor.disk_reads(vmid, id).await?;
        let mib = read / MIB;
        if read < BOOT_BYTES {
            let detail = format!("no system has started, only {mib} MiB were read");
            return Ok((TestOutcome::Failed, detail));
        }
        let detail = format!(
            "the VM runs and has read {mib} MiB, but there is no guest agent that could confirm it"
        );
        Ok((TestOutcome::Started, detail))
    }

    async fn remove_test(&self, recovery: &Recovery) -> Result<(), ApiError> {
        let workload = &recovery.workload;
        self.hypervisor.release_workload(workload).await?;
        self.store.delete_workload_key(workload.id)?;
        self.end_recovery(recovery).await
    }
}

/// Where the disks of a test go. A directory of this host is the fastest, because the VM can
/// start there before anything has been copied.
fn scratch_pool(pools: &[StoragePoolStatus]) -> Option<&StoragePoolStatus> {
    let online = || pools.iter().filter(|pool| pool.online);
    online()
        .find(|pool| pool.kind == StorageKind::Directory && !pool.shared)
        .or_else(|| online().find(|pool| !pool.shared))
        .or_else(|| online().next())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn tests_prefer_a_directory_of_this_host() {
        let pool = |name: &str, kind, shared, online| StoragePoolStatus {
            name: name.to_owned(),
            kind,
            shared,
            online,
            total_bytes: 0,
            available_bytes: 0,
            forecast: None,
        };
        let name = |pools: &[StoragePoolStatus]| scratch_pool(pools).map(|pool| pool.name.clone());
        let zfs = pool("tank", StorageKind::Zfs, false, true);
        let shared = pool("nfs", StorageKind::Directory, true, true);
        let local = pool("local", StorageKind::Directory, false, true);
        let offline = pool("gone", StorageKind::Directory, false, false);
        assert_eq!(
            name(&[zfs.clone(), shared.clone(), local]).as_deref(),
            Some("local")
        );
        assert_eq!(
            name(&[offline.clone(), shared.clone(), zfs]).as_deref(),
            Some("tank")
        );
        assert_eq!(name(&[offline.clone(), shared]).as_deref(), Some("nfs"));
        assert_eq!(name(&[offline]), None);
    }

    pub(crate) fn workload() -> Workload {
        Workload {
            id: Uuid::nil(),
            vmid: 100,
            project_id: "a".to_owned(),
            name: "w".to_owned(),
            kind: WorkloadKind::KvmVm,
            status: WorkloadStatus::Stopped,
            node: "n".to_owned(),
            vcpus: 1,
            memory: whiter_core::MemorySpec {
                value: 1,
                unit: whiter_core::MemoryUnit::Gb,
            },
            ip_address: None,
            tailscale_dns: None,
            shielded_vtpm: false,
            vm: None,
            container: None,
            stack: None,
            network_policy: NetworkPolicy::default(),
            cpu_control: Default::default(),
            migration: None,
            labels: Default::default(),
            revision: 0,
        }
    }

    #[test]
    fn waiting_has_a_limit() {
        for (wait_secs, expected) in [(0, false), (1, true), (3600, true), (3601, false)] {
            assert_eq!(TestSettings { wait_secs }.validate().is_ok(), expected);
        }
    }
}
