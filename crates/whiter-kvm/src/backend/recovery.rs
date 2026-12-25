//! VMs that run from a backup until their disks have been copied.
//!
//! Each disk is a new image in front of the backup, which an NBD server provides. What the guest
//! writes goes to the image. What it does not write is copied there meanwhile, after which the
//! image stands on its own.

use std::time::Duration;

use serde_json::Value;
use uuid::Uuid;
use whiter_core::json::object;
use whiter_core::{CoreError, CoreResult, DiskSource, DiskSpec, Progress, Workload};

use super::migration::hypervisor_error;
use super::{KvmBackend, QmpSession, Vm, volume_name};
use crate::command::node_name;
use crate::qmp::QmpError;

const JOB_PREFIX: &str = "fill.";
const POLL: Duration = Duration::from_millis(500);
/// The guest waits that long while the daemon, which provides the backup, is being restarted.
const RECONNECT_SECS: u32 = 1800;
/// For the first contact.
const OPEN_SECS: u32 = 20;

/// The disk of a backup behind an NBD server.
pub(super) fn backing_node(socket: &str, disk: &str) -> Value {
    object([
        ("driver", Value::from("raw")),
        (
            "file",
            object([
                ("driver", Value::from("nbd")),
                (
                    "server",
                    object([("type", Value::from("unix")), ("path", Value::from(socket))]),
                ),
                ("export", Value::from(disk)),
                ("reconnect-delay", Value::from(RECONNECT_SECS)),
                ("open-timeout", Value::from(OPEN_SECS)),
            ]),
        ),
    ])
}

impl QmpSession<'_> {
    async fn fill_job(&mut self, id: &str) -> CoreResult<Option<Value>> {
        let jobs = self.query("query-jobs").await?;
        let mut jobs = jobs.as_array().into_iter().flatten();
        let job = jobs.find(|job| job.get("id").and_then(Value::as_str) == Some(id));
        Ok(job.cloned())
    }
}

impl KvmBackend {
    fn is_overlay(&self, workload: &Workload, disk: &DiskSpec) -> CoreResult<bool> {
        // Linked clones are based on another image for good.
        if matches!(disk.source, Some(DiskSource::Clone { linked: true, .. })) {
            return Ok(false);
        }
        let name = volume_name(workload, &disk.id);
        self.pool(&disk.pool)?.is_overlay(&name)
    }

    /// Most operations need disks that are complete.
    pub(super) fn ensure_settled(&self, workload: &Workload) -> CoreResult<()> {
        for disk in &workload.vm_config().disks {
            if self.is_overlay(workload, disk)? {
                return Err(CoreError::Conflict(format!(
                    "{} is still being copied from its backup",
                    disk.id
                )));
            }
        }
        Ok(())
    }

    pub(super) async fn settle_recovery(
        &self,
        vmid: u32,
        id: Uuid,
        progress: &Progress,
    ) -> CoreResult<()> {
        let vm = self.vm(vmid, id)?;
        let workload = vm.spec();
        let hardware = workload.vm_config();
        let bytes = |disk: &DiskSpec| u64::from(disk.size_gib) << 30;
        progress.restart(hardware.disks.iter().map(bytes).sum());
        let mut before = 0;
        for disk in &hardware.disks {
            if self.is_overlay(&workload, disk)? {
                if vm.is_running() {
                    fill(&vm, disk, |part| {
                        let done = (bytes(disk) as f64 * part) as u64;
                        progress.set(before + done, progress.total());
                    })
                    .await?;
                } else {
                    let key = self.disk_key(&workload).await?;
                    let key = key.as_ref().map(|key| key.as_str());
                    let name = volume_name(&workload, &disk.id);
                    self.pool(&disk.pool)?
                        .absorb_backing(&name, disk.size_gib, key)
                        .await?;
                }
            }
            before += bytes(disk);
            progress.set(before, progress.total());
        }
        self.ensure_settled(&workload)
    }

    pub(super) async fn count_reads(&self, vmid: u32, id: Uuid) -> CoreResult<u64> {
        let vm = self.vm(vmid, id)?;
        vm.ensure_running()?;
        let stats = vm.qmp().await?.query("query-blockstats").await?;
        let read = |device: &Value| {
            // CD-ROM drives do not count.
            let is_disk = device.get("qdev")?.as_str()?.contains("disk");
            let bytes = device.pointer("/stats/rd_bytes")?.as_u64()?;
            is_disk.then_some(bytes)
        };
        Ok(stats
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(read)
            .sum())
    }
}

/// Lets a running VM copy everything it still reads from the backup.
async fn fill(vm: &Vm, disk: &DiskSpec, report: impl Fn(f64)) -> CoreResult<()> {
    let id = format!("{JOB_PREFIX}{}", disk.id);
    // It may still be there from before the daemon was restarted.
    if vm.qmp().await?.fill_job(&id).await?.is_none() {
        let arguments = object([
            ("job-id", Value::from(id.as_str())),
            ("device", Value::from(node_name(&disk.id, &disk.pool))),
            ("auto-dismiss", Value::from(false)),
        ]);
        vm.qmp().await?.command("block-stream", arguments).await?;
    }
    loop {
        // Others need the connection as well.
        let job = vm.qmp().await?.fill_job(&id).await?;
        let job = job.ok_or_else(|| hypervisor_error("the copy of a disk has disappeared"))?;
        let number = |key: &str| job.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        if job.get("status").and_then(Value::as_str) == Some("concluded") {
            let arguments = object([("id", Value::from(id.as_str()))]);
            match vm.qmp().await?.command("job-dismiss", arguments).await {
                Ok(_) | Err(QmpError::Rejected { .. }) => {}
                Err(err) => return Err(err.into()),
            }
            return match job.get("error").and_then(Value::as_str) {
                Some(reason) => Err(hypervisor_error(format!(
                    "failed to copy {} from its backup: {reason}",
                    disk.id
                ))),
                None => Ok(()),
            };
        }
        report((number("current-progress") / number("total-progress").max(1.0)).min(1.0));
        tokio::time::sleep(POLL).await;
    }
}
