//! What a workload was at one moment.

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use whiter_core::{CoreError, CoreResult, HostFile, Workload, validate_workload};
use zeroize::Zeroizing;

use crate::chunk::{Digest, pieces};

/// Most points a site keeps of one workload.
pub const MAX_POINTS: u16 = 100;
const GIB: u64 = 1 << 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskImage {
    pub id: String,
    pub size_gib: u32,
    pub bytes: u64,
    /// In the order of their position. `None` stands for zeros.
    pub chunks: Vec<Option<Digest>>,
}

/// What stood out when the content was read: much of it was new, and what was new looked like
/// noise. That is what a disk looks like after someone has encrypted its files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unusual {
    /// Share of the content that was different from the copy before.
    pub changed_percent: u8,
    /// Share of the different content that looks like noise.
    pub random_percent: u8,
}

/// A complete copy, except for the content of the chunks.
#[derive(Clone, Serialize, Deserialize)]
pub struct Point {
    pub id: Uuid,
    pub taken_utc: String,
    /// When all of the content was read for the last time. Since then, only what had changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete_utc: Option<String>,
    /// How many points to keep, including this one.
    pub keep: u16,
    pub workload: Workload,
    pub files: Vec<HostFile>,
    /// The state of a virtual TPM is encrypted with it.
    pub key: Option<Zeroizing<String>>,
    pub disks: Vec<DiskImage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unusual: Option<Unusual>,
}

impl std::fmt::Debug for Point {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Point({} of {})", self.id, self.workload.id)
    }
}

impl Point {
    pub fn validate(&self) -> CoreResult<()> {
        let invalid = |reason: &str| Err(CoreError::Validation(reason.to_owned()));
        validate_workload(&self.workload)?;
        if !(1..=MAX_POINTS).contains(&self.keep) {
            return invalid("between 1 and 100 points can be kept");
        }
        if chrono::DateTime::parse_from_rfc3339(&self.taken_utc).is_err() {
            return invalid("the time of the copy is not valid");
        }
        for disk in &self.disks {
            let is_possible = disk.bytes <= u64::from(disk.size_gib) * GIB
                && disk.chunks.len() == pieces(disk.bytes).count();
            if !is_possible {
                return invalid("the list of chunks does not match the size of the disk");
            }
        }
        Ok(())
    }

    pub fn digests(&self) -> impl Iterator<Item = Digest> {
        let chunks = self.disks.iter().flat_map(|disk| &disk.chunks);
        chunks.filter_map(|chunk| *chunk)
    }

    /// Size of the disks as the guest sees them.
    pub fn bytes(&self) -> u64 {
        self.disks.iter().map(|disk| disk.bytes).sum()
    }
}
