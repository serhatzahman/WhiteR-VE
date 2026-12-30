//! Looking after a host: its checkup, the disks of its pools, the recycle bin, and how well the
//! backups protect.

use whiter_client::{ApiRequest, DeletedWorkload, Finding, Guarded, Method, PoolDisk, PoolScan};
use whiter_core::WorkloadKind;

use crate::cluster::{all, visible};
use crate::models::Kind;
use crate::{BridgeError, Cluster};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Severity {
    /// Would be better, but nothing is wrong.
    Hint,
    Warning,
    Failure,
}

/// Something about a host that is not as it should be.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CheckFinding {
    /// Such as `pool_redundancy`.
    pub name: String,
    pub severity: Severity,
    /// What it is about, if a host has several of them.
    pub subject: Option<String>,
    /// What was measured.
    pub value: Option<String>,
}

impl From<Finding> for CheckFinding {
    fn from(finding: Finding) -> Self {
        let severity = match finding.status.as_str() {
            "fail" => Severity::Failure,
            "warn" => Severity::Warning,
            _ => Severity::Hint,
        };
        Self {
            name: finding.name,
            severity,
            subject: finding.subject,
            value: finding.value,
        }
    }
}

/// Whether a host is set up well and in good health.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HostCheck {
    pub host: String,
    /// From 0 to 100.
    pub score: u8,
    pub setup_done: u32,
    pub setup_total: u32,
    /// Only what is not well, the worst first.
    pub findings: Vec<CheckFinding>,
}

impl From<whiter_client::Checkup> for HostCheck {
    fn from(checkup: whiter_client::Checkup) -> Self {
        let mut open: Vec<Finding> = checkup.findings;
        open.retain(Finding::is_open);
        open.sort_by_key(Finding::rank);
        Self {
            host: checkup.node,
            score: checkup.score,
            setup_done: u32::try_from(checkup.setup_done).unwrap_or(u32::MAX),
            setup_total: u32::try_from(checkup.setup_total).unwrap_or(u32::MAX),
            findings: all(open),
        }
    }
}

/// The last time a pool was read through, or the one that is under way.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PoolCheck {
    /// A disk is filled again, which is more than a check.
    pub is_rebuild: bool,
    pub is_running: bool,
    /// From 0 to 100.
    pub percent: Option<f32>,
    pub errors: Option<u64>,
    /// In seconds since 1970.
    pub finished: Option<i64>,
}

impl From<PoolScan> for PoolCheck {
    fn from(scan: PoolScan) -> Self {
        Self {
            is_rebuild: scan.kind == "resilver",
            is_running: scan.running,
            percent: scan.percent,
            errors: scan.errors,
            finished: scan.finished,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PoolMember {
    pub device: String,
    /// `ONLINE` when it is well.
    pub state: String,
    pub is_well: bool,
    pub errors: u64,
    /// Empty for a disk that is not there.
    pub model: String,
    pub size: u64,
}

impl From<PoolDisk> for PoolMember {
    fn from(disk: PoolDisk) -> Self {
        Self {
            is_well: disk.is_well(),
            errors: disk.errors(),
            device: disk.device,
            state: disk.state,
            model: disk.model,
            size: disk.size_bytes,
        }
    }
}

/// A pool of a host and the disks it is made of.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct DiskPool {
    pub name: String,
    pub state: String,
    pub is_well: bool,
    /// No disk holds data alone.
    pub is_safe: bool,
    /// The host starts from it.
    pub is_system: bool,
    pub monthly_check: bool,
    pub size: u64,
    pub used: u64,
    pub check: Option<PoolCheck>,
    pub disks: Vec<PoolMember>,
}

impl From<whiter_client::DiskPool> for DiskPool {
    fn from(pool: whiter_client::DiskPool) -> Self {
        let (is_well, is_safe) = (pool.is_well(), pool.is_safe());
        let disks = pool.groups.into_iter().flat_map(|group| group.disks);
        Self {
            is_well,
            is_safe,
            name: pool.name,
            state: pool.state,
            is_system: pool.system,
            monthly_check: pool.monthly_check,
            size: pool.size_bytes,
            used: pool.used_bytes,
            check: pool.scan.map(Into::into),
            disks: disks.map(Into::into).collect(),
        }
    }
}

/// A workload that waits in the recycle bin.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DeletedItem {
    pub vmid: u32,
    pub name: String,
    pub project: String,
    pub kind: Kind,
    pub host: String,
    pub deleted_by: String,
    /// When it is removed for good.
    pub purge_utc: String,
}

impl From<DeletedWorkload> for DeletedItem {
    fn from(deleted: DeletedWorkload) -> Self {
        let kind = match deleted.kind {
            WorkloadKind::KvmVm => Kind::Vm,
            WorkloadKind::LxcCt => Kind::Container,
            WorkloadKind::OciCompose => Kind::Stack,
        };
        Self {
            kind,
            vmid: deleted.vmid,
            name: deleted.name,
            project: deleted.project_id,
            host: deleted.node,
            deleted_by: deleted.deleted_by,
            purge_utc: deleted.purge_utc,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Shield {
    Missing,
    Weak,
    Fair,
    Good,
}

/// A workload whose backups leave something to wish for.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Exposed {
    pub vmid: u32,
    pub name: String,
    pub project: String,
    pub shield: Shield,
    /// What is missing, such as `no_offsite`.
    pub gaps: Vec<String>,
}

impl From<whiter_client::Protected> for Exposed {
    fn from(workload: whiter_client::Protected) -> Self {
        let shield = match workload.level.as_str() {
            "good" => Shield::Good,
            "fair" => Shield::Fair,
            "weak" => Shield::Weak,
            _ => Shield::Missing,
        };
        Self {
            shield,
            vmid: workload.vmid,
            name: workload.name,
            project: workload.project_id,
            gaps: workload.gaps,
        }
    }
}

/// How well the workloads are protected by their backups.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct BackupShield {
    /// From 0 to 100.
    pub score: u32,
    pub missing: u32,
    pub weak: u32,
    pub fair: u32,
    pub good: u32,
    /// Those that are not well protected, the least protected first.
    pub exposed: Vec<Exposed>,
}

impl From<whiter_client::Protection> for BackupShield {
    fn from(known: whiter_client::Protection) -> Self {
        let count = |count: usize| u32::try_from(count).unwrap_or(u32::MAX);
        let mut exposed: Vec<Exposed> = all(known.workloads);
        exposed.retain(|workload| workload.shield != Shield::Good);
        Self {
            exposed,
            score: known.score,
            missing: count(known.none),
            weak: count(known.weak),
            fair: count(known.fair),
            good: count(known.good),
        }
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Cluster {
    /// Without a host, this is about the one that is connected. Only for administrators.
    pub async fn host_check(&self, host: Option<String>) -> Result<HostCheck, BridgeError> {
        let path = ["host", "checkup"];
        let checkup: whiter_client::Checkup = self.read_on(host.as_deref(), &path).await?;
        Ok(checkup.into())
    }

    /// Only for administrators.
    pub async fn disk_pools(&self, host: Option<String>) -> Result<Vec<DiskPool>, BridgeError> {
        let path = ["host", "pools"];
        let pools: Vec<whiter_client::DiskPool> = self.read_on(host.as_deref(), &path).await?;
        Ok(all(pools))
    }

    pub async fn deleted(&self) -> Result<Vec<DeletedItem>, BridgeError> {
        let deleted: Result<Vec<DeletedWorkload>, _> = self.read(&["workloads", "deleted"]).await;
        Ok(all(visible(deleted)?))
    }

    pub async fn backup_shield(&self) -> Result<BackupShield, BridgeError> {
        let known: whiter_client::Protection = self.read(&["backup", "protection"]).await?;
        Ok(known.into())
    }
}

impl Cluster {
    /// Removes a workload of the recycle bin for good, which asks for the same approval as
    /// deleting it.
    pub(crate) async fn purge(&self, vmid: u32) -> Result<Guarded, BridgeError> {
        let deleted: Vec<DeletedWorkload> = self.read(&["workloads", "deleted"]).await?;
        let mut deleted = deleted.into_iter();
        let Some(deleted) = deleted.find(|one| one.vmid == vmid) else {
            return Err(BridgeError::failed(
                "the workload is not in the recycle bin",
            ));
        };
        Ok(Guarded {
            request: ApiRequest::new(Method::DELETE, &["workloads", &vmid.to_string()]),
            project_id: deleted.project_id,
            action: "workload.delete".to_owned(),
            target: format!("workload:{}", deleted.workload),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_not_well_is_shown_and_the_worst_comes_first() -> Result<(), serde_json::Error> {
        let finding =
            |name: &str, status: &str| format!(r#"{{"name":"{name}","status":"{status}"}}"#);
        let findings = [
            finding("mail", "hint"),
            finding("pool_state", "ok"),
            finding("backup_plan", "warn"),
            finding("disk_health", "fail"),
        ];
        let text = format!(
            r#"{{"node":"pve-01","score":61,"setup_done":3,"setup_total":5,"findings":[{}]}}"#,
            findings.join(",")
        );
        let check = HostCheck::from(serde_json::from_str::<whiter_client::Checkup>(&text)?);
        let names: Vec<&str> = check.findings.iter().map(|one| one.name.as_str()).collect();
        assert_eq!(names, ["disk_health", "backup_plan", "mail"]);
        let severities: Vec<Severity> = check.findings.iter().map(|one| one.severity).collect();
        assert_eq!(
            severities,
            [Severity::Failure, Severity::Warning, Severity::Hint]
        );
        Ok(())
    }

    #[test]
    fn a_pool_with_one_disk_is_well_but_not_safe() -> Result<(), serde_json::Error> {
        let text = r#"{"name":"rpool","state":"ONLINE","problem":"","size_bytes":1000,"used_bytes":250,
            "groups":[{"name":"nvme0n1","layout":"disk","role":"data","state":"ONLINE","disks":[
            {"device":"nvme0n1","state":"ONLINE","read_errors":0,"write_errors":0,"checksum_errors":0,
            "note":"","model":"SSD","size_bytes":1000}]}],
            "scan":{"kind":"scrub","running":false,"percent":null,"errors":0,"finished":1700000000},
            "data_errors":false,"system":true,"monthly_check":true}"#;
        let pool = DiskPool::from(serde_json::from_str::<whiter_client::DiskPool>(text)?);
        assert!(pool.is_well && !pool.is_safe && pool.is_system);
        assert_eq!(pool.disks.len(), 1);
        assert_eq!(pool.check.map(|check| check.is_rebuild), Some(false));
        Ok(())
    }

    #[test]
    fn well_protected_workloads_are_only_counted() -> Result<(), serde_json::Error> {
        let workload = |vmid: u32, level: &str| {
            format!(
                r#"{{"vmid":{vmid},"name":"vm","project_id":"default","level":"{level}","gaps":[],"last_utc":null,"tested":false}}"#
            )
        };
        let text = format!(
            r#"{{"score":50,"none":1,"weak":0,"fair":0,"good":1,"workloads":[{},{}]}}"#,
            workload(100, "none"),
            workload(101, "good")
        );
        let shield = BackupShield::from(serde_json::from_str::<whiter_client::Protection>(&text)?);
        assert_eq!((shield.missing, shield.good), (1, 1));
        let exposed: Vec<u32> = shield.exposed.iter().map(|one| one.vmid).collect();
        assert_eq!(exposed, [100]);
        Ok(())
    }
}
