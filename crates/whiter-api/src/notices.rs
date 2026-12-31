//! Finds out what people should hear about, and tells them.
//!
//! Phones ask again and again, and wait for the answer. That works without the push services of
//! others, through every tunnel, and with a token that can do nothing else.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::warn;
use uuid::Uuid;
use whiter_core::{
    CoreResult, NodeMetricsSample, Notice, NoticeFeed, NoticeKind, Records, StoragePoolStatus,
    Workload, evaluate_alert_rules,
};
use whiter_ha::WorkloadPolicy;
use whiter_host::HostHealth;

use crate::AppState;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::telemetry::TelemetryEvent;

const MAX_WAIT: Duration = Duration::from_secs(300);
/// How a storage pool that is missing is named among the problems of a host.
const MISSING_POOL: &str = "pool-";
/// Everything looks strange while a host starts.
const SETTLING: Duration = Duration::from_secs(180);

pub(crate) struct NoticeRuntime {
    /// Number of the last one that the clients of this host were told about.
    announced: Mutex<Option<u64>>,
    changed: watch::Sender<u64>,
    /// Since when a measurement has been on one side of the threshold of a rule.
    sides: Mutex<HashMap<Uuid, (bool, Instant)>>,
}

impl Default for NoticeRuntime {
    fn default() -> Self {
        Self {
            announced: Mutex::default(),
            changed: watch::Sender::new(0),
            sides: Mutex::default(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // No critical section leaves the data half-updated, so poisoning carries no meaning.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl NoticeRuntime {
    /// How long it has been like that.
    fn held(&self, rule: Uuid, is_above: bool, now: Instant) -> Duration {
        let mut sides = lock(&self.sides);
        let side = sides.entry(rule).or_insert((is_above, now));
        if side.0 != is_above {
            *side = (is_above, now);
        }
        now.saturating_duration_since(side.1)
    }
}

fn log(what: &str, result: CoreResult<()>) {
    if let Err(err) = result {
        warn!(what, error = %err, "people could not be told about something");
    }
}

impl AppState {
    fn notices(&self) -> &NoticeRuntime {
        &self.runtime.notices
    }

    /// Tells the clients of this host about everything that is new, also from other hosts.
    pub(crate) fn announce_notices(&self) -> CoreResult<()> {
        let feed = NoticeFeed::load(&*self.store)?;
        let mut announced = lock(&self.notices().announced);
        let from = announced.replace(feed.last).unwrap_or(feed.last);
        for notice in feed.after(from) {
            // Fails only if nobody listens.
            let _ = self.telemetry_tx.send(TelemetryEvent::NoticeAdded {
                notice: notice.clone(),
            });
        }
        self.notices().changed.send_replace(feed.last);
        Ok(())
    }

    /// Changes the feed, and delivers what was added.
    fn tell(
        &self,
        what: &NoticeKind,
        change: impl FnOnce(&dyn whiter_core::StateStore) -> CoreResult<bool>,
    ) -> CoreResult<bool> {
        if lock(&self.notices().announced).is_none() {
            // Whatever comes from now on is new.
            self.announce_notices()?;
        }
        let is_new = change(&*self.store)?;
        if is_new {
            // Only by the host that has noticed it, so that nobody gets it several times.
            self.webhooks.dispatch(&self.cluster_name, what);
            log("mail", self.mail(what));
            self.forward_notice(what);
            self.announce_notices()?;
        }
        Ok(is_new)
    }

    /// Tells people something. A failure is only logged, because the event itself has happened.
    pub(crate) fn note(&self, project_id: &str, what: &NoticeKind) {
        let told = self.tell(what, |store| {
            NoticeFeed::note(store, project_id, what).map(|()| true)
        });
        log("a notice", told.map(|_| ()));
    }

    pub(crate) fn begin_condition(
        &self,
        condition: &str,
        project_id: &str,
        what: &NoticeKind,
    ) -> CoreResult<bool> {
        self.tell(what, |store| {
            NoticeFeed::begin(store, condition, project_id, what)
        })
    }

    pub(crate) fn end_condition(
        &self,
        condition: &str,
        project_id: &str,
        what: Option<&NoticeKind>,
    ) -> CoreResult<()> {
        match what {
            Some(what) => self
                .tell(what, |store| {
                    NoticeFeed::end(store, condition, project_id, Some(what))
                })
                .map(|_| ()),
            None => NoticeFeed::end(&*self.store, condition, project_id, None).map(|_| ()),
        }
    }

    /// Ends the conditions of this kind that nobody looks at any more.
    fn forget_conditions(&self, prefix: &str, is_known: impl Fn(&str) -> bool) -> CoreResult<()> {
        let feed = NoticeFeed::load(&*self.store)?;
        let known = feed.ongoing.iter();
        let ours = known.filter_map(|condition| Some((condition, condition.strip_prefix(prefix)?)));
        for (condition, _) in ours.filter(|(_, rest)| !is_known(rest)) {
            self.end_condition(condition, "*", None)?;
        }
        Ok(())
    }

    /// Compares the load of this host with the rules. Each one is only told about after it has
    /// been exceeded for as long as it says, and then once until the load has been normal for as
    /// long. Call this regularly.
    pub fn check_alerts(&self, sample: &NodeMetricsSample, now: Instant) -> CoreResult<()> {
        let mut rules = self.store.list_alert_rules(None)?;
        rules.retain(|rule| rule.enabled);
        let events = evaluate_alert_rules(&rules, sample);
        let node = &sample.node_name;
        let prefix = format!("alert/{node}/");
        for rule in &rules {
            let event = events.iter().find(|event| event.rule_id == rule.id);
            let held = self.notices().held(rule.id, event.is_some(), now);
            if held < Duration::from_secs(u64::from(rule.duration_secs)) {
                continue;
            }
            let condition = format!("{prefix}{}", rule.id);
            let (metric, value) = (rule.metric, sample.value(rule.metric));
            let Some(event) = event else {
                let node = node.clone();
                let over = NoticeKind::AlertOver {
                    node,
                    metric,
                    value,
                };
                self.end_condition(&condition, &rule.project_id, Some(&over))?;
                continue;
            };
            let alert = NoticeKind::Alert {
                node: node.clone(),
                metric,
                value,
                threshold: rule.threshold,
            };
            if self.begin_condition(&condition, &rule.project_id, &alert)? {
                let event = event.clone();
                let _ = self
                    .telemetry_tx
                    .send(TelemetryEvent::AlertTriggered { event });
            }
        }
        let is_rule = |id: &str| rules.iter().any(|rule| rule.id.to_string() == id);
        lock(&self.notices().sides).retain(|id, _| rules.iter().any(|rule| rule.id == *id));
        self.forget_conditions(&prefix, is_rule)
    }

    /// Call this whenever the disks were asked how they are.
    pub fn check_disks(&self, health: &HostHealth) -> CoreResult<()> {
        let prefix = format!("disk/{}/", self.node);
        let failing: Vec<_> = health.disks.iter().filter(|disk| disk.failing).collect();
        for disk in &failing {
            let what = NoticeKind::DiskFailing {
                node: self.node.clone(),
                device: disk.device.clone(),
                model: disk.model.clone(),
            };
            self.begin_condition(&format!("{prefix}{}", disk.device), "*", &what)?;
        }
        self.forget_conditions(&prefix, |device| {
            failing.iter().any(|disk| disk.device == device)
        })
    }

    /// Call this regularly with the pools of this host.
    pub fn check_pools(&self, pools: &[StoragePoolStatus]) -> CoreResult<()> {
        if self.runtime.started.elapsed() < SETTLING {
            return Ok(());
        }
        for pool in pools {
            let condition = format!("storage/{}/{}", self.node, pool.name);
            let (node, name) = (self.node.clone(), pool.name.clone());
            if pool.online {
                let back = NoticeKind::StorageBack { node, pool: name };
                self.end_condition(&condition, "*", Some(&back))?;
            } else {
                let lost = NoticeKind::StorageLost { node, pool: name };
                self.begin_condition(&condition, "*", &lost)?;
            }
        }
        Ok(())
    }

    /// Tells people in time about pools that will be full, and again only after there was enough
    /// room for a while.
    pub(crate) fn check_forecasts(&self, pools: &[StoragePoolStatus]) -> CoreResult<()> {
        const SOON: u32 = 14;
        const NOT_SOON: u32 = 21;
        let prefix = format!("filling/{}/", self.node);
        for pool in pools {
            let Some(forecast) = pool.forecast else {
                continue;
            };
            // Every host sees a shared one, but it is only one pool.
            let condition = match pool.shared {
                true => format!("filling/*/{}", pool.name),
                false => format!("{prefix}{}", pool.name),
            };
            match forecast.full_in_days {
                Some(days @ ..=SOON) => {
                    let (node, name) = (self.node.clone(), pool.name.clone());
                    let what = NoticeKind::StorageFilling {
                        node,
                        pool: name,
                        days,
                    };
                    self.begin_condition(&condition, "*", &what)?;
                }
                Some(..=NOT_SOON) => {}
                _ => self.end_condition(&condition, "*", None)?,
            }
        }
        self.forget_conditions(&prefix, |name| pools.iter().any(|pool| pool.name == name))
    }

    /// Whether a host answers. Only the leader decides that.
    pub(crate) fn note_host(&self, name: &str, is_there: bool) -> CoreResult<()> {
        let (condition, node) = (format!("host/{name}"), name.to_owned());
        if is_there {
            let back = NoticeKind::HostBack { node };
            self.end_condition(&condition, "*", Some(&back))
        } else {
            let lost = NoticeKind::HostLost { node };
            self.begin_condition(&condition, "*", &lost).map(|_| ())
        }
    }

    /// Tells people what is wrong with this host, by what it is about, until it is called without
    /// it. Call it after the start. A storage pool that is missing is named `pool-` and its name.
    pub fn note_host_problems(
        &self,
        problems: &std::collections::BTreeMap<String, String>,
    ) -> CoreResult<()> {
        let prefix = format!("host-problem/{}/", self.node);
        // The checkup counts the pools among them.
        let pools = problems
            .keys()
            .filter_map(|about| about.strip_prefix(MISSING_POOL));
        self.runtime
            .note_missing_pools(pools.map(str::to_owned).collect());
        for (about, problem) in problems {
            let problem = problem.clone();
            let what = NoticeKind::Attention { problem };
            self.begin_condition(&format!("{prefix}{about}"), "*", &what)?;
        }
        self.forget_conditions(&prefix, |about| problems.contains_key(about))
    }

    /// Tells people what is wrong with the ZFS pools of this host, by their names, until it is
    /// called without them.
    pub(crate) fn note_pool_problems(
        &self,
        problems: &std::collections::BTreeMap<String, String>,
    ) -> CoreResult<()> {
        let prefix = format!("pool-problem/{}/", self.node);
        for (pool, problem) in problems {
            let problem = problem.clone();
            let what = NoticeKind::Attention { problem };
            self.begin_condition(&format!("{prefix}{pool}"), "*", &what)?;
        }
        self.forget_conditions(&prefix, |pool| problems.contains_key(pool))
    }

    /// Tells people about the problems of the cluster, by what they are about.
    pub(crate) fn note_problems(
        &self,
        problems: &std::collections::BTreeMap<String, String>,
    ) -> CoreResult<()> {
        const PREFIX: &str = "problem/";
        for (about, problem) in problems {
            let problem = problem.clone();
            let what = NoticeKind::Attention { problem };
            self.begin_condition(&format!("{PREFIX}{about}"), "*", &what)?;
        }
        self.forget_conditions(PREFIX, |about| problems.contains_key(about))
    }

    pub(crate) fn note_down(&self, workload: &Workload) {
        let what = NoticeKind::WorkloadDown {
            vmid: workload.vmid,
            name: workload.name.clone(),
        };
        let condition = format!("workload/{}", workload.id);
        let told = self.begin_condition(&condition, &workload.project_id, &what);
        log("a workload", told.map(|_| ()));
    }

    /// Tells people that the content of a workload looked as if someone had encrypted its disks,
    /// until a later copy looks like always again.
    pub(crate) fn note_copy(&self, workload: &Workload, unusual: Option<whiter_backup::Unusual>) {
        let condition = format!("unusual-copy/{}", workload.id);
        let told = match unusual {
            Some(unusual) => {
                let problem = format!(
                    "The newest copy of {} is unusual: {} percent of its disks have changed \
                     since the copy before, and {} percent of that looks encrypted. If nobody \
                     did that on purpose, it may be the work of ransomware. Keep the older \
                     copies until this is clear.",
                    workload.name, unusual.changed_percent, unusual.random_percent
                );
                let what = NoticeKind::Attention { problem };
                self.begin_condition(&condition, &workload.project_id, &what)
                    .map(|_| ())
            }
            None => self.end_condition(&condition, &workload.project_id, None),
        };
        log("a copy", told);
    }

    /// It runs, or nobody expects that any more.
    pub(crate) fn note_up(&self, workload: &Workload) {
        let condition = format!("workload/{}", workload.id);
        let told = self.end_condition(&condition, &workload.project_id, None);
        log("a workload", told);
    }

    /// Tells people about a workload that has ended although it should always run. Those that
    /// are started again at once are none of their business yet.
    pub(crate) fn note_ended(&self, workload: &Workload) {
        if self.runtime.started.elapsed() < SETTLING {
            return;
        }
        let policy = self
            .store
            .record::<WorkloadPolicy>(&workload.id.to_string());
        match policy {
            Ok(Some(policy)) if policy.wanted && policy.autostart && !policy.high_availability => {
                self.note_down(workload);
            }
            Ok(_) => {}
            Err(err) => log("a workload", Err(err)),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NoticeQuery {
    /// Number of the last one that is already known.
    #[serde(default)]
    after: u64,
    /// How long to wait for a new one, in seconds.
    #[serde(default)]
    wait: u64,
}

#[derive(Serialize)]
pub(crate) struct NoticeList {
    /// To ask for what comes next.
    last: u64,
    /// The oldest one first.
    notices: Vec<Notice>,
}

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<NoticeQuery>,
) -> Result<Json<NoticeList>, ApiError> {
    let mut changes = state.notices().changed.subscribe();
    let wait = Duration::from_secs(query.wait).min(MAX_WAIT);
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        changes.mark_unchanged();
        let feed = NoticeFeed::load(&*state.store)?;
        // The numbers start again if someone has set the cluster up again.
        let after = if query.after > feed.last {
            0
        } else {
            query.after
        };
        let notices: Vec<Notice> = feed
            .after(after)
            .filter(|notice| is_for(notice, &auth))
            .cloned()
            .collect();
        let next = tokio::time::timeout_at(deadline, changes.changed());
        if !notices.is_empty() || !matches!(next.await, Ok(Ok(()))) {
            return Ok(Json(NoticeList {
                last: feed.last,
                notices,
            }));
        }
    }
}

pub(crate) fn is_for(notice: &Notice, auth: &AuthContext) -> bool {
    auth.can_access_project(&notice.project_id) && !notice.what.is_from(&auth.username)
}
