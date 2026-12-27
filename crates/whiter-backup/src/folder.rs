//! Where the files of a repository are: in a directory of this host, or far away.
//!
//! Paths are relative and have `/` between their parts. Everything here blocks, so it belongs
//! into tasks that may.

use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use whiter_core::{CoreError, CoreResult};

use crate::immutable;

/// Part of the file system that is left free, because other things on it need space as well.
#[cfg(target_os = "linux")]
const RESERVED_PERCENT: u64 = 5;

/// A file somewhere below a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Relative to the folder that was asked about.
    pub path: String,
    pub bytes: u64,
    /// Unix time in milliseconds, by the clock of where the file is.
    pub modified: i64,
}

/// Keeps others away from a folder until it is dropped.
pub trait Turn: Send {
    /// Fails if others may have stopped waiting, so that nothing more can be deleted.
    fn check(&self) -> CoreResult<()>;
}

pub trait Folder: Send + Sync {
    /// For people.
    fn address(&self) -> String;

    /// Every question takes a while, so answers are worth keeping.
    fn is_far(&self) -> bool;

    /// Makes it possible to put files here.
    fn prepare(&self) -> CoreResult<()>;

    /// Files and folders in `dir` in alphabetical order. There are none if it does not exist.
    fn names(&self, dir: &str) -> CoreResult<Vec<String>>;

    /// All files below `dir`.
    fn tree(&self, dir: &str) -> CoreResult<Vec<Found>>;

    fn has(&self, path: &str) -> CoreResult<bool>;

    /// `None` if there is no such file.
    fn read(&self, path: &str) -> CoreResult<Option<Vec<u8>>>;

    /// Up to `length` bytes from the beginning of files that must exist.
    fn starts(&self, paths: &[String], length: usize) -> CoreResult<Vec<Vec<u8>>>;

    /// Either the whole file appears or nothing.
    fn write(&self, path: &str, content: &[u8]) -> CoreResult<()>;

    /// Removes files, even if they are immutable. Those that are gone already are fine.
    fn remove(&self, paths: &[String]) -> CoreResult<()>;

    fn remove_dir(&self, dir: &str) -> CoreResult<()>;

    /// Waits until nobody else works in `dir`, but not longer than `patience` if the others may
    /// have gone away without a word.
    fn lock(&self, dir: &str, patience: Duration) -> CoreResult<Box<dyn Turn>>;

    /// Makes the place itself refuse changes of a file.
    fn protect(&self, path: &str) -> CoreResult<()>;

    /// Fails if nothing more should be put here.
    fn ensure_space(&self) -> CoreResult<()>;

    /// Total and available bytes, if anybody can tell.
    fn space(&self) -> Option<(u64, u64)>;
}

pub(crate) fn join(dir: &str, name: &str) -> String {
    match (dir, name) {
        ("", name) => name.to_owned(),
        (dir, "") => dir.to_owned(),
        (dir, name) => format!("{dir}/{name}"),
    }
}

pub(crate) fn failed(action: &str, path: &Path) -> impl FnOnce(io::Error) -> CoreError {
    let context = format!("failed to {action} {}", path.display());
    move |err| CoreError::Storage(format!("{context}: {err}"))
}

/// A directory of this host.
pub struct LocalFolder {
    root: PathBuf,
}

impl LocalFolder {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn at(&self, path: &str) -> PathBuf {
        let parts = path.split('/').filter(|part| !part.is_empty());
        parts.fold(self.root.clone(), |path, part| path.join(part))
    }
}

fn create_dir(path: &Path) -> CoreResult<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path).map_err(failed("create", path))
}

fn entries(dir: &Path) -> CoreResult<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(Vec::new());
        }
        entries => entries.map_err(failed("read", dir))?,
    };
    let mut paths = Vec::new();
    for entry in entries {
        paths.push(entry.map_err(failed("read", dir))?.path());
    }
    paths.sort();
    Ok(paths)
}

fn collect(dir: &Path, prefix: &str, found: &mut Vec<Found>) -> CoreResult<()> {
    for path in entries(dir)? {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let name = join(prefix, name);
        let about = match std::fs::symlink_metadata(&path) {
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            about => about.map_err(failed("read", &path))?,
        };
        if about.is_dir() {
            collect(&path, &name, found)?;
            continue;
        }
        let modified = about.modified().ok();
        let modified = modified.and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
        found.push(Found {
            path: name,
            bytes: about.len(),
            modified: modified.map_or(0, |time| i64::try_from(time.as_millis()).unwrap_or(0)),
        });
    }
    Ok(())
}

/// The operating system ends it with the process.
struct FileTurn(#[allow(dead_code)] File);

impl Turn for FileTurn {
    fn check(&self) -> CoreResult<()> {
        Ok(())
    }
}

impl Folder for LocalFolder {
    fn address(&self) -> String {
        self.root.display().to_string()
    }

    fn is_far(&self) -> bool {
        false
    }

    fn prepare(&self) -> CoreResult<()> {
        create_dir(&self.root)
    }

    fn names(&self, dir: &str) -> CoreResult<Vec<String>> {
        let paths = entries(&self.at(dir))?;
        let names = paths.iter().filter_map(|path| path.file_name()?.to_str());
        Ok(names.map(str::to_owned).collect())
    }

    fn tree(&self, dir: &str) -> CoreResult<Vec<Found>> {
        let mut found = Vec::new();
        collect(&self.at(dir), "", &mut found)?;
        Ok(found)
    }

    fn has(&self, path: &str) -> CoreResult<bool> {
        Ok(self.at(path).is_file())
    }

    fn read(&self, path: &str) -> CoreResult<Option<Vec<u8>>> {
        let path = self.at(path);
        match std::fs::read(&path) {
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            content => content.map(Some).map_err(failed("read", &path)),
        }
    }

    fn starts(&self, paths: &[String], length: usize) -> CoreResult<Vec<Vec<u8>>> {
        let start = |path: &String| {
            let path = self.at(path);
            let read = || -> io::Result<Vec<u8>> {
                let mut start = Vec::new();
                let file = File::open(&path)?;
                file.take(length as u64).read_to_end(&mut start)?;
                Ok(start)
            };
            read().map_err(failed("read", &path))
        };
        paths.iter().map(start).collect()
    }

    fn write(&self, path: &str, content: &[u8]) -> CoreResult<()> {
        let path = self.at(path);
        if let Some(dir) = path.parent() {
            create_dir(dir)?;
        }
        let draft = path.with_extension("new");
        let write = || -> io::Result<()> {
            let mut file = File::create(&draft)?;
            file.write_all(content)?;
            file.sync_all()?;
            std::fs::rename(&draft, &path)?;
            #[cfg(unix)]
            if let Some(dir) = path.parent() {
                File::open(dir)?.sync_all()?;
            }
            Ok(())
        };
        write().map_err(failed("write", &path))
    }

    fn remove(&self, paths: &[String]) -> CoreResult<()> {
        for path in paths {
            let path = self.at(path);
            if !path.exists() {
                continue;
            }
            immutable::set(&path, false)?;
            match std::fs::remove_file(&path) {
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                result => result.map_err(failed("remove", &path))?,
            }
        }
        Ok(())
    }

    fn remove_dir(&self, dir: &str) -> CoreResult<()> {
        let dir = self.at(dir);
        std::fs::remove_dir_all(&dir).map_err(failed("remove", &dir))
    }

    /// Others that wait here are alive, so this waits as well.
    fn lock(&self, dir: &str, _patience: Duration) -> CoreResult<Box<dyn Turn>> {
        let dir = self.at(dir);
        create_dir(&dir)?;
        let path = dir.join("lock");
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(failed("open", &path))?;
        match file.lock() {
            // Some network file systems cannot. A workload is only copied by one host at a time.
            Err(err) if err.kind() == ErrorKind::Unsupported => {}
            result => result.map_err(failed("lock", &path))?,
        }
        Ok(Box::new(FileTurn(file)))
    }

    fn protect(&self, path: &str) -> CoreResult<()> {
        immutable::set(&self.at(path), true)
    }

    #[cfg(target_os = "linux")]
    fn ensure_space(&self) -> CoreResult<()> {
        let usage = nix::sys::statvfs::statvfs(&self.root)
            .map_err(|err| CoreError::Storage(format!("failed to look for free space: {err}")))?;
        if usage.blocks_available() * 100 < usage.blocks() * RESERVED_PERCENT {
            return Err(CoreError::Conflict(
                "there is no space for more copies".to_owned(),
            ));
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn ensure_space(&self) -> CoreResult<()> {
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn space(&self) -> Option<(u64, u64)> {
        let stats = nix::sys::statvfs::statvfs(&self.root).ok()?;
        let block = stats.fragment_size();
        Some((
            stats.blocks().saturating_mul(block),
            stats.blocks_available().saturating_mul(block),
        ))
    }

    #[cfg(not(target_os = "linux"))]
    fn space(&self) -> Option<(u64, u64)> {
        None
    }
}
