//! Snapshots of the disks of a VM in their storage pools.
//!
//! A running VM pauses for a moment, so that all of its disks are from the same time and nothing
//! is on its way to them. The guest agent, if there is one, completes the file systems before.

use serde_json::Value;
use tracing::warn;
use uuid::Uuid;
use whiter_core::json::object;
use whiter_core::{CoreError, CoreResult, DiskSpec, SnapshotContent, TakenSnapshot, Workload};
use whiter_storage::process::{remove_file, write_private};
use whiter_storage::{Pool, VolumeAccess, snapshot_tag};

use super::{KvmBackend, QmpSession, Vm, agent, volume_name};
use crate::command::node_name;

/// One disk with everything it takes to work on its volume.
struct Target<'a> {
    disk: DiskSpec,
    pool: &'a Pool,
    volume: String,
}

impl Target<'_> {
    fn access<'a>(&'a self, key: Option<&'a str>) -> VolumeAccess<'a> {
        VolumeAccess {
            name: &self.volume,
            size_gib: self.disk.size_gib,
            key,
        }
    }
}

impl QmpSession<'_> {
    /// Has QEMU take snapshots of all images at once.
    async fn snapshot_images(&mut self, disks: &[&DiskSpec], tag: &str) -> CoreResult<()> {
        if disks.is_empty() {
            return Ok(());
        }
        let actions: Vec<Value> = disks
            .iter()
            .map(|disk| {
                object([
                    ("type", Value::from("blockdev-snapshot-internal-sync")),
                    ("data", image_snapshot(disk, tag)),
                ])
            })
            .collect();
        self.command("transaction", object([("actions", Value::from(actions))]))
            .await?;
        Ok(())
    }

    /// Names of the snapshots within the image of a disk.
    async fn image_tags(&mut self, disk: &DiskSpec) -> CoreResult<Vec<String>> {
        let node = node_name(&disk.id, &disk.pool);
        let nodes = self.query("query-named-block-nodes").await?;
        let node = nodes
            .as_array()
            .into_iter()
            .flatten()
            .find(|known| known.get("node-name").and_then(Value::as_str) == Some(&node));
        let snapshots = node.and_then(|node| node.pointer("/image/snapshots")?.as_array());
        Ok(snapshots
            .into_iter()
            .flatten()
            .filter_map(|snapshot| Some(snapshot.get("name")?.as_str()?.to_owned()))
            .collect())
    }
}

fn image_snapshot(disk: &DiskSpec, tag: &str) -> Value {
    object([
        ("device", Value::from(node_name(&disk.id, &disk.pool))),
        ("name", Value::from(tag)),
    ])
}

impl KvmBackend {
    fn targets(&self, workload: &Workload) -> CoreResult<Vec<Target<'_>>> {
        let disks = workload.vm_config().disks.into_iter();
        disks
            .map(|disk| {
                Ok(Target {
                    pool: self.pool(&disk.pool)?,
                    volume: volume_name(workload, &disk.id),
                    disk,
                })
            })
            .collect()
    }

    pub(super) async fn snapshot(
        &self,
        vmid: u32,
        id: Uuid,
        name: &str,
    ) -> CoreResult<TakenSnapshot> {
        let vm = self.vm(vmid, id)?;
        vm.ensure_not_isolated()?;
        vm.ensure_not_template()?;
        let workload = vm.spec();
        self.ensure_settled(&workload)?;
        let targets = self.targets(&workload)?;
        if targets.is_empty() {
            return Err(CoreError::Conflict(format!("workload {vmid} has no disks")));
        }
        // It would keep the images from changing in the way a snapshot needs.
        self.interrupt_export(&vm).await;
        let key = self.disk_key(&workload).await?;
        let key = key.as_ref().map(|key| key.as_str());
        let content = if vm.is_running() {
            self.snapshot_live(&vm, &targets, key, name).await?
        } else {
            self.settle_disks(&vm).await?;
            for target in &targets {
                target.pool.take_snapshot(target.access(key), name).await?;
            }
            SnapshotContent::Stopped
        };
        Ok(TakenSnapshot {
            disks: targets.into_iter().map(|target| target.disk.id).collect(),
            content,
        })
    }

    async fn snapshot_live(
        &self,
        vm: &Vm,
        targets: &[Target<'_>],
        key: Option<&str>,
        name: &str,
    ) -> CoreResult<SnapshotContent> {
        let mut qmp = vm.qmp().await?;
        for target in targets {
            if qmp.move_job(&target.disk.id).await?.is_some() {
                return Err(CoreError::Conflict(format!(
                    "{} is being moved to another storage pool",
                    target.disk.id
                )));
            }
        }
        let was_executing = qmp.is_executing().await?;
        // Without its agent, the disks look as if the power of the guest had failed.
        let has_agent = was_executing && vm.agent("guest-ping", agent::FAST).await.is_ok();
        let is_quiet = has_agent
            && vm
                .agent("guest-fsfreeze-freeze", agent::FREEZE)
                .await
                .is_ok();
        let taken = async {
            if was_executing {
                // Tells the next daemon if this one does not live to continue the guest.
                write_private(&vm.paths.pause_marker(), b"")?;
                // Also completes everything the guest has already written.
                qmp.query("stop").await?;
            }
            let (images, others): (Vec<_>, Vec<_>) = targets
                .iter()
                .partition(|target| target.pool.keeps_snapshots_in_images());
            for target in others {
                target.pool.take_snapshot(target.access(key), name).await?;
            }
            let images: Vec<&DiskSpec> = images.iter().map(|target| &target.disk).collect();
            qmp.snapshot_images(&images, &snapshot_tag(name)).await
        }
        .await;
        if was_executing {
            let continued = async {
                qmp.query("cont").await?;
                remove_file(&vm.paths.pause_marker())
            };
            if let Err(err) = continued.await {
                // The snapshot is worth nothing compared to a guest that stands still.
                warn!(error = %err, "failed to continue a guest after a snapshot");
                return Err(err);
            }
        }
        // Also if freezing has failed, because only its answer may have got lost.
        if has_agent && let Err(err) = vm.thaw().await {
            warn!(error = %err, "failed to thaw a guest after a snapshot");
        }
        taken?;
        Ok(if is_quiet {
            SnapshotContent::FileSystems
        } else {
            SnapshotContent::PowerLoss
        })
    }

    /// Continues a guest that an earlier daemon has paused for a snapshot.
    pub(super) async fn end_pause(&self, vm: &Vm) -> CoreResult<()> {
        let marker = vm.paths.pause_marker();
        if !marker.exists() {
            return Ok(());
        }
        if vm.is_running() && !vm.is_isolated() {
            vm.qmp().await?.query("cont").await?;
        }
        remove_file(&marker)
    }

    pub(super) async fn go_back(
        &self,
        vmid: u32,
        id: Uuid,
        name: &str,
        disks: &[String],
    ) -> CoreResult<()> {
        let vm = self.vm(vmid, id)?;
        vm.ensure_stopped()?;
        vm.ensure_not_template()?;
        let workload = vm.spec();
        self.ensure_settled(&workload)?;
        self.interrupt_export(&vm).await;
        self.settle_disks(&vm).await?;
        let mut targets = self.targets(&workload)?;
        targets.retain(|target| disks.contains(&target.disk.id));
        if targets.len() != disks.len() {
            return Err(CoreError::Conflict(
                "a disk of the snapshot does not exist any more".to_owned(),
            ));
        }
        let key = self.disk_key(&workload).await?;
        let key = key.as_ref().map(|key| key.as_str());
        for target in &targets {
            target.pool.check_restore(target.access(key), name).await?;
        }
        for target in &targets {
            let restored = target.pool.restore_snapshot(target.access(key), name);
            restored.await.map_err(|err| {
                CoreError::Hypervisor(format!("{} was not restored: {err}", target.disk.id))
            })?;
        }
        Ok(())
    }

    pub(super) async fn drop_snapshot(&self, vmid: u32, id: Uuid, name: &str) -> CoreResult<()> {
        let vm = self.vm(vmid, id)?;
        vm.ensure_not_isolated()?;
        let workload = vm.spec();
        self.interrupt_export(&vm).await;
        let key = self.disk_key(&workload).await?;
        let key = key.as_ref().map(|key| key.as_str());
        let is_running = vm.is_running();
        for target in &self.targets(&workload)? {
            if !is_running || !target.pool.keeps_snapshots_in_images() {
                let deleted = target.pool.delete_snapshot(target.access(key), name);
                deleted.await?;
                continue;
            }
            let mut qmp = vm.qmp().await?;
            let tag = snapshot_tag(name);
            if qmp.image_tags(&target.disk).await?.contains(&tag) {
                let snapshot = image_snapshot(&target.disk, &tag);
                qmp.command("blockdev-snapshot-delete-internal-sync", snapshot)
                    .await?;
            }
        }
        Ok(())
    }
}
