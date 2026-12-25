//! Single files out of stored disks.
//!
//! Everything is read by this process alone. The disks come from guests, who could have prepared
//! them to attack whoever opens them, so they are never mounted on the host.

mod ext;
mod fat;
mod ntfs;
mod table;

use std::io::{self, Write};
use std::sync::Arc;

use chrono::{DateTime, SecondsFormat};
use serde::Serialize;
use whiter_core::{CoreError, CoreResult};

use crate::reader::{Section, StoredDisk};

/// Deeper directories do not occur, unless somebody made a loop.
const MAX_DEPTH: usize = 128;
const MAX_PATH_BYTES: usize = 4096;
const TAR_BLOCK: u64 = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileSystem {
    /// Also ext2 and ext3.
    Ext4,
    Ntfs,
    Fat,
    /// These are only recognized.
    Xfs,
    Btrfs,
    Swap,
    Encrypted,
    Unknown,
}

/// Something on a disk that can hold a file system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VolumeInfo {
    /// `disk`, `part1`, or `lvm/<group>/<volume>`.
    pub id: String,
    pub file_system: FileSystem,
    pub bytes: u64,
    pub readable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Directory,
    Link,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileInfo {
    pub name: String,
    pub kind: FileKind,
    pub bytes: u64,
    pub modified_utc: Option<String>,
    /// Where a link leads.
    pub link: Option<String>,
    /// Permissions, if the file system has them.
    pub mode: Option<u32>,
    #[serde(skip)]
    modified: i64,
}

impl FileInfo {
    fn new(name: String, kind: FileKind, bytes: u64, modified: Option<i64>) -> Self {
        let time = modified.and_then(|seconds| DateTime::from_timestamp(seconds, 0));
        Self {
            name,
            kind,
            bytes: if kind == FileKind::File { bytes } else { 0 },
            modified_utc: time.map(|time| time.to_rfc3339_opts(SecondsFormat::Secs, true)),
            link: None,
            mode: None,
            modified: modified.unwrap_or(0),
        }
    }
}

/// A file system. Paths consist of names below the root.
trait Tree {
    fn info(&mut self, path: &[String]) -> CoreResult<FileInfo>;
    fn list(&mut self, path: &[String]) -> CoreResult<Vec<FileInfo>>;
    fn read(&mut self, path: &[String], out: &mut dyn Write) -> CoreResult<()>;
}

fn damaged(err: impl std::fmt::Display) -> CoreError {
    CoreError::Storage(format!("the file system cannot be read: {err}"))
}

fn no_such_file() -> CoreError {
    CoreError::NotFound("there is no such file".to_owned())
}

fn not_written(err: io::Error) -> CoreError {
    CoreError::Unavailable(format!("the content of a file could not be sent: {err}"))
}

/// Splits a path, which must not leave the file system.
fn names(path: &str) -> CoreResult<Vec<String>> {
    let names: Vec<String> = path
        .split('/')
        .filter(|name| !name.is_empty() && *name != ".")
        .map(str::to_owned)
        .collect();
    let is_odd = |name: &String| name == ".." || name.contains('\0');
    if path.len() > MAX_PATH_BYTES || names.len() > MAX_DEPTH || names.iter().any(is_odd) {
        return Err(CoreError::Validation("the path is not valid".to_owned()));
    }
    Ok(names)
}

fn open(disk: &Arc<StoredDisk>, volume: &str) -> CoreResult<Box<dyn Tree>> {
    let volumes = table::volumes(&Section::whole(Arc::clone(disk)))?;
    let found = volumes.into_iter().find(|(id, _)| id == volume);
    let (_, section) =
        found.ok_or_else(|| CoreError::NotFound(format!("the disk has no volume '{volume}'")))?;
    match table::file_system(&section) {
        FileSystem::Ext4 => Ok(Box::new(ext::Ext::open(section)?)),
        FileSystem::Ntfs => Ok(Box::new(ntfs::NtfsTree::open(section)?)),
        FileSystem::Fat => Ok(Box::new(fat::Fat::open(section)?)),
        _ => Err(CoreError::Unsupported(
            "single files can only be taken from ext2, ext3, ext4, NTFS, and FAT, restore the \
             whole disk instead"
                .to_owned(),
        )),
    }
}

/// What is on a disk. This and everything else here blocks.
pub fn volumes(disk: &Arc<StoredDisk>) -> CoreResult<Vec<VolumeInfo>> {
    let volumes = table::volumes(&Section::whole(Arc::clone(disk)))?;
    let info = |(id, section): (String, Section)| {
        let file_system = table::file_system(&section);
        VolumeInfo {
            id,
            file_system,
            bytes: section.length(),
            readable: matches!(
                file_system,
                FileSystem::Ext4 | FileSystem::Ntfs | FileSystem::Fat
            ),
        }
    };
    Ok(volumes.into_iter().map(info).collect())
}

/// Content of a directory, sorted by name.
pub fn list(disk: &Arc<StoredDisk>, volume: &str, path: &str) -> CoreResult<Vec<FileInfo>> {
    let path = names(path)?;
    let mut files = open(disk, volume)?.list(&path)?;
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

pub fn info(disk: &Arc<StoredDisk>, volume: &str, path: &str) -> CoreResult<FileInfo> {
    open(disk, volume)?.info(&names(path)?)
}

/// Writes the content of a file, or a tar archive of a directory with everything in it.
pub fn read(
    disk: &Arc<StoredDisk>,
    volume: &str,
    path: &str,
    out: &mut dyn Write,
) -> CoreResult<()> {
    let mut path = names(path)?;
    let mut tree = open(disk, volume)?;
    let info = tree.info(&path)?;
    match info.kind {
        FileKind::File => tree.read(&path, out),
        FileKind::Directory => {
            archive(tree.as_mut(), &mut path, 0, out)?;
            // Marks the end.
            out.write_all(&[0; 2 * TAR_BLOCK as usize])
                .map_err(not_written)
        }
        FileKind::Link => Err(CoreError::Validation(format!(
            "it is a link to {}",
            info.link.unwrap_or_default()
        ))),
        FileKind::Other => Err(CoreError::Validation(
            "it is neither a file nor a directory".to_owned(),
        )),
    }
}

/// Counts what passes, and refuses more than was announced.
struct Exactly<'a> {
    out: &'a mut dyn Write,
    left: u64,
}

impl Write for Exactly<'_> {
    fn write(&mut self, content: &[u8]) -> io::Result<usize> {
        self.left = self
            .left
            .checked_sub(content.len() as u64)
            .ok_or_else(|| io::Error::other("a file is longer than it claims to be"))?;
        self.out.write_all(content)?;
        Ok(content.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

fn padding(bytes: u64) -> Vec<u8> {
    // Less than a block.
    vec![0; (bytes.next_multiple_of(TAR_BLOCK) - bytes) as usize]
}

/// Writes one header, preceded by whatever does not fit into it.
fn write_header(out: &mut dyn Write, name: &str, info: &FileInfo) -> CoreResult<()> {
    let mut header = ::tar::Header::new_gnu();
    let long = |kind: u8, text: &str, out: &mut dyn Write| {
        let mut content = text.as_bytes().to_vec();
        content.push(0);
        let mut header = ::tar::Header::new_gnu();
        header.set_entry_type(::tar::EntryType::new(kind));
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        // `set_path` would shorten it.
        let marker = b"././@LongLink";
        if let Some(name) = header.as_old_mut().name.get_mut(..marker.len()) {
            name.copy_from_slice(marker);
        }
        header.set_cksum();
        out.write_all(header.as_bytes())?;
        out.write_all(&content)?;
        out.write_all(&padding(content.len() as u64))
    };
    if header.set_path(name).is_err() {
        long(b'L', name, out).map_err(not_written)?;
        // Only seen by programs that do not know about long names.
        header.set_path("long-name").map_err(not_written)?;
    }
    let mode = info.mode.map(|mode| mode & 0o7777);
    match info.kind {
        FileKind::Directory => {
            header.set_entry_type(::tar::EntryType::Directory);
            header.set_mode(mode.unwrap_or(0o755));
        }
        FileKind::Link => {
            let target = info.link.as_deref().unwrap_or_default();
            if header.set_link_name(target).is_err() {
                long(b'K', target, out).map_err(not_written)?;
            }
            header.set_entry_type(::tar::EntryType::Symlink);
            header.set_mode(0o777);
        }
        FileKind::File | FileKind::Other => header.set_mode(mode.unwrap_or(0o644)),
    }
    header.set_size(info.bytes);
    header.set_mtime(u64::try_from(info.modified).unwrap_or(0));
    header.set_cksum();
    out.write_all(header.as_bytes()).map_err(not_written)
}

/// Adds everything in the directory `path`. Its last `depth` names are part of those in the
/// archive.
fn archive(
    tree: &mut dyn Tree,
    path: &mut Vec<String>,
    depth: usize,
    out: &mut dyn Write,
) -> CoreResult<()> {
    if depth > MAX_DEPTH {
        return Err(damaged("its directories are too deep"));
    }
    let start = path.len() - depth;
    let mut files = tree.list(path)?;
    files.sort_by(|a, b| a.name.cmp(&b.name));
    for info in files {
        path.push(info.name.clone());
        let name = path.get(start..).unwrap_or_default().join("/");
        match info.kind {
            FileKind::Directory => {
                write_header(out, &format!("{name}/"), &info)?;
                archive(tree, path, depth + 1, out)?;
            }
            FileKind::Link => write_header(out, &name, &info)?,
            FileKind::File => {
                write_header(out, &name, &info)?;
                let mut exactly = Exactly {
                    out,
                    left: info.bytes,
                };
                tree.read(path, &mut exactly)?;
                if exactly.left > 0 {
                    return Err(damaged(format!("{name} is shorter than it claims to be")));
                }
                out.write_all(&padding(info.bytes)).map_err(not_written)?;
            }
            // Devices and sockets have no content.
            FileKind::Other => {}
        }
        path.pop();
    }
    Ok(())
}

#[cfg(test)]
mod tests;
