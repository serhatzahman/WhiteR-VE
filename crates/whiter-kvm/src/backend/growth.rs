//! Makes disks larger, also while the guest uses them.

use serde_json::Value;
use uuid::Uuid;
use whiter_core::json::object;
use whiter_core::{CoreError, CoreResult};
use whiter_storage::VolumeAccess;

use super::{KvmBackend, volume_name};
use crate::command::node_name;

const GIB: u64 = 1 << 30;

impl KvmBackend {
    pub(super) async fn enlarge(
        &self,
        vmid: u32,
        id: Uuid,
        disk_id: &str,
        size_gib: u32,
    ) -> CoreResult<()> {
        let vm = self.vm(vmid, id)?;
        vm.ensure_not_isolated()?;
        // Its linked clones begin where the disk of a template ends.
        vm.ensure_not_template()?;
        let workload = vm.spec();
        self.ensure_settled(&workload)?;
        let mut hardware = workload.vm_config();
        let disk = hardware.disks.iter_mut().find(|disk| disk.id == disk_id);
        let disk = disk
            .ok_or_else(|| CoreError::NotFound(format!("workload {vmid} has no disk {disk_id}")))?;
        disk.size_gib = size_gib.max(disk.size_gib);
        let pool = self.pool(&disk.pool)?;
        let is_encrypted = workload.encrypts_disks();
        let is_image = pool.keeps_snapshots_in_images();
        if vm.is_running() && is_encrypted && !is_image {
            // QEMU could only show the guest the space together with some that it must not use.
            return Err(CoreError::Conflict(format!(
                "the workload has to be stopped, because the disk in storage pool '{}' is encrypted",
                disk.pool
            )));
        }
        // It would keep the disk from changing.
        self.interrupt_export(&vm).await;
        let name = volume_name(&workload, disk_id);
        let key = self.disk_key(&workload).await?;
        let access = VolumeAccess {
            name: &name,
            size_gib: disk.size_gib,
            key: key.as_ref().map(|key| key.as_str()),
        };
        if vm.is_running() {
            let node = node_name(&disk.id, &disk.pool);
            let mut qmp = vm.qmp().await?;
            if qmp.move_job(disk_id).await?.is_some() {
                return Err(CoreError::Conflict(format!(
                    "{disk_id} is being moved to another storage pool"
                )));
            }
            if !is_image {
                pool.grow(access).await?;
                // The node was limited to the old size.
                let options = Value::Array(vec![pool.volume(&name).whole(&node)?]);
                qmp.command("blockdev-reopen", object([("options", options)]))
                    .await?;
            }
            let bytes = u64::from(disk.size_gib) * GIB;
            let resize = object([
                ("node-name", Value::from(node.as_str())),
                ("size", Value::from(bytes)),
            ]);
            qmp.command("block_resize", resize).await?;
        } else {
            self.settle_disks(&vm).await?;
            pool.grow(access).await?;
        }
        let size_gib = disk.size_gib;
        vm.update(|hardware| {
            for disk in hardware.disks.iter_mut().filter(|disk| disk.id == disk_id) {
                disk.size_gib = size_gib;
            }
        });
        Ok(())
    }
}
