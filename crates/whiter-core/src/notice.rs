//! What people should hear about even if they are not looking.
//!
//! Every host appends to the same feed, whose numbers only grow. A client remembers the last
//! number it has seen, and asks for what came after it.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{AlertMetric, CoreResult, Record, Records};

/// Older ones are forgotten.
const MAX_NOTICES: usize = 200;
const MAX_TEXT_CHARS: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Something is well again.
    Good,
    Warning,
    Critical,
}

/// What has happened, in parts, so that every client can say it in the language of its user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NoticeKind {
    /// A measurement has been above the threshold of a rule for long enough.
    Alert {
        node: String,
        metric: AlertMetric,
        value: f32,
        threshold: f32,
    },
    AlertOver {
        node: String,
        metric: AlertMetric,
        value: f32,
    },
    HostLost {
        node: String,
    },
    HostBack {
        node: String,
    },
    DiskFailing {
        node: String,
        device: String,
        model: String,
    },
    StorageLost {
        node: String,
        pool: String,
    },
    StorageBack {
        node: String,
        pool: String,
    },
    /// It will be full in so many days if it goes on like this.
    StorageFilling {
        node: String,
        pool: String,
        days: u32,
    },
    /// A host lives on its battery.
    PowerLost {
        node: String,
        charge_pct: Option<u8>,
    },
    PowerBack {
        node: String,
    },
    /// Its battery is almost empty, so it has stopped its workloads and switches itself off.
    PoweringOff {
        node: String,
        charge_pct: Option<u8>,
    },
    /// There is a new version of the server.
    UpdateAvailable {
        version: String,
    },
    /// There are newer images for the services of a stack.
    AppUpdate {
        vmid: u32,
        name: String,
    },
    /// It did not run after an update, so it is again as it was before.
    UpdateUndone {
        vmid: u32,
        name: String,
        reason: String,
    },
    /// It should run, but it does not.
    WorkloadDown {
        vmid: u32,
        name: String,
    },
    /// A planned backup of a workload, or of the settings of a host.
    BackupFailed {
        name: String,
        plan: String,
        reason: String,
    },
    /// The backup exists, but not in the second repository.
    CopyFailed {
        name: String,
        plan: String,
        reason: String,
    },
    /// The backup did not start in its test.
    TestFailed {
        name: String,
        plan: String,
        reason: String,
    },
    ApprovalWaiting {
        /// Its number is not called `id`, because that is the number of the notice.
        ticket: uuid::Uuid,
        requested_by: String,
        action: String,
        /// With names instead of ids. The ticket has the exact one.
        target: String,
        expires_utc: String,
    },
    /// Anything else that the cluster cannot solve without a person.
    Attention {
        problem: String,
    },
    /// Of a newer server.
    #[serde(other)]
    Unknown,
}

impl NoticeKind {
    pub fn severity(&self) -> Severity {
        match self {
            Self::AlertOver { .. }
            | Self::HostBack { .. }
            | Self::StorageBack { .. }
            | Self::PowerBack { .. }
            | Self::AppUpdate { .. }
            | Self::UpdateAvailable { .. } => Severity::Good,
            Self::HostLost { .. }
            | Self::DiskFailing { .. }
            | Self::StorageLost { .. }
            | Self::PoweringOff { .. } => Severity::Critical,
            _ => Severity::Warning,
        }
    }

    /// Nobody has to be told about what they have asked for themselves.
    pub fn is_from(&self, username: &str) -> bool {
        matches!(self, Self::ApprovalWaiting { requested_by, .. } if requested_by == username)
    }
}

fn unit(metric: AlertMetric) -> (&'static str, &'static str) {
    match metric {
        AlertMetric::CpuPct => ("CPU usage", "%"),
        AlertMetric::ZfsCapacityPct => ("storage usage", "%"),
        AlertMetric::NvmeTempC => ("disk temperature", " C"),
    }
}

impl fmt::Display for NoticeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Alert {
                node,
                metric,
                value,
                threshold,
            } => {
                let (name, unit) = unit(*metric);
                write!(
                    f,
                    "{node}: {name} is {value:.0}{unit}, the limit is {threshold:.0}{unit}"
                )
            }
            Self::AlertOver {
                node,
                metric,
                value,
            } => {
                let (name, unit) = unit(*metric);
                write!(f, "{node}: {name} is normal again, {value:.0}{unit}")
            }
            Self::HostLost { node } => write!(f, "host {node} does not answer any more"),
            Self::HostBack { node } => write!(f, "host {node} answers again"),
            Self::DiskFailing {
                node,
                device,
                model,
            } => write!(
                f,
                "{node}: disk {device} ({model}) reports that it is failing"
            ),
            Self::StorageLost { node, pool } => {
                write!(f, "{node}: storage pool {pool} is not available")
            }
            Self::StorageBack { node, pool } => {
                write!(f, "{node}: storage pool {pool} is available again")
            }
            Self::StorageFilling { node, pool, days } => {
                write!(f, "{node}: storage pool {pool} will be full in {days} days")
            }
            Self::PowerLost { node, charge_pct } => {
                write!(f, "host {node} runs on its battery")?;
                charge_pct.map_or(Ok(()), |charge| write!(f, ", {charge}% left"))
            }
            Self::PowerBack { node } => write!(f, "host {node} has power again"),
            Self::PoweringOff { node, charge_pct } => {
                write!(f, "host {node} switches itself off")?;
                charge_pct.map_or(Ok(()), |charge| {
                    write!(f, ", its battery has {charge}% left")
                })
            }
            Self::UpdateAvailable { version } => write!(f, "version {version} is available"),
            Self::AppUpdate { vmid, name } => {
                write!(f, "there is an update for {name} ({vmid})")
            }
            Self::UpdateUndone { vmid, name, reason } => write!(
                f,
                "{name} ({vmid}) did not run after its update and is as before again: {reason}"
            ),
            Self::WorkloadDown { vmid, name } => {
                write!(f, "{name} ({vmid}) should run, but has stopped")
            }
            Self::BackupFailed { name, plan, reason } => {
                write!(f, "backup of {name} by plan {plan} has failed: {reason}")
            }
            Self::CopyFailed { name, plan, reason } => write!(
                f,
                "backup of {name} by plan {plan} was not copied to the second repository: {reason}"
            ),
            Self::TestFailed { name, plan, reason } => write!(
                f,
                "backup of {name} by plan {plan} did not pass its test: {reason}"
            ),
            Self::ApprovalWaiting {
                requested_by,
                action,
                target,
                ..
            } => write!(
                f,
                "{requested_by} waits for an approval: {action} of {target}"
            ),
            Self::Attention { problem } => f.write_str(problem),
            Self::Unknown => f.write_str("something that only a newer client understands"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notice {
    pub id: u64,
    pub time_utc: String,
    pub severity: Severity,
    /// `*` if it concerns everyone.
    pub project_id: String,
    #[serde(flatten)]
    pub what: NoticeKind,
}

/// All of them are one record, so that two hosts never use the same number.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NoticeFeed {
    /// Number of the latest one.
    pub last: u64,
    /// The oldest one first.
    pub notices: Vec<Notice>,
    /// Conditions that go on, so that nobody hears about them twice.
    #[serde(default)]
    pub ongoing: BTreeSet<String>,
}

impl Record for NoticeFeed {
    const KIND: &'static str = "notice_feed";

    fn key(&self) -> String {
        "all".to_owned()
    }
}

fn shorten(text: &str) -> String {
    let mut chars = text.chars();
    let mut short: String = chars.by_ref().take(MAX_TEXT_CHARS).collect();
    if chars.next().is_some() {
        short.push_str("...");
    }
    short
}

impl NoticeFeed {
    pub fn load(store: &(impl Records + ?Sized)) -> CoreResult<Self> {
        Ok(store.record("all")?.unwrap_or_default())
    }

    /// Those that came after `id`.
    pub fn after(&self, id: u64) -> impl Iterator<Item = &Notice> {
        self.notices.iter().filter(move |notice| notice.id > id)
    }

    fn add(&mut self, project_id: &str, what: &NoticeKind) {
        self.last += 1;
        let mut what = what.clone();
        if let NoticeKind::BackupFailed { reason: text, .. }
        | NoticeKind::CopyFailed { reason: text, .. }
        | NoticeKind::TestFailed { reason: text, .. }
        | NoticeKind::Attention { problem: text } = &mut what
        {
            *text = shorten(text);
        }
        self.notices.push(Notice {
            id: self.last,
            time_utc: chrono::Utc::now().to_rfc3339(),
            severity: what.severity(),
            project_id: project_id.to_owned(),
            what,
        });
        let excess = self.notices.len().saturating_sub(MAX_NOTICES);
        self.notices.drain(..excess);
    }

    /// Adds a notice.
    pub fn note(
        store: &(impl Records + ?Sized),
        project_id: &str,
        what: &NoticeKind,
    ) -> CoreResult<()> {
        store
            .upsert_record(Self::default(), |feed: &mut Self| {
                feed.add(project_id, what);
                Ok(())
            })
            .map(|_| ())
    }

    /// Notes that a condition has begun. Returns whether that is new.
    pub fn begin(
        store: &(impl Records + ?Sized),
        condition: &str,
        project_id: &str,
        what: &NoticeKind,
    ) -> CoreResult<bool> {
        // Looked at again and again, but it hardly ever changes.
        if Self::load(store)?.ongoing.contains(condition) {
            return Ok(false);
        }
        let is_new = std::cell::Cell::new(false);
        store.upsert_record(Self::default(), |feed: &mut Self| {
            is_new.set(feed.ongoing.insert(condition.to_owned()));
            if is_new.get() {
                feed.add(project_id, what);
            }
            Ok(())
        })?;
        Ok(is_new.get())
    }

    /// Notes that a condition is over, with a notice if there is something to say about it.
    /// Returns whether it was going on.
    pub fn end(
        store: &(impl Records + ?Sized),
        condition: &str,
        project_id: &str,
        what: Option<&NoticeKind>,
    ) -> CoreResult<bool> {
        if !Self::load(store)?.ongoing.contains(condition) {
            return Ok(false);
        }
        let has_ended = std::cell::Cell::new(false);
        store.upsert_record(Self::default(), |feed: &mut Self| {
            has_ended.set(feed.ongoing.remove(condition));
            if has_ended.get()
                && let Some(what) = what
            {
                feed.add(project_id, what);
            }
            Ok(())
        })?;
        Ok(has_ended.get())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RedbStateStore, VaultArgon2Params, VaultCipher};

    fn store() -> CoreResult<RedbStateStore> {
        let params = VaultArgon2Params::fast_for_tests();
        RedbStateStore::in_memory(VaultCipher::with_params("test-passphrase", params)?)
    }

    fn lost() -> NoticeKind {
        NoticeKind::HostLost {
            node: "pve-02".to_owned(),
        }
    }

    #[test]
    fn a_condition_is_told_once_until_it_ends() -> CoreResult<()> {
        let store = store()?;
        let back = NoticeKind::HostBack {
            node: "pve-02".to_owned(),
        };
        assert!(!NoticeFeed::end(&store, "host/pve-02", "*", Some(&back))?);
        assert!(NoticeFeed::begin(&store, "host/pve-02", "*", &lost())?);
        assert!(!NoticeFeed::begin(&store, "host/pve-02", "*", &lost())?);
        assert!(NoticeFeed::end(&store, "host/pve-02", "*", Some(&back))?);
        assert!(NoticeFeed::begin(&store, "host/pve-02", "*", &lost())?);
        let feed = NoticeFeed::load(&store)?;
        let ids: Vec<u64> = feed.after(1).map(|notice| notice.id).collect();
        assert_eq!((feed.last, ids), (3, vec![2, 3]));
        assert_eq!(feed.notices[1].severity, Severity::Good);
        Ok(())
    }

    #[test]
    fn old_notices_are_forgotten_but_numbers_go_on() -> CoreResult<()> {
        let store = store()?;
        let long = NoticeKind::Attention {
            problem: "x".repeat(5000),
        };
        for _ in 0..MAX_NOTICES + 5 {
            NoticeFeed::note(&store, "*", &long)?;
        }
        let feed = NoticeFeed::load(&store)?;
        assert_eq!(feed.notices.len(), MAX_NOTICES);
        assert_eq!(feed.last, (MAX_NOTICES + 5) as u64);
        assert!(feed.notices[0].what.to_string().len() < 500);
        Ok(())
    }

    #[test]
    fn notices_of_newer_servers_are_no_obstacle() -> Result<(), serde_json::Error> {
        let json = r#"{"id":1,"time_utc":"t","severity":"warning","project_id":"*",
            "kind":"aliens_have_landed","where":"garden"}"#;
        let notice: Notice = serde_json::from_str(json)?;
        assert_eq!(notice.what, NoticeKind::Unknown);
        let known = Notice {
            what: lost(),
            ..notice
        };
        let text = serde_json::to_string(&known)?;
        assert!(text.contains(r#""kind":"host_lost","node":"pve-02""#));
        assert_eq!(serde_json::from_str::<Notice>(&text)?, known);
        let waiting = Notice {
            what: NoticeKind::ApprovalWaiting {
                ticket: uuid::Uuid::new_v4(),
                requested_by: "olga".to_owned(),
                action: "workload.stop".to_owned(),
                target: "workload:1".to_owned(),
                expires_utc: "t".to_owned(),
            },
            ..known
        };
        let text = serde_json::to_string(&waiting)?;
        assert_eq!(serde_json::from_str::<Notice>(&text)?, waiting);
        Ok(())
    }
}
