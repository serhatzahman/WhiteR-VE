//! Shows the disks of a VM as they are at one moment, so that they can be copied elsewhere.
//!
//! While the VM runs, QEMU saves every block to a scratch image before the guest overwrites it.
//! The scratch images together with the disks behind them then look like the disks did in the
//! beginning. The guest neither waits for the reader nor notices anything.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::Value;
use tracing::{debug, warn};
use uuid::Uuid;
use whiter_core::json::object;
use whiter_core::{BoxedDisk, CoreError, CoreResult, MigrationOffer, Workload};
use whiter_storage::arrival::read_host_files;
use whiter_storage::process::{remove_file, run};
use whiter_storage::{Exporter, KEY_SECRET, NbdClient, path_text};

use super::migration::{FILES, connect, hypervisor_error};
use super::{JOB_TIMEOUT, KvmBackend, QmpSession, Vm, agent, volume_name};
use crate::command::node_name;
use crate::qmp::QmpError;

const JOB_PREFIX: &str = "export.";
const POLL: Duration = Duration::from_millis(50);

fn job_id(disk: &str) -> String {
    format!("{JOB_PREFIX}{disk}")
}

/// Node that shows the disk as it was.
fn scratch_node(disk: &str) -> String {
    format!("then.{disk}")
}

impl QmpSession<'_> {
    /// Ids and states of the jobs that save old blocks.
    async fn export_jobs(&mut self) -> CoreResult<Vec<(String, String)>> {
        let jobs = self.query("query-jobs").await?;
        let text = |job: &Value, key: &str| job.get(key).and_then(Value::as_str).map(str::to_owned);
        let jobs = jobs.as_array().into_iter().flatten().filter_map(|job| {
            let id = text(job, "id")?;
            id.starts_with(JOB_PREFIX)
                .then(|| (id, text(job, "status").unwrap_or_default()))
        });
        Ok(jobs.collect())
    }

    /// Stops showing old content. Fails if it was not complete to the end.
    async fn end_exports(&mut self, disks: &[String]) -> CoreResult<()> {
        let nodes = self.query("query-named-block-nodes").await?;
        let is_used = |disk: &String| {
            let node = scratch_node(disk);
            let mut names = nodes.as_array().into_iter().flatten();
            names.any(|known| known.get("node-name").and_then(Value::as_str) == Some(&node))
        };
        let used: Vec<&String> = disks.iter().filter(|disk| is_used(disk)).collect();
        if used.is_empty() {
            return Ok(());
        }
        match self.query("nbd-server-stop").await {
            Ok(_) => {}
            Err(QmpError::Rejected { description, .. }) => debug!(description, "no disk server"),
            Err(err) => return Err(err.into()),
        }
        let jobs = self.export_jobs().await?;
        let is_complete = jobs.iter().filter(|(_, state)| state == "running").count() == used.len();
        for (id, state) in jobs {
            let (command, key) = match state.as_str() {
                "concluded" => ("job-dismiss", "id"),
                _ => ("job-cancel", "id"),
            };
            match self
                .command(command, object([(key, Value::from(id))]))
                .await
            {
                // It may have ended by itself in the meantime.
                Ok(_) | Err(QmpError::Rejected { .. }) => {}
                Err(err) => return Err(err.into()),
            }
        }
        let deadline = Instant::now() + JOB_TIMEOUT;
        for disk in used {
            loop {
                let concluded = self.export_jobs().await?;
                for (id, _) in concluded.iter().filter(|(_, state)| state == "concluded") {
                    let id = object([("id", Value::from(id.as_str()))]);
                    let _ = self.command("job-dismiss", id).await;
                }
                match self.remove_node(&scratch_node(disk)).await {
                    Ok(()) => break,
                    // Its last users are still about to end.
                    Err(QmpError::Rejected { .. }) if Instant::now() < deadline => {
                        tokio::time::sleep(POLL).await;
                    }
                    Err(err) => return Err(err.into()),
                }
            }
        }
        if is_complete {
            return Ok(());
        }
        Err(hypervisor_error(
            "the old content of a disk could not be kept, there may not be enough space for it",
        ))
    }
}

impl KvmBackend {
    pub(super) async fn start_export(&self, vmid: u32, id: Uuid) -> CoreResult<MigrationOffer> {
        let vm = self.vm(vmid, id)?;
        vm.ensure_not_isolated()?;
        if let Err(err) = self.stop_export(&vm).await {
            debug!(vmid, error = %err, "an earlier export was not complete");
        }
        let mut workload = vm.spec();
        let disks = self.describe_disks(&workload)?;
        let is_running = vm.is_running();
        vm.export_is_live.store(is_running, Ordering::SeqCst);
        if is_running {
            let result = self.hold_on(&vm, &workload).await;
            if result.is_err() {
                // The first error is the interesting one.
                let _ = self.stop_export(&vm).await;
            }
            result?;
        } else {
            self.settle_disks(&vm).await?;
        }
        if let Some(hardware) = &mut workload.vm {
            // They belong to this host and are not part of the content.
            hardware.pci_devices.clear();
            hardware.usb_devices.clear();
        }
        Ok(MigrationOffer {
            files: read_host_files(&vm.paths.dir, &FILES)?,
            workload,
            machine: None,
            disks,
            restored: false,
            backing: None,
        })
    }

    async fn hold_on(&self, vm: &Vm, workload: &Workload) -> CoreResult<()> {
        let hardware = workload.vm_config();
        if hardware.disks.is_empty() {
            return Ok(());
        }
        let key = self.disk_key(workload).await?;
        let key = key.as_ref().map(|key| key.as_str());
        for disk in &hardware.disks {
            self.create_scratch(&vm.paths.scratch(&disk.id), disk.size_gib, key)
                .await?;
        }
        let mut qmp = vm.qmp().await?;
        let mut actions = Vec::new();
        for disk in &hardware.disks {
            if qmp.move_job(&disk.id).await?.is_some() {
                return Err(CoreError::Conflict(format!(
                    "{} is being moved to another storage pool",
                    disk.id
                )));
            }
            let (now, then) = (node_name(&disk.id, &disk.pool), scratch_node(&disk.id));
            let file = object([
                ("driver", Value::from("file")),
                (
                    "filename",
                    Value::from(path_text(&vm.paths.scratch(&disk.id))?),
                ),
            ]);
            let mut scratch = vec![
                ("driver", Value::from("qcow2")),
                ("node-name", Value::from(then.as_str())),
                ("file", file),
                ("backing", Value::from(now.as_str())),
            ];
            if key.is_some() {
                scratch.push(("encrypt", encryption()));
            }
            qmp.command("blockdev-add", scratch.into_iter().collect())
                .await?;
            let backup = object([
                ("job-id", Value::from(job_id(&disk.id))),
                ("device", Value::from(now)),
                ("target", Value::from(then)),
                ("sync", Value::from("none")),
                ("auto-dismiss", Value::from(false)),
            ]);
            actions.push(object([
                ("type", Value::from("blockdev-backup")),
                ("data", backup),
            ]));
        }
        // Without its agent, the guest is copied as if its power had failed.
        let is_quiet = match vm.agent("guest-ping", agent::FAST).await {
            Ok(_) => vm
                .agent("guest-fsfreeze-freeze", agent::FREEZE)
                .await
                .is_ok(),
            Err(_) => false,
        };
        let begun = qmp
            .command("transaction", object([("actions", Value::from(actions))]))
            .await;
        if is_quiet && let Err(err) = vm.thaw().await {
            warn!(error = %err, "failed to thaw a guest after its disks were held");
        }
        begun?;
        let server = object([(
            "addr",
            object([
                ("type", Value::from("unix")),
                (
                    "data",
                    object([("path", Value::from(path_text(&vm.paths.export_socket())?))]),
                ),
            ]),
        )]);
        qmp.command("nbd-server-start", server).await?;
        for disk in &hardware.disks {
            let export = object([
                ("type", Value::from("nbd")),
                ("id", Value::from(job_id(&disk.id))),
                ("node-name", Value::from(scratch_node(&disk.id))),
                ("name", Value::from(disk.id.as_str())),
            ]);
            qmp.command("block-export-add", export).await?;
        }
        Ok(())
    }

    /// Encrypted like the disk, because it contains parts of it.
    async fn create_scratch(
        &self,
        path: &Path,
        size_gib: u32,
        key: Option<&str>,
    ) -> CoreResult<()> {
        remove_file(path)?;
        let secret = format!("secret,id={KEY_SECRET},file=/dev/stdin");
        // The key is random already, so there is no need to make guessing it slower.
        let options =
            format!("encrypt.format=luks,encrypt.key-secret={KEY_SECRET},encrypt.iter-time=10");
        let size = format!("{size_gib}G");
        let mut args = vec!["create", "-q", "-f", "qcow2"];
        if key.is_some() {
            args.extend(["--object", &secret, "-o", &options]);
        }
        args.extend([path_text(path)?, &size]);
        run(&self.config.qemu_img, &args, key).await.map(|_| ())
    }

    pub(super) async fn read_export(
        &self,
        vmid: u32,
        id: Uuid,
        disk_id: &str,
    ) -> CoreResult<BoxedDisk> {
        let vm = self.vm(vmid, id)?;
        let workload = vm.spec();
        let was_running = vm.export_is_live.load(Ordering::SeqCst);
        if was_running != vm.is_running() {
            return Err(CoreError::Conflict(
                "the workload was started or stopped in the meantime".to_owned(),
            ));
        }
        if was_running {
            let stream = connect(&vm.paths.export_socket()).await?;
            return Ok(Box::new(NbdClient::connect(stream, disk_id).await?));
        }
        let disk = super::find_disk(&workload, disk_id)
            .ok_or_else(|| CoreError::NotFound(format!("workload {vmid} has no disk {disk_id}")))?;
        let key = self.disk_key(&workload).await?;
        Exporter::new(&vm.paths.dir, disk_id)
            .open(
                &self.config.qemu_nbd,
                self.pool(&disk.pool)?,
                &volume_name(&workload, disk_id),
                disk.size_gib,
                key.as_ref().map(|key| key.as_str()),
            )
            .await
    }

    /// Whatever else happens to a disk goes first, so this is also called before its nodes are
    /// needed for something else.
    pub(super) async fn stop_export(&self, vm: &Vm) -> CoreResult<()> {
        let disks: Vec<String> = vm
            .spec()
            .vm_config()
            .disks
            .into_iter()
            .map(|d| d.id)
            .collect();
        let mut held = Ok(());
        if vm.is_running() {
            if disks.iter().any(|disk| vm.paths.scratch(disk).exists()) {
                held = vm.qmp().await?.end_exports(&disks).await;
            }
        } else {
            for disk in &disks {
                Exporter::new(&vm.paths.dir, disk).end().await?;
            }
        }
        for disk in &disks {
            remove_file(&vm.paths.scratch(disk))?;
        }
        remove_file(&vm.paths.export_socket())?;
        held
    }

    pub(super) async fn fill_restored(
        &self,
        vmid: u32,
        id: Uuid,
        disk_id: &str,
    ) -> CoreResult<BoxedDisk> {
        let stream = self.open_channel(vmid, id, disk_id).await?;
        Ok(Box::new(NbdClient::connect(stream, "").await?))
    }
}

fn encryption() -> Value {
    object([
        ("format", Value::from("luks")),
        ("key-secret", Value::from(KEY_SECRET)),
    ])
}
