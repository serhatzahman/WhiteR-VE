//! Guest side of the QEMU guest agent protocol, limited to what WhiteR VE uses: synchronization,
//! freezing file systems for consistent snapshots, and reporting network addresses.
//!
//! It deliberately cannot run commands or access files, so a compromised host API gains nothing
//! inside the guest. On Windows use the stock `qemu-ga` from the virtio-win drivers, which speaks
//! the same protocol and freezes volumes through its VSS provider.

pub mod protocol;

#[cfg(target_os = "linux")]
pub mod linux;
