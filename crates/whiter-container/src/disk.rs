//! Disks of containers.
//!
//! Containers share the kernel of the host, so their file systems have to be mounted there.
//! `qemu-nbd` turns a volume of any storage pool, encrypted or not, into a block device.
//!
//! What is attached can be told from the runtime directory of the workload, which is lost
//! together with the devices when the host restarts.

use std::collections::BTreeMap;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, chown, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nix::fcntl::OFlag;
use nix::sys::stat::{major, minor};
use rustix::net::AddressFamily;
use rustix::net::sockopt::{set_socket_send_buffer_size_force, socket_domain};
use rustix::process::{Pid, PidfdFlags, PidfdGetfdFlags, pidfd_getfd, pidfd_open};
use tokio::process::Command;
use tracing::warn;
use uuid::Uuid;
use whiter_core::{
    BoxedDisk, BoxedStream, CoreError, CoreResult, MigrationDisk, MigrationOffer, Progress,
    ROOT_DISK as ROOT, RootDisk, SharedLink, SnapshotContent, StoragePoolStatus, TakenSnapshot,
    Workload, WorkloadKeys,
};
use whiter_storage::arrival::{arrival, disk_bytes, end_arrival};
use whiter_storage::process::{
    find_process, io_error, remove_file, run, terminate, wait_for_end, write_private,
};
use whiter_storage::{
    CopySource, Exporter, KEY_SECRET, NbdClient, Pool, PoolSpec, Receiver, VolumeAccess,
    VolumeState, image_options, path_text,
};

use crate::user_ids::{RANGE, Slot};

const ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
const ATTACH_ATTEMPTS: u32 = 5;
const DETACH_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// More than all requests that a device can have under way.
const SEND_BUFFER: usize = 32 << 20;
const MODULE: &str = "nbd";

/// Storage pools as seen by containers.
pub struct Disks {
    pools: BTreeMap<String, Pool>,
    keys: Arc<dyn WorkloadKeys>,
    qemu_nbd: PathBuf,
    /// The device taken last. Held while a free one is being looked for and taken.
    last_device: tokio::sync::Mutex<Option<u32>>,
}

/// Directory of a workload below `/run`, containing its mounted disk.
#[derive(Debug, Clone)]
pub struct RuntimeDir(PathBuf);

impl RuntimeDir {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Where the disk is mounted.
    pub fn mount_point(&self) -> PathBuf {
        self.0.join("disk")
    }

    /// Bytes read from and written to the mounted disk. None if there is no disk.
    pub fn traffic(&self) -> Option<(u64, u64)> {
        let device = |path: &Path| path.metadata().ok().map(|file| file.dev());
        let disk = device(&self.mount_point())?;
        if Some(disk) == device(&self.0) {
            return None;
        }
        let (major, minor) = (major(disk), minor(disk));
        let stat = std::fs::read_to_string(format!("/sys/dev/block/{major}:{minor}/stat"));
        parse_block_stat(&stat.ok()?)
    }

    /// Link to the block device.
    fn device_link(&self) -> PathBuf {
        self.0.join("device")
    }

    fn pid_file(&self) -> PathBuf {
        self.0.join("nbd.pid")
    }

    /// Exists while nothing can be written to the disk.
    fn freeze_marker(&self) -> PathBuf {
        self.0.join("frozen")
    }

    /// Creates the directory so that only the superuser and, if given, the root group of a
    /// container can get to its content.
    pub fn create(&self, container: Option<Slot>) -> CoreResult<()> {
        let mount_point = self.mount_point();
        std::fs::create_dir_all(&mount_point).map_err(io_error("create", &mount_point))?;
        let group = container.map_or(0, Slot::first_id);
        chown(&self.0, Some(0), Some(group)).map_err(io_error("change the owner of", &self.0))?;
        std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o710))
            .map_err(io_error("protect", &self.0))
    }

    /// Creates a directory in here that the container can pass through but not list.
    pub fn create_passage(&self, name: &str) -> CoreResult<PathBuf> {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).map_err(io_error("create", &path))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o711))
            .map_err(io_error("protect", &path))?;
        Ok(path)
    }

    pub fn is_mounted(&self) -> CoreResult<bool> {
        let table = Path::new("/proc/self/mountinfo");
        let content = std::fs::read_to_string(table).map_err(io_error("read", table))?;
        // Runtime directories contain no characters the kernel would escape.
        let mount_point = self.mount_point();
        let mount_point = path_text(&mount_point)?;
        Ok(content
            .lines()
            .any(|line| line.split(' ').nth(4) == Some(mount_point)))
    }

    /// The device, if it is connected.
    fn device(&self) -> Option<PathBuf> {
        let device = std::fs::read_link(self.device_link()).ok()?;
        let server = find_process(&self.pid_file(), &connect_argument(&device))?;
        is_served_by(&device, server).then_some(device)
    }
}

fn connect_argument(device: &Path) -> String {
    format!("--connect={}", device.display())
}

/// The same in every pool.
fn volume_name(workload: &Workload) -> String {
    format!("{}{ROOT}", volume_prefix(workload.vmid, workload.id))
}

fn volume_prefix(vmid: u32, workload_id: Uuid) -> String {
    format!("{vmid}-{workload_id}-")
}

fn root_disk(workload: &Workload) -> CoreResult<&RootDisk> {
    workload.root_disk().ok_or_else(|| {
        CoreError::Validation(format!("workload {} has no disk settings", workload.vmid))
    })
}

impl Disks {
    /// Opens the pools and loads the kernel module.
    pub async fn open(
        pools: &BTreeMap<String, PoolSpec>,
        keys: Arc<dyn WorkloadKeys>,
        qemu_img: &Path,
        qemu_nbd: &Path,
    ) -> CoreResult<Self> {
        run(qemu_nbd, &["--version"], None).await?;
        if !Path::new("/sys/block/nbd0").exists() {
            run(Path::new("modprobe"), &[MODULE], None).await?;
        }
        let mut opened = BTreeMap::new();
        for (name, spec) in pools {
            opened.insert(name.clone(), Pool::open(name, spec, qemu_img).await?);
        }
        Ok(Self {
            pools: opened,
            keys,
            qemu_nbd: qemu_nbd.to_owned(),
            last_device: tokio::sync::Mutex::default(),
        })
    }

    pub fn pool(&self, name: &str) -> CoreResult<&Pool> {
        self.pools
            .get(name)
            .ok_or_else(|| CoreError::Validation(format!("storage pool '{name}' does not exist")))
    }

    pub async fn status(&self) -> Vec<StoragePoolStatus> {
        let mut status = Vec::new();
        for pool in self.pools.values() {
            status.push(pool.status().await);
        }
        status
    }

    /// Loads or creates the key, which costs an Argon2 run.
    async fn key(&self, workload_id: Uuid, create: bool) -> CoreResult<zeroize::Zeroizing<String>> {
        let keys = Arc::clone(&self.keys);
        tokio::task::spawn_blocking(move || {
            if create {
                keys.create_workload_key(workload_id)
            } else {
                keys.workload_key(workload_id)
            }
        })
        .await
        .map_err(|err| CoreError::Hypervisor(format!("key task failed: {err}")))?
    }

    /// Creates the volume of a new workload with an empty file system and mounts it.
    pub async fn create(
        &self,
        workload: &Workload,
        runtime: &RuntimeDir,
        slot: Option<Slot>,
    ) -> CoreResult<()> {
        let disk = root_disk(workload)?;
        let pool = self.pool(&disk.pool)?;
        let key = if disk.encrypted {
            Some(self.key(workload.id, true).await?)
        } else {
            None
        };
        let key = key.as_ref().map(|key| key.as_str());
        pool.create(&volume_name(workload), disk.size_gib, None, key)
            .await?;
        runtime.create(slot)?;
        let device = self.attach(workload, runtime).await?;
        let format = ["-q", "-F", "-m", "0", path_text(&device)?];
        run(Path::new("mkfs.ext4"), &format, None).await?;
        mount(&device, runtime, slot).await
    }

    /// Creates the volume of a new workload with the content of another one and mounts it.
    /// Without a snapshot, the other one must not be mounted.
    pub async fn create_copy(
        &self,
        workload: &Workload,
        runtime: &RuntimeDir,
        slot: Option<Slot>,
        source: &Workload,
        snapshot: Option<&str>,
    ) -> CoreResult<()> {
        let (disk, source_disk) = (root_disk(workload)?, root_disk(source)?);
        if source_disk.encrypted {
            return Err(CoreError::Conflict(
                "workloads with encrypted disks cannot be cloned".to_owned(),
            ));
        }
        let key = if disk.encrypted {
            Some(self.key(workload.id, true).await?)
        } else {
            None
        };
        let source = CopySource {
            pool: self.pool(&source_disk.pool)?,
            name: &volume_name(source),
            snapshot,
        };
        let key = key.as_ref().map(|key| key.as_str());
        self.pool(&disk.pool)?
            .create_copy(&volume_name(workload), disk.size_gib, source, key)
            .await?;
        self.mount(workload, runtime, slot).await
    }

    /// Makes the unmounted disk of a workload at least as large as `workload` says. The file
    /// system follows as soon as it is mounted.
    pub async fn grow(&self, workload: &Workload, runtime: &RuntimeDir) -> CoreResult<()> {
        if runtime.is_mounted()? {
            return Err(CoreError::Conflict(
                "the workload has to be stopped".to_owned(),
            ));
        }
        self.with_volume(workload, runtime, async |pool, volume| {
            pool.grow(volume).await
        })
        .await
    }

    /// Makes the content of the disk available below [`RuntimeDir::mount_point`]. With a slot,
    /// ids on the disk are shown as those of the container.
    pub async fn mount(
        &self,
        workload: &Workload,
        runtime: &RuntimeDir,
        slot: Option<Slot>,
    ) -> CoreResult<()> {
        if runtime.is_mounted()? {
            if runtime.device().is_some() {
                return Ok(());
            }
            // Its device failed under it.
            self.unmount(runtime).await?;
        }
        runtime.create(slot)?;
        let device = self.attach(workload, runtime).await?;
        mount(&device, runtime, slot).await?;
        // The volume can have grown since the last time. Otherwise this does nothing.
        let resized = run(Path::new("resize2fs"), &[path_text(&device)?], None).await;
        if let Err(err) = resized {
            warn!(vmid = workload.vmid, error = %err, "a file system does not use its whole disk");
        }
        Ok(())
    }

    async fn attach(&self, workload: &Workload, runtime: &RuntimeDir) -> CoreResult<PathBuf> {
        if let Some(device) = runtime.device() {
            return Ok(device);
        }
        let disk = root_disk(workload)?;
        let pool = self.pool(&disk.pool)?;
        let name = volume_name(workload);
        if pool.state(&name).await? != VolumeState::Complete {
            return Err(CoreError::Conflict(format!(
                "the disk is missing from storage pool '{}'",
                disk.pool
            )));
        }
        let node = pool
            .volume(&name)
            .blockdev("root", disk.size_gib, disk.encrypted)?;
        let options = image_options(&node);
        let key = if disk.encrypted {
            Some(self.key(workload.id, false).await?)
        } else {
            None
        };
        let key = key.as_ref().map(|key| key.as_str());
        let mut last_device = self.last_device.lock().await;
        for _ in 0..ATTACH_ATTEMPTS {
            let number = free_device(*last_device)?;
            *last_device = Some(number);
            let device = device_path(number);
            if self.connect(&device, &options, key, runtime).await? {
                return Ok(device);
            }
            // Another program was faster, or the device was not completely released yet.
        }
        Err(CoreError::Hypervisor(
            "no network block device could be connected".to_owned(),
        ))
    }

    /// Starts the server of a device. Returns false if the device belongs to somebody else.
    async fn connect(
        &self,
        device: &Path,
        image: &str,
        key: Option<&str>,
        runtime: &RuntimeDir,
    ) -> CoreResult<bool> {
        let connect = connect_argument(device);
        let pid_file = format!("--pid-file={}", path_text(&runtime.pid_file())?);
        // The default is shared by all servers of a device, so that one of two that start at the
        // same time would connect the kernel to the image of the other.
        let socket = format!("--socket={}", path_text(&runtime.0.join("nbd.sock"))?);
        let secret = format!("secret,id={KEY_SECRET},file=/dev/stdin");
        let mut args = vec![connect.as_str(), &socket, "--fork", &pid_file];
        args.push("--discard=unmap");
        if key.is_some() {
            args.extend(["--object", &secret]);
        }
        args.extend(["--image-opts", image]);
        let link = runtime.device_link();
        remove_file(&link)?;
        // Before the server starts, so that no daemon can ever lose track of it.
        symlink(device, &link).map_err(io_error("create", &link))?;
        run(&self.qemu_nbd, &args, key).await?;
        // The server returns before the kernel has set the device up, and ends by itself if it
        // cannot have the device.
        let deadline = tokio::time::Instant::now() + ATTACH_TIMEOUT;
        while let Some(server) = find_process(&runtime.pid_file(), &connect) {
            match serving_thread(device) {
                Some(thread) if !belongs_to(&thread, server) => {
                    // The server does not always notice.
                    terminate(&runtime.pid_file(), &connect, DETACH_TIMEOUT).await?;
                    return Ok(false);
                }
                Some(_) if has_size(device) => {
                    enlarge_send_buffers(server)
                        .map_err(io_error("prepare the connection of", device))?;
                    return Ok(true);
                }
                _ => {}
            }
            if tokio::time::Instant::now() > deadline {
                return Err(CoreError::Hypervisor(format!(
                    "{} did not become ready",
                    device.display()
                )));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(false)
    }

    /// Unmounts the disk and releases its device. Succeeds if there is nothing to do.
    pub async fn unmount(&self, runtime: &RuntimeDir) -> CoreResult<()> {
        let mount_point = runtime.mount_point();
        // Podman mounts some of its own directories again.
        let args = ["--recursive", path_text(&mount_point)?];
        let deadline = Instant::now() + DETACH_TIMEOUT;
        while runtime.is_mounted()? {
            // Something that was just killed can still be about to end.
            if let Err(err) = run(Path::new("umount"), &args, None).await {
                if Instant::now() > deadline {
                    return Err(err);
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        }
        if let Ok(device) = std::fs::read_link(runtime.device_link()) {
            let argument = connect_argument(&device);
            if let Some(server) = find_process(&runtime.pid_file(), &argument) {
                if is_served_by(&device, server) {
                    wait_until_free(&device).await?;
                    run(&self.qemu_nbd, &["--disconnect", path_text(&device)?], None).await?;
                } else {
                    // It never got the device, which may be used by another program.
                    terminate(&runtime.pid_file(), &argument, DETACH_TIMEOUT).await?;
                }
                // Its last actions would disturb the next user of the device.
                if !wait_for_end(server, DETACH_TIMEOUT).await {
                    return Err(CoreError::Hypervisor(format!(
                        "{} is still in use",
                        device.display()
                    )));
                }
            }
        }
        remove_file(&runtime.device_link())?;
        remove_file(&runtime.pid_file())
    }

    /// Opens the volume of a workload, which nobody else may have open, unless its storage takes
    /// snapshots by itself.
    async fn with_volume<T>(
        &self,
        workload: &Workload,
        runtime: &RuntimeDir,
        act: impl AsyncFnOnce(&Pool, VolumeAccess<'_>) -> CoreResult<T>,
    ) -> CoreResult<T> {
        let disk = root_disk(workload)?;
        let pool = self.pool(&disk.pool)?;
        if pool.keeps_snapshots_in_images() && runtime.is_mounted()? {
            return Err(CoreError::Conflict(format!(
                "the workload has to be stopped, because storage pool '{}' keeps snapshots in the \
                 file of the disk",
                disk.pool
            )));
        }
        let key = self.disk_key(workload).await?;
        let access = VolumeAccess {
            name: &volume_name(workload),
            size_gib: disk.size_gib,
            key: key.as_ref().map(|key| key.as_str()),
        };
        act(pool, access).await
    }

    /// Keeps the current content of the disk. A workload that runs waits for a moment whenever it
    /// writes something.
    pub async fn take_snapshot(
        &self,
        workload: &Workload,
        runtime: &RuntimeDir,
        name: &str,
    ) -> CoreResult<TakenSnapshot> {
        let is_mounted = runtime.is_mounted()?;
        self.with_volume(workload, runtime, async |pool, volume| {
            if !is_mounted {
                return pool.take_snapshot(volume, name).await;
            }
            // Tells the next daemon if this one does not live to continue the file system.
            write_private(&runtime.freeze_marker(), b"")?;
            let frozen = freeze(runtime, "--freeze").await;
            let taken = match &frozen {
                Ok(()) => pool.take_snapshot(volume, name).await,
                Err(_) => Ok(()),
            };
            let thawed = self.thaw(runtime).await;
            frozen.and(thawed).and(taken)
        })
        .await?;
        Ok(TakenSnapshot {
            disks: vec![ROOT.to_owned()],
            content: if is_mounted {
                SnapshotContent::FileSystems
            } else {
                SnapshotContent::Stopped
            },
        })
    }

    /// Lets a workload write again after a snapshot, also one an earlier daemon was taking.
    pub async fn thaw(&self, runtime: &RuntimeDir) -> CoreResult<()> {
        let marker = runtime.freeze_marker();
        if !marker.exists() {
            return Ok(());
        }
        if runtime.is_mounted()?
            && let Err(err) = freeze(runtime, "--unfreeze").await
            // It was not frozen.
            && !err.to_string().contains("Invalid argument")
        {
            return Err(err);
        }
        remove_file(&marker)
    }

    /// Gives the unmounted disk of a workload the content it had. Only `Hypervisor` errors can
    /// mean that it has changed.
    pub async fn restore_snapshot(
        &self,
        workload: &Workload,
        runtime: &RuntimeDir,
        name: &str,
    ) -> CoreResult<()> {
        if runtime.is_mounted()? {
            return Err(CoreError::Conflict(
                "the workload has to be stopped".to_owned(),
            ));
        }
        self.with_volume(workload, runtime, async |pool, volume| {
            pool.check_restore(volume, name).await?;
            pool.restore_snapshot(volume, name)
                .await
                .map_err(|err| CoreError::Hypervisor(format!("the disk was not restored: {err}")))
        })
        .await
    }

    /// Succeeds if there is no such snapshot.
    pub async fn delete_snapshot(
        &self,
        workload: &Workload,
        runtime: &RuntimeDir,
        name: &str,
    ) -> CoreResult<()> {
        self.with_volume(workload, runtime, async |pool, volume| {
            pool.delete_snapshot(volume, name).await
        })
        .await
    }

    /// Describes the disk for the host the workload moves to.
    pub fn offer(&self, workload: &Workload) -> CoreResult<Vec<MigrationDisk>> {
        let disk = root_disk(workload)?;
        Ok(vec![MigrationDisk {
            id: ROOT.to_owned(),
            pool: disk.pool.clone(),
            size_gib: disk.size_gib,
            shared: self.pool(&disk.pool)?.is_shared(),
        }])
    }

    async fn disk_key(
        &self,
        workload: &Workload,
    ) -> CoreResult<Option<zeroize::Zeroizing<String>>> {
        if !root_disk(workload)?.encrypted {
            return Ok(None);
        }
        self.key(workload.id, false).await.map(Some)
    }

    /// Creates a volume for a workload that is about to arrive.
    pub async fn expect(&self, offer: &MigrationOffer) -> CoreResult<()> {
        let workload = &offer.workload;
        let disk = root_disk(workload)?;
        let offered = offer.disks.iter().find(|offered| {
            offered.id == ROOT && offered.pool == disk.pool && offered.size_gib == disk.size_gib
        });
        let offered = offered.ok_or_else(|| {
            CoreError::Conflict("the disk has changed in the meantime".to_owned())
        })?;
        let key = self.disk_key(workload).await?;
        let key = key.as_ref().map(|key| key.as_str());
        self.pool(&disk.pool)?
            .expect(&volume_name(workload), offered, key, offer.restored)
            .await
    }

    /// Accepts the content of a disk. `state` is the state directory of the workload.
    pub async fn open_channel(&self, state: &Path, channel: &str) -> CoreResult<BoxedStream> {
        let offer = arrival(state)?.ok_or_else(|| {
            CoreError::Conflict("this host does not wait for the workload".to_owned())
        })?;
        let disk = offer
            .disks
            .iter()
            .find(|disk| disk.id == channel && !disk.shared)
            .ok_or_else(|| CoreError::NotFound("there is no such channel".to_owned()))?;
        let key = self.disk_key(&offer.workload).await?;
        let key = key.as_ref().map(|key| key.as_str());
        let volume = volume_name(&offer.workload);
        let pool = self.pool(&disk.pool)?;
        let stream = Receiver::new(state, &disk.id)
            .open(&self.qemu_nbd, pool, &volume, disk.size_gib, key)
            .await?;
        Ok(Box::pin(stream))
    }

    /// Sends the disk of a workload that does not run.
    pub async fn send(
        &self,
        offer: &MigrationOffer,
        state: &Path,
        link: &SharedLink,
        progress: &Arc<Progress>,
    ) -> CoreResult<()> {
        let key = self.disk_key(&offer.workload).await?;
        let key = key.as_ref().map(|key| key.as_str());
        let volume = volume_name(&offer.workload);
        let copied: Vec<_> = offer.disks.iter().filter(|disk| !disk.shared).collect();
        progress.restart(copied.iter().map(|disk| disk_bytes(disk)).sum());
        for disk in copied {
            self.pool(&disk.pool)?
                .send_disk(&volume, disk, key, state, link, progress)
                .await?;
        }
        Ok(())
    }

    /// Makes the disk of a workload that has arrived usable. Can be repeated.
    pub async fn finish(&self, state: &Path) -> CoreResult<()> {
        let Some(offer) = arrival(state)? else {
            return Ok(());
        };
        for disk in &offer.disks {
            self.pool(&disk.pool)?
                .complete(&volume_name(&offer.workload), disk, state)
                .await?;
        }
        end_arrival(state)
    }

    /// Opens the disk of a workload that does not run for reading.
    pub async fn open_export(
        &self,
        workload: &Workload,
        state: &Path,
        disk_id: &str,
    ) -> CoreResult<BoxedDisk> {
        if disk_id != ROOT {
            return Err(CoreError::NotFound("there is no such disk".to_owned()));
        }
        let disk = root_disk(workload)?;
        let key = self.disk_key(workload).await?;
        let key = key.as_ref().map(|key| key.as_str());
        let (pool, volume) = (self.pool(&disk.pool)?, volume_name(workload));
        Exporter::new(state, ROOT)
            .open(&self.qemu_nbd, pool, &volume, disk.size_gib, key)
            .await
    }

    pub async fn end_export(&self, state: &Path) -> CoreResult<()> {
        Exporter::new(state, ROOT).end().await
    }

    /// Opens the disk of a workload that is being restored for writing.
    pub async fn open_restore(&self, state: &Path, disk_id: &str) -> CoreResult<BoxedDisk> {
        let stream = self.open_channel(state, disk_id).await?;
        Ok(Box::new(NbdClient::connect(stream, "").await?))
    }

    /// Removes what this host has of the disk of a workload that belongs to another one.
    pub async fn release(
        &self,
        vmid: u32,
        workload_id: Uuid,
        state: &Path,
        runtime: &RuntimeDir,
    ) -> CoreResult<()> {
        Receiver::new(state, ROOT).end().await?;
        self.unmount(runtime).await?;
        for pool in self.pools.values().filter(|pool| !pool.is_shared()) {
            for name in pool.list(&volume_prefix(vmid, workload_id)).await? {
                pool.delete(&name).await?;
            }
        }
        remove_dir(&runtime.0)
    }

    /// Unmounts and deletes the disk in whatever pool it is, together with the directory.
    pub async fn delete(
        &self,
        vmid: u32,
        workload_id: Uuid,
        runtime: &RuntimeDir,
    ) -> CoreResult<()> {
        self.unmount(runtime).await?;
        for pool in self.pools.values() {
            for name in pool.list(&volume_prefix(vmid, workload_id)).await? {
                pool.delete(&name).await?;
            }
        }
        remove_dir(&runtime.0)
    }
}

/// Waits until no mount uses the device any more. Containers that are being started have copies of
/// all mounts of the host for a moment, and until the last one is gone, data can be unwritten.
async fn wait_until_free(device: &Path) -> CoreResult<()> {
    let deadline = Instant::now() + DETACH_TIMEOUT;
    loop {
        // The kernel refuses this for the devices of file systems.
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(OFlag::O_EXCL.bits())
            .open(device);
        match opened {
            Ok(_) => return Ok(()),
            Err(err) if Instant::now() > deadline => return Err(io_error("release", device)(err)),
            Err(_) => tokio::time::sleep(POLL_INTERVAL).await,
        }
    }
}

/// Creates a directory whose content is protected individually, so that users of containers can
/// reach their own part.
pub fn create_passage(path: &Path) -> CoreResult<()> {
    let missing: Vec<&Path> = path.ancestors().take_while(|dir| !dir.exists()).collect();
    std::fs::create_dir_all(path).map_err(io_error("create", path))?;
    // The umask of a service makes every new directory private.
    for dir in std::iter::once(path).chain(missing) {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o711))
            .map_err(io_error("protect", dir))?;
    }
    for dir in path.ancestors() {
        let metadata = std::fs::metadata(dir).map_err(io_error("inspect", dir))?;
        if metadata.permissions().mode() & 0o001 == 0 {
            return Err(CoreError::Validation(format!(
                "containers cannot get to {} because {} is private",
                path.display(),
                dir.display()
            )));
        }
    }
    Ok(())
}

/// Removes a directory that may already be gone.
pub fn remove_dir(path: &Path) -> CoreResult<()> {
    match std::fs::remove_dir_all(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(io_error("remove", path)(err))
        }
        _ => Ok(()),
    }
}

async fn mount(device: &Path, runtime: &RuntimeDir, slot: Option<Slot>) -> CoreResult<()> {
    let mut options = "nodev,noatime".to_owned();
    if let Some(slot) = slot {
        options.push_str(&format!(",X-mount.idmap=b:0:{}:{RANGE}", slot.first_id()));
    }
    let mount_point = runtime.mount_point();
    let args = [
        "-t",
        "ext4",
        "-o",
        &options,
        path_text(device)?,
        path_text(&mount_point)?,
    ];
    run(Path::new("mount"), &args, None).await.map(|_| ())
}

async fn freeze(runtime: &RuntimeDir, action: &str) -> CoreResult<()> {
    let mount_point = runtime.mount_point();
    run(
        Path::new("fsfreeze"),
        &[action, path_text(&mount_point)?],
        None,
    )
    .await
    .map(|_| ())
}

fn attribute(device: &Path, name: &str) -> Option<String> {
    let path = Path::new("/sys/block").join(device.file_name()?).join(name);
    let value = std::fs::read_to_string(path).ok()?;
    Some(value.trim().to_owned())
}

/// The thread that connects the kernel to the server of a device.
fn serving_thread(device: &Path) -> Option<String> {
    attribute(device, "pid")
}

fn belongs_to(thread: &str, server: i32) -> bool {
    Path::new(&format!("/proc/{server}/task/{thread}")).exists()
}

/// Whether a device really belongs to the server with this process id. Anything else must never
/// be formatted, mounted, or disconnected.
fn is_served_by(device: &Path, server: i32) -> bool {
    serving_thread(device).is_some_and(|thread| belongs_to(&thread, server))
}

/// Makes room for all requests that the kernel can send to a server at the same time.
///
/// Before Linux 6.14, a signal that arrives while the kernel waits for room in the middle of a
/// request makes it mix up the answers and give the device up, which loses data. Programs written
/// in Go, such as Podman itself, get signals all the time.
fn enlarge_send_buffers(server: i32) -> std::io::Result<()> {
    let process = Pid::from_raw(server).ok_or(std::io::ErrorKind::InvalidInput)?;
    let process = pidfd_open(process, PidfdFlags::empty())?;
    let mut found = false;
    for entry in std::fs::read_dir(format!("/proc/{server}/fd"))? {
        let entry = entry?;
        let is_socket = std::fs::read_link(entry.path()).is_ok_and(|target| {
            target
                .as_os_str()
                .as_encoded_bytes()
                .starts_with(b"socket:")
        });
        let number = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok());
        let (true, Some(number)) = (is_socket, number) else {
            continue;
        };
        // The kernel uses one of these sockets itself, so it can only be reached there.
        let socket = pidfd_getfd(&process, number, PidfdGetfdFlags::empty())?;
        // Others belong to the storage behind the server.
        if socket_domain(&socket)? == AddressFamily::UNIX {
            set_socket_send_buffer_size_force(&socket, SEND_BUFFER)?;
            found = true;
        }
    }
    if found {
        Ok(())
    } else {
        Err(std::io::Error::other("the server has no socket"))
    }
}

/// Devices get their size last.
fn has_size(device: &Path) -> bool {
    attribute(device, "size").is_some_and(|size| size != "0")
}

fn device_path(number: u32) -> PathBuf {
    PathBuf::from(format!("/dev/{MODULE}{number}"))
}

/// Next network block device without a server. Taking turns gives the host time to notice that
/// a device was released.
fn free_device(last: Option<u32>) -> CoreResult<u32> {
    let blocks = Path::new("/sys/block");
    let mut numbers: Vec<u32> = std::fs::read_dir(blocks)
        .map_err(io_error("list", blocks))?
        .filter_map(|entry| {
            let name = entry.ok()?.file_name();
            name.to_str()?.strip_prefix(MODULE)?.parse().ok()
        })
        .collect();
    numbers.sort_unstable();
    let next = numbers.partition_point(|number| Some(*number) <= last);
    numbers.rotate_left(next);
    numbers
        .into_iter()
        .find(|number| serving_thread(&device_path(*number)).is_none())
        .ok_or_else(|| {
            CoreError::Conflict(
                "all network block devices are in use, load the nbd module with a larger nbds_max"
                    .to_owned(),
            )
        })
}

/// Feeds an archive to `tar` with the rights of the container, so that nothing in it can touch
/// the host. `source` is the archive, `target` the mounted file system, and `exclude` lists
/// patterns relative to it.
pub async fn unpack(
    source: std::fs::File,
    decompress: Option<&str>,
    exclude: &[&str],
    target: &Path,
    slot: Slot,
) -> CoreResult<()> {
    let map = format!("b:0:{}:{RANGE}", slot.first_id());
    let exclude = exclude
        .iter()
        // Archives name their members in either way.
        .flat_map(|pattern| [format!("--exclude=./{pattern}"), format!("--exclude={pattern}")]);
    let mut command = Command::new("lxc-usernsexec");
    command
        .args([
            "-m",
            &map,
            "--",
            "tar",
            "--extract",
            "--preserve-permissions",
        ])
        .args([
            "--numeric-owner",
            "--xattrs",
            "--xattrs-include=*",
            "--acls",
        ])
        .args(exclude)
        .args(decompress)
        .current_dir(target)
        .stdin(source)
        .kill_on_drop(true);
    let output = command
        .output()
        .await
        .map_err(|err| CoreError::Hypervisor(format!("failed to start lxc-usernsexec: {err}")))?;
    if output.status.success() {
        return Ok(());
    }
    let errors = String::from_utf8_lossy(&output.stderr);
    Err(CoreError::Validation(format!(
        "the archive cannot be unpacked: {}",
        whiter_storage::process::tail(&errors)
    )))
}

/// Bytes read and written according to the statistics of a block device.
fn parse_block_stat(text: &str) -> Option<(u64, u64)> {
    // Whatever the device uses itself.
    const SECTOR: u64 = 512;
    let mut fields = text.split_ascii_whitespace();
    let read: u64 = fields.nth(2)?.parse().ok()?;
    let written: u64 = fields.nth(3)?.parse().ok()?;
    Some((read.saturating_mul(SECTOR), written.saturating_mul(SECTOR)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traffic_is_that_of_the_mounted_device() -> Result<(), Box<dyn std::error::Error>> {
        let stat = "  12  3  80  5  7  2  16  9  0  9  9  0  0  0  0\n";
        assert_eq!(parse_block_stat(stat), Some((80 * 512, 16 * 512)));
        assert_eq!(parse_block_stat("1 2"), None);
        // Nothing is mounted, so the file system is not the one of a container.
        let dir = tempfile::tempdir()?;
        let runtime = RuntimeDir::new(dir.path().to_owned());
        assert_eq!(runtime.traffic(), None);
        std::fs::create_dir(runtime.mount_point())?;
        assert_eq!(runtime.traffic(), None);
        Ok(())
    }

    #[test]
    fn attached_devices_are_recognized_by_their_server() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let runtime = RuntimeDir::new(dir.path().to_owned());
        assert!(runtime.device().is_none());
        assert!(!runtime.is_mounted()?);
        symlink("/dev/nbd3", runtime.device_link())?;
        assert!(runtime.device().is_none());

        // Another process that has reused the id does not count.
        std::fs::write(runtime.pid_file(), std::process::id().to_string())?;
        assert!(runtime.device().is_none());
        Ok(())
    }

    #[test]
    fn new_directories_let_containers_through() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("a/b");
        create_passage(&path)?;
        for dir in [dir.path().join("a"), path] {
            assert_eq!(std::fs::metadata(dir)?.permissions().mode() & 0o777, 0o711);
        }
        Ok(())
    }
}
