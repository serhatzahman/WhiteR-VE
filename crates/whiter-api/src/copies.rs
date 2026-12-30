//! Taking copies of workloads, and turning them into workloads again. Used by backups and by the
//! copies at other sites.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use tracing::{debug, warn};
use uuid::Uuid;
use whiter_backup::{ChunkSink, Earlier, Point, Reading, Shelf, fill_disk, send_disk};
use whiter_core::vm::generate_mac;
use whiter_core::{
    CoreError, CoreResult, ExportMarks, HostFile, MigrationDisk, MigrationOffer, NicNetwork,
    Progress, Workload, WorkloadStatus, validate_workload,
};

use crate::AppState;
use crate::error::ApiError;
use crate::handlers::workloads::{announce_created, roll_back_definition};

pub(crate) fn now_text() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) fn days(days: u16) -> Duration {
    Duration::from_secs(u64::from(days) * 24 * 60 * 60)
}

pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> CoreResult<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| ApiError::Internal(format!("a task of the copies failed: {err}")))?
        .map_err(ApiError::from)
}

/// Copies this host is taking.
#[derive(Default)]
pub(crate) struct Copies {
    /// Workloads whose run has not ended yet. The hypervisor can only hold on to the content of
    /// a workload for one of them.
    pending: Arc<Mutex<HashSet<Uuid>>>,
    /// One run after the other, because each one keeps the disks busy.
    pub(crate) turn: tokio::sync::Mutex<()>,
}

/// A workload in [`Copies::pending`], until this is dropped.
pub(crate) struct Pending {
    id: Uuid,
    all: Arc<Mutex<HashSet<Uuid>>>,
}

impl Copies {
    pub(crate) fn begin(&self, id: Uuid) -> Option<Pending> {
        let mut all = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        all.insert(id).then(|| Pending {
            id,
            all: Arc::clone(&self.pending),
        })
    }

    pub(crate) fn is_pending(&self, id: Uuid) -> bool {
        let all = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        all.contains(&id)
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let mut all = self.all.lock().unwrap_or_else(PoisonError::into_inner);
        all.remove(&self.id);
    }
}

/// Makes a workload independent of the one it was copied from, so that both can exist.
#[derive(Clone)]
pub(crate) struct NewIdentity {
    pub(crate) id: Uuid,
    pub(crate) name: Option<String>,
}

/// Where a copy becomes a workload.
#[derive(Clone)]
pub(crate) struct Placement {
    pub(crate) vmid: u32,
    pub(crate) project_id: String,
    /// Which storage pool to use instead of each one of the original. Others keep their name.
    pub(crate) pools: BTreeMap<String, String>,
    /// The same for bridges.
    pub(crate) networks: BTreeMap<String, String>,
    pub(crate) copy_as: Option<NewIdentity>,
}

fn replace(name: &mut String, by: &BTreeMap<String, String>) {
    if let Some(other) = by.get(name) {
        other.clone_into(name);
    }
}

/// A copy must not appear in a tailnet as the original.
fn is_identity(file: &HostFile) -> bool {
    file.name.starts_with("tailscale")
}

impl Placement {
    pub(crate) fn offer(&self, point: &Point, node: &str) -> Result<MigrationOffer, ApiError> {
        let mut workload = Workload {
            vmid: self.vmid,
            project_id: self.project_id.clone(),
            node: node.to_owned(),
            status: WorkloadStatus::Stopped,
            tailscale_dns: None,
            migration: None,
            revision: 0,
            ..point.workload.clone()
        };
        if let Some(vm) = &mut workload.vm {
            for disk in &mut vm.disks {
                replace(&mut disk.pool, &self.pools);
                // It shares nothing with other disks any more.
                disk.source = None;
            }
            for nic in &mut vm.nics {
                if let NicNetwork::Bridge { bridge, .. } = &mut nic.network {
                    replace(bridge, &self.networks);
                }
            }
        }
        if let Some(container) = &mut workload.container {
            replace(&mut container.disk.pool, &self.pools);
            for nic in &mut container.nics {
                replace(&mut nic.bridge, &self.networks);
            }
        }
        if let Some(stack) = &mut workload.stack {
            replace(&mut stack.disk.pool, &self.pools);
        }
        let mut files = point.files.clone();
        if let Some(identity) = &self.copy_as {
            workload.id = identity.id;
            if let Some(name) = &identity.name {
                workload.name.clone_from(name);
            }
            workload.ip_address = None;
            workload.network_policy = workload.network_policy.for_clone();
            for nic in workload.vm.iter_mut().flat_map(|vm| &mut vm.nics) {
                nic.mac = generate_mac();
            }
            let containers = workload.container.iter_mut();
            for nic in containers.flat_map(|container| &mut container.nics) {
                nic.mac = generate_mac();
            }
            files.retain(|file| !is_identity(file));
        }
        validate_workload(&workload)?;
        let config = workload.vm_config();
        let pool_of = |id: &str| {
            let disk = config.disks.iter().find(|disk| disk.id == id);
            let root = workload.root_disk();
            disk.map(|disk| disk.pool.clone())
                .or_else(|| root.map(|root| root.pool.clone()))
        };
        let mut disks = Vec::new();
        for image in &point.disks {
            disks.push(MigrationDisk {
                id: image.id.clone(),
                pool: pool_of(&image.id).ok_or_else(|| {
                    ApiError::Conflict(format!("the workload has no disk {}", image.id))
                })?,
                size_gib: image.size_gib,
                shared: false,
            });
        }
        Ok(MigrationOffer {
            workload,
            machine: None,
            disks,
            files,
            restored: true,
            backing: None,
        })
    }
}

/// A copy whose content is at its destination, but which is not stored yet.
pub(crate) struct Captured {
    pub(crate) point: Point,
    /// How much of the disks had to be read.
    pub(crate) read_bytes: u64,
    pub(crate) marks: ExportMarks,
}

/// Now and then everything is read again, so that no mistake lasts forever.
fn is_recently_complete(point: &Point, now: DateTime<Utc>) -> bool {
    const TRUSTED: TimeDelta = TimeDelta::days(30);
    let complete = point.complete_utc.as_deref();
    let complete = complete.and_then(|time| DateTime::parse_from_rfc3339(time).ok());
    complete.is_some_and(|time| now.signed_duration_since(time) < TRUSTED)
}

impl AppState {
    /// The latest copy in `shelf` since when the hypervisor knows what has changed.
    async fn earlier_copy(&self, (vmid, id): (u32, Uuid), shelf: &Shelf) -> Option<Point> {
        let marks = match self.hypervisor.export_marks(vmid, id).await {
            Ok(marks) => marks,
            Err(err) => {
                debug!(vmid, error = %err, "nobody knows what has changed");
                return None;
            }
        };
        if marks.is_empty() {
            return None;
        }
        let shelf = shelf.clone();
        let find = move || {
            let point = |mark| shelf.store.point(&shelf.source, id, Some(mark)).ok();
            let mut points = marks.into_iter().filter_map(point);
            points.find(|point| is_recently_complete(point, Utc::now()))
        };
        tokio::task::spawn_blocking(find).await.ok().flatten()
    }

    /// Copies a workload to `sink` as it is at one moment. The result still has to be stored, and
    /// then [`Self::settle_capture`] called. With `earlier`, where the copies before this one
    /// are, only what has changed since then is read if possible.
    pub(crate) async fn capture(
        &self,
        (vmid, id): (u32, Uuid),
        keep: u16,
        sink: &dyn ChunkSink,
        earlier: Option<&Shelf>,
        progress: &Progress,
    ) -> Result<Captured, ApiError> {
        let guard = self.runtime.lock_workload(vmid).await;
        let workload = self.store.get_workload(vmid)?;
        let workload = workload
            .filter(|known| known.id == id && self.is_local(known) && known.migration.is_none())
            .ok_or_else(|| ApiError::Conflict("the workload has just moved".to_owned()))?;
        let mut disks = workload.vm.iter().flat_map(|vm| &vm.disks);
        if disks.any(|disk| self.runtime.disk_moves.is_active(id, &disk.id)) {
            return Err(ApiError::Conflict(
                "a disk of the workload is being moved to another pool".to_owned(),
            ));
        }
        let point_id = Uuid::new_v4();
        let before = match earlier {
            Some(shelf) => self.earlier_copy((vmid, id), shelf).await,
            None => None,
        };
        let marks = ExportMarks {
            since: before.as_ref().map(|point| point.id),
            mark: earlier.map(|_| point_id),
        };
        let taken_utc = now_text();
        let hypervisor = &self.hypervisor;
        let offer = hypervisor.begin_marked_export(vmid, id, &marks).await?;
        // A running guest keeps its old content aside. Others must not change meanwhile.
        let guard = (workload.status != WorkloadStatus::Running).then_some(guard);
        let copied = async {
            let mut images = Vec::new();
            let (mut read, mut is_complete) = (Reading::default(), true);
            for disk in &offer.disks {
                let image = before.iter().flat_map(|point| &point.disks);
                let image = image.into_iter().find(|image| image.id == disk.id);
                let changed = match image {
                    Some(_) => hypervisor.export_changes(vmid, id, &disk.id).await?,
                    None => None,
                };
                let known = image.zip(changed.as_deref());
                is_complete &= known.is_none();
                let mut content = self.hypervisor.open_export(vmid, id, &disk.id).await?;
                progress.expect_more(content.size());
                let sent = send_disk(
                    &mut content,
                    (&disk.id, disk.size_gib),
                    (sink, id),
                    known.map(|(image, changed)| Earlier { image, changed }),
                    progress,
                );
                let (image, reading) = sent.await?;
                images.push(image);
                read.add(reading);
            }
            Ok::<_, ApiError>((images, read, is_complete))
        };
        let copied = copied.await;
        let guard = match guard {
            Some(guard) => guard,
            None => self.runtime.lock_workload(vmid).await,
        };
        // Only now is it certain that everything was from the same moment.
        let held = self.hypervisor.end_export(vmid, id).await;
        drop(guard);
        let key = match self.store.workload_key(id) {
            Ok(key) => Ok(Some(key)),
            Err(CoreError::NotFound(_)) => Ok(None),
            Err(err) => Err(ApiError::from(err)),
        };
        let copied = copied.and_then(|copied| {
            held?;
            Ok((copied, key?))
        });
        let ((disks, read, is_complete), key) = match copied {
            Ok(copied) => copied,
            Err(err) => {
                self.settle_capture((vmid, id), &marks, false).await;
                return Err(err);
            }
        };
        let complete_utc = match is_complete {
            true => Some(taken_utc.clone()),
            false => before.and_then(|point| point.complete_utc),
        };
        let point = Point {
            id: point_id,
            taken_utc,
            complete_utc,
            keep,
            workload: Workload {
                migration: None,
                ..offer.workload
            },
            files: offer.files,
            key,
            disks,
            unusual: read.unusual(),
        };
        // Without a copy before there was nothing to compare with.
        if point.unusual.is_some() || read.known > 0 {
            self.note_copy(&point.workload, point.unusual);
        }
        Ok(Captured {
            point,
            read_bytes: read.bytes,
            marks,
        })
    }

    /// Forgets the moments that no later copy will refer to. After a failure these are all of
    /// them, so that the next copy reads everything and does not depend on what went wrong.
    pub(crate) async fn settle_capture(
        &self,
        (vmid, id): (u32, Uuid),
        marks: &ExportMarks,
        is_stored: bool,
    ) {
        let failed = marks.mark.filter(|_| !is_stored);
        let unneeded: Vec<Uuid> = marks.since.into_iter().chain(failed).collect();
        if unneeded.is_empty() {
            return;
        }
        let dropped = self.hypervisor.drop_export_marks(vmid, id, &unneeded).await;
        if let Err(err) = dropped {
            debug!(vmid, error = %err, "failed to forget an earlier copy");
        }
    }

    /// Creates a stopped workload from a copy. It is only stored after its content is complete,
    /// so that nobody can mistake a part of it for the whole. With [`MigrationOffer::backing`]
    /// the content stays where it is for now.
    pub(crate) async fn restore(
        &self,
        offer: MigrationOffer,
        point: &Point,
        shelf: &Shelf,
        progress: &Progress,
    ) -> Result<Workload, ApiError> {
        let workload = &offer.workload;
        let (vmid, id) = (workload.vmid, workload.id);
        let _guard = self.runtime.lock_workload(vmid).await;
        if let Some(known) = self.store.list_workloads()?.iter().find(|w| w.id == id) {
            return Err(ApiError::Conflict(format!(
                "the workload still exists here as {}, delete it first",
                known.vmid
            )));
        }
        // Found out now rather than after everything has been copied.
        self.store.check_new_workload(workload)?;
        for (vmid, _) in self.hypervisor.traces().await?.iter().filter(|t| t.1 == id) {
            debug!(vmid, "removing what an earlier attempt has left behind");
            let leftover = Workload {
                vmid: *vmid,
                ..workload.clone()
            };
            self.hypervisor.release_workload(&leftover).await?;
        }
        if let Some(key) = &point.key {
            self.store.restore_workload_key(id, key)?;
        }
        let filled = async {
            self.hypervisor.accept_migration(&offer).await?;
            if offer.backing.is_none() {
                progress.restart(point.bytes());
                for image in &point.disks {
                    let mut disk = self.hypervisor.open_restore(vmid, id, &image.id).await?;
                    let original = point.workload.id;
                    fill_disk(&mut disk, image, shelf, original, progress).await?;
                }
            }
            self.store.create_workload_checked(workload)
        };
        let created = match filled.await {
            Ok(created) => created,
            Err(err) => {
                if let Err(err) = self.hypervisor.release_workload(workload).await {
                    warn!(vmid, error = %err, "failed to clean up after an incomplete copy");
                }
                return Err(err.into());
            }
        };
        let taken_over = async {
            self.receive(&created).await?;
            self.guard_workload(&created).await
        };
        if let Err(err) = taken_over.await {
            roll_back_definition(self, &created).await;
            return Err(err);
        }
        announce_created(self, &created);
        Ok(created)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workload_has_one_run_at_a_time() {
        let runs = Copies::default();
        let id = Uuid::new_v4();
        let first = runs.begin(id);
        assert!(first.is_some() && runs.is_pending(id));
        assert!(runs.begin(id).is_none());
        drop(first);
        assert!(!runs.is_pending(id));
    }
}
