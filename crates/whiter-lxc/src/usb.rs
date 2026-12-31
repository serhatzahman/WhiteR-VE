//! USB devices of the host that a container uses by itself.
//!
//! A container without privileges can neither make device nodes nor open those of the host,
//! which belong to its root. So when the container starts, the host makes nodes of its own that
//! belong to the root of the container, and LXC puts them into `/dev` of the container. They are
//! made below [`NODES`], because device nodes do not work in the directories of running
//! workloads, and the container has to get to them.
//!
//! The numbers of a device change when it is plugged in again, so the container has to be
//! started again after that.

use std::path::{Path, PathBuf};

use whiter_core::{CoreError, CoreResult, UsbPassthrough};

/// Where the kernel lists USB devices.
pub const SYSFS: &str = "/sys/bus/usb/devices";
/// Where the nodes for containers are made, each container in a directory of its own. It is
/// empty after a restart of the host.
pub const NODES: &str = "/dev/whiter";
/// How deep the device files of a USB device lie below it, with room to spare.
const MAX_DEPTH: usize = 6;
/// Kinds of device files that are handed over, by the beginning of their name below `/dev`:
/// the device itself, serial lines, input reports, cameras, and printers. Disks are not among
/// them, because they have their own way into a workload.
const KINDS: [&str; 6] = ["bus/usb/", "ttyUSB", "ttyACM", "hidraw", "video", "usb/lp"];

/// A device file of the host that the container gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceFile {
    /// Name below `/dev`, the same in the container as on the host.
    pub name: String,
    pub major: u32,
    pub minor: u32,
}

impl DeviceFile {
    /// Name of the node that the host makes for the container.
    pub fn file_name(&self) -> String {
        self.name.replace('/', "_")
    }
}

/// What a container gets: the node on the host, and where it appears in the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceNode {
    pub host: PathBuf,
    /// Relative to the root of the container.
    pub inside: String,
}

fn read_hex(path: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(path).ok()?;
    u16::from_str_radix(text.trim(), 16).ok()
}

/// Names below `/dev` come from the kernel. Still, nothing but plain names gets into the
/// configuration of the container.
fn is_plain_name(name: &str) -> bool {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-');
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(is_plain)
        && !name.starts_with('/')
        && !name.contains("//")
        && KINDS.iter().any(|kind| name.starts_with(kind))
}

/// Reads what the kernel says about one device file.
fn device_file(uevent: &Path) -> Option<DeviceFile> {
    let text = std::fs::read_to_string(uevent).ok()?;
    let value = |key: &str| {
        let mut lines = text.lines();
        lines.find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
    };
    let name = value("DEVNAME")?;
    let file = DeviceFile {
        name: name.to_owned(),
        major: value("MAJOR")?.parse().ok()?,
        minor: value("MINOR")?.parse().ok()?,
    };
    is_plain_name(name).then_some(file)
}

/// Collects the device files below `dir`, without those of other USB devices behind a hub.
fn collect(dir: &Path, depth: usize, found: &mut Vec<DeviceFile>) {
    found.extend(device_file(&dir.join("uevent")));
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Links lead out of the device, for example to its driver.
        let is_dir = std::fs::symlink_metadata(&path).is_ok_and(|about| about.is_dir());
        if is_dir && !path.join("idVendor").exists() {
            collect(&path, depth - 1, found);
        }
    }
}

/// Device files of the first plugged-in device with the vendor and product of `usb`. `sysfs` is
/// [`SYSFS`], or a copy of it in a test.
pub fn device_files(sysfs: &Path, usb: &UsbPassthrough) -> CoreResult<Vec<DeviceFile>> {
    let unplugged = || {
        CoreError::Conflict(format!(
            "the USB device {:04x}:{:04x} is not plugged into this host",
            usb.vendor_id, usb.product_id
        ))
    };
    let entries = std::fs::read_dir(sysfs).map_err(|_| unplugged())?;
    let mut devices: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    devices.sort();
    let is_wanted = |device: &PathBuf| {
        read_hex(&device.join("idVendor")) == Some(usb.vendor_id)
            && read_hex(&device.join("idProduct")) == Some(usb.product_id)
    };
    let device = devices.into_iter().find(is_wanted).ok_or_else(unplugged)?;
    // The entries are links, and what is below them is looked at without following links.
    let device = std::fs::canonicalize(&device).map_err(|_| unplugged())?;
    let mut found = Vec::new();
    collect(&device, MAX_DEPTH, &mut found);
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found.dedup();
    if found.is_empty() {
        return Err(unplugged());
    }
    Ok(found)
}

/// Removes the nodes of a container.
#[cfg(target_os = "linux")]
pub fn clear(dir: &Path) -> CoreResult<()> {
    match std::fs::remove_dir_all(dir) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(whiter_storage::process::io_error("remove", dir)(err))
        }
        _ => Ok(()),
    }
}

/// Makes the nodes of all `devices` in `dir`, a directory below [`NODES`]. They belong to the
/// user `owner` of the host, the root of the container. Nodes of an earlier start are removed
/// first.
#[cfg(target_os = "linux")]
pub fn prepare(dir: &Path, devices: &[UsbPassthrough], owner: u32) -> CoreResult<Vec<DeviceNode>> {
    use std::os::unix::fs::PermissionsExt;

    use nix::sys::stat::{Mode, SFlag, makedev, mknod};
    use whiter_storage::process::io_error;

    clear(dir)?;
    if devices.is_empty() {
        return Ok(Vec::new());
    }
    std::fs::create_dir_all(dir).map_err(io_error("create", dir))?;
    // The container passes through to its nodes, but cannot list what others have.
    for passage in [dir.parent(), Some(dir)].into_iter().flatten() {
        std::fs::set_permissions(passage, std::fs::Permissions::from_mode(0o711))
            .map_err(io_error("protect", passage))?;
    }
    let mut nodes = Vec::new();
    for usb in devices {
        for file in device_files(Path::new(SYSFS), usb)? {
            let host = dir.join(file.file_name());
            let number = makedev(file.major.into(), file.minor.into());
            let mode = Mode::from_bits_truncate(0o660);
            mknod(&host, SFlag::S_IFCHR, mode, number).map_err(|err| {
                CoreError::Hypervisor(format!("failed to make {}: {err}", host.display()))
            })?;
            std::os::unix::fs::chown(&host, Some(owner), Some(owner))
                .map_err(io_error("hand over", &host))?;
            // The mask of the service has taken bits away from the mode.
            std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o660))
                .map_err(io_error("protect", &host))?;
            nodes.push(DeviceNode {
                host,
                inside: format!("dev/{}", file.name),
            });
        }
    }
    Ok(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn write(path: &Path, text: &str) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, text)
    }

    fn stick(vendor: u16, product: u16) -> UsbPassthrough {
        UsbPassthrough {
            id: "usb0".to_owned(),
            vendor_id: vendor,
            product_id: product,
        }
    }

    #[test]
    fn the_files_of_a_plugged_in_device_are_found() -> TestResult {
        let sysfs = tempfile::tempdir()?;
        let hub = sysfs.path().join("1-1");
        write(&hub.join("idVendor"), "1d6b\n")?;
        write(&hub.join("idProduct"), "0002\n")?;
        write(
            &hub.join("uevent"),
            "MAJOR=189\nMINOR=1\nDEVNAME=bus/usb/001/002\nDEVTYPE=usb_device\n",
        )?;
        // A radio stick with a serial line behind the hub. The kernel lists every device at the
        // top, and again below the hub it is plugged into.
        let radio = sysfs.path().join("1-1.2");
        for radio in [&radio, &hub.join("1-1.2")] {
            write(&radio.join("idVendor"), "1a86\n")?;
            write(&radio.join("idProduct"), "7523\n")?;
            write(
                &radio.join("uevent"),
                "MAJOR=189\nMINOR=3\nDEVNAME=bus/usb/001/004\nDEVTYPE=usb_device\n",
            )?;
        }
        // The kernel writes a colon, which the file systems of Windows do not take.
        let part = |number: u8| {
            let colon = if cfg!(windows) { '_' } else { ':' };
            radio.join(format!("1-1.2{colon}1.{number}"))
        };
        let line = part(0).join("ttyUSB0/tty/ttyUSB0/uevent");
        write(&line, "MAJOR=188\nMINOR=0\nDEVNAME=ttyUSB0\n")?;
        // Something that is not handed over, and a name nobody expects.
        let disk = part(1).join("host0/block/sda/uevent");
        write(&disk, "MAJOR=8\nMINOR=0\nDEVNAME=sda\nDEVTYPE=disk\n")?;
        let odd = part(2).join("uevent");
        write(&odd, "MAJOR=188\nMINOR=9\nDEVNAME=ttyUSB9 x\n")?;

        let found = device_files(sysfs.path(), &stick(0x1a86, 0x7523))?;
        let names: Vec<&str> = found.iter().map(|file| file.name.as_str()).collect();
        assert_eq!(names, ["bus/usb/001/004", "ttyUSB0"]);
        assert_eq!((found[1].major, found[1].minor), (188, 0));
        assert_eq!(found[0].file_name(), "bus_usb_001_004");

        // The hub does not bring the devices behind it.
        let found = device_files(sysfs.path(), &stick(0x1d6b, 0x0002))?;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "bus/usb/001/002");

        let missing = device_files(sysfs.path(), &stick(0x046d, 0xc52b));
        assert!(matches!(missing, Err(CoreError::Conflict(text)) if text.contains("046d:c52b")));
        Ok(())
    }
}
