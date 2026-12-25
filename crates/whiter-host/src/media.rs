//! Disks that are only connected at times, such as those that carry backups to another place.

use std::path::Path;
use std::time::Duration;

use whiter_core::{CoreError, CoreResult};

use crate::command::run;

const MOUNT_TIMEOUT: Duration = Duration::from_secs(60);
/// Everything that is not on the disk yet has to be written first.
const EJECT_TIMEOUT: Duration = Duration::from_secs(1800);

/// The id of a file system, as `blkid` shows it.
pub fn validate_disk_id(id: &str) -> CoreResult<()> {
    let is_valid = (4..=36).contains(&id.len())
        && !id.starts_with('-')
        && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    if is_valid {
        return Ok(());
    }
    Err(CoreError::Validation(
        "the id of a file system consists of hex digits and hyphens, see blkid".to_owned(),
    ))
}

fn text(path: &Path) -> CoreResult<&str> {
    path.to_str()
        .filter(|path| path.starts_with('/'))
        .ok_or_else(|| CoreError::Validation("the path has to start with a slash".to_owned()))
}

pub(crate) fn is_mounted(path: &Path) -> CoreResult<bool> {
    let table = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|err| CoreError::Hypervisor(format!("failed to read the mounts: {err}")))?;
    // The file only knows the real names of directories.
    let real = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    Ok(has_mount(&table, text(&real)?))
}

fn has_mount(table: &str, path: &str) -> bool {
    let escaped = path.replace('\\', "\\134").replace(' ', "\\040");
    let mut points = table.lines().filter_map(|line| line.split(' ').nth(4));
    points.any(|point| point == escaped)
}

pub(crate) async fn connect(id: &str, path: &Path) -> CoreResult<()> {
    validate_disk_id(id)?;
    if is_mounted(path)? {
        return Ok(());
    }
    let device = format!("/dev/disk/by-uuid/{id}");
    if !Path::new(&device).exists() {
        return Err(CoreError::Unavailable(format!(
            "the disk {id} is not plugged in"
        )));
    }
    std::fs::create_dir_all(path).map_err(|err| {
        CoreError::Hypervisor(format!("failed to create {}: {err}", path.display()))
    })?;
    let args = ["-o", "nosuid,nodev,noexec", &device, text(path)?];
    run("mount", &args, MOUNT_TIMEOUT).await.map(|_| ())
}

pub(crate) async fn eject(path: &Path) -> CoreResult<()> {
    if !is_mounted(path)? {
        return Ok(());
    }
    match run("umount", &[text(path)?], EJECT_TIMEOUT).await {
        Err(CoreError::Hypervisor(reason)) if reason.contains("busy") => Err(CoreError::Conflict(
            "the disk is still being used, try again later".to_owned(),
        )),
        result => result.map(|_| ()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounts_and_ids_are_recognized() {
        let table = "22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
                     40 22 8:17 / /mnt/my\\040disk rw,nosuid - ext4 /dev/sdb1 rw\n";
        assert!(has_mount(table, "/mnt/my disk"));
        assert!(!has_mount(table, "/mnt/my"));
        assert!(!has_mount(table, "/dev/sdb1"));
        for id in ["0b2f8a3e-5f3a-4c1d-9b1e-6d2b8a0c4f11", "4A21-9C0B"] {
            assert!(validate_disk_id(id).is_ok());
        }
        for id in ["", "../sda1", "-abcd", "x y"] {
            assert!(validate_disk_id(id).is_err());
        }
    }
}
