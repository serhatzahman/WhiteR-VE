//! NTFS.

use std::io::{BufReader, Read, Write};

use ntfs::indexes::NtfsFileNameIndex;
use ntfs::structured_values::{NtfsFileName, NtfsFileNamespace};
use ntfs::{Ntfs, NtfsError, NtfsFile, NtfsTime};
use whiter_core::{CoreError, CoreResult};

use super::{FileInfo, FileKind, Tree, damaged, no_such_file, not_written};
use crate::reader::Section;

/// 100-nanosecond intervals between 1601 and 1970.
const UNIX_EPOCH: i64 = 116_444_736_000_000_000;
const INTERVALS_PER_SEC: i64 = 10_000_000;

pub(super) struct NtfsTree {
    ntfs: Ntfs,
    source: BufReader<Section>,
}

fn failed(err: NtfsError) -> CoreError {
    damaged(err)
}

fn seconds(time: NtfsTime) -> Option<i64> {
    let time = i64::try_from(time.nt_timestamp()).ok()?;
    Some(time.checked_sub(UNIX_EPOCH)?.div_euclid(INTERVALS_PER_SEC))
}

fn describe(name: &NtfsFileName) -> CoreResult<FileInfo> {
    let text = name.name().to_string().map_err(damaged)?;
    let kind = if name.is_directory() {
        FileKind::Directory
    } else {
        FileKind::File
    };
    let modified = seconds(name.modification_time());
    Ok(FileInfo::new(text, kind, name.data_size(), modified))
}

impl NtfsTree {
    pub(super) fn open(section: Section) -> CoreResult<Self> {
        let mut source = BufReader::new(section);
        let mut ntfs = Ntfs::new(&mut source).map_err(failed)?;
        ntfs.read_upcase_table(&mut source).map_err(failed)?;
        Ok(Self { ntfs, source })
    }

    fn find(&mut self, path: &[String]) -> CoreResult<(NtfsFile<'_>, Option<FileInfo>)> {
        let Self { ntfs, source } = self;
        let mut file = ntfs.root_directory(source).map_err(failed)?;
        let mut info = None;
        for name in path {
            if !file.is_directory() {
                return Err(no_such_file());
            }
            let index = file.directory_index(source).map_err(failed)?;
            let mut finder = index.finder();
            let entry = NtfsFileNameIndex::find(&mut finder, ntfs, source, name)
                .ok_or_else(no_such_file)?
                .map_err(failed)?;
            let key = entry.key().ok_or_else(no_such_file)?.map_err(failed)?;
            info = Some(describe(&key)?);
            let next = entry.to_file(ntfs, source).map_err(failed)?;
            file = next;
        }
        Ok((file, info))
    }

    /// The directory only learns about the size of a file when the file is closed.
    fn actual_bytes(&mut self, path: &[String]) -> CoreResult<u64> {
        let (file, _) = self.find(path)?;
        // The numbers stay valid without the borrow.
        let number = file.file_record_number();
        let file = self.ntfs.file(&mut self.source, number).map_err(failed)?;
        let Some(data) = file.data(&mut self.source, "") else {
            return Ok(0);
        };
        let data = data.map_err(failed)?;
        let attribute = data.to_attribute().map_err(failed)?;
        Ok(attribute.value_length())
    }
}

impl Tree for NtfsTree {
    fn info(&mut self, path: &[String]) -> CoreResult<FileInfo> {
        let info = self.find(path)?.1;
        let Some(mut info) = info else {
            return Ok(FileInfo::new(String::new(), FileKind::Directory, 0, None));
        };
        if info.kind == FileKind::File {
            info.bytes = self.actual_bytes(path)?;
        }
        Ok(info)
    }

    fn list(&mut self, path: &[String]) -> CoreResult<Vec<FileInfo>> {
        let number = {
            let (dir, _) = self.find(path)?;
            if !dir.is_directory() {
                return Err(no_such_file());
            }
            dir.file_record_number()
        };
        let Self { ntfs, source } = self;
        let dir = ntfs.file(source, number).map_err(failed)?;
        let index = dir.directory_index(source).map_err(failed)?;
        let mut entries = index.entries();
        let mut files = Vec::new();
        while let Some(entry) = entries.next(source) {
            let entry = entry.map_err(failed)?;
            let Some(key) = entry.key() else { continue };
            let key = key.map_err(failed)?;
            let info = describe(&key)?;
            // Short names repeat long ones. Files of the system itself start with a dollar sign.
            let is_system = path.is_empty() && info.name.starts_with('$');
            if key.namespace() == NtfsFileNamespace::Dos || is_system || info.name == "." {
                continue;
            }
            let bytes = if info.kind == FileKind::File {
                let file = entry.to_file(ntfs, source).map_err(failed)?;
                match file.data(source, "") {
                    Some(data) => {
                        let data = data.map_err(failed)?;
                        data.to_attribute().map_err(failed)?.value_length()
                    }
                    None => 0,
                }
            } else {
                0
            };
            files.push(FileInfo { bytes, ..info });
        }
        Ok(files)
    }

    fn read(&mut self, path: &[String], out: &mut dyn Write) -> CoreResult<()> {
        let number = {
            let (file, _) = self.find(path)?;
            if file.is_directory() {
                return Err(no_such_file());
            }
            file.file_record_number()
        };
        let Self { ntfs, source } = self;
        let file = ntfs.file(source, number).map_err(failed)?;
        let Some(data) = file.data(source, "") else {
            return Ok(());
        };
        let data = data.map_err(failed)?;
        let attribute = data.to_attribute().map_err(failed)?;
        let mut content = attribute.value(source).map_err(failed)?.attach(source);
        let mut buffer = vec![0; 256 * 1024];
        loop {
            let length = content.read(&mut buffer).map_err(damaged)?;
            match buffer.get(..length) {
                None | Some([]) => return Ok(()),
                Some(content) => out.write_all(content).map_err(not_written)?,
            }
        }
    }
}
