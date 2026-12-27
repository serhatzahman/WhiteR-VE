//! Files the file system itself refuses to change, rename, or delete.

use std::path::Path;

use whiter_core::CoreResult;

/// Marks a file, or removes the mark. Removing it where marks do not exist is fine.
#[cfg(target_os = "linux")]
pub(crate) fn set(path: &Path, immutable: bool) -> CoreResult<()> {
    use rustix::fs::{IFlags, ioctl_getflags, ioctl_setflags};

    let change = || -> std::io::Result<()> {
        let file = std::fs::File::open(path)?;
        let flags = match ioctl_getflags(&file) {
            Err(_) if !immutable => return Ok(()),
            flags => flags?,
        };
        let mut wanted = flags;
        wanted.set(IFlags::IMMUTABLE, immutable);
        if wanted != flags {
            ioctl_setflags(&file, wanted)?;
        }
        Ok(())
    };
    change().map_err(crate::folder::failed("protect", path))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn set(_path: &Path, immutable: bool) -> CoreResult<()> {
    if immutable {
        return Err(whiter_core::CoreError::Unsupported(
            "files cannot be made immutable on this host".to_owned(),
        ));
    }
    Ok(())
}

/// Whether files in `dir` can be made immutable, which needs the right file system and
/// `CAP_LINUX_IMMUTABLE`.
pub fn can_be_immutable(dir: &Path) -> bool {
    let probe = dir.join(format!(".probe-{}", uuid::Uuid::new_v4()));
    if std::fs::write(&probe, b"").is_err() {
        return false;
    }
    let is_possible = set(&probe, true).is_ok() && std::fs::remove_file(&probe).is_err();
    let _ = set(&probe, false);
    let _ = std::fs::remove_file(&probe);
    is_possible
}
