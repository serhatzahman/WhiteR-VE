//! FAT, which systems with UEFI boot from.

use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};

use chrono::{NaiveDate, NaiveDateTime};
use fatfs::{DateTime, Dir, DirEntry, FileSystem, FsOptions};
use whiter_core::{CoreError, CoreResult};

use super::{FileInfo, FileKind, Tree, damaged, no_such_file, not_written};
use crate::reader::Section;

pub(super) struct Fat(FileSystem<ReadOnly>);

/// The library wants to be able to write.
pub(super) struct ReadOnly(Section);

impl Read for ReadOnly {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

impl Seek for ReadOnly {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}

impl Write for ReadOnly {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(ErrorKind::PermissionDenied.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn failed(err: io::Error) -> CoreError {
    match err.kind() {
        ErrorKind::NotFound | ErrorKind::InvalidInput => no_such_file(),
        _ => damaged(err),
    }
}

/// FAT knows no time zones.
fn seconds(time: DateTime) -> Option<i64> {
    let (date, time) = (time.date, time.time);
    let date = NaiveDate::from_ymd_opt(date.year.into(), date.month.into(), date.day.into())?;
    let time = date.and_hms_opt(time.hour.into(), time.min.into(), time.sec.into());
    time.map(|time: NaiveDateTime| time.and_utc().timestamp())
}

fn describe(entry: &DirEntry<'_, ReadOnly>) -> FileInfo {
    let kind = if entry.is_dir() {
        FileKind::Directory
    } else {
        FileKind::File
    };
    let modified = seconds(entry.modified());
    FileInfo::new(entry.file_name(), kind, entry.len(), modified)
}

impl Fat {
    pub(super) fn open(section: Section) -> CoreResult<Self> {
        FileSystem::new(ReadOnly(section), FsOptions::new())
            .map(Self)
            .map_err(damaged)
    }

    fn dir(&self, path: &[String]) -> CoreResult<Dir<'_, ReadOnly>> {
        let root = self.0.root_dir();
        if path.is_empty() {
            return Ok(root);
        }
        root.open_dir(&path.join("/")).map_err(failed)
    }

    fn entries(&self, path: &[String]) -> CoreResult<Vec<DirEntry<'_, ReadOnly>>> {
        let mut entries = Vec::new();
        for entry in self.dir(path)?.iter() {
            let entry = entry.map_err(failed)?;
            if !matches!(entry.file_name().as_str(), "." | "..") {
                entries.push(entry);
            }
        }
        Ok(entries)
    }
}

impl Tree for Fat {
    fn info(&mut self, path: &[String]) -> CoreResult<FileInfo> {
        let Some((name, dir)) = path.split_last() else {
            return Ok(FileInfo::new(String::new(), FileKind::Directory, 0, None));
        };
        let entries = self.entries(dir)?;
        let entry = entries
            .iter()
            .find(|entry| entry.file_name().eq_ignore_ascii_case(name));
        entry.map(describe).ok_or_else(no_such_file)
    }

    fn list(&mut self, path: &[String]) -> CoreResult<Vec<FileInfo>> {
        Ok(self.entries(path)?.iter().map(describe).collect())
    }

    fn read(&mut self, path: &[String], out: &mut dyn Write) -> CoreResult<()> {
        let root = self.0.root_dir();
        let mut file = root.open_file(&path.join("/")).map_err(failed)?;
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let length = file.read(&mut buffer).map_err(damaged)?;
            match buffer.get(..length) {
                None | Some([]) => return Ok(()),
                Some(content) => out.write_all(content).map_err(not_written)?,
            }
        }
    }
}
