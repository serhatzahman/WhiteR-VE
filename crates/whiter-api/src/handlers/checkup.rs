//! A checkup of one host: what its owner has not set up yet, and what is wrong or about to go
//! wrong. Administrators only. In a cluster the query parameter `node` chooses the host.
//!
//! Every finding has a stable name, which the clients translate, and says what it is about.

use axum::Json;
use axum::extract::State;
use chrono::Utc;
use serde::Serialize;
use whiter_core::{CoreResult, Records, UserRole, WebAccess};
use whiter_host::{DiskPool, HostHealth};

use crate::AppState;
use crate::auth::AuthContext;
use crate::backup::protection::Gap;
use crate::error::ApiError;
use crate::mail::MailSettings;

/// A pool that has not been read through for longer may hide damage.
const MAX_SCAN_AGE_DAYS: i64 = 45;
const FULL_PCT: u64 = 80;
const VERY_FULL_PCT: u64 = 90;
const HOT_DISK_C: i32 = 60;
const WORN_DISK_SCORE: u8 = 80;
const BAD_DISK_SCORE: u8 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Group {
    /// Things to set up once.
    Setup,
    /// How the host is doing now.
    Health,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Ok,
    /// Worth knowing, and fine to leave as it is.
    Hint,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Finding {
    /// Stable, such as `pool_state`.
    name: &'static str,
    group: Group,
    status: Status,
    /// The pool, the disk, or the people it is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    subject: Option<String>,
    /// A number or a few words that belong to the finding.
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
}

impl Finding {
    fn new(name: &'static str, group: Group, status: Status) -> Self {
        Self {
            name,
            group,
            status,
            subject: None,
            value: None,
        }
    }

    fn about(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    fn with(mut self, value: impl ToString) -> Self {
        self.value = Some(value.to_string());
        self
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct Checkup {
    node: String,
    /// From 0 to 100.
    score: u8,
    /// How many of the things to set up are done.
    setup_done: usize,
    setup_total: usize,
    findings: Vec<Finding>,
}

/// One number for everything that was found.
pub(crate) fn score(findings: &[Finding]) -> u8 {
    let lost: u32 = findings
        .iter()
        .map(|finding| match finding.status {
            Status::Ok => 0,
            Status::Hint => 2,
            Status::Warn => 10,
            Status::Fail => 30,
        })
        .sum();
    u8::try_from(100u32.saturating_sub(lost)).unwrap_or(0)
}

/// What the ZFS pools of a host say, with the time in seconds since 1970.
pub(crate) fn check_pools(pools: &[DiskPool], now: i64) -> Vec<Finding> {
    let mut findings = Vec::new();
    for pool in pools {
        let state = if pool.is_well() {
            Finding::new("pool_state", Group::Health, Status::Ok)
        } else {
            Finding::new("pool_state", Group::Health, Status::Fail).with(&pool.state)
        };
        findings.push(state.about(&pool.name));
        let redundancy = if pool.is_redundant() {
            Status::Ok
        } else if pool.system {
            Status::Warn
        } else {
            Status::Hint
        };
        findings.push(Finding::new("pool_redundancy", Group::Setup, redundancy).about(&pool.name));
        let monthly = if pool.monthly_check {
            Status::Ok
        } else {
            Status::Warn
        };
        findings.push(Finding::new("pool_monthly_check", Group::Setup, monthly).about(&pool.name));
        let scan = pool.scan.as_ref();
        let age_days = scan
            .and_then(|scan| scan.finished)
            .map(|finished| (now - finished).max(0) / 86_400);
        let is_running = scan.is_some_and(|scan| scan.running);
        let checked = match age_days {
            _ if is_running => Finding::new("pool_checked", Group::Health, Status::Ok),
            Some(days) if days <= MAX_SCAN_AGE_DAYS => {
                Finding::new("pool_checked", Group::Health, Status::Ok).with(days)
            }
            Some(days) => Finding::new("pool_checked", Group::Health, Status::Warn).with(days),
            None => Finding::new("pool_checked", Group::Health, Status::Hint),
        };
        findings.push(checked.about(&pool.name));
    }
    findings
}

/// What the disks of a host say about themselves.
pub(crate) fn check_disks(health: &HostHealth) -> Vec<Finding> {
    let mut findings = Vec::new();
    for disk in &health.disks {
        let score = disk.score();
        let status = if score < BAD_DISK_SCORE {
            Status::Fail
        } else if score < WORN_DISK_SCORE {
            Status::Warn
        } else {
            Status::Ok
        };
        let name = format!("{} ({})", disk.model, disk.device);
        findings.push(
            Finding::new("disk_health", Group::Health, status)
                .about(&name)
                .with(score),
        );
        if let Some(degrees) = disk.temperature_c.filter(|degrees| *degrees >= HOT_DISK_C) {
            findings.push(
                Finding::new("disk_temperature", Group::Health, Status::Warn)
                    .about(&name)
                    .with(degrees),
            );
        }
    }
    findings
}

impl AppState {
    fn check_accounts(&self) -> CoreResult<Vec<Finding>> {
        let mut admins = self.store.list_users()?;
        admins.retain(|user| user.role == UserRole::Admin && !user.disabled);
        let names = |users: Vec<&whiter_core::UserAccount>| {
            let names: Vec<&str> = users.iter().map(|user| user.username.as_str()).collect();
            names.join(", ")
        };
        let unprotected: Vec<_> = admins
            .iter()
            .filter(|user| user.totp_secret_encrypted.is_none())
            .collect();
        let first: Vec<_> = admins
            .iter()
            .filter(|user| user.must_change_password)
            .collect();
        let mut findings = Vec::new();
        findings.push(if first.is_empty() {
            Finding::new("first_password", Group::Setup, Status::Ok)
        } else {
            Finding::new("first_password", Group::Setup, Status::Warn).about(names(first))
        });
        findings.push(if unprotected.is_empty() {
            Finding::new("second_factor", Group::Setup, Status::Ok)
        } else {
            Finding::new("second_factor", Group::Setup, Status::Warn).about(names(unprotected))
        });
        Ok(findings)
    }

    fn check_backups(&self) -> CoreResult<Vec<Finding>> {
        let protection = self.protection(self.store.list_workloads()?)?;
        let total = protection.total();
        let mut findings = Vec::new();
        let plan = if self.has_backup_plan()? {
            Status::Ok
        } else if total == 0 {
            Status::Hint
        } else {
            Status::Warn
        };
        findings.push(Finding::new("backup_plan", Group::Setup, plan));
        if total == 0 {
            return Ok(findings);
        }
        let unprotected = protection.with_gap(Gap::NoBackup);
        findings.push(if unprotected == 0 {
            Finding::new("backup_coverage", Group::Health, Status::Ok)
        } else {
            Finding::new("backup_coverage", Group::Health, Status::Fail).with(unprotected)
        });
        // The rest is about the backups that exist.
        if unprotected == total {
            return Ok(findings);
        }
        let here = protection.with_gap(Gap::NoOffsite);
        findings.push(if here == 0 {
            Finding::new("backup_elsewhere", Group::Setup, Status::Ok)
        } else {
            Finding::new("backup_elsewhere", Group::Setup, Status::Warn).with(here)
        });
        let failed = protection.with_gap(Gap::LastFailed) + protection.with_gap(Gap::Stale);
        findings.push(if failed == 0 {
            Finding::new("backup_recent", Group::Health, Status::Ok)
        } else {
            Finding::new("backup_recent", Group::Health, Status::Warn).with(failed)
        });
        Ok(findings)
    }

    /// Updates of the operating system, as far as the host can count them.
    async fn check_system_updates(&self) -> Option<Finding> {
        let never = crate::handlers::sysupdate::Fetch::Never;
        // What cannot be counted now is told as it was.
        let _ = self.look_for_system_updates(never).await;
        let look = self.runtime.system_look();
        let updates = look.found()?;
        let finding = |status| Finding::new("system_updates", Group::Health, status);
        Some(match (updates.pending, updates.security) {
            (0, _) => finding(Status::Ok),
            (pending, 0) => finding(Status::Hint).with(pending),
            // Some of them close security holes.
            (pending, _) => finding(Status::Warn).with(pending),
        })
    }

    async fn check_space(&self) -> CoreResult<Vec<Finding>> {
        let mut findings = Vec::new();
        let pools = self.hypervisor.storage_pools().await?;
        // A pool that was not there at the start is not among those of the hypervisor.
        for missing in self.runtime.missing_pools() {
            if pools.iter().all(|pool| pool.name != missing) {
                let offline = Finding::new("storage_online", Group::Health, Status::Fail);
                findings.push(offline.about(missing));
            }
        }
        for pool in pools {
            if !pool.online {
                let offline = Finding::new("storage_online", Group::Health, Status::Fail);
                findings.push(offline.about(&pool.name));
                continue;
            }
            if pool.total_bytes == 0 {
                continue;
            }
            let used = u128::from(pool.used_bytes()) * 100 / u128::from(pool.total_bytes);
            let used = u64::try_from(used).unwrap_or(100);
            let status = match used {
                used if used >= VERY_FULL_PCT => Status::Fail,
                used if used >= FULL_PCT => Status::Warn,
                _ => Status::Ok,
            };
            findings.push(
                Finding::new("storage_space", Group::Health, status)
                    .about(&pool.name)
                    .with(used),
            );
        }
        Ok(findings)
    }

    fn check_settings(&self) -> CoreResult<Vec<Finding>> {
        let mut findings = Vec::new();
        let mail = self.store.record::<MailSettings>(crate::mail::KEY)?;
        let mail = if mail.is_some() {
            Status::Ok
        } else {
            Status::Warn
        };
        findings.push(Finding::new("mail", Group::Setup, mail));
        let ups = if self.has_ups()? {
            Status::Ok
        } else {
            Status::Hint
        };
        findings.push(Finding::new("ups", Group::Setup, ups));
        if let Some(access) = self.web_access {
            let status = match access {
                WebAccess::Lan => Status::Hint,
                WebAccess::Vpn | WebAccess::Off => Status::Ok,
            };
            let finding = Finding::new("web_access", Group::Setup, status);
            findings.push(finding.with(access.name()));
        }
        if let Some(updates) = &self.updates {
            findings.push(match updates.newer() {
                Some(version) => Finding::new("update", Group::Health, Status::Hint).with(version),
                None => Finding::new("update", Group::Health, Status::Ok),
            });
        }
        Ok(findings)
    }

    /// Looks at everything on this host that its owner should know about.
    pub(crate) async fn checkup(&self) -> CoreResult<Checkup> {
        let mut findings = Vec::new();
        // A witness is not meant to run anything.
        if !self.witness {
            let runs_vms = self.hypervisor.capabilities().runs_vms;
            let virtualization = if runs_vms { Status::Ok } else { Status::Fail };
            findings.push(Finding::new(
                "virtualization",
                Group::Health,
                virtualization,
            ));
        }
        if let Some(host) = &self.host {
            // A host that cannot answer one question may answer the others.
            if let Ok(pools) = host.disk_pools().await {
                findings.extend(check_pools(&pools, Utc::now().timestamp()));
            }
            if let Ok(health) = host.health().await {
                findings.extend(check_disks(&health));
            }
        }
        findings.extend(self.check_system_updates().await);
        findings.extend(self.check_space().await?);
        findings.extend(self.check_backups()?);
        findings.extend(self.check_accounts()?);
        findings.extend(self.check_settings()?);
        findings.sort_by_key(|finding| std::cmp::Reverse(finding.status));
        let setup = || findings.iter().filter(|one| one.group == Group::Setup);
        Ok(Checkup {
            node: self.node.clone(),
            score: score(&findings),
            setup_done: setup().filter(|one| one.status <= Status::Hint).count(),
            setup_total: setup().count(),
            findings,
        })
    }
}

pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Checkup>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.checkup().await?))
}

#[cfg(test)]
mod tests {
    use whiter_host::{PoolDisk, PoolGroup, PoolScan, ScanKind};

    use super::*;

    fn pool(layout: &str, system: bool) -> DiskPool {
        let disk = PoolDisk {
            device: "/dev/sda2".to_owned(),
            state: "ONLINE".to_owned(),
            read_errors: 0,
            write_errors: 0,
            checksum_errors: 0,
            note: String::new(),
            model: String::new(),
            size_bytes: 0,
        };
        DiskPool {
            name: "rpool".to_owned(),
            state: "ONLINE".to_owned(),
            problem: String::new(),
            size_bytes: 100,
            used_bytes: 10,
            groups: vec![PoolGroup {
                name: layout.to_owned(),
                layout: layout.to_owned(),
                role: "data".to_owned(),
                state: "ONLINE".to_owned(),
                disks: vec![disk],
            }],
            scan: None,
            data_errors: false,
            system,
            monthly_check: true,
        }
    }

    fn status_of(findings: &[Finding], name: &str) -> Option<Status> {
        let found = findings.iter().find(|finding| finding.name == name);
        found.map(|finding| finding.status)
    }

    #[test]
    fn a_system_pool_on_one_disk_is_a_warning() {
        let findings = check_pools(&[pool("disk", true)], 0);
        assert_eq!(status_of(&findings, "pool_state"), Some(Status::Ok));
        assert_eq!(status_of(&findings, "pool_redundancy"), Some(Status::Warn));
        let findings = check_pools(&[pool("mirror", true)], 0);
        assert_eq!(status_of(&findings, "pool_redundancy"), Some(Status::Ok));
        let findings = check_pools(&[pool("disk", false)], 0);
        assert_eq!(status_of(&findings, "pool_redundancy"), Some(Status::Hint));
    }

    #[test]
    fn a_pool_that_was_not_read_for_long_is_a_warning() {
        let mut one = pool("mirror", false);
        let day = 86_400;
        one.scan = Some(PoolScan {
            kind: ScanKind::Scrub,
            running: false,
            percent: None,
            errors: Some(0),
            finished: Some(0),
        });
        let findings = check_pools(std::slice::from_ref(&one), 10 * day);
        assert_eq!(status_of(&findings, "pool_checked"), Some(Status::Ok));
        let findings = check_pools(std::slice::from_ref(&one), 100 * day);
        assert_eq!(status_of(&findings, "pool_checked"), Some(Status::Warn));
        one.state = "DEGRADED".to_owned();
        let findings = check_pools(&[one], 100 * day);
        assert_eq!(status_of(&findings, "pool_state"), Some(Status::Fail));
    }

    #[test]
    fn the_score_falls_with_what_is_wrong() {
        let ok = Finding::new("a", Group::Health, Status::Ok);
        let warn = Finding::new("b", Group::Health, Status::Warn);
        let fail = Finding::new("c", Group::Health, Status::Fail);
        assert_eq!(score(std::slice::from_ref(&ok)), 100);
        assert_eq!(score(&[ok, warn.clone(), fail.clone()]), 60);
        let many = vec![fail; 10];
        assert_eq!(score(&many), 0);
        assert_eq!(score(&[warn]), 90);
    }
}
