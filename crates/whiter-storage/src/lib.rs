//! Storage pools holding the disks of virtual machines.
//!
//! A [`Pool`] keeps one volume per disk. Directories store qcow2 images; ZFS, LVM-Thin, and Ceph
//! RBD provide raw block devices. [`Volume::blockdev`] hides the difference from QEMU, and every
//! kind of pool can create linked clones.
//!
//! Volumes are filled in place, so each one records whether its content is complete. Whatever is
//! not complete was left behind by an interrupted operation.

#![forbid(unsafe_code)]

pub mod image;
mod nbd;
mod spec;
mod volume;

#[cfg(target_os = "linux")]
pub mod arrival;
#[cfg(target_os = "linux")]
mod benchmark;
#[cfg(target_os = "linux")]
mod ceph;
#[cfg(target_os = "linux")]
mod directory;
#[cfg(target_os = "linux")]
mod lvm;
#[cfg(target_os = "linux")]
mod pool;
#[cfg(target_os = "linux")]
pub mod process;
#[cfg(target_os = "linux")]
mod relay;
#[cfg(target_os = "linux")]
mod snapshot;
#[cfg(target_os = "linux")]
mod transfer;
#[cfg(target_os = "linux")]
mod zfs;

use serde::{Deserialize, Serialize};

pub use nbd::{NbdClient, marked_ranges};
#[cfg(target_os = "linux")]
pub use pool::{CopySource, Pool, StorageBackend, VolumeState};
#[cfg(target_os = "linux")]
pub use relay::Relay;
#[cfg(target_os = "linux")]
pub use snapshot::{VolumeAccess, snapshot_tag};
pub use spec::PoolSpec;
#[cfg(target_os = "linux")]
pub use transfer::{Exporter, Receiver};
pub use volume::{KEY_SECRET, Volume, image_options, path_text};

/// ZFS boot environment for atomic host updates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZfsBootEnvironment {
    pub name: String,
    pub active: bool,
    pub next_boot: bool,
    pub created_utc: String,
}
