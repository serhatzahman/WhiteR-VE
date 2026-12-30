//! How well each workload is protected against losing its data, measured against the old rule of
//! three copies on two kinds of storage with one of them somewhere else.
//!
//! Only what happens regularly counts: backup plans and copies to other sites. A backup that
//! someone made once by hand protects nothing next month.

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use whiter_core::{CoreResult, Workload, WorkloadKind};

use super::BackupRepository;
use crate::AppState;
use crate::auth::AuthContext;
use crate::error::ApiError;

/// A backup that is older says little about the workload of today.
const STALE_DAYS: i64 = 8;

/// Where a copy is, seen from the workload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Place {
    /// A directory of the host that runs the workload. It is lost with the host.
    SameHost,
    /// A directory of another host, or one that all hosts see, such as a file server.
    OtherHost,
    /// A disk that is only connected at times.
    Removable,
    /// S3, an SSH server, or another place far away.
    Remote,
    /// Another site that receives copies of the disks.
    Site,
}

impl Place {
    fn is_elsewhere(self) -> bool {
        matches!(self, Self::Removable | Self::Remote | Self::Site)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Level {
    None,
    Weak,
    Fair,
    Good,
}

impl Level {
    fn points(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Weak => 40,
            Self::Fair => 70,
            Self::Good => 100,
        }
    }
}

/// What is missing for better protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Gap {
    NoBackup,
    /// The last backup that worked is old.
    Stale,
    /// The last attempt has failed.
    LastFailed,
    /// Every copy is on the host of the workload.
    SameHost,
    /// There is only one copy besides the workload itself.
    SingleCopy,
    /// No copy is outside the building.
    NoOffsite,
    /// Nothing keeps the copies from being deleted or changed.
    NotLocked,
    /// Nobody has tried whether a backup starts.
    NotTested,
}

/// One copy of a workload that is renewed regularly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Copy {
    /// Name of the repository, or of the site.
    pub(crate) at: String,
    pub(crate) place: Place,
    /// Name of the plan, unless it is a copy at another site.
    pub(crate) plan: Option<String>,
    pub(crate) made_utc: DateTime<Utc>,
    /// Whether it can be neither deleted nor changed for some time.
    pub(crate) locked: bool,
}

/// What is known about the regular backups of one workload.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Known {
    pub(crate) copies: Vec<Copy>,
    pub(crate) has_failed: bool,
    pub(crate) is_tested: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct Protected {
    vmid: u32,
    name: String,
    project_id: String,
    kind: WorkloadKind,
    level: Level,
    gaps: Vec<Gap>,
    copies: Vec<Copy>,
    /// When the newest copy was made.
    last_utc: Option<DateTime<Utc>>,
    tested: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct Protection {
    /// From 0 to 100, over all workloads.
    score: u32,
    none: usize,
    weak: usize,
    fair: usize,
    good: usize,
    workloads: Vec<Protected>,
}

impl Protection {
    pub(crate) fn total(&self) -> usize {
        self.workloads.len()
    }

    /// How many workloads lack something.
    pub(crate) fn with_gap(&self, gap: Gap) -> usize {
        let has = |one: &&Protected| one.gaps.contains(&gap);
        self.workloads.iter().filter(has).count()
    }
}

/// Says how well a workload is protected and what is missing.
pub(crate) fn judge(known: &Known, now: DateTime<Utc>) -> (Level, Vec<Gap>) {
    let newest = known.copies.iter().map(|copy| copy.made_utc).max();
    let Some(newest) = newest else {
        return (Level::None, vec![Gap::NoBackup]);
    };
    let mut gaps = Vec::new();
    if newest + Duration::days(STALE_DAYS) < now {
        gaps.push(Gap::Stale);
    }
    if known.has_failed {
        gaps.push(Gap::LastFailed);
    }
    let mut places: Vec<&str> = known.copies.iter().map(|copy| copy.at.as_str()).collect();
    places.sort_unstable();
    places.dedup();
    let is_away = known
        .copies
        .iter()
        .any(|copy| copy.place != Place::SameHost);
    let is_elsewhere = known.copies.iter().any(|copy| copy.place.is_elsewhere());
    if !is_away {
        gaps.push(Gap::SameHost);
    }
    if places.len() < 2 {
        gaps.push(Gap::SingleCopy);
    }
    if !is_elsewhere {
        gaps.push(Gap::NoOffsite);
    }
    if !known.copies.iter().any(|copy| copy.locked) {
        gaps.push(Gap::NotLocked);
    }
    if !known.is_tested {
        gaps.push(Gap::NotTested);
    }
    let level = if !is_away || gaps.contains(&Gap::Stale) {
        Level::Weak
    } else if places.len() >= 2 && is_elsewhere && !known.has_failed {
        Level::Good
    } else {
        Level::Fair
    };
    (level, gaps)
}

impl BackupRepository {
    /// Where the repository is, seen from a workload on `node`.
    pub(super) fn place_from(&self, node: &str) -> Place {
        if self.remote.is_some() {
            Place::Remote
        } else if self.removable.is_some() {
            Place::Removable
        } else if self.node.as_deref() == Some(node) {
            Place::SameHost
        } else {
            Place::OtherHost
        }
    }

    pub(super) fn is_locked(&self) -> bool {
        self.immutable || self.protect_days > 0
    }
}

impl AppState {
    fn known_protection(&self, workload: &Workload) -> CoreResult<Known> {
        let mut known = self.planned_backups(workload)?;
        if let Some((site, made_utc)) = self.replicated_to(workload.id)? {
            known.copies.push(Copy {
                at: site,
                place: Place::Site,
                plan: None,
                made_utc,
                locked: false,
            });
        }
        Ok(known)
    }

    pub(crate) fn protection(&self, mut workloads: Vec<Workload>) -> CoreResult<Protection> {
        let now = Utc::now();
        workloads.retain(|workload| !workload.vm.as_ref().is_some_and(|vm| vm.template));
        self.without_deleted(&mut workloads)?;
        let mut list = Vec::new();
        for workload in workloads {
            let known = self.known_protection(&workload)?;
            let (level, gaps) = judge(&known, now);
            list.push(Protected {
                vmid: workload.vmid,
                name: workload.name,
                project_id: workload.project_id,
                kind: workload.kind,
                level,
                gaps,
                last_utc: known.copies.iter().map(|copy| copy.made_utc).max(),
                tested: known.is_tested,
                copies: known.copies,
            });
        }
        list.sort_by_key(|one| (one.level, one.vmid));
        let count = |level: Level| list.iter().filter(|one| one.level == level).count();
        let points: u32 = list.iter().map(|one| one.level.points()).sum();
        let score = u32::try_from(list.len())
            .ok()
            .filter(|count| *count > 0)
            .map_or(0, |count| points / count);
        Ok(Protection {
            score,
            none: count(Level::None),
            weak: count(Level::Weak),
            fair: count(Level::Fair),
            good: count(Level::Good),
            workloads: list,
        })
    }
}

pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Protection>, ApiError> {
    let mut workloads = state.store.list_workloads()?;
    workloads.retain(|workload| auth.can_access_project(&workload.project_id));
    Ok(Json(state.protection(workloads)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(at: &str, place: Place, days_ago: i64, now: DateTime<Utc>) -> Copy {
        Copy {
            at: at.to_owned(),
            place,
            plan: Some("nightly".to_owned()),
            made_utc: now - Duration::days(days_ago),
            locked: false,
        }
    }

    #[test]
    fn a_workload_without_backups_is_not_protected() {
        let (level, gaps) = judge(&Known::default(), Utc::now());
        assert_eq!(level, Level::None);
        assert_eq!(gaps, vec![Gap::NoBackup]);
    }

    #[test]
    fn a_backup_on_the_same_host_is_weak() {
        let now = Utc::now();
        let known = Known {
            copies: vec![copy("local", Place::SameHost, 0, now)],
            ..Known::default()
        };
        let (level, gaps) = judge(&known, now);
        assert_eq!(level, Level::Weak);
        assert!(gaps.contains(&Gap::SameHost));
        assert!(gaps.contains(&Gap::NoOffsite));
    }

    #[test]
    fn two_places_with_one_elsewhere_are_good() {
        let now = Utc::now();
        let mut far = copy("cloud", Place::Remote, 1, now);
        far.locked = true;
        let known = Known {
            copies: vec![copy("nas", Place::OtherHost, 0, now), far],
            has_failed: false,
            is_tested: true,
        };
        let (level, gaps) = judge(&known, now);
        assert_eq!(level, Level::Good);
        assert!(gaps.is_empty());
    }

    #[test]
    fn one_copy_elsewhere_is_fair_and_old_copies_are_weak() {
        let now = Utc::now();
        let mut known = Known {
            copies: vec![copy("cloud", Place::Remote, 1, now)],
            ..Known::default()
        };
        let (level, gaps) = judge(&known, now);
        assert_eq!(level, Level::Fair);
        assert!(gaps.contains(&Gap::SingleCopy));
        known.copies = vec![copy("cloud", Place::Remote, 30, now)];
        let (level, gaps) = judge(&known, now);
        assert_eq!(level, Level::Weak);
        assert!(gaps.contains(&Gap::Stale));
    }
}
