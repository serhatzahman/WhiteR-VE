//! Backups of workloads, and copies of them at other sites.
//!
//! A [`Repository`] is a directory that holds backups, on this host or on a disk that is only
//! connected at times. A site is another WhiteR host that does not belong to the cluster, so
//! nothing that happens to the cluster can harm it. Both keep the content of the disks in chunks
//! named after their SHA-256 digest, and only receive those they do not have yet. A [`Point`]
//! lists the chunks that make up a workload at one moment. Everything is encrypted before it is
//! written there.

#![forbid(unsafe_code)]

mod chunk;
mod config;
mod copy;
mod far;
pub mod files;
mod folder;
mod immutable;
pub mod nbd;
mod point;
mod reader;
mod repository;
mod retention;
mod site;
mod store;

use whiter_core::{CoreError, CoreResult};

pub use chunk::{CHUNK_BYTES, Digest};
pub use config::{HostConfig, validate_passphrase};
pub use copy::{ChunkSink, Earlier, Reading, Shelf, copy_point, fill_disk, send_disk};
pub use far::{FarAccess, FarPlace, host_key_of};
pub use folder::{Folder, Found, LocalFolder, Turn};
pub use immutable::can_be_immutable;
pub use point::{DiskImage, MAX_POINTS, Point, Unusual};
pub use reader::{Extent, Section, StoredDisk};
pub use repository::{BACKUPS, Repository, RepositoryKey, StoredConfig};
pub use retention::Retention;
pub use site::{SiteClient, validate_url};
pub use store::{PointStore, Protection, Replica, ReplicaPoint};

/// Most digests in one question.
pub const MAX_BATCH: usize = 1024;

/// Names of sites and sources become parts of paths.
pub fn validate_name(name: &str) -> CoreResult<()> {
    let is_valid = (1..=40).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if is_valid {
        return Ok(());
    }
    Err(CoreError::Validation(
        "a name may contain up to 40 lowercase letters, digits, and hyphens".to_owned(),
    ))
}
