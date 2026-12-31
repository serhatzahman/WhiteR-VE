//! qcow2 images in a directory, which can also be a mounted NFS or CephFS export.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Mutex;
use whiter_core::{CoreError, CoreResult, StorageKind};

use crate::path_text;
use crate::pool::{StorageBackend, VolumeState};
use crate::process::{
    create_private_dir, io_error, remove_file, run, sync_directory, write_private,
};
use crate::volume::Volume;

const EXTENSION: &str = "qcow2";

pub(crate) struct Directory {
    dir: PathBuf,
    qemu_img: PathBuf,
    shared: bool,
    /// Held by the one question about the size that is under way.
    asking: Arc<Mutex<()>>,
}

impl Directory {
    pub(crate) fn new(dir: PathBuf, qemu_img: PathBuf, shared: bool) -> Self {
        Self {
            dir,
            qemu_img,
            shared,
            asking: Arc::default(),
        }
    }

    fn image(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.{EXTENSION}"))
    }

    /// Exists next to an image that is not complete.
    fn marker(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.incomplete"))
    }

    fn mark_incomplete(&self, name: &str) -> CoreResult<()> {
        let marker = self.marker(name);
        write_private(&marker, b"")?;
        sync_directory(&marker)
    }
}

#[async_trait]
impl StorageBackend for Directory {
    fn kind(&self) -> StorageKind {
        StorageKind::Directory
    }

    fn is_shared(&self) -> bool {
        self.shared
    }

    fn volume(&self, name: &str) -> Volume {
        Volume::File(self.image(name))
    }

    async fn check(&self) -> CoreResult<()> {
        if self.shared {
            use std::os::unix::fs::MetadataExt;

            let device = |dir: &Path| {
                let metadata = std::fs::metadata(dir).map_err(io_error("open", dir))?;
                Ok::<_, CoreError>(metadata.dev())
            };
            // Otherwise the disks would end up below the mount point, where only this host is.
            if device(&self.dir)? == device(Path::new("/"))? {
                return Err(CoreError::Validation(format!(
                    "no shared file system is mounted at {}",
                    self.dir.display()
                )));
            }
        }
        create_private_dir(&self.dir)
    }

    async fn state(&self, name: &str) -> CoreResult<VolumeState> {
        Ok(if self.marker(name).exists() {
            VolumeState::Incomplete
        } else if self.image(name).is_file() {
            VolumeState::Complete
        } else {
            VolumeState::Missing
        })
    }

    async fn set_complete(&self, name: &str, complete: bool) -> CoreResult<()> {
        if !complete {
            return self.mark_incomplete(name);
        }
        let image = self.image(name);
        let to_sync = image.clone();
        // The content has to be durable before the marker disappears.
        tokio::task::spawn_blocking(move || std::fs::File::open(&to_sync)?.sync_all())
            .await
            .unwrap_or_else(|err| Err(std::io::Error::other(err)))
            .map_err(io_error("store", &image))?;
        remove_file(&self.marker(name))?;
        sync_directory(&image)
    }

    async fn allocate(&self, name: &str, _bytes: u64) -> CoreResult<()> {
        self.mark_incomplete(name)?;
        // Created here so that nobody else can read what is written later.
        write_private(&self.image(name), b"")
    }

    async fn delete(&self, name: &str) -> CoreResult<()> {
        let image = self.image(name);
        remove_file(&image)?;
        remove_file(&self.marker(name))?;
        sync_directory(&image)
    }

    async fn list(&self, prefix: &str) -> CoreResult<Vec<String>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&self.dir).map_err(io_error("list", &self.dir))? {
            let path = entry.map_err(io_error("list", &self.dir))?.path();
            let known = path
                .extension()
                .is_some_and(|extension| extension == EXTENSION || extension == "incomplete");
            if let Some(name) = path.file_stem().and_then(|name| name.to_str())
                && known
                && name.starts_with(prefix)
            {
                names.push(name.to_owned());
            }
        }
        names.sort();
        names.dedup();
        Ok(names)
    }

    async fn seal(&self, name: &str) -> CoreResult<()> {
        use std::os::unix::fs::PermissionsExt;

        let image = self.image(name);
        std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o400))
            .map_err(io_error("protect", &image))
    }

    async fn clone_linked(&self, base: &str, name: &str) -> CoreResult<()> {
        self.allocate(name, 0).await?;
        // Relative, so that the pool can be mounted somewhere else.
        let base = format!("{base}.{EXTENSION}");
        let image = self.image(name);
        let args = [
            "create",
            "-q",
            "-f",
            "qcow2",
            "-F",
            "qcow2",
            "-b",
            &base,
            path_text(&image)?,
        ];
        run(&self.qemu_img, &args, None).await.map(|_| ())
    }

    async fn usage(&self) -> CoreResult<(u64, u64)> {
        // A directory on a server that is away keeps the question waiting for minutes. It is
        // asked on a thread of its own, one question at a time, so that whoever asks can give
        // up and such a directory holds only one thread.
        let asking = Arc::clone(&self.asking).lock_owned().await;
        let dir = self.dir.clone();
        let asked = tokio::task::spawn_blocking(move || {
            let usage = file_system_usage(&dir);
            drop(asking);
            usage
        });
        asked
            .await
            .map_err(|err| CoreError::Storage(format!("blocking task failed: {err}")))?
    }
}

fn file_system_usage(dir: &Path) -> CoreResult<(u64, u64)> {
    let stats =
        nix::sys::statvfs::statvfs(dir).map_err(|err| io_error("inspect", dir)(err.into()))?;
    let block = stats.fragment_size();
    Ok((
        stats.blocks().saturating_mul(block),
        stats.blocks_available().saturating_mul(block),
    ))
}
