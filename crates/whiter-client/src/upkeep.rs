//! What the API answers about looking after a host: its health, the disks of its pools, what was
//! deleted, how well workloads are protected, and the backups of computers.

use serde::Deserialize;
use uuid::Uuid;
use whiter_core::{WebAccess, WorkloadKind};

/// Whether a host is set up well and in good health.
#[derive(Debug, Clone, Deserialize)]
pub struct Checkup {
    pub node: String,
    /// From 0 to 100.
    pub score: u8,
    pub setup_done: usize,
    pub setup_total: usize,
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Finding {
    /// Such as `pool_redundancy`.
    pub name: String,
    /// `ok`, `hint`, `warn` or `fail`.
    pub status: String,
    /// What it is about, if a host has several of them.
    pub subject: Option<String>,
    /// What was measured.
    pub value: Option<String>,
}

impl Finding {
    pub fn is_open(&self) -> bool {
        self.status != "ok"
    }

    /// The worst ones come first.
    pub fn rank(&self) -> u8 {
        match self.status.as_str() {
            "fail" => 0,
            "warn" => 1,
            "hint" => 2,
            _ => 3,
        }
    }
}

/// The last time a pool was read through, or the one that is under way.
#[derive(Debug, Clone, Deserialize)]
pub struct PoolScan {
    /// `scrub` or `resilver`.
    pub kind: String,
    pub running: bool,
    /// From 0 to 100.
    pub percent: Option<f32>,
    pub errors: Option<u64>,
    /// In seconds since 1970.
    pub finished: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PoolDisk {
    /// As the pool knows it, which is what requests take.
    pub device: String,
    pub state: String,
    pub read_errors: u64,
    pub write_errors: u64,
    pub checksum_errors: u64,
    pub note: String,
    /// Empty for a disk that is not there.
    pub model: String,
    pub size_bytes: u64,
}

impl PoolDisk {
    pub fn errors(&self) -> u64 {
        self.read_errors + self.write_errors + self.checksum_errors
    }

    pub fn is_well(&self) -> bool {
        self.state == "ONLINE" && self.errors() == 0
    }
}

/// Disks that hold the same data, or one that stands alone.
#[derive(Debug, Clone, Deserialize)]
pub struct PoolGroup {
    pub name: String,
    /// `disk`, `mirror`, `raidz1` and so on.
    pub layout: String,
    /// `data`, `log`, `cache`, `spare`, `special` or `dedup`.
    pub role: String,
    pub state: String,
    pub disks: Vec<PoolDisk>,
}

impl PoolGroup {
    /// A disk can join a single disk or a mirror, but not the other layouts.
    pub fn can_grow(&self) -> bool {
        self.role == "data" && matches!(self.layout.as_str(), "disk" | "mirror")
    }
}

/// A ZFS pool of a host and the disks it is made of.
#[derive(Debug, Clone, Deserialize)]
pub struct DiskPool {
    pub name: String,
    /// `ONLINE` when everything is well.
    pub state: String,
    pub problem: String,
    pub size_bytes: u64,
    pub used_bytes: u64,
    pub groups: Vec<PoolGroup>,
    pub scan: Option<PoolScan>,
    /// Data has been lost.
    pub data_errors: bool,
    /// The host starts from it.
    pub system: bool,
    pub monthly_check: bool,
}

impl DiskPool {
    pub fn is_well(&self) -> bool {
        self.state == "ONLINE" && !self.data_errors
    }

    /// No disk holds data alone.
    pub fn is_safe(&self) -> bool {
        let mut data = self.groups.iter().filter(|group| group.role == "data");
        data.all(|group| group.layout != "disk")
    }

    pub fn can_grow(&self) -> bool {
        self.groups.iter().any(PoolGroup::can_grow)
    }

    /// The disks that a new one can hold the same data as.
    pub fn partners(&self) -> impl Iterator<Item = &PoolDisk> {
        let groups = self.groups.iter().filter(|group| group.can_grow());
        groups.flat_map(|group| &group.disks)
    }
}

/// A disk that nothing uses.
#[derive(Debug, Clone, Deserialize)]
pub struct SpareDisk {
    /// Path that stays the same when disks are added or taken away.
    pub id: String,
    /// Such as `sdb`.
    pub name: String,
    pub model: String,
    pub size_bytes: u64,
    pub rotational: bool,
    /// What is on it and would be lost. Empty for a blank disk.
    pub content: String,
}

/// A workload that waits in the recycle bin.
#[derive(Debug, Clone, Deserialize)]
pub struct DeletedWorkload {
    pub workload: Uuid,
    pub vmid: u32,
    pub project_id: String,
    pub deleted_utc: String,
    pub deleted_by: String,
    /// When it is removed for good.
    pub purge_utc: String,
    pub name: String,
    pub kind: WorkloadKind,
    pub node: String,
}

/// How well the workloads are protected by their backups.
#[derive(Debug, Clone, Deserialize)]
pub struct Protection {
    /// From 0 to 100.
    pub score: u32,
    pub none: usize,
    pub weak: usize,
    pub fair: usize,
    pub good: usize,
    /// The least protected ones first.
    pub workloads: Vec<Protected>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Protected {
    pub vmid: u32,
    pub name: String,
    pub project_id: String,
    /// `none`, `weak`, `fair` or `good`.
    pub level: String,
    /// What is missing, such as `no_offsite`.
    pub gaps: Vec<String>,
    pub last_utc: Option<String>,
    pub tested: bool,
}

/// A computer whose files are backed up to the cluster.
#[derive(Debug, Clone, Deserialize)]
pub struct Computer {
    pub name: String,
    pub owner: String,
    /// Oldest first.
    pub snapshots: Vec<ComputerSnapshot>,
    pub stored_bytes: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ComputerSnapshot {
    pub id: String,
    pub taken_utc: String,
    pub files: u64,
    pub bytes: u64,
    pub skipped: u64,
    pub folders: Vec<String>,
}

/// Updates of the operating system that wait on a host.
#[derive(Debug, Clone, Deserialize)]
pub struct SystemUpdates {
    pub pending: u32,
    /// Those of them that close security holes.
    pub security: u32,
    /// The first of them.
    pub packages: Vec<PendingPackage>,
    /// When the host last asked what there is, as Unix time.
    pub lists_from: Option<i64>,
    /// Why the answer may be old.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PendingPackage {
    pub name: String,
    pub version: String,
    pub security: bool,
}

/// A folder of another computer on a host, over NFS or SMB.
#[derive(Debug, Clone, Deserialize)]
pub struct NetworkFolder {
    pub name: String,
    /// `nfs` or `smb`.
    pub kind: String,
    pub server: String,
    pub path: String,
    /// The server answers and the folder can be used.
    pub connected: bool,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

/// Who reaches the pages of the web interface.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct WebAccessState {
    pub access: WebAccess,
    /// The options of the host have switched the pages off, and nothing else changes that.
    pub fixed: bool,
}

/// Where the logs go.
#[derive(Debug, Clone, Deserialize)]
pub struct SyslogState {
    pub settings: Option<SyslogSettings>,
    /// Why the last line did not arrive.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SyslogSettings {
    pub server: String,
    pub port: u16,
    /// `udp` or `tcp`.
    pub protocol: String,
    pub audit: bool,
    pub notices: bool,
}

/// Which host runs which version, and how far an update of all hosts is.
#[derive(Debug, Clone, Deserialize)]
pub struct RollingState {
    pub plan: Option<RollingPlan>,
    pub nodes: Vec<NodeVersion>,
    pub latest: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NodeVersion {
    pub node: String,
    pub online: bool,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RollingPlan {
    pub version: String,
    pub started_by: String,
    pub finished_utc: Option<String>,
    pub steps: Vec<RollingStep>,
}

impl RollingPlan {
    pub fn is_running(&self) -> bool {
        self.finished_utc.is_none()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RollingStep {
    pub node: String,
    /// `waiting`, `emptying`, `installing`, `done` or `failed`.
    #[serde(default)]
    pub state: String,
    pub problem: Option<String>,
}

/// Which copies of another site become workloads when that site is lost.
#[derive(Debug, Clone, Deserialize)]
pub struct RecoveryPlan {
    pub id: Uuid,
    pub name: String,
    pub project_id: String,
    pub test_bridge: Option<String>,
    pub steps: Vec<RecoveryStep>,
    pub last_run: Option<RecoveryRun>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RecoveryStep {
    pub source: String,
    pub vmid: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RecoveryRun {
    pub test: bool,
    pub by: String,
    pub started_utc: String,
    pub finished_utc: Option<String>,
    pub problem: Option<String>,
    #[serde(default)]
    pub made: Vec<Recovered>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Recovered {
    pub vmid: u32,
    pub name: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(device: &str, state: &str, errors: u64) -> String {
        format!(
            r#"{{"device": "{device}", "state": "{state}", "read_errors": {errors},
            "write_errors": 0, "checksum_errors": 0, "note": "", "model": "Disk",
            "size_bytes": 1000}}"#
        )
    }

    fn pool(groups: &str) -> Result<DiskPool, serde_json::Error> {
        serde_json::from_str(&format!(
            r#"{{"name": "tank", "state": "ONLINE", "problem": "", "size_bytes": 1000,
            "used_bytes": 10, "groups": [{groups}], "scan": null, "data_errors": false,
            "system": false, "monthly_check": true}}"#
        ))
    }

    fn group(layout: &str, role: &str, disks: &[String]) -> String {
        let disks = disks.join(",");
        format!(
            r#"{{"name": "g", "layout": "{layout}", "role": "{role}", "state": "ONLINE",
            "disks": [{disks}]}}"#
        )
    }

    #[test]
    fn a_pool_with_a_single_disk_is_not_safe_but_can_grow() -> Result<(), serde_json::Error> {
        let data = group("disk", "data", &[disk("sda", "ONLINE", 0)]);
        let cache = group("disk", "cache", &[disk("sdc", "ONLINE", 0)]);
        let single = pool(&format!("{data},{cache}"))?;
        assert!(single.is_well() && !single.is_safe() && single.can_grow());
        let partners: Vec<_> = single.partners().map(|disk| disk.device.as_str()).collect();
        assert_eq!(partners, ["sda"]);

        let both = [disk("sda", "ONLINE", 3), disk("sdb", "FAULTED", 0)];
        let mirror = pool(&group("mirror", "data", &both))?;
        assert!(mirror.is_safe() && mirror.can_grow());
        let well: Vec<bool> = mirror.partners().map(PoolDisk::is_well).collect();
        assert_eq!(well, [false, false]);

        let raid = pool(&group("raidz1", "data", &[disk("sda", "ONLINE", 0)]))?;
        assert!(raid.is_safe() && !raid.can_grow());
        Ok(())
    }

    #[test]
    fn the_worst_findings_come_first() {
        let finding = |status: &str| Finding {
            name: "mail".to_owned(),
            status: status.to_owned(),
            subject: None,
            value: None,
        };
        let mut all = ["ok", "hint", "fail", "warn"].map(finding).to_vec();
        all.sort_by_key(Finding::rank);
        let order: Vec<_> = all.iter().map(|one| one.status.as_str()).collect();
        assert_eq!(order, ["fail", "warn", "hint", "ok"]);
        assert_eq!(all.iter().filter(|one| one.is_open()).count(), 3);
    }
}
