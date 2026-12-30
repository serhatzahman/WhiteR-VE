//! Operations that work the same way in every kind of pool.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tracing::warn;
use whiter_core::{CoreError, CoreResult, StorageKind, StoragePoolStatus};

use crate::ceph::Ceph;
use crate::directory::Directory;
use crate::lvm::LvmThin;
use crate::process::{io_error, run};
use crate::snapshot::{VolumeAccess, snapshot_tag};
use crate::volume::{KEY_SECRET, Volume, image_options};
use crate::zfs::Zfs;
use crate::{PoolSpec, path_text};

const GIB: u64 = 1024 * 1024 * 1024;
/// Room for the LUKS header in front of the content of an encrypted block device.
const LUKS_HEADER_BYTES: u64 = 16 * 1024 * 1024;
/// A cluster that cannot be reached would otherwise block forever.
const STATUS_TIMEOUT: Duration = Duration::from_secs(15);
/// Snapshot that linked clones of a sealed volume are based on.
pub(crate) const GOLDEN_SNAPSHOT: &str = "golden";
/// Ends the name of the temporary volume that shows a snapshot while it is copied.
const VIEW_SUFFIX: &str = "-view";
/// udev and closing processes can keep a device open for a moment.
const BUSY_RETRIES: u32 = 20;
const BUSY_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeState {
    Missing,
    /// Still being filled, outdated, or abandoned.
    Incomplete,
    Complete,
}

/// Primitive operations of one kind of storage. Names are chosen by [`Pool`]'s callers and
/// consist of letters, digits, and `-`.
#[async_trait]
pub trait StorageBackend: Send + Sync {
    fn kind(&self) -> StorageKind;
    /// Whether the other hosts of the cluster see the same volumes.
    fn is_shared(&self) -> bool {
        false
    }
    fn volume(&self, name: &str) -> Volume;
    /// Checks at startup that the pool is usable.
    async fn check(&self) -> CoreResult<()>;
    async fn state(&self, name: &str) -> CoreResult<VolumeState>;
    async fn set_complete(&self, name: &str, complete: bool) -> CoreResult<()>;
    /// Reserves the name as an incomplete volume. Block devices read as zeros afterwards; image
    /// files still have to be created.
    async fn allocate(&self, name: &str, bytes: u64) -> CoreResult<()>;
    /// Removes a volume in any state. Succeeds if there is none.
    async fn delete(&self, name: &str) -> CoreResult<()>;
    async fn list(&self, prefix: &str) -> CoreResult<Vec<String>>;
    /// Protects a volume from changes, so that linked clones can be based on it.
    async fn seal(&self, name: &str) -> CoreResult<()>;
    /// Creates `name`, incomplete, as a writable copy of the sealed volume `base`.
    async fn clone_linked(&self, base: &str, name: &str) -> CoreResult<()>;
    /// Names of all snapshots of a volume, oldest first.
    async fn snapshots(&self, _name: &str) -> CoreResult<Vec<String>> {
        Err(no_snapshots())
    }
    async fn take_snapshot(&self, _name: &str, _snapshot: &str) -> CoreResult<()> {
        Err(no_snapshots())
    }
    /// Whether newer snapshots would be lost by going back to an older one.
    fn restores_only_newest(&self) -> bool {
        false
    }
    /// Gives an unused volume the content it had at a snapshot, which stays.
    async fn restore_snapshot(&self, _name: &str, _snapshot: &str) -> CoreResult<()> {
        Err(no_snapshots())
    }
    /// Brings a volume back that an interrupted [`Self::restore_snapshot`] has left missing.
    async fn finish_restore(&self, _name: &str) -> CoreResult<()> {
        Ok(())
    }
    /// Succeeds if there is no such snapshot.
    async fn delete_snapshot(&self, _name: &str, _snapshot: &str) -> CoreResult<()> {
        Err(no_snapshots())
    }
    /// Makes the content of a snapshot readable. This can take a volume of its own, `view`, which
    /// has to be deleted afterwards.
    async fn open_snapshot(&self, _name: &str, _snapshot: &str, _view: &str) -> CoreResult<Volume> {
        Err(no_snapshots())
    }
    /// Makes a volume at least this large. Not for images, whose size only QEMU can change.
    async fn grow(&self, _name: &str, _bytes: u64) -> CoreResult<()> {
        Err(CoreError::Unsupported(
            "this kind of storage does not change sizes itself".to_owned(),
        ))
    }
    /// Total and available bytes.
    async fn usage(&self) -> CoreResult<(u64, u64)>;
}

fn no_snapshots() -> CoreError {
    CoreError::Unsupported("this kind of storage does not take snapshots itself".to_owned())
}

/// A volume to copy, as it is or as it was at a snapshot.
#[derive(Clone, Copy)]
pub struct CopySource<'a> {
    pub pool: &'a Pool,
    pub name: &'a str,
    /// Without one, nobody may have the volume open.
    pub snapshot: Option<&'a str>,
}

pub struct Pool {
    name: String,
    backend: Box<dyn StorageBackend>,
    qemu_img: PathBuf,
    /// Held during a measurement.
    measuring: tokio::sync::Mutex<()>,
}

impl Pool {
    /// Opens a pool. Directories are created, everything else has to exist.
    pub async fn open(name: &str, spec: &PoolSpec, qemu_img: &Path) -> CoreResult<Self> {
        let backend: Box<dyn StorageBackend> = match spec {
            PoolSpec::Directory(path) => {
                Box::new(Directory::new(path.clone(), qemu_img.to_owned(), false))
            }
            PoolSpec::SharedDirectory(path) => {
                Box::new(Directory::new(path.clone(), qemu_img.to_owned(), true))
            }
            PoolSpec::Zfs { dataset } => Box::new(Zfs::new(dataset)),
            PoolSpec::LvmThin {
                volume_group,
                thin_pool,
            } => Box::new(LvmThin::new(volume_group, thin_pool)),
            PoolSpec::CephRbd { user, pool } => Box::new(Ceph::new(user, pool)),
        };
        backend.check().await.map_err(|err| {
            CoreError::Validation(format!("storage pool '{name}' is not usable: {err}"))
        })?;
        Ok(Self {
            name: name.to_owned(),
            backend,
            qemu_img: qemu_img.to_owned(),
            measuring: tokio::sync::Mutex::new(()),
        })
    }

    pub(crate) fn measuring(&self) -> &tokio::sync::Mutex<()> {
        &self.measuring
    }

    pub(crate) fn backend(&self) -> &dyn StorageBackend {
        &*self.backend
    }

    pub(crate) async fn allocate(&self, name: &str, bytes: u64) -> CoreResult<()> {
        self.backend.allocate(name, bytes).await
    }

    pub fn volume(&self, name: &str) -> Volume {
        self.backend.volume(name)
    }

    pub fn is_shared(&self) -> bool {
        self.backend.is_shared()
    }

    pub(crate) fn qemu_img(&self) -> &Path {
        &self.qemu_img
    }

    pub async fn state(&self, name: &str) -> CoreResult<VolumeState> {
        self.backend.state(name).await
    }

    pub async fn set_complete(&self, name: &str, complete: bool) -> CoreResult<()> {
        self.backend.set_complete(name, complete).await
    }

    pub async fn delete(&self, name: &str) -> CoreResult<()> {
        self.backend.delete(name).await
    }

    pub async fn list(&self, prefix: &str) -> CoreResult<Vec<String>> {
        self.backend.list(prefix).await
    }

    pub async fn seal(&self, name: &str) -> CoreResult<()> {
        self.backend.seal(name).await
    }

    pub async fn status(&self) -> StoragePoolStatus {
        let usage = tokio::time::timeout(STATUS_TIMEOUT, self.backend.usage()).await;
        let usage = match usage.unwrap_or_else(|_| {
            let seconds = STATUS_TIMEOUT.as_secs();
            Err(CoreError::Hypervisor(format!(
                "no answer within {seconds} seconds"
            )))
        }) {
            Ok(usage) => Some(usage),
            Err(err) => {
                warn!(pool = %self.name, error = %err, "storage pool is not available");
                None
            }
        };
        let (total_bytes, available_bytes) = usage.unwrap_or_default();
        StoragePoolStatus {
            name: self.name.clone(),
            kind: self.backend.kind(),
            shared: self.backend.is_shared(),
            online: usage.is_some(),
            total_bytes,
            available_bytes,
            forecast: None,
        }
    }

    /// Creates an empty volume that is still marked as incomplete, for a mirror to fill.
    pub async fn create_target(
        &self,
        name: &str,
        size_gib: u32,
        key: Option<&str>,
    ) -> CoreResult<()> {
        if self.state(name).await? != VolumeState::Missing {
            return Err(CoreError::Conflict(format!(
                "volume {name} already exists in storage pool '{}'",
                self.name
            )));
        }
        let result = self.format(name, size_gib, key, None).await;
        self.clean_up_after(name, result).await
    }

    /// Creates an incomplete volume that shows what is in the raw image node `backing` until
    /// something else is written. Only possible in directories.
    pub async fn create_overlay(
        &self,
        name: &str,
        size_gib: u32,
        backing: &Value,
        key: Option<&str>,
    ) -> CoreResult<()> {
        if self.backend.kind() != StorageKind::Directory {
            return Err(CoreError::Unsupported(format!(
                "storage pool '{}' is not a directory, which instant recovery needs",
                self.name
            )));
        }
        if self.state(name).await? != VolumeState::Missing {
            return Err(CoreError::Conflict(format!("volume {name} already exists")));
        }
        let backing = format!("json:{backing}");
        let result = self.format(name, size_gib, key, Some(&backing)).await;
        self.clean_up_after(name, result).await
    }

    /// Whether volumes of this pool can show another image until they are written, which only
    /// files can.
    pub fn holds_overlays(&self) -> bool {
        self.backend.kind() == StorageKind::Directory
    }

    /// Whether a volume needs another image besides itself.
    pub fn is_overlay(&self, name: &str) -> CoreResult<bool> {
        match self.volume(name) {
            Volume::File(path) => qcow2_has_backing(&path),
            Volume::Block(_) | Volume::Rbd { .. } => Ok(false),
        }
    }

    /// Copies everything an overlay still shows of the image behind it. Nobody else may use the
    /// volume meanwhile.
    pub async fn absorb_backing(
        &self,
        name: &str,
        size_gib: u32,
        key: Option<&str>,
    ) -> CoreResult<()> {
        let secret = format!("secret,id={KEY_SECRET},file=/dev/stdin");
        let node = self
            .volume(name)
            .blockdev("overlay", size_gib, key.is_some())?;
        let node = image_options(&node);
        let mut args = vec!["rebase", "-q"];
        if key.is_some() {
            args.extend(["--object", &secret]);
        }
        args.extend(["--image-opts", "-b", "", &node]);
        run(&self.qemu_img, &args, key).await.map(|_| ())
    }

    /// Creates a volume, empty or as a copy of the image node `source`, encrypted if `key` is
    /// given. The same key also opens `source` if that is encrypted.
    pub async fn create(
        &self,
        name: &str,
        size_gib: u32,
        source: Option<&Value>,
        key: Option<&str>,
    ) -> CoreResult<()> {
        self.create_target(name, size_gib, key).await?;
        let result = async {
            if let Some(source) = source {
                self.fill(name, size_gib, source, &[], key).await?;
            }
            self.set_complete(name, true).await
        }
        .await;
        self.clean_up_after(name, result).await
    }

    /// Creates a volume as a copy of an unencrypted one, which can be smaller.
    pub async fn create_copy(
        &self,
        name: &str,
        size_gib: u32,
        source: CopySource<'_>,
        key: Option<&str>,
    ) -> CoreResult<()> {
        self.create_target(name, size_gib, key).await?;
        let result = async {
            self.copy(name, size_gib, source, key).await?;
            self.set_complete(name, true).await
        }
        .await;
        self.clean_up_after(name, result).await
    }

    async fn copy(
        &self,
        name: &str,
        size_gib: u32,
        source: CopySource<'_>,
        key: Option<&str>,
    ) -> CoreResult<()> {
        let volume = source.pool.volume(source.name);
        let Some(snapshot) = source.snapshot else {
            return self
                .fill(name, size_gib, &volume.whole("source")?, &[], key)
                .await;
        };
        let tag = snapshot_tag(snapshot);
        if source.pool.keeps_snapshots_in_images() {
            // A snapshot does not change, also while QEMU writes to the rest of the image.
            let options = ["-U", "-l", &format!("snapshot.name={tag}")];
            let node = volume.whole("source")?;
            return self.fill(name, size_gib, &node, &options, key).await;
        }
        // Belongs to the new volume by its name, so that it goes together with it.
        let view = format!("{name}{VIEW_SUFFIX}");
        let backend = source.pool.backend();
        backend.delete(&view).await?;
        let copied = async {
            let opened = backend.open_snapshot(source.name, &tag, &view).await?;
            self.fill(name, size_gib, &opened.whole("source")?, &[], key)
                .await
        }
        .await;
        copied.and(backend.delete(&view).await)
    }

    /// Makes a volume at least as large as it is described. Whoever has it open does not notice
    /// by itself, and images must not be open at all.
    pub async fn grow(&self, volume: VolumeAccess<'_>) -> CoreResult<()> {
        let mut bytes = u64::from(volume.size_gib) * GIB;
        if self.keeps_snapshots_in_images() {
            if self.image_size(volume).await? >= bytes {
                return Ok(());
            }
            let size = bytes.to_string();
            return self.resize_image(volume, &size).await;
        }
        if volume.key.is_some() {
            bytes += LUKS_HEADER_BYTES;
        }
        self.backend.grow(volume.name, bytes).await
    }

    /// Creates a volume sharing all blocks with the sealed volume `base` of this pool.
    pub async fn create_linked(&self, base: &str, name: &str) -> CoreResult<()> {
        if self.state(name).await? != VolumeState::Missing {
            return Err(CoreError::Conflict(format!("volume {name} already exists")));
        }
        let result = async {
            self.backend.clone_linked(base, name).await?;
            self.set_complete(name, true).await
        }
        .await;
        self.clean_up_after(name, result).await
    }

    async fn clean_up_after(&self, name: &str, result: CoreResult<()>) -> CoreResult<()> {
        if result.is_err() {
            // The first error is the interesting one.
            let _ = self.delete(name).await;
        }
        result
    }

    async fn format(
        &self,
        name: &str,
        size_gib: u32,
        key: Option<&str>,
        backing: Option<&str>,
    ) -> CoreResult<()> {
        let bytes = u64::from(size_gib) * GIB;
        let volume = self.volume(name);
        let secret = format!("secret,id={KEY_SECRET},file=/dev/stdin");
        let uri = storage_uri(&volume)?;
        let size = bytes.to_string();
        let mut args = vec!["create", "-q"];
        if key.is_some() {
            args.extend(["--object", &secret]);
        }
        // The key is random already. Making guesses slower would only delay every start.
        let encryption =
            format!("encrypt.format=luks,encrypt.key-secret={KEY_SECRET},encrypt.iter-time=10");
        let key_option = format!("key-secret={KEY_SECRET},iter-time=10");
        if matches!(volume, Volume::File(_)) {
            self.backend.allocate(name, bytes).await?;
            args.extend(["-f", "qcow2"]);
            if key.is_some() {
                args.extend(["-o", &encryption]);
            }
            if let Some(backing) = backing {
                // Without looking at it, because it may not be there yet.
                args.extend(["-u", "-F", "raw", "-b", backing]);
            }
        } else if key.is_some() {
            // An RBD image is created by `qemu-img` itself, and counts as incomplete at first.
            if !matches!(volume, Volume::Rbd { .. }) {
                let bytes = bytes + LUKS_HEADER_BYTES;
                self.backend.allocate(name, bytes).await?;
            }
            args.extend(["-f", "luks", "-o", &key_option]);
        } else {
            return self.backend.allocate(name, bytes).await;
        }
        args.extend([uri.as_str(), &size]);
        run(&self.qemu_img, &args, key).await.map(|_| ())
    }

    async fn fill(
        &self,
        name: &str,
        size_gib: u32,
        source: &Value,
        source_options: &[&str],
        key: Option<&str>,
    ) -> CoreResult<()> {
        let volume = self.volume(name);
        let secret = format!("secret,id={KEY_SECRET},file=/dev/stdin");
        let source = format!("json:{source}");
        let target = image_options(&volume.blockdev("target", size_gib, key.is_some())?);
        let mut args = vec!["convert", "-n", "--target-image-opts"];
        // What has never been written through the encryption reads as garbage.
        if key.is_none() || matches!(volume, Volume::File(_)) {
            args.push("--target-is-zero");
        }
        if key.is_some() {
            args.extend(["--object", &secret]);
        }
        args.extend(source_options);
        args.extend([source.as_str(), &target]);
        match run(&self.qemu_img, &args, key).await {
            // Part of "Output file is smaller than input file".
            Err(CoreError::Hypervisor(reason)) if reason.contains("smaller than") => {
                Err(CoreError::Validation(format!(
                    "the source image is larger than the disk of {size_gib} GiB"
                )))
            }
            other => other.map(|_| ()),
        }
    }
}

fn qcow2_has_backing(path: &Path) -> CoreResult<bool> {
    let mut header = [0; 16];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(io_error("read", path))?;
    let (magic, offset) = header.split_at(8);
    Ok(magic.starts_with(b"QFI\xfb") && offset.iter().any(|byte| *byte != 0))
}

/// Name of the bare storage for formatting it.
fn storage_uri(volume: &Volume) -> CoreResult<String> {
    match volume {
        Volume::File(path) | Volume::Block(path) => Ok(path_text(path)?.to_owned()),
        // Names contain neither colons nor slashes.
        Volume::Rbd {
            user, pool, image, ..
        } => Ok(format!("rbd:{pool}/{image}:id={user}")),
    }
}

/// Waits for the device node of a new block device.
pub(crate) async fn wait_for_device(path: &Path) -> CoreResult<()> {
    for _ in 0..BUSY_RETRIES {
        if path.exists() {
            return Ok(());
        }
        tokio::time::sleep(BUSY_INTERVAL).await;
    }
    Err(CoreError::Hypervisor(format!(
        "{} did not appear",
        path_text(path)?
    )))
}

/// Runs a program that removes or replaces something, waiting for the last user to let go of it.
/// `missing` is part of the message for something that does not exist, which counts as success.
pub(crate) async fn remove_with_retries(
    program: &str,
    args: &[&str],
    missing: Option<&str>,
) -> CoreResult<()> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        match run(Path::new(program), args, None).await {
            Err(CoreError::Hypervisor(reason))
                if missing.is_some_and(|missing| reason.contains(missing)) =>
            {
                return Ok(());
            }
            Err(CoreError::Hypervisor(reason))
                if attempt < BUSY_RETRIES
                    && (reason.contains("busy") || reason.contains("in use")) =>
            {
                tokio::time::sleep(BUSY_INTERVAL).await;
            }
            other => return other.map(|_| ()),
        }
    }
}
