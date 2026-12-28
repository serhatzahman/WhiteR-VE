//! Moving workloads between hosts.
//!
//! The shared state decides where a workload belongs. A migration is recorded in the workload
//! before anything happens. It ends with one more change of the workload, which either gives it to
//! the other host or calls the migration off. Whoever finds an unfinished migration can therefore
//! always tell whether the workload may run, and where.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::io::{AsyncRead, AsyncWrite};
use uuid::Uuid;

use crate::{CoreError, CoreResult, Workload, WorkloadStatus};

/// Unfinished migration, recorded in the workload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Migration {
    pub id: Uuid,
    pub to: String,
    /// The status before, which the workload also has afterwards.
    pub was: WorkloadStatus,
}

/// Bytes handled so far by a long operation, readable while it runs.
#[derive(Debug, Default)]
pub struct Progress {
    done: AtomicU64,
    total: AtomicU64,
}

impl Progress {
    pub fn done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }

    /// Zero while unknown.
    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    /// Begins the next step of the operation.
    pub fn restart(&self, total: u64) {
        self.set(0, total);
    }

    pub fn set(&self, done: u64, total: u64) {
        self.done.store(done, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    pub fn expect_more(&self, bytes: u64) {
        self.total.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn advance(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// File a host keeps for a workload besides its disks, such as UEFI variables.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostFile {
    /// Path below the directory of the workload.
    pub name: String,
    #[serde(serialize_with = "to_base64", deserialize_with = "from_base64")]
    pub content: Vec<u8>,
}

impl std::fmt::Debug for HostFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The content can be secret.
        write!(f, "HostFile({}, {} bytes)", self.name, self.content.len())
    }
}

fn to_base64<S: Serializer>(content: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&STANDARD.encode(content))
}

fn from_base64<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    let text = String::deserialize(deserializer)?;
    STANDARD.decode(text).map_err(serde::de::Error::custom)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationDisk {
    pub id: String,
    pub pool: String,
    pub size_gib: u32,
    /// Both hosts see the same volume, so there is nothing to copy.
    pub shared: bool,
}

/// What the running machine looks like, where that does not follow from its settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineLayout {
    /// Exact version of the virtual hardware.
    pub machine: String,
    /// PCI port of each device that is connected to one.
    pub ports: BTreeMap<String, String>,
    /// Network cards with NAT in the order they were added. An empty string stands for one that
    /// was removed.
    #[serde(default)]
    pub nats: Vec<String>,
    /// Whether it has a sound card, and shares its clipboard with those who look at its screen.
    #[serde(default)]
    pub has_media: bool,
}

/// Everything the other host has to know to take over a workload, except for the content of its
/// disks and memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationOffer {
    pub workload: Workload,
    /// Present if the workload keeps running.
    pub machine: Option<MachineLayout>,
    pub disks: Vec<MigrationDisk>,
    pub files: Vec<HostFile>,
    /// The workload comes from a stored copy, so even its disks in shared pools have to be
    /// created.
    #[serde(default)]
    pub restored: bool,
    /// Socket of an NBD server from which the disks of a restored VM are read at first, so that
    /// it can start before they have been copied. The exports are named after the disks.
    #[serde(default)]
    pub backing: Option<String>,
}

impl MigrationOffer {
    pub fn is_live(&self) -> bool {
        self.machine.is_some()
    }
}

/// Content of a disk as the guest sees it.
#[async_trait]
pub trait BlockAccess: Send {
    fn size(&self) -> u64;
    /// Fills the whole buffer.
    async fn read(&mut self, offset: u64, buffer: &mut [u8]) -> CoreResult<()>;
    async fn write(&mut self, offset: u64, data: &[u8]) -> CoreResult<()>;
    /// Like writing zeros, but without using space if possible.
    async fn write_zeroes(&mut self, offset: u64, length: usize) -> CoreResult<()>;
    /// Stores everything and closes the disk.
    async fn finish(&mut self) -> CoreResult<()>;
}

pub type BoxedDisk = Box<dyn BlockAccess>;

/// Moments that an export refers to. Each one is called like the copy that is made then.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExportMarks {
    /// Tell what has changed since then.
    pub since: Option<Uuid>,
    /// Remember the moment of this export.
    pub mark: Option<Uuid>,
}

pub trait DataStream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> DataStream for T {}

pub type BoxedStream = Pin<Box<dyn DataStream>>;

/// Connects the sender of a migration to the receiver.
#[async_trait]
pub trait MigrationLink: Send + Sync {
    /// Opens a connection that [`HypervisorBackend::open_migration_channel`] answers on the other
    /// host.
    ///
    /// [`HypervisorBackend::open_migration_channel`]: crate::HypervisorBackend::open_migration_channel
    async fn connect(&self, channel: &str) -> CoreResult<BoxedStream>;
}

pub type SharedLink = Arc<dyn MigrationLink>;

/// Names of files and channels come from another host and become paths.
pub fn validate_migration_name(name: &str) -> CoreResult<()> {
    let is_part = |part: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if name.len() <= 100 && name.split('/').count() <= 2 && name.split('/').all(is_part) {
        return Ok(());
    }
    Err(CoreError::Validation(
        "the name of a file or channel is not valid".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_below_the_directory_of_the_workload() {
        for name in ["firmware-vars.fd", "tpm/tpm2-00.permall", "disk0"] {
            assert!(validate_migration_name(name).is_ok(), "{name}");
        }
        for name in [
            "",
            "/etc/passwd",
            "../x",
            "a/../b",
            "a//b",
            "a/b/c",
            ".x",
            "a b",
        ] {
            assert!(validate_migration_name(name).is_err(), "{name}");
        }
    }

    #[test]
    fn files_survive_the_transfer_and_stay_out_of_logs() -> Result<(), serde_json::Error> {
        let file = HostFile {
            name: "tpm/state".to_owned(),
            content: vec![0, 159, 146, 150],
        };
        let text = serde_json::to_string(&file)?;
        assert_eq!(serde_json::from_str::<HostFile>(&text)?, file);
        assert_eq!(format!("{file:?}"), "HostFile(tpm/state, 4 bytes)");
        Ok(())
    }
}
