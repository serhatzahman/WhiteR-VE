//! Moves VMs to other hosts, while they run or while they are stopped.
//!
//! The receiving host starts QEMU without running the guest and exports the new, incomplete
//! volumes. The sending QEMU first mirrors its disks to them and then sends the memory. Just
//! before it hands over the rest, the guest is paused and the mirrors are concluded, so that both
//! copies are the same. Disks of stopped VMs are copied by `qemu-img` instead.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::net::UnixStream;
use tracing::{debug, warn};
use uuid::Uuid;
use whiter_core::json::object;
use whiter_core::{
    BoxedStream, ContainerUsage, CoreError, CoreResult, HostFile, HypervisorBackend, MachineLayout,
    MigrationDisk, MigrationOffer, Progress, SharedLink, Traffic, Workload, WorkloadKind,
    validate_workload,
};
use whiter_storage::arrival::{
    adopt_state, arrival, begin_arrival, disk_bytes, end_arrival, read_host_files,
};
use whiter_storage::process::{find_process, io_error};
use whiter_storage::{Pool, Receiver, Relay, path_text};

use super::{
    JOB_TIMEOUT, KvmBackend, QmpSession, Vm, checked_nats, ensure_same_workload, find_disk, lock,
    nats_of, paths_of, recovery, volume_name,
};
use crate::command::{CLIPBOARD_ID, nat_gap, node_name};
use crate::qmp::QmpError;

/// The state of the TPM comes last.
pub(super) const FILES: [&str; 3] = ["firmware-vars.fd", "seed.iso", "tpm/"];
/// Channel for the memory and the state of the devices. The others are named after disks.
const MEMORY: &str = "memory";
const JOB_PREFIX: &str = "send.";
const COPY_POLL: Duration = Duration::from_millis(250);
/// The guest stands still during the last steps.
const SWITCH_POLL: Duration = Duration::from_millis(20);
/// Practically no limit. The network and the disks are slower.
const MAX_BANDWIDTH: u64 = 64 << 30;
/// Clock ticks per second in `/proc`, the same on all supported platforms.
const TICKS_PER_SEC: u64 = 100;
const PAGE_BYTES: u64 = 4096;

fn job_id(disk: &str) -> String {
    format!("{JOB_PREFIX}{disk}")
}

/// Node that leads to a disk of the other host.
fn remote_node(disk: &str) -> String {
    format!("out.{disk}")
}

fn state_of(value: &Value) -> &str {
    value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("none")
}

fn unix_server(path: &std::path::Path) -> CoreResult<Value> {
    Ok(object([
        ("type", Value::from("unix")),
        ("path", Value::from(path_text(path)?)),
    ]))
}

pub(super) fn hypervisor_error(text: impl Into<String>) -> CoreError {
    CoreError::Hypervisor(text.into())
}

struct SendJob {
    id: String,
    status: String,
    error: Option<String>,
    done: u64,
    total: u64,
}

impl QmpSession<'_> {
    async fn send_jobs(&mut self) -> CoreResult<Vec<SendJob>> {
        let jobs = self.query("query-jobs").await?;
        let jobs = jobs.as_array().into_iter().flatten().filter_map(|job| {
            let id = job.get("id")?.as_str()?;
            let number = |key: &str| job.get(key).and_then(Value::as_u64).unwrap_or(0);
            id.starts_with(JOB_PREFIX).then(|| SendJob {
                id: id.to_owned(),
                status: state_of(job).to_owned(),
                error: job.get("error").and_then(Value::as_str).map(str::to_owned),
                done: number("current-progress"),
                total: number("total-progress"),
            })
        });
        Ok(jobs.collect())
    }

    /// Ends all mirrors to the other host. Without `force` they write everything first, and an
    /// error of one of them is returned.
    async fn end_send_jobs(&mut self, force: bool) -> CoreResult<()> {
        for job in self.send_jobs().await? {
            if job.status == "concluded" {
                continue;
            }
            let arguments = object([
                ("device", Value::from(job.id)),
                ("force", Value::from(force)),
            ]);
            match self.command("block-job-cancel", arguments).await {
                // It may have ended by itself in the meantime, which shows up below.
                Ok(_) | Err(QmpError::Rejected { .. }) => {}
                Err(err) => return Err(err.into()),
            }
        }
        let deadline = Instant::now() + JOB_TIMEOUT;
        let mut failure = None;
        loop {
            let jobs = self.send_jobs().await?;
            if jobs.is_empty() {
                break;
            }
            for job in jobs.into_iter().filter(|job| job.status == "concluded") {
                failure = failure.or(job.error);
                let id = object([("id", Value::from(job.id))]);
                self.command("job-dismiss", id).await?;
            }
            if Instant::now() >= deadline {
                return Err(hypervisor_error("the copy of a disk does not end"));
            }
            tokio::time::sleep(SWITCH_POLL).await;
        }
        match failure {
            Some(reason) if !force => Err(hypervisor_error(format!(
                "failed to copy a disk to the other host: {reason}"
            ))),
            _ => Ok(()),
        }
    }

    /// What the clipboard is connected with, unless the machine has none.
    async fn clipboard(&mut self) -> CoreResult<Option<String>> {
        let devices = self.query("query-chardev").await?;
        let text = |device: &Value, key| Some(device.get(key)?.as_str()?.to_owned());
        let mut devices = devices.as_array().into_iter().flatten();
        let device = devices.find(|device| text(device, "label").as_deref() == Some(CLIPBOARD_ID));
        Ok(device.and_then(|device| text(device, "filename")))
    }

    /// Connects the agent for desktops in the guest with those who look at the screen. It finds
    /// nobody at the other end otherwise.
    async fn share_clipboard(&mut self, shared: bool) -> CoreResult<()> {
        let Some(present) = self.clipboard().await? else {
            return Ok(());
        };
        if shared == (present != "null") {
            return Ok(());
        }
        let backend = if shared {
            let options = [("mouse", false), ("clipboard", true)];
            object([
                ("type", Value::from("qemu-vdagent")),
                ("data", Value::from_iter(options)),
            ])
        } else {
            object([("type", Value::from("null")), ("data", object([]))])
        };
        let change = object([("id", Value::from(CLIPBOARD_ID)), ("backend", backend)]);
        self.command("chardev-change", change).await?;
        Ok(())
    }

    /// Since version 10.1 QEMU takes the clipboard along, and crashes if it has been replaced before.
    /// Older versions refuse to move while they share one.
    async fn takes_clipboard_along(&mut self) -> CoreResult<bool> {
        let version = self.query("query-version").await?;
        let part = |name| version.get("qemu")?.get(name)?.as_u64();
        Ok((part("major"), part("minor")) >= (Some(10), Some(1)))
    }

    async fn set_migration_options(&mut self) -> CoreResult<()> {
        let capabilities = ["pause-before-switchover", "auto-converge", "return-path"];
        let capabilities = capabilities.map(|name| {
            object([
                ("capability", Value::from(name)),
                ("state", Value::from(true)),
            ])
        });
        let capabilities = object([("capabilities", Value::from(capabilities.to_vec()))]);
        self.command("migrate-set-capabilities", capabilities)
            .await?;
        let parameters = object([("max-bandwidth", Value::from(MAX_BANDWIDTH))]);
        self.command("migrate-set-parameters", parameters).await?;
        Ok(())
    }
}

fn migration_failure(status: &Value) -> CoreError {
    let reason = status.get("error-desc").and_then(Value::as_str);
    hypervisor_error(format!(
        "failed to send the memory of the VM: {}",
        reason.unwrap_or("the other host has refused it")
    ))
}

impl KvmBackend {
    pub(super) fn collect_host_files(&self, vmid: u32, id: Uuid) -> CoreResult<Vec<HostFile>> {
        read_host_files(&self.vm(vmid, id)?.paths.dir, &FILES)
    }

    pub(super) async fn adopt(&self, spec: &Workload, files: &[HostFile]) -> CoreResult<()> {
        let paths = paths_of(&self.config.vm_dir, spec.vmid, spec.id);
        adopt_state(&paths.dir, files, &FILES)?;
        self.define_workload(spec).await
    }

    pub(super) async fn offer(&self, vmid: u32, id: Uuid) -> CoreResult<MigrationOffer> {
        let vm = self.vm(vmid, id)?;
        vm.ensure_not_isolated()?;
        self.ensure_no_linked_clones(id)?;
        self.interrupt_export(&vm).await;
        let is_running = vm.is_running();
        let machine = if is_running {
            Some(machine_layout(&vm).await?)
        } else {
            self.settle_disks(&vm).await?;
            None
        };
        let workload = vm.spec();
        let hardware = workload.vm_config();
        if hardware.devices().any(|device| device.is_host_device()) {
            return Err(CoreError::Conflict(
                "a workload with passed-through devices cannot leave its host".to_owned(),
            ));
        }
        if !hardware.folders.is_empty() {
            return Err(CoreError::Conflict(
                "a workload with shared folders of its host cannot leave it".to_owned(),
            ));
        }
        let disks = self.describe_disks(&workload)?;
        // The running TPM is part of the machine and moves with it.
        let files = if is_running { &FILES[..2] } else { &FILES[..] };
        Ok(MigrationOffer {
            files: read_host_files(&vm.paths.dir, files)?,
            workload,
            machine,
            disks,
            restored: false,
            backing: None,
        })
    }

    pub(super) fn describe_disks(&self, workload: &Workload) -> CoreResult<Vec<MigrationDisk>> {
        self.ensure_settled(workload)?;
        let hardware = workload.vm_config();
        let mut disks = Vec::new();
        for disk in &hardware.disks {
            disks.push(MigrationDisk {
                id: disk.id.clone(),
                pool: disk.pool.clone(),
                size_gib: disk.size_gib,
                shared: self.pool(&disk.pool)?.is_shared(),
            });
        }
        Ok(disks)
    }

    pub(super) async fn accept(&self, offer: &MigrationOffer) -> CoreResult<()> {
        let spec = &offer.workload;
        validate_workload(spec)?;
        if spec.kind != WorkloadKind::KvmVm {
            return Err(CoreError::Unsupported(
                "this hypervisor only runs kvm_vm workloads".to_owned(),
            ));
        }
        if self.find(spec.vmid).is_some() {
            return Err(CoreError::Conflict(format!(
                "workload {} is already on this host",
                spec.vmid
            )));
        }
        // Their places are those of another host, and nobody has checked them here.
        if !spec.vm_config().folders.is_empty() {
            return Err(CoreError::Validation(
                "a workload cannot bring shared folders of another host".to_owned(),
            ));
        }
        self.check_host_support(spec)?;
        let has_media = offer
            .machine
            .as_ref()
            .is_some_and(|layout| layout.has_media);
        if has_media && !self.supports_media {
            return Err(CoreError::Unsupported(
                "QEMU on this host has no sound or no clipboard, so the workload has to be \
                 stopped to move here"
                    .to_owned(),
            ));
        }
        let vm = Vm::new(&self.config.vm_dir, spec);
        begin_arrival(&vm.paths.dir, offer, &FILES)?;
        let key = self.disk_key(spec).await?;
        let key = key.as_ref().map(|key| key.as_str());
        for disk in &spec.vm_config().disks {
            let offered = offer.disks.iter().find(|offered| {
                (&offered.id, &offered.pool, offered.size_gib)
                    == (&disk.id, &disk.pool, disk.size_gib)
            });
            let offered = offered.ok_or_else(|| {
                CoreError::Conflict(format!("{} has changed in the meantime", disk.id))
            })?;
            let volume = volume_name(spec, &disk.id);
            let pool = self.pool(&disk.pool)?;
            match &offer.backing {
                Some(socket) => {
                    let backing = recovery::backing_node(socket, &disk.id);
                    if pool.holds_overlays() {
                        pool.create_overlay(&volume, disk.size_gib, &backing, key)
                            .await?;
                    } else {
                        // Slower, but the result is the same disk.
                        pool.create(&volume, disk.size_gib, Some(&backing), key)
                            .await?;
                    }
                }
                None => pool.expect(&volume, offered, key, offer.restored).await?,
            }
        }
        match &offer.machine {
            Some(machine) => self.await_memory(&vm, offer, machine).await,
            None => Ok(()),
        }
    }

    /// Starts QEMU without running the guest, ready to receive the disks and the memory.
    async fn await_memory(
        &self,
        vm: &Vm,
        offer: &MigrationOffer,
        machine: &MachineLayout,
    ) -> CoreResult<()> {
        vm.clean_up_runtime().await?;
        self.try_launch(vm, None, Some(machine)).await?;
        let mut qmp = vm.qmp().await?;
        let nats = machine.nats.iter().enumerate();
        for (number, _) in nats.filter(|(_, id)| id.is_empty()) {
            let id = object([("id", Value::from(nat_gap(number)))]);
            qmp.command("netdev_del", id).await?;
        }
        let copied: Vec<_> = offer.disks.iter().filter(|disk| !disk.shared).collect();
        if !copied.is_empty() {
            let address = object([
                ("type", Value::from("unix")),
                (
                    "data",
                    object([("path", Value::from(path_text(&vm.paths.incoming_disks())?))]),
                ),
            ]);
            qmp.command("nbd-server-start", object([("addr", address)]))
                .await?;
        }
        for disk in copied {
            let export = object([
                ("type", Value::from("nbd")),
                ("id", Value::from(format!("in.{}", disk.id))),
                ("node-name", Value::from(node_name(&disk.id, &disk.pool))),
                ("name", Value::from(disk.id.as_str())),
                ("writable", Value::from(true)),
            ]);
            qmp.command("block-export-add", export).await?;
        }
        qmp.set_migration_options().await?;
        let uri = format!("unix:{}", path_text(&vm.paths.incoming_memory())?);
        qmp.command("migrate-incoming", object([("uri", Value::from(uri))]))
            .await?;
        Ok(())
    }

    pub(super) async fn open_channel(
        &self,
        vmid: u32,
        id: Uuid,
        channel: &str,
    ) -> CoreResult<BoxedStream> {
        let paths = paths_of(&self.config.vm_dir, vmid, id);
        let offer = arrival(&paths.dir)?.ok_or_else(|| {
            CoreError::Conflict(format!("this host does not wait for workload {vmid}"))
        })?;
        if channel == MEMORY && offer.is_live() {
            return connect(&paths.incoming_memory()).await;
        }
        let disk = offer.disks.iter().find(|disk| disk.id == channel);
        let disk = disk
            .filter(|disk| !disk.shared)
            .ok_or_else(|| CoreError::NotFound("there is no such channel".to_owned()))?;
        if offer.is_live() {
            return connect(&paths.incoming_disks()).await;
        }
        let spec = &offer.workload;
        let key = self.disk_key(spec).await?;
        let stream = Receiver::new(&paths.dir, &disk.id)
            .open(
                &self.config.qemu_nbd,
                self.pool(&disk.pool)?,
                &volume_name(spec, &disk.id),
                disk.size_gib,
                key.as_ref().map(|key| key.as_str()),
            )
            .await?;
        Ok(Box::pin(stream))
    }

    pub(super) async fn send(
        &self,
        offer: &MigrationOffer,
        link: SharedLink,
        progress: Arc<Progress>,
    ) -> CoreResult<()> {
        let vm = self.vm(offer.workload.vmid, offer.workload.id)?;
        if offer.is_live() {
            return self.send_running(&vm, offer, link, &progress).await;
        }
        vm.ensure_stopped()?;
        let spec = vm.spec();
        let key = self.disk_key(&spec).await?;
        let key = key.as_ref().map(|key| key.as_str());
        let copied: Vec<_> = offer.disks.iter().filter(|disk| !disk.shared).collect();
        progress.restart(copied.iter().map(|disk| disk_bytes(disk)).sum());
        for disk in copied {
            let volume = volume_name(&spec, &disk.id);
            self.pool(&disk.pool)?
                .send_disk(&volume, disk, key, &vm.paths.dir, &link, &progress)
                .await?;
        }
        Ok(())
    }

    async fn send_running(
        &self,
        vm: &Vm,
        offer: &MigrationOffer,
        link: SharedLink,
        progress: &Progress,
    ) -> CoreResult<()> {
        // What the relays count includes the protocol, so QEMU is asked instead.
        let relayed = Arc::new(Progress::default());
        let relay = |channel: &str| {
            let socket = vm.paths.outgoing(channel);
            Relay::start(socket, Arc::clone(&link), channel, Arc::clone(&relayed))
        };
        let mut relays = Vec::new();
        for disk in offer.disks.iter().filter(|disk| !disk.shared) {
            let relay = relay(&disk.id)?;
            mirror_to(vm, disk, &relay)
                .await
                .map_err(|err| relay.explain(err))?;
            relays.push(relay);
        }
        let memory = relay(MEMORY)?;
        let explain = |err: CoreError| {
            relays
                .iter()
                .chain([&memory])
                .fold(err, |err, relay| relay.explain(err))
        };
        copy_disks(vm, progress).await.map_err(&explain)?;
        copy_memory(vm, &memory, progress).await.map_err(&explain)
    }

    pub(super) async fn resume(&self, vmid: u32, id: Uuid) -> CoreResult<()> {
        let vm = self.vm(vmid, id)?;
        if !vm.is_running() {
            return Ok(());
        }
        {
            // After the connection to the other host has broken off, QEMU does not answer until it
            // has looked through the rest of the memory.
            let mut qmp = vm.qmp_within(JOB_TIMEOUT).await?;
            let deadline = Instant::now() + JOB_TIMEOUT;
            let mut is_cancelled = false;
            loop {
                let status = qmp.query("query-migrate").await?;
                if matches!(
                    state_of(&status),
                    "none" | "completed" | "failed" | "cancelled"
                ) {
                    break;
                }
                if !is_cancelled {
                    qmp.query("migrate_cancel").await?;
                    is_cancelled = true;
                }
                if Instant::now() >= deadline {
                    return Err(hypervisor_error("the migration cannot be cancelled"));
                }
                tokio::time::sleep(SWITCH_POLL).await;
            }
            qmp.end_send_jobs(true).await?;
            for disk in vm.spec().vm_config().disks {
                qmp.remove_node(&remote_node(&disk.id)).await?;
            }
            qmp.share_clipboard(true).await?;
            let status = qmp.query("query-status").await?;
            // Other reasons to stand still have nothing to do with the migration.
            if matches!(
                state_of(&status),
                "postmigrate" | "finish-migrate" | "paused" | "prelaunch"
            ) && !vm.is_isolated()
            {
                qmp.query("cont").await?;
            }
        }
        self.settle_disks(&vm).await
    }

    pub(super) async fn finish(&self, spec: &Workload) -> CoreResult<()> {
        let vm = Vm::new(&self.config.vm_dir, spec);
        let Some(offer) = arrival(&vm.paths.dir)? else {
            return Ok(());
        };
        let is_running = offer.is_live() && vm.is_running();
        if is_running {
            // Lets go of the disks, so that only the guest writes to them.
            let mut qmp = vm.qmp().await?;
            let deadline = Instant::now() + JOB_TIMEOUT;
            while state_of(&qmp.query("query-status").await?) == "inmigrate" {
                if Instant::now() >= deadline {
                    return Err(hypervisor_error("the memory of the VM is not complete"));
                }
                tokio::time::sleep(SWITCH_POLL).await;
            }
            match qmp.query("nbd-server-stop").await {
                // Has already happened, or there are no disks to copy.
                Ok(_) | Err(QmpError::Rejected { .. }) => {}
                Err(err) => return Err(err.into()),
            }
        }
        for disk in offer.disks.iter().filter(|disk| !disk.shared) {
            let pool = self.pool(&disk.pool)?;
            let name = volume_name(&offer.workload, &disk.id);
            pool.complete(&name, disk, &vm.paths.dir).await?;
            if spec.vm_config().template {
                pool.seal(&name).await?;
            }
        }
        if is_running {
            vm.qmp().await?.query("cont").await?;
        }
        end_arrival(&vm.paths.dir)
    }

    pub(super) async fn release(&self, spec: &Workload) -> CoreResult<()> {
        let known = self.find(spec.vmid);
        let vm = match known {
            Some(vm) => {
                ensure_same_workload(spec.vmid, &vm, spec.id)?;
                vm
            }
            None => Arc::new(Vm::new(&self.config.vm_dir, spec)),
        };
        for disk in &spec.vm_config().disks {
            Receiver::new(&vm.paths.dir, &disk.id).end().await?;
        }
        if vm.is_running() {
            vm.power_off().await?;
        } else {
            vm.clean_up_runtime().await?;
        }
        let prefix = volume_name(spec, "");
        for pool in self.pools.values().filter(|pool| !pool.is_shared()) {
            delete_all(pool, &prefix).await?;
        }
        match std::fs::remove_dir_all(&vm.paths.dir) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                return Err(io_error("remove", &vm.paths.dir)(err));
            }
            _ => {}
        }
        lock(&self.vms).remove(&spec.vmid);
        Ok(())
    }

    pub(super) fn usage(&self, vmid: u32, id: Uuid) -> CoreResult<ContainerUsage> {
        let vm = self.vm(vmid, id)?;
        let usage = find_process(&vm.paths.pid_file(), &vm.uuid()).and_then(|pid| {
            let read = |file: &str| std::fs::read_to_string(format!("/proc/{pid}/{file}")).ok();
            let mut usage = process_usage(&read("stat")?, &read("statm")?)?;
            // Of the disks and, which is little, of the program itself.
            let io = read("io").unwrap_or_default();
            usage.traffic = whiter_net::traffic_of(vmid);
            usage.traffic.disk_read = field(&io, "read_bytes: ").unwrap_or_default();
            usage.traffic.disk_written = field(&io, "write_bytes: ").unwrap_or_default();
            Some(usage)
        });
        usage.ok_or_else(|| CoreError::Conflict("the workload is not running".to_owned()))
    }
}

async fn delete_all(pool: &Pool, prefix: &str) -> CoreResult<()> {
    for name in pool.list(prefix).await? {
        pool.delete(&name).await?;
    }
    Ok(())
}

pub(super) async fn connect(socket: &std::path::Path) -> CoreResult<BoxedStream> {
    let stream = UnixStream::connect(socket)
        .await
        .map_err(io_error("connect to", socket))?;
    Ok(Box::pin(stream))
}

/// CPU time and memory of a process from its files in `/proc`.
fn process_usage(stat: &str, statm: &str) -> Option<ContainerUsage> {
    // The fields follow the name of the program, which may contain anything.
    let mut fields = stat.rsplit_once(") ")?.1.split(' ').skip(11);
    let user: u64 = fields.next()?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    let resident: u64 = statm.split(' ').nth(1)?.parse().ok()?;
    Some(ContainerUsage {
        cpu_usec: (user + system).saturating_mul(1_000_000 / TICKS_PER_SEC),
        memory_bytes: resident.saturating_mul(PAGE_BYTES),
        processes: 1,
        traffic: Traffic::default(),
    })
}

fn field(text: &str, name: &str) -> Option<u64> {
    let mut lines = text.lines();
    lines.find_map(|line| line.strip_prefix(name)?.parse().ok())
}

async fn machine_layout(vm: &Vm) -> CoreResult<MachineLayout> {
    let mut qmp = vm.qmp().await?;
    if !qmp.is_executing().await? {
        return Err(CoreError::Conflict(
            "the workload is paused, it has to run or be stopped to move".to_owned(),
        ));
    }
    let blocks = qmp.query("query-block").await?;
    let mut blocks = blocks.as_array().into_iter().flatten();
    if blocks.any(|block| block.get("qdev").and_then(Value::as_str) == Some("rescue")) {
        return Err(CoreError::Conflict(
            "the workload runs from a rescue image, restart it first".to_owned(),
        ));
    }
    let machine = object([
        ("path", Value::from("/machine")),
        ("property", Value::from("type")),
    ]);
    let machine = qmp.command("qom-get", machine).await?;
    let machine = machine
        .as_str()
        .and_then(|name| name.strip_suffix("-machine"))
        .ok_or_else(|| hypervisor_error("QEMU does not name its machine type"))?;
    let ports = qmp.occupied_ports().await?;
    Ok(MachineLayout {
        has_media: qmp.clipboard().await?.is_some(),
        machine: machine.to_owned(),
        ports: ports.into_iter().map(|(port, id)| (id, port)).collect(),
        // Refused here rather than after everything has been copied.
        nats: checked_nats(&vm.known_nats()?, nats_of(&vm.spec().vm_config()))?,
    })
}

/// Starts to copy a disk of a running VM.
async fn mirror_to(vm: &Vm, disk: &MigrationDisk, relay: &Relay) -> CoreResult<()> {
    if find_disk(&vm.spec(), &disk.id).is_none_or(|known| known.pool != disk.pool) {
        return Err(CoreError::Conflict(format!(
            "{} has changed in the meantime",
            disk.id
        )));
    }
    let node = remote_node(&disk.id);
    let mut qmp = vm.qmp().await?;
    let remote = object([
        ("driver", Value::from("nbd")),
        ("node-name", Value::from(node.as_str())),
        ("server", unix_server(relay.socket())?),
        ("export", Value::from(disk.id.as_str())),
        ("discard", Value::from("unmap")),
    ]);
    qmp.command("blockdev-add", remote).await?;
    let mirror = object([
        ("job-id", Value::from(job_id(&disk.id))),
        ("device", Value::from(node_name(&disk.id, &disk.pool))),
        ("target", Value::from(node)),
        ("sync", Value::from("full")),
        ("auto-dismiss", Value::from(false)),
    ]);
    qmp.command("blockdev-mirror", mirror).await?;
    Ok(())
}

/// Waits until the other host has everything except for what the guest writes at the moment.
async fn copy_disks(vm: &Vm, progress: &Progress) -> CoreResult<()> {
    loop {
        // Others need the only connection to QEMU in between.
        let jobs = vm.qmp().await?.send_jobs().await?;
        if let Some(job) = jobs.iter().find(|job| job.status == "concluded") {
            let reason = job.error.as_deref().unwrap_or("it has ended early");
            return Err(hypervisor_error(format!(
                "failed to copy a disk to the other host: {reason}"
            )));
        }
        let sum = |value: fn(&SendJob) -> u64| jobs.iter().map(value).sum();
        progress.set(sum(|job| job.done), sum(|job| job.total));
        if jobs.iter().all(|job| job.status == "ready") {
            break;
        }
        tokio::time::sleep(COPY_POLL).await;
    }
    // From now on the guest waits for the other host as well, so it cannot get ahead again.
    let mut qmp = vm.qmp().await?;
    for job in qmp.send_jobs().await? {
        let change = object([
            ("id", Value::from(job.id)),
            ("type", Value::from("mirror")),
            ("copy-mode", Value::from("write-blocking")),
        ]);
        match qmp.command("block-job-change", change).await {
            Ok(_) => {}
            // Older versions of QEMU cannot do that. The rest is then copied at the end.
            Err(QmpError::Rejected { description, .. }) => debug!(description, "mirror unchanged"),
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

async fn copy_memory(vm: &Vm, relay: &Relay, progress: &Progress) -> CoreResult<()> {
    {
        let mut qmp = vm.qmp().await?;
        qmp.set_migration_options().await?;
        if !qmp.takes_clipboard_along().await? {
            qmp.share_clipboard(false).await?;
        }
        let uri = format!("unix:{}", path_text(relay.socket())?);
        qmp.command("migrate", object([("uri", Value::from(uri))]))
            .await?;
    }
    let copied = (progress.done(), progress.total());
    loop {
        let mut qmp = vm.qmp().await?;
        let status = qmp.query("query-migrate").await?;
        if let Some(ram) = status.get("ram") {
            let number = |key: &str| ram.get(key).and_then(Value::as_u64).unwrap_or(0);
            let remaining = number("remaining");
            let total = number("total").max(remaining);
            progress.set(copied.0 + total - remaining, copied.1 + total);
        }
        match state_of(&status) {
            "pre-switchover" => {
                qmp.end_send_jobs(false).await?;
                for disk in vm.spec().vm_config().disks {
                    qmp.remove_node(&remote_node(&disk.id)).await?;
                }
                let state = object([("state", Value::from("pre-switchover"))]);
                qmp.command("migrate-continue", state).await?;
                break;
            }
            "failed" | "cancelled" => return Err(migration_failure(&status)),
            // Without the pause the disks would not be the same.
            "completed" => {
                return Err(hypervisor_error("the migration did not wait for the disks"));
            }
            _ => {}
        }
        drop(qmp);
        tokio::time::sleep(COPY_POLL).await;
    }
    let mut qmp = vm.qmp().await?;
    let deadline = Instant::now() + JOB_TIMEOUT;
    loop {
        let status = qmp.query("query-migrate").await?;
        match state_of(&status) {
            "completed" => {
                progress.set(progress.total(), progress.total());
                return Ok(());
            }
            "failed" | "cancelled" => return Err(migration_failure(&status)),
            _ if Instant::now() >= deadline => {
                warn!("the other host does not confirm the memory of a VM");
                return Err(hypervisor_error("the migration does not end"));
            }
            _ => tokio::time::sleep(SWITCH_POLL).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_is_read_past_strange_program_names() {
        let stat = "42 (a) b (c) S 1 2 3 4 5 6 7 8 9 10 250 50 0 0 20 0 5 0 99 1 2";
        let usage = process_usage(stat, "9000 300 20 1 0 40 0");
        let expected = ContainerUsage {
            cpu_usec: 3_000_000,
            memory_bytes: 300 * 4096,
            processes: 1,
            traffic: Traffic::default(),
        };
        assert_eq!(usage, Some(expected));
        let io = "rchar: 9\nread_bytes: 4096\nwrite_bytes: 8192\ncancelled_write_bytes: 1\n";
        assert_eq!(field(io, "read_bytes: "), Some(4096));
        assert_eq!(field(io, "write_bytes: "), Some(8192));
        assert_eq!(process_usage("42 (a) S 1", "1 2"), None);
    }
}
