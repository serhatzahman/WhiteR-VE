//! Files that workloads are created from.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use uuid::Uuid;
use whiter_core::vm::{validate_image_name, validate_import_path};
use whiter_core::{CoreError, CoreResult, validate_iso_name};
use whiter_storage::image;

use crate::Progress;

const PARTIAL_SUFFIX: &str = ".part";
const EXTRACTED_PREFIX: &str = "extracted-";
/// Granularity for leaving out zeros.
const BLOCK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryKind {
    /// Disk images that new disks are copied from.
    Image,
    /// Installation, driver, and rescue media.
    Iso,
    /// Root file systems of containers.
    ContainerTemplate,
    /// Archives with images for the services of stacks.
    ContainerImage,
    /// Virtual machines of other hypervisors.
    Import,
}

impl LibraryKind {
    pub const ALL: [Self; 5] = [
        Self::Image,
        Self::Iso,
        Self::ContainerTemplate,
        Self::ContainerImage,
        Self::Import,
    ];

    /// Stable identifier, identical to the serialized form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Iso => "iso",
            Self::ContainerTemplate => "container_template",
            Self::ContainerImage => "container_image",
            Self::Import => "import",
        }
    }

    pub fn validate_name(self, name: &str) -> CoreResult<()> {
        match self {
            Self::Image | Self::ContainerTemplate | Self::ContainerImage => {
                validate_image_name(name)
            }
            Self::Iso => validate_iso_name(name),
            Self::Import => validate_import_path(name),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LibraryFile {
    /// For imports, this can include one directory.
    pub name: String,
    pub size_bytes: u64,
}

/// Result of adding a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoredFile {
    pub kind: LibraryKind,
    pub name: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// One directory for each kind of file.
#[derive(Debug, Clone)]
pub struct LibraryDirs {
    pub images: PathBuf,
    pub isos: PathBuf,
    pub container_templates: PathBuf,
    pub container_images: PathBuf,
    pub imports: PathBuf,
}

impl LibraryDirs {
    /// The usual names below one directory.
    pub fn below(dir: &Path) -> Self {
        Self {
            images: dir.join("images"),
            isos: dir.join("iso"),
            container_templates: dir.join("templates"),
            container_images: dir.join("archives"),
            imports: dir.join("import"),
        }
    }

    fn of(&self, kind: LibraryKind) -> &Path {
        match kind {
            LibraryKind::Image => &self.images,
            LibraryKind::Iso => &self.isos,
            LibraryKind::ContainerTemplate => &self.container_templates,
            LibraryKind::ContainerImage => &self.container_images,
            LibraryKind::Import => &self.imports,
        }
    }
}

/// The directories of the library. Files only appear in it once they are complete and verified.
#[derive(Debug)]
pub struct Library {
    dirs: LibraryDirs,
    /// Files being written, so that two uploads cannot replace each other.
    busy: Mutex<HashSet<PathBuf>>,
}

struct BusyGuard<'a> {
    library: &'a Library,
    path: PathBuf,
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.library.busy().remove(&self.path);
    }
}

fn failed(action: &str, path: &Path) -> impl FnOnce(std::io::Error) -> CoreError {
    let context = format!("failed to {action} {}", path.display());
    move |err| CoreError::Storage(format!("{context}: {err}"))
}

fn not_found(name: &str) -> CoreError {
    CoreError::NotFound(format!("'{name}' does not exist in the library"))
}

impl Library {
    /// Creates missing directories and removes what interrupted operations left behind.
    pub fn open(dirs: LibraryDirs) -> CoreResult<Self> {
        for kind in LibraryKind::ALL {
            let dir = dirs.of(kind);
            std::fs::create_dir_all(dir).map_err(failed("create", dir))?;
            for entry in std::fs::read_dir(dir).map_err(failed("list", dir))? {
                let path = entry.map_err(failed("list", dir))?.path();
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if is_partial(&name) {
                    std::fs::remove_file(&path).map_err(failed("remove", &path))?;
                } else if kind == LibraryKind::Import && is_extracted(&name) {
                    std::fs::remove_dir_all(&path).map_err(failed("remove", &path))?;
                }
            }
        }
        Ok(Self {
            dirs,
            busy: Mutex::default(),
        })
    }

    pub fn dir(&self, kind: LibraryKind) -> &Path {
        self.dirs.of(kind)
    }

    fn busy(&self) -> std::sync::MutexGuard<'_, HashSet<PathBuf>> {
        self.busy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn list(&self, kind: LibraryKind) -> CoreResult<Vec<LibraryFile>> {
        let mut files = Vec::new();
        self.list_into(kind, self.dir(kind), "", &mut files)?;
        files.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(files)
    }

    fn list_into(
        &self,
        kind: LibraryKind,
        dir: &Path,
        prefix: &str,
        files: &mut Vec<LibraryFile>,
    ) -> CoreResult<()> {
        for entry in std::fs::read_dir(dir).map_err(failed("list", dir))? {
            let path = entry.map_err(failed("list", dir))?.path();
            let base = path.file_name().unwrap_or_default().to_string_lossy();
            let name = format!("{prefix}{base}");
            // Something put there by hand can have a name that cannot be used, or vanish again.
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                if kind == LibraryKind::Import && prefix.is_empty() && !is_extracted(&base) {
                    self.list_into(kind, &path, &format!("{name}/"), files)?;
                }
            } else if kind.validate_name(&name).is_ok() {
                files.push(LibraryFile {
                    name,
                    size_bytes: metadata.len(),
                });
            }
        }
        Ok(())
    }

    /// Path of an existing file.
    pub fn path(&self, kind: LibraryKind, name: &str) -> CoreResult<PathBuf> {
        kind.validate_name(name)?;
        image::resolve(self.dir(kind), name).map_err(|_| not_found(name))
    }

    /// Adds a file, whose content must have the given SHA-256 checksum, if there is one.
    pub async fn store<B, E>(
        &self,
        kind: LibraryKind,
        name: &str,
        content: impl Stream<Item = Result<B, E>> + Unpin,
        sha256: Option<&str>,
        progress: &Progress,
    ) -> CoreResult<StoredFile>
    where
        B: AsRef<[u8]>,
        E: std::fmt::Display,
    {
        kind.validate_name(name)?;
        let target = self.dir(kind).join(name);
        let exists = || CoreError::Conflict(format!("'{name}' already exists in the library"));
        if !self.busy().insert(target.clone()) {
            return Err(exists());
        }
        let _busy = BusyGuard {
            library: self,
            path: target.clone(),
        };
        if target.exists() {
            return Err(exists());
        }
        let parent = target.parent().unwrap_or(self.dir(kind));
        std::fs::create_dir_all(parent).map_err(failed("create", parent))?;
        let partial = self
            .dir(kind)
            .join(format!(".{}{PARTIAL_SUFFIX}", Uuid::new_v4()));
        let result = async {
            let (size_bytes, digest) = write(&partial, content, progress).await?;
            if sha256.is_some_and(|expected| !expected.eq_ignore_ascii_case(&digest)) {
                return Err(CoreError::Validation(format!(
                    "'{name}' does not have the expected SHA-256 checksum, but {digest}"
                )));
            }
            std::fs::rename(&partial, &target).map_err(failed("store", &target))?;
            Ok(StoredFile {
                kind,
                name: name.to_owned(),
                size_bytes,
                sha256: digest,
            })
        }
        .await;
        if result.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        result
    }

    /// Removes a file, or an import with all its files.
    pub fn delete(&self, kind: LibraryKind, name: &str) -> CoreResult<()> {
        kind.validate_name(name)?;
        let path = self.dir(kind).join(name);
        let metadata = std::fs::symlink_metadata(&path).map_err(|_| not_found(name))?;
        if metadata.is_dir() {
            if kind != LibraryKind::Import {
                return Err(not_found(name));
            }
            return std::fs::remove_dir_all(&path).map_err(failed("remove", &path));
        }
        std::fs::remove_file(&path).map_err(failed("remove", &path))
    }

    /// Creates a directory for unpacking a backup. It is removed at the next start if
    /// [`Library::remove_extracted`] is never called.
    pub fn create_extraction_dir(&self) -> CoreResult<String> {
        let name = format!("{EXTRACTED_PREFIX}{}", Uuid::new_v4());
        let path = self.dirs.imports.join(&name);
        std::fs::create_dir(&path).map_err(failed("create", &path))?;
        Ok(name)
    }

    pub fn remove_extracted(&self, name: &str) -> CoreResult<()> {
        let path = self.dirs.imports.join(name);
        std::fs::remove_dir_all(&path).map_err(failed("remove", &path))
    }
}

fn is_generated(name: &str, prefix: &str, suffix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|name| name.strip_suffix(suffix))
        .is_some_and(|id| Uuid::parse_str(id).is_ok())
}

fn is_partial(name: &str) -> bool {
    is_generated(name, ".", PARTIAL_SUFFIX)
}

fn is_extracted(name: &str) -> bool {
    is_generated(name, EXTRACTED_PREFIX, "")
}

/// Writes a new private file, leaving holes for zeros, and returns its size and checksum.
async fn write<B, E>(
    path: &Path,
    mut content: impl Stream<Item = Result<B, E>> + Unpin,
    progress: &Progress,
) -> CoreResult<(u64, String)>
where
    B: AsRef<[u8]>,
    E: std::fmt::Display,
{
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).await.map_err(failed("create", path))?;
    let mut hash = Sha256::new();
    let mut size = 0u64;
    let mut pending = Vec::with_capacity(BLOCK * 2);
    while let Some(chunk) = content.next().await {
        let chunk =
            chunk.map_err(|err| CoreError::Conflict(format!("the transfer failed: {err}")))?;
        let chunk = chunk.as_ref();
        hash.update(chunk);
        size += chunk.len() as u64;
        progress.advance(chunk.len() as u64);
        pending.extend_from_slice(chunk);
        let complete = pending.len() - pending.len() % BLOCK;
        write_blocks(&mut file, pending.get(..complete).unwrap_or_default())
            .await
            .map_err(failed("write", path))?;
        pending.drain(..complete);
    }
    let finish = async {
        write_blocks(&mut file, &pending).await?;
        // The file could end with a hole.
        file.set_len(size).await?;
        file.sync_all().await
    };
    finish.await.map_err(failed("write", path))?;
    Ok((size, hex::encode(hash.finalize())))
}

async fn write_blocks(file: &mut tokio::fs::File, blocks: &[u8]) -> std::io::Result<()> {
    for block in blocks.chunks(BLOCK) {
        if block.iter().all(|byte| *byte == 0) {
            let length = i64::try_from(block.len()).map_err(std::io::Error::other)?;
            file.seek(std::io::SeekFrom::Current(length)).await?;
        } else {
            file.write_all(block).await?;
        }
    }
    file.flush().await
}

#[cfg(test)]
pub(crate) mod tests {
    use futures_util::stream;

    use super::*;

    pub(crate) type TestResult = Result<(), Box<dyn std::error::Error>>;

    pub(crate) fn run(test: impl Future<Output = TestResult>) -> TestResult {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?
            .block_on(test)
    }

    pub(crate) fn library(root: &Path) -> CoreResult<Library> {
        Library::open(LibraryDirs::below(root))
    }

    fn chunks(parts: &[&[u8]]) -> impl Stream<Item = Result<Vec<u8>, String>> + Unpin {
        stream::iter(
            parts
                .iter()
                .map(|part| Ok(part.to_vec()))
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn only_complete_and_verified_files_appear() -> TestResult {
        run(async {
            let root = tempfile::tempdir()?;
            let library = library(root.path())?;
            let progress = Progress::default();
            let iso = LibraryKind::Iso;
            let zeros = vec![0u8; BLOCK * 3 + 5];
            let content = [b"head".as_slice(), &zeros, b"tail"].concat();
            let digest = hex::encode(Sha256::digest(&content));

            let parts = [
                content.get(..7).unwrap_or_default(),
                content.get(7..).unwrap_or_default(),
            ];
            let wrong = library
                .store(
                    iso,
                    "a.iso",
                    chunks(&parts),
                    Some(&"0".repeat(64)),
                    &progress,
                )
                .await;
            assert!(matches!(wrong, Err(CoreError::Validation(_))));
            let broken = stream::iter([Ok(b"x".to_vec()), Err("connection lost".to_owned())]);
            let failed = library.store(iso, "a.iso", broken, None, &progress).await;
            assert!(failed.is_err());
            assert_eq!(std::fs::read_dir(library.dir(iso))?.count(), 0);

            let stored = library
                .store(iso, "a.iso", chunks(&parts), Some(&digest), &progress)
                .await?;
            assert_eq!(stored.size_bytes, content.len() as u64);
            assert_eq!(std::fs::read(library.path(iso, "a.iso")?)?, content);
            let again = library
                .store(iso, "a.iso", chunks(&[]), None, &progress)
                .await;
            assert!(matches!(again, Err(CoreError::Conflict(_))));
            library.delete(iso, "a.iso")?;
            assert!(library.path(iso, "a.iso").is_err());
            Ok(())
        })
    }

    #[test]
    fn names_stay_inside_and_leftovers_are_removed() -> TestResult {
        run(async {
            let root = tempfile::tempdir()?;
            let first = library(root.path())?;
            let progress = Progress::default();
            let import = LibraryKind::Import;
            first
                .store(
                    import,
                    "Old VM/disk 1.vmdk",
                    chunks(&[b"x"]),
                    None,
                    &progress,
                )
                .await?;
            for (kind, name) in [
                (import, "../iso/a.iso"),
                (import, "a/b/c.vmdk"),
                (LibraryKind::Image, "a/b.img"),
                (LibraryKind::Iso, ".hidden.iso"),
            ] {
                assert!(first.delete(kind, name).is_err());
                let stored = first.store(kind, name, chunks(&[b"x"]), None, &progress);
                assert!(stored.await.is_err(), "{name}");
            }
            first.create_extraction_dir()?;
            let partial = format!(".{}{PARTIAL_SUFFIX}", Uuid::new_v4());
            std::fs::write(first.dir(import).join(partial), b"x")?;
            drop(first);

            let second = library(root.path())?;
            assert_eq!(std::fs::read_dir(second.dir(import))?.count(), 1);
            let files = second.list(import)?;
            let names: Vec<&str> = files.iter().map(|file| &*file.name).collect();
            assert_eq!(names, ["Old VM/disk 1.vmdk"]);
            second.delete(import, "Old VM")?;
            assert!(second.list(import)?.is_empty());
            Ok(())
        })
    }
}
