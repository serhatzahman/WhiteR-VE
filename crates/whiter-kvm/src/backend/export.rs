//! Shows the disks of a VM as they are at one moment, so that they can be copied elsewhere.
//!
//! While the VM runs, QEMU saves every block to a scratch image before the guest overwrites it.
//! The scratch images together with the disks behind them then look like the disks did in the
//! beginning. The guest neither waits for the reader nor notices anything.
//!
//! From one export to the next, QEMU can also note which parts the guest writes to, so that only
//! those have to be read. It does so in its memory: when the VM stops, the notes are gone, and
//! nobody can take old ones for current ones.

use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tracing::{debug, warn};
use uuid::Uuid;
use whiter_core::json::object;
use whiter_core::{BoxedDisk, CoreError, CoreResult, ExportMarks, MigrationOffer, Workload};
use whiter_storage::arrival::read_host_files;
use whiter_storage::process::{remove_file, run};
use whiter_storage::{Exporter, KEY_SECRET, NbdClient, marked_ranges, path_text};

use super::migration::{FILES, connect, hypervisor_error};
use super::{JOB_TIMEOUT, KvmBackend, QmpSession, Vm, agent, volume_name};
use crate::command::node_name;
use crate::qmp::QmpError;

const JOB_PREFIX: &str = "export.";
/// Dirty bitmap with what has changed since an earlier export. Only there during an export.
const CHANGES: &str = "changes";
const MARK_PREFIX: &str = "mark.";
/// Bytes that one bit stands for, as many as the pieces that copies are made of.
const MARK_GRANULARITY: u32 = 4 * 1024 * 1024;
/// Every plan with another destination needs one. Those of deleted plans are never used again.
const MAX_MARKS: usize = 8;
const POLL: Duration = Duration::from_millis(50);

fn job_id(disk: &str) -> String {
    format!("{JOB_PREFIX}{disk}")
}

/// Node that shows the disk as it was.
fn scratch_node(disk: &str) -> String {
    format!("then.{disk}")
}

/// Name of the bitmap that collects changes from now on. In the order of time.
fn mark_name(mark: Uuid) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let millis = now.map_or(0, |now| now.as_millis());
    format!("{MARK_PREFIX}{millis:015}.{mark}")
}

fn mark_of(bitmap: &str) -> Option<Uuid> {
    let (_, mark) = bitmap.strip_prefix(MARK_PREFIX)?.split_once('.')?;
    mark.parse().ok()
}

/// Names of the bitmaps of each node.
fn bitmaps_of(nodes: &Value) -> HashMap<String, Vec<String>> {
    let text = |value: &Value, key: &str| value.get(key)?.as_str().map(str::to_owned);
    let nodes = nodes.as_array().into_iter().flatten();
    nodes
        .filter_map(|node| {
            let bitmaps = node.get("dirty-bitmaps")?.as_array()?.iter();
            let mut names: Vec<String> = bitmaps.filter_map(|known| text(known, "name")).collect();
            names.sort_unstable();
            Some((text(node, "node-name")?, names))
        })
        .collect()
}

fn action(kind: &str, data: Value) -> Value {
    object([("type", Value::from(kind)), ("data", data)])
}

fn bitmap_at(node: &str, name: &str) -> Value {
    object([("node", Value::from(node)), ("name", Value::from(name))])
}

/// Changes of the bitmaps of a disk that belong to the moment of the export. Also returns whether
/// it will be known what has changed.
fn mark_actions(node: &str, known: &[String], marks: &ExportMarks) -> (Vec<Value>, bool) {
    let granularity = ("granularity", Value::from(MARK_GRANULARITY));
    let mut actions = Vec::new();
    let since = marks.since.and_then(|since| {
        let mut known = known.iter();
        known.find(|bitmap| mark_of(bitmap) == Some(since))
    });
    if let Some(since) = since {
        let changes = object([
            ("node", Value::from(node)),
            ("name", Value::from(CHANGES)),
            ("disabled", Value::from(true)),
            granularity.clone(),
        ]);
        actions.push(action("block-dirty-bitmap-add", changes));
        let merge = object([
            ("node", Value::from(node)),
            ("target", Value::from(CHANGES)),
            ("bitmaps", Value::from(vec![since.as_str()])),
        ]);
        actions.push(action("block-dirty-bitmap-merge", merge));
    }
    if let Some(mark) = marks.mark {
        let mark = object([
            ("node", Value::from(node)),
            ("name", Value::from(mark_name(mark))),
            granularity,
        ]);
        actions.push(action("block-dirty-bitmap-add", mark));
    }
    (actions, since.is_some())
}

/// Whether a bitmap or its node is not there any more.
fn is_gone(description: &str) -> bool {
    description.contains("not found") || description.contains("annot find")
}

impl QmpSession<'_> {
    async fn bitmaps(&mut self) -> CoreResult<HashMap<String, Vec<String>>> {
        Ok(bitmaps_of(&self.query("query-named-block-nodes").await?))
    }

    async fn remove_bitmap(&mut self, node: &str, name: &str) -> CoreResult<()> {
        let deadline = Instant::now() + JOB_TIMEOUT;
        loop {
            let removed = self
                .command("block-dirty-bitmap-remove", bitmap_at(node, name))
                .await;
            match removed {
                Ok(_) => return Ok(()),
                Err(QmpError::Rejected { description, .. }) if is_gone(&description) => {
                    return Ok(());
                }
                // Its last readers are still about to end.
                Err(QmpError::Rejected { .. }) if Instant::now() < deadline => {
                    tokio::time::sleep(POLL).await;
                }
                Err(err) => return Err(err.into()),
            }
        }
    }

    /// Removes the bitmaps for which `is_unwanted` is true.
    async fn remove_bitmaps(&mut self, is_unwanted: impl Fn(&str) -> bool) -> CoreResult<()> {
        for (node, names) in self.bitmaps().await? {
            for name in names.iter().filter(|name| is_unwanted(name)) {
                self.remove_bitmap(&node, name).await?;
            }
        }
        Ok(())
    }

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
        self.remove_bitmaps(|name| name == CHANGES).await?;
        if is_complete {
            return Ok(());
        }
        Err(hypervisor_error(
            "the old content of a disk could not be kept, there may not be enough space for it",
        ))
    }
}

impl KvmBackend {
    pub(super) async fn start_export(
        &self,
        vmid: u32,
        id: Uuid,
        marks: &ExportMarks,
    ) -> CoreResult<MigrationOffer> {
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
            let result = self.hold_on(&vm, &workload, marks).await;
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
            hardware.folders.clear();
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

    async fn hold_on(&self, vm: &Vm, workload: &Workload, marks: &ExportMarks) -> CoreResult<()> {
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
        // An earlier export may have ended before it could do this.
        qmp.remove_bitmaps(|name| name == CHANGES).await?;
        let bitmaps = qmp.bitmaps().await?;
        let mut actions = Vec::new();
        let mut with_changes = Vec::new();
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
            let mut known = bitmaps.get(&now).cloned().unwrap_or_default();
            known.retain(|name| mark_of(name).is_some());
            while marks.mark.is_some() && known.len() >= MAX_MARKS {
                qmp.remove_bitmap(&now, &known.remove(0)).await?;
            }
            let (marked, has_changes) = mark_actions(&now, &known, marks);
            actions.extend(marked);
            if has_changes {
                with_changes.push(disk.id.as_str());
            }
            let backup = object([
                ("job-id", Value::from(job_id(&disk.id))),
                ("device", Value::from(now)),
                ("target", Value::from(then)),
                ("sync", Value::from("none")),
                ("auto-dismiss", Value::from(false)),
            ]);
            actions.push(action("blockdev-backup", backup));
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
            let mut export = vec![
                ("type", Value::from("nbd")),
                ("id", Value::from(job_id(&disk.id))),
                ("node-name", Value::from(scratch_node(&disk.id))),
                ("name", Value::from(disk.id.as_str())),
            ];
            if with_changes.contains(&disk.id.as_str()) {
                export.push(("bitmaps", Value::from(vec![CHANGES])));
            }
            qmp.command("block-export-add", export.into_iter().collect())
                .await?;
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

    pub(super) async fn read_changes(
        &self,
        vmid: u32,
        id: Uuid,
        disk_id: &str,
    ) -> CoreResult<Option<Vec<Range<u64>>>> {
        let vm = self.vm(vmid, id)?;
        if !vm.export_is_live.load(Ordering::SeqCst) || !vm.is_running() {
            return Ok(None);
        }
        let workload = vm.spec();
        let disk = super::find_disk(&workload, disk_id)
            .ok_or_else(|| CoreError::NotFound(format!("workload {vmid} has no disk {disk_id}")))?;
        let bitmaps = vm.qmp().await?.bitmaps().await?;
        let known = bitmaps.get(&node_name(disk_id, &disk.pool));
        if !known.is_some_and(|names| names.iter().any(|name| name == CHANGES)) {
            return Ok(None);
        }
        let stream = connect(&vm.paths.export_socket()).await?;
        marked_ranges(stream, disk_id, CHANGES).await.map(Some)
    }

    /// The latest one first. A disk that was added or moved since then has none of them.
    pub(super) async fn known_marks(&self, vmid: u32, id: Uuid) -> CoreResult<Vec<Uuid>> {
        let vm = self.vm(vmid, id)?;
        if !vm.is_running() {
            return Ok(Vec::new());
        }
        let bitmaps = vm.qmp().await?.bitmaps().await?;
        let mut names: Vec<&String> = bitmaps.values().flatten().collect();
        names.sort_unstable();
        let mut marks: Vec<Uuid> = names.into_iter().filter_map(|name| mark_of(name)).collect();
        marks.dedup();
        marks.reverse();
        Ok(marks)
    }

    pub(super) async fn forget_marks(&self, vmid: u32, id: Uuid, marks: &[Uuid]) -> CoreResult<()> {
        let vm = self.vm(vmid, id)?;
        if !vm.is_running() || marks.is_empty() {
            return Ok(());
        }
        let is_forgotten = |name: &str| mark_of(name).is_some_and(|mark| marks.contains(&mark));
        vm.qmp().await?.remove_bitmaps(is_forgotten).await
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_are_in_the_order_of_time() {
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        let names = [mark_name(first), mark_name(second)];
        assert_eq!(mark_of(&names[0]), Some(first));
        assert_eq!(names[0].len(), names[1].len());
        assert!(names[0].split('.').nth(1) <= names[1].split('.').nth(1));
        for other in [CHANGES, "mark.1", "mark.1.x", ""] {
            assert_eq!(mark_of(other), None);
        }
    }

    #[test]
    fn changes_are_only_promised_if_they_were_collected() -> serde_json::Result<()> {
        let nodes = serde_json::from_str(
            r#"[{"node-name": "disk0.local", "dirty-bitmaps": [
                    {"name": "mark.000000000000002.67e55044-10b1-426f-9247-bb680e5fe0c8"},
                    {"count": 0}]},
                {"node-name": "disk1.local"}]"#,
        )?;
        let bitmaps = bitmaps_of(&nodes);
        assert_eq!(bitmaps.len(), 1);
        let known = bitmaps.get("disk0.local").cloned().unwrap_or_default();
        let since = known.first().and_then(|name| mark_of(name));
        assert!(since.is_some());
        let kinds = |known: &[String], marks| {
            let (actions, has_changes) = mark_actions("n", known, &marks);
            let kind = |action: &Value| action.get("type")?.as_str().map(str::to_owned);
            (
                actions.iter().filter_map(kind).collect::<Vec<_>>(),
                has_changes,
            )
        };
        let mark = Some(Uuid::new_v4());
        let (add, merge) = ("block-dirty-bitmap-add", "block-dirty-bitmap-merge");
        let both = ExportMarks { since, mark };
        assert_eq!(
            kinds(&known, both),
            ([add, merge, add].map(str::to_owned).into(), true)
        );
        assert_eq!(kinds(&[], both), (vec![add.to_owned()], false));
        assert_eq!(kinds(&known, ExportMarks::default()), (Vec::new(), false));
        Ok(())
    }
}
