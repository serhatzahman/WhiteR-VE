//! Linux implementation: `FIFREEZE`/`FITHAW` ioctls and `getifaddrs`.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::net::IpAddr;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::libc::c_int;

use crate::protocol::{Agent, AgentError, GuestSystem, Interface, LineBuffer};

/// How long to wait before looking for a request again while the host is not connected.
const IDLE_INTERVAL: Duration = Duration::from_millis(200);

/// The unsafe kernel interface, kept apart from everything else.
mod ioctl {
    use nix::libc::c_int;

    // Both calls ignore their argument, but it is declared as `int *`.
    nix::ioctl_readwrite!(fifreeze, b'X', 119, c_int);
    nix::ioctl_readwrite!(fithaw, b'X', 120, c_int);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Freeze,
    Thaw,
}

fn apply(operation: Operation, mount_point: &File) -> Result<(), Errno> {
    let mut unused: c_int = 0;
    let fd = mount_point.as_raw_fd();
    let result = match operation {
        // SAFETY: `fd` is open for the whole call and `unused` is a valid, writable `int`, which
        // is all that FIFREEZE requires.
        Operation::Freeze => unsafe { ioctl::fifreeze(fd, &raw mut unused) },
        // SAFETY: as above, for FITHAW.
        Operation::Thaw => unsafe { ioctl::fithaw(fd, &raw mut unused) },
    };
    result.map(|_| ())
}

fn system_error(action: &'static str, target: &Path, source: std::io::Error) -> AgentError {
    AgentError::System {
        action,
        target: target.display().to_string(),
        source,
    }
}

#[derive(Debug, Default)]
pub struct LinuxGuest {
    /// Mount points opened before freezing. Opening them on a frozen system could block.
    frozen: Vec<(PathBuf, File)>,
}

impl GuestSystem for LinuxGuest {
    fn freeze(&mut self) -> Result<usize, AgentError> {
        let mountinfo = Path::new("/proc/self/mountinfo");
        let mounts = std::fs::read_to_string(mountinfo)
            .map_err(|err| system_error("reading", mountinfo, err))?;
        let mut targets = Vec::new();
        for path in block_mounts(&mounts) {
            let file = File::open(&path).map_err(|err| system_error("opening", &path, err))?;
            targets.push((path, file));
        }
        // Later mounts first: a file system must not be frozen before a loop device on top of it.
        for (path, file) in targets.into_iter().rev() {
            match apply(Operation::Freeze, &file) {
                Ok(()) => self.frozen.push((path, file)),
                // Not a freezable file system.
                Err(Errno::EOPNOTSUPP) => {}
                Err(err) => {
                    let failure = system_error("freezing", &path, err.into());
                    // The first error is the interesting one.
                    let _ = self.thaw();
                    return Err(failure);
                }
            }
        }
        Ok(self.frozen.len())
    }

    fn thaw(&mut self) -> Result<usize, AgentError> {
        let mut thawed = 0;
        let mut failure = None;
        while let Some((path, file)) = self.frozen.pop() {
            match apply(Operation::Thaw, &file) {
                Ok(()) => thawed += 1,
                // Somebody else has thawed it.
                Err(Errno::EINVAL) => {}
                Err(err) => failure = Some(system_error("thawing", &path, err.into())),
            }
        }
        match failure {
            Some(err) => Err(err),
            None => Ok(thawed),
        }
    }

    fn interfaces(&self) -> Result<Vec<Interface>, AgentError> {
        let addresses = nix::ifaddrs::getifaddrs()
            .map_err(|err| system_error("listing", Path::new("network interfaces"), err.into()))?;
        let mut interfaces: BTreeMap<String, Interface> = BTreeMap::new();
        for item in addresses {
            let entry = interfaces
                .entry(item.interface_name.clone())
                .or_insert_with(|| Interface {
                    name: item.interface_name.clone(),
                    mac: None,
                    addresses: Vec::new(),
                });
            let Some(address) = item.address else {
                continue;
            };
            if let Some(mac) = address.as_link_addr().and_then(|link| link.addr()) {
                let octets: Vec<String> = mac.iter().map(|octet| format!("{octet:02x}")).collect();
                entry.mac = Some(octets.join(":"));
            }
            let mask = item.netmask;
            if let Some(v4) = address.as_sockaddr_in() {
                let prefix = mask
                    .and_then(|mask| mask.as_sockaddr_in().map(|mask| mask.ip().to_bits()))
                    .map_or(32, u32::count_ones);
                entry
                    .addresses
                    .push((IpAddr::V4(v4.ip()), prefix_len(prefix)));
            } else if let Some(v6) = address.as_sockaddr_in6() {
                let prefix = mask
                    .and_then(|mask| mask.as_sockaddr_in6().map(|mask| mask.ip().to_bits()))
                    .map_or(128, u128::count_ones);
                entry
                    .addresses
                    .push((IpAddr::V6(v6.ip()), prefix_len(prefix)));
            }
        }
        Ok(interfaces.into_values().collect())
    }
}

fn prefix_len(bits: u32) -> u8 {
    u8::try_from(bits).unwrap_or(u8::MAX)
}

/// Mount points of writable file systems on block devices, one per device, in mount order.
fn block_mounts(mountinfo: &str) -> Vec<PathBuf> {
    let mut devices = HashSet::new();
    let mut mounts = Vec::new();
    for line in mountinfo.lines() {
        // 36 35 98:0 /root /mount/point rw,noatime shared:1 - ext4 /dev/sda1 rw
        let Some((mount, file_system)) = line.split_once(" - ") else {
            continue;
        };
        let mount: Vec<&str> = mount.split(' ').collect();
        let file_system: Vec<&str> = file_system.split(' ').collect();
        let (Some(device), Some(path)) = (mount.get(2), mount.get(4)) else {
            continue;
        };
        let (Some(source), Some(options)) = (file_system.get(1), file_system.get(2)) else {
            continue;
        };
        let writable = options.split(',').next() == Some("rw");
        if source.starts_with("/dev/") && writable && devices.insert(*device) {
            mounts.push(PathBuf::from(unescape(path)));
        }
    }
    mounts
}

/// The kernel writes blanks and backslashes in paths as three octal digits.
fn unescape(path: &str) -> String {
    [
        ("\\040", " "),
        ("\\011", "\t"),
        ("\\012", "\n"),
        ("\\134", "\\"),
    ]
    .iter()
    .fold(path.to_owned(), |path, (escaped, plain)| {
        path.replace(escaped, plain)
    })
}

/// Answers requests on the virtio serial port until an unrecoverable error occurs.
///
/// Nothing in here may write to a file system: with the guest frozen, the agent would block and
/// could never thaw it again.
pub fn serve(port: &Path) -> Result<(), AgentError> {
    use std::os::unix::fs::OpenOptionsExt;

    let mut port_file = File::options()
        .read(true)
        .write(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open(port)
        .map_err(|err| system_error("opening", port, err))?;
    let mut agent = Agent::new(LinuxGuest::default());
    let mut lines = LineBuffer::default();
    let mut chunk = [0u8; 4096];
    loop {
        // A failed thaw is retried on the next round.
        let _ = agent.enforce_freeze_limit(Instant::now());
        match port_file.read(&mut chunk) {
            // Zero bytes mean that no host is connected.
            Ok(0) => std::thread::sleep(IDLE_INTERVAL),
            Ok(read) => {
                for line in lines.push(chunk.get(..read).unwrap_or_default()) {
                    reply(&mut port_file, &agent.handle(&line));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(IDLE_INTERVAL / 10);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => {
                let _ = agent.enforce_freeze_limit(Instant::now() + crate::protocol::MAX_FREEZE);
                return Err(system_error("reading", port, err));
            }
        }
    }
}

/// Sends a reply, giving up if the host does not read it: it will synchronize again.
fn reply(port: &mut File, mut bytes: &[u8]) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !bytes.is_empty() && Instant::now() < deadline {
        match port.write(bytes) {
            Ok(0) => return,
            Ok(written) => bytes = bytes.get(written..).unwrap_or_default(),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(IDLE_INTERVAL / 10);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_writable_block_devices_are_frozen_once() {
        let mountinfo = "\
22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw,errors=remount-ro
23 22 0:21 / /proc rw,nosuid shared:2 - proc proc rw
24 22 8:2 / /my\\040data rw - xfs /dev/sda2 rw
25 22 8:1 /var/lib /mnt/bind rw - ext4 /dev/sda1 rw
26 22 11:0 / /cdrom ro - iso9660 /dev/sr0 ro
27 22 0:40 / /mnt/nfs rw - nfs4 server:/share rw
garbage";
        assert_eq!(
            block_mounts(mountinfo),
            [PathBuf::from("/"), PathBuf::from("/my data")]
        );
    }

    #[test]
    fn loopback_interface_is_reported() -> Result<(), AgentError> {
        let interfaces = LinuxGuest::default().interfaces()?;
        let loopback = interfaces.iter().find(|item| item.name == "lo");
        assert!(
            loopback
                .is_some_and(|lo| { lo.addresses.contains(&(IpAddr::from([127, 0, 0, 1]), 8)) })
        );
        Ok(())
    }
}
