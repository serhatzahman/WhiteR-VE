//! ext2, ext3, and ext4.

use std::io::{Read, Write};

use ext4_view::{Ext4, Ext4Error, Ext4Read, FileType, Metadata};
use whiter_core::{CoreError, CoreResult};

use super::{FileInfo, FileKind, Tree, damaged, no_such_file, not_written};
use crate::reader::Section;

pub(super) struct Ext(Ext4);

struct Source(Section);

impl Ext4Read for Source {
    fn read(
        &mut self,
        start: u64,
        buffer: &mut [u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync + 'static>> {
        self.0.read_exact_at(start, buffer).map_err(Into::into)
    }
}

fn failed(err: Ext4Error) -> CoreError {
    match err {
        Ext4Error::NotFound | Ext4Error::NotADirectory => no_such_file(),
        // Among others, the journals of old systems. They only matter if the file system was in
        // use, and reading without them could show files as they never were.
        Ext4Error::Incompatible(_) | Ext4Error::Corrupt(_) | Ext4Error::Encrypted => {
            CoreError::Unsupported(format!(
                "single files cannot be taken from this file system ({err}), restore the whole \
                 disk instead. It may work with a backup that was made with the guest agent, or \
                 while the machine was off"
            ))
        }
        err => damaged(err),
    }
}

fn absolute(path: &[String]) -> String {
    format!("/{}", path.join("/"))
}

fn kind_of(kind: FileType) -> FileKind {
    if kind.is_dir() {
        FileKind::Directory
    } else if kind.is_regular_file() {
        FileKind::File
    } else if kind.is_symlink() {
        FileKind::Link
    } else {
        FileKind::Other
    }
}

impl Ext {
    pub(super) fn open(section: Section) -> CoreResult<Self> {
        Ext4::load(Box::new(Source(section)))
            .map(Self)
            .map_err(failed)
    }

    fn describe(&self, name: String, path: &str, metadata: &Metadata) -> FileInfo {
        let kind = kind_of(metadata.file_type());
        let modified = metadata.modified().seconds();
        let mut info = FileInfo::new(name, kind, metadata.len(), Some(modified));
        info.mode = Some(u32::from(metadata.mode()) & 0o7777);
        if kind == FileKind::Link {
            let target = self.0.read_link(path).ok();
            info.link = target.map(|target| target.display().to_string());
        }
        info
    }
}

impl Tree for Ext {
    fn info(&mut self, path: &[String]) -> CoreResult<FileInfo> {
        let name = path.last().cloned().unwrap_or_default();
        let path = absolute(path);
        let metadata = self.0.symlink_metadata(path.as_str()).map_err(failed)?;
        Ok(self.describe(name, &path, &metadata))
    }

    fn list(&mut self, path: &[String]) -> CoreResult<Vec<FileInfo>> {
        let dir = absolute(path);
        let mut files = Vec::new();
        for entry in self.0.read_dir(dir.as_str()).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let name = entry.file_name();
            // Names that are not text could not be asked for later.
            let Ok(name) = name.as_str() else { continue };
            if matches!(name, "." | "..") {
                continue;
            }
            let path = format!("{}/{name}", dir.trim_end_matches('/'));
            // One damaged file is no reason to hide the others.
            files.push(match entry.metadata() {
                Ok(metadata) => self.describe(name.to_owned(), &path, &metadata),
                Err(_) => FileInfo::new(name.to_owned(), FileKind::Other, 0, None),
            });
        }
        Ok(files)
    }

    fn read(&mut self, path: &[String], out: &mut dyn Write) -> CoreResult<()> {
        let mut file = self.0.open(absolute(path).as_str()).map_err(failed)?;
        let mut buffer = vec![0; 256 * 1024];
        loop {
            let length = file.read(&mut buffer).map_err(damaged)?;
            match buffer.get(..length) {
                None | Some([]) => return Ok(()),
                Some(content) => out.write_all(content).map_err(not_written)?,
            }
        }
    }
}
