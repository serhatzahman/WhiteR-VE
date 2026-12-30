//! Backups on a schedule. Every host takes care of its own workloads.

use std::collections::{BTreeSet, HashSet};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, warn};
use uuid::Uuid;
use whiter_backup::{Point, Shelf, copy_point, validate_name};
use whiter_core::{CoreResult, NoticeKind, Progress, Record, Records, Workload};
use whiter_ha::Calendar;

use super::BackupRepository;
use super::protection::{Copy, Known};
use super::recovery::{TestResult, TestSettings};
use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::cluster::done;
use crate::copies::{Captured, blocking};
use crate::error::ApiError;
use crate::handlers::cluster::administer;
use crate::handlers::workloads::{audit_target, load_operable};
use crate::request::RequestMeta;
use crate::tasks::Task;

const ACTION_BACK_UP: &str = "workload.backup";
/// A failed backup is repeated after this time.
const RETRY_MINUTES: i64 = 30;

/// Which workloads belong to a plan.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    #[serde(default)]
    all: bool,
    #[serde(default)]
    projects: BTreeSet<String>,
    #[serde(default)]
    vmids: BTreeSet<u32>,
    /// Everything with one of these tags.
    #[serde(default)]
    tags: BTreeSet<String>,
    #[serde(default)]
    except_vmids: BTreeSet<u32>,
}

impl Selection {
    fn has(&self, workload: &Workload) -> bool {
        let is_chosen = self.all
            || !self.tags.is_disjoint(&workload.labels.tags)
            || self.projects.contains(&workload.project_id)
            || self.vmids.contains(&workload.vmid);
        is_chosen && !self.except_vmids.contains(&workload.vmid)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanSettings {
    repository: String,
    /// Time table in the notation of cron.
    calendar: String,
    timezone: String,
    #[serde(default)]
    select: Selection,
    /// Every backup is also copied there, for example to a disk that leaves the building.
    #[serde(default)]
    copy_to: Option<String>,
    /// Starts every backup of a VM in a closed environment to see whether it works.
    #[serde(default)]
    test: Option<TestSettings>,
    /// Also keeps the settings of the hosts.
    #[serde(default)]
    host_config: bool,
    #[serde(default = "enabled")]
    enabled: bool,
}

fn enabled() -> bool {
    true
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct BackupPlan {
    pub(crate) name: String,
    #[serde(flatten)]
    settings: PlanSettings,
    /// What was due before has been dealt with by an earlier schedule, or by nobody.
    since: DateTime<Utc>,
    /// Someone wanted a run without waiting for the schedule.
    requested: Option<DateTime<Utc>>,
}

impl Record for BackupPlan {
    const KIND: &'static str = "backup_plan";

    fn key(&self) -> String {
        self.name.clone()
    }
}

impl BackupPlan {
    pub(crate) fn uses(&self, repository: &str) -> bool {
        self.settings.repository == repository
            || self.settings.copy_to.as_deref() == Some(repository)
    }
}

/// What became of one workload of a plan, or of the settings of one host.
#[derive(Clone, Serialize, Deserialize)]
struct PlanState {
    plan: String,
    /// Id of the workload, or `node:` and the name of a host.
    subject: String,
    last_attempt: Option<DateTime<Utc>>,
    last_success: Option<DateTime<Utc>>,
    last_error: Option<String>,
    /// Why the last backup is not at the second repository. The next one will be.
    #[serde(default)]
    copy_error: Option<String>,
    #[serde(default)]
    last_test: Option<TestResult>,
}

impl Record for PlanState {
    const KIND: &'static str = "backup_plan_state";

    fn key(&self) -> String {
        state_key(&self.plan, &self.subject)
    }
}

fn state_key(plan: &str, subject: &str) -> String {
    format!("{plan}/{subject}")
}

fn node_subject(node: &str) -> String {
    format!("node:{node}")
}

impl BackupPlan {
    fn is_due(&self, state: Option<&PlanState>, now: DateTime<Utc>) -> bool {
        if !self.settings.enabled {
            return false;
        }
        let last = state.and_then(|state| state.last_attempt);
        if self
            .requested
            .is_some_and(|at| last.is_none_or(|last| last < at))
        {
            return true;
        }
        let has_failed = state.is_some_and(|state| state.last_error.is_some());
        if has_failed && last.is_some_and(|last| last + Duration::minutes(RETRY_MINUTES) <= now) {
            return true;
        }
        let after = last.map_or(self.since, |last| last.max(self.since));
        Calendar::parse(&self.settings.calendar, &self.settings.timezone)
            .is_ok_and(|calendar| calendar.is_due(after, now))
    }
}

impl AppState {
    /// Whether anything is backed up on a schedule.
    pub(crate) fn has_backup_plan(&self) -> CoreResult<bool> {
        let plans: Vec<BackupPlan> = self.store.records()?;
        Ok(plans.iter().any(|plan| plan.settings.enabled))
    }

    /// What the plans do for a workload: where its backups are, and whether they work.
    pub(super) fn planned_backups(&self, workload: &Workload) -> CoreResult<Known> {
        let plans: Vec<BackupPlan> = self.store.records()?;
        let mut known = Known::default();
        for plan in plans {
            let settings = &plan.settings;
            if !settings.enabled || !settings.select.has(workload) {
                continue;
            }
            let key = state_key(&plan.name, &workload.id.to_string());
            let Some(state) = self.store.record::<PlanState>(&key)? else {
                continue;
            };
            known.has_failed |= state.last_error.is_some();
            let is_tested = |test: &TestResult| test.failure().is_none();
            known.is_tested |= state.last_test.as_ref().is_some_and(is_tested);
            let Some(made_utc) = state.last_success else {
                continue;
            };
            let copied = settings
                .copy_to
                .as_ref()
                .filter(|_| state.copy_error.is_none());
            for name in std::iter::once(&settings.repository).chain(copied) {
                // Its plan is of no use any more, which the list of plans shows.
                let Some(repository) = self.store.record::<BackupRepository>(name)? else {
                    continue;
                };
                known.copies.push(Copy {
                    at: repository.name.clone(),
                    place: repository.place_from(&workload.node),
                    plan: Some(plan.name.clone()),
                    made_utc,
                    locked: repository.is_locked(),
                });
            }
        }
        Ok(known)
    }
}

pub(crate) async fn list_plans(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<BackupPlan>>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.store.records()?))
}

pub(crate) async fn put_plan(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(settings): Json<PlanSettings>,
) -> Result<Json<BackupPlan>, ApiError> {
    validate_name(&name)?;
    Calendar::parse(&settings.calendar, &settings.timezone)?;
    for project in &settings.select.projects {
        whiter_core::validate_project_id(project)?;
    }
    if let Some(test) = &settings.test {
        test.validate()?;
    }
    let target = format!("backup_plan/{name}");
    let change = move |state: AppState| async move {
        let repository = state.repository(&settings.repository)?;
        if let Some(copy_to) = &settings.copy_to {
            let other = state.repository(copy_to)?;
            if other.name == repository.name {
                return Err(ApiError::BadRequest(
                    "the copies have to go to another repository".to_owned(),
                ));
            }
        }
        let now = Utc::now();
        let initial = BackupPlan {
            name,
            settings: settings.clone(),
            since: now,
            requested: None,
        };
        let plan = state.store.upsert_record(initial, |plan| {
            let old = &plan.settings;
            let is_same = (&old.calendar, &old.timezone, old.enabled)
                == (&settings.calendar, &settings.timezone, settings.enabled);
            if !is_same {
                plan.since = now;
            }
            plan.settings = settings.clone();
            Ok(())
        })?;
        Ok(Json(plan))
    };
    administer(state, auth, "backup.put_plan", target, change).await
}

/// The backups stay.
pub(crate) async fn delete_plan(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    validate_name(&name)?;
    let target = format!("backup_plan/{name}");
    let change = move |state: AppState| async move {
        state
            .store
            .delete_record::<BackupPlan>(&name)?
            .ok_or_else(|| no_such_plan(&name))?;
        for known in state.store.records::<PlanState>()? {
            if known.plan == name {
                state.store.delete_record::<PlanState>(&known.key())?;
            }
        }
        Ok(done())
    };
    administer(state, auth, "backup.delete_plan", target, change).await
}

fn no_such_plan(name: &str) -> ApiError {
    ApiError::NotFound(format!("there is no plan '{name}'"))
}

/// Every host begins with its workloads within a minute.
pub(crate) async fn run_plan(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<BackupPlan>, ApiError> {
    validate_name(&name)?;
    let target = format!("backup_plan/{name}");
    let change = move |state: AppState| async move {
        let plan = state.store.change_record::<BackupPlan>(&name, |plan| {
            if !plan.settings.enabled {
                return Err(whiter_core::CoreError::Conflict(
                    "the plan is switched off".to_owned(),
                ));
            }
            plan.requested = Some(Utc::now());
            Ok(())
        })?;
        Ok(Json(plan))
    };
    administer(state, auth, "backup.run_plan", target, change).await
}

#[derive(Serialize)]
pub(crate) struct PlanStatus {
    next: Option<DateTime<Utc>>,
    results: Vec<PlanState>,
}

pub(crate) async fn plan_status(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<PlanStatus>, ApiError> {
    auth.require_admin()?;
    let plan: Option<BackupPlan> = state.store.record(&name)?;
    let settings = plan.ok_or_else(|| no_such_plan(&name))?.settings;
    let mut results: Vec<PlanState> = state.store.records()?;
    results.retain(|state| state.plan == name);
    let calendar = Calendar::parse(&settings.calendar, &settings.timezone)?;
    Ok(Json(PlanStatus {
        next: calendar.next_after(Utc::now()).filter(|_| settings.enabled),
        results,
    }))
}

/// What to do with one workload.
#[derive(Clone)]
struct Job {
    repository: String,
    copy_to: Option<String>,
    test: Option<TestSettings>,
    plan: Option<String>,
}

#[derive(Serialize)]
struct BackedUp {
    repository: String,
    point: Uuid,
    taken_utc: String,
    /// Less than the size of the disks if only the changes since an earlier backup were read.
    read_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    copy_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    test: Option<TestResult>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BackUpRequest {
    repository: String,
    #[serde(default)]
    test: Option<TestSettings>,
}

/// Backs a workload up now.
pub(crate) async fn back_up(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(req): Json<BackUpRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    let workload = load_operable(&state, &auth, vmid, ACTION_BACK_UP)?;
    if let Some(test) = &req.test {
        test.validate()?;
    }
    state.repository(&req.repository)?;
    let job = Job {
        repository: req.repository,
        copy_to: None,
        test: req.test,
        plan: None,
    };
    state.begin_backup(&auth, &workload, job)
}

impl AppState {
    fn begin_backup(
        &self,
        auth: &AuthContext,
        workload: &Workload,
        job: Job,
    ) -> Result<(StatusCode, Json<Task>), ApiError> {
        let (vmid, id) = (workload.vmid, workload.id);
        let pending = self.runtime.copies.begin(id).ok_or_else(|| {
            ApiError::Conflict(format!("workload {vmid} is already being copied"))
        })?;
        let target = format!(
            "{} -> repository/{}",
            audit_target(workload),
            job.repository
        );
        let scope = AuditScope::begin(self, auth, &workload.project_id, ACTION_BACK_UP, &target)?;
        let state = self.clone();
        Ok(self.runtime.tasks.spawn(scope, |progress| async move {
            let _pending = pending;
            let _turn = state.runtime.copies.turn.lock().await;
            state.run_backup(vmid, id, &job, &progress).await
        }))
    }

    async fn run_backup(
        &self,
        vmid: u32,
        id: Uuid,
        job: &Job,
        progress: &Progress,
    ) -> Result<BackedUp, ApiError> {
        let begun = Utc::now();
        let subject = id.to_string();
        if let Some(plan) = &job.plan {
            self.note_attempt(plan, &subject, begun)?;
        }
        let result = self.take_backup(vmid, id, job, progress).await;
        if let Some(plan) = &job.plan {
            let failure = result.as_ref().err();
            let failure = failure.map(|err| err.public_message().to_owned());
            if let Some(reason) = &failure {
                warn!(vmid, plan, reason, "a planned backup has failed");
            }
            self.note_result(plan, &subject, begun, failure.clone(), result.as_ref().ok());
            if let Ok(Some(workload)) = self.store.get_workload(vmid) {
                let about = (workload.name.as_str(), workload.project_id.as_str());
                self.tell_result(about, plan, failure, result.as_ref().ok());
            }
        }
        result
    }

    /// Stores what is true if this host fails now.
    fn note_attempt(&self, plan: &str, subject: &str, begun: DateTime<Utc>) -> CoreResult<()> {
        let initial = PlanState {
            plan: plan.to_owned(),
            subject: subject.to_owned(),
            last_attempt: Some(begun),
            last_success: None,
            last_error: None,
            copy_error: None,
            last_test: None,
        };
        self.store
            .upsert_record(initial, |state| {
                state.last_attempt = Some(begun);
                state.last_error = Some("the last run was interrupted".to_owned());
                Ok(())
            })
            .map(|_| ())
    }

    fn note_result(
        &self,
        plan: &str,
        subject: &str,
        begun: DateTime<Utc>,
        failure: Option<String>,
        done: Option<&BackedUp>,
    ) {
        let key = state_key(plan, subject);
        let noted = self.store.change_record::<PlanState>(&key, |state| {
            if failure.is_none() {
                state.last_success = Some(begun);
            }
            state.last_error.clone_from(&failure);
            if let Some(done) = done {
                state.copy_error.clone_from(&done.copy_error);
                if done.test.is_some() {
                    state.last_test.clone_from(&done.test);
                }
            }
            Ok(())
        });
        if let Err(err) = noted {
            // The plan may have been deleted in the meantime.
            debug!(plan, subject, error = %err, "the result of a backup could not be stored");
        }
    }

    /// Nobody watches a plan, so people are told if something was wrong.
    fn tell_result(
        &self,
        (name, project_id): (&str, &str),
        plan: &str,
        failure: Option<String>,
        done: Option<&BackedUp>,
    ) {
        let (name, plan) = (name.to_owned(), plan.to_owned());
        if let Some(reason) = failure {
            let what = NoticeKind::BackupFailed { name, plan, reason };
            return self.note(project_id, &what);
        }
        let Some(done) = done else { return };
        if let Some(reason) = done.copy_error.clone() {
            let (name, plan) = (name.clone(), plan.clone());
            let what = NoticeKind::CopyFailed { name, plan, reason };
            self.note(project_id, &what);
        }
        if let Some(reason) = done.test.as_ref().and_then(TestResult::failure) {
            let what = NoticeKind::TestFailed { name, plan, reason };
            self.note(project_id, &what);
        }
    }

    async fn take_backup(
        &self,
        vmid: u32,
        id: Uuid,
        job: &Job,
        progress: &Progress,
    ) -> Result<BackedUp, ApiError> {
        let opened = self.open_repository(&job.repository).await?;
        let result = async {
            let shelf = opened.shelf();
            let captured = self.capture((vmid, id), 1, &shelf, Some(&shelf), progress);
            let Captured {
                point,
                read_bytes,
                marks,
            } = captured.await?;
            let (stored, retention) = (point.clone(), opened.record.retention);
            let protection = opened.record.protection();
            let target = shelf.clone();
            let added = blocking(move || {
                let store = &target.store;
                store.add_point(&target.source, &stored, &retention, protection)
            })
            .await;
            self.settle_capture((vmid, id), &marks, added.is_ok()).await;
            added?;
            let copy_error = match &job.copy_to {
                Some(other) => self
                    .copy_further(&shelf, &point, other, progress)
                    .await
                    .err(),
                None => None,
            };
            let copy_error = copy_error.map(|err| err.public_message().to_owned());
            if let Some(reason) = &copy_error {
                warn!(
                    vmid,
                    reason, "a backup could not be copied to the second repository"
                );
            }
            let test = match &job.test {
                Some(settings) => Some(self.test_point(&opened, &point, settings).await),
                None => None,
            };
            Ok(BackedUp {
                repository: job.repository.clone(),
                point: point.id,
                taken_utc: point.taken_utc,
                read_bytes,
                copy_error,
                test,
            })
        };
        let result = result.await;
        opened.close().await;
        result
    }

    async fn copy_further(
        &self,
        from: &Shelf,
        point: &Point,
        repository: &str,
        progress: &Progress,
    ) -> Result<(), ApiError> {
        let other = self.open_repository(repository).await?;
        let rules = (other.record.retention, other.record.protection());
        let copied = copy_point(from, &other.shelf(), point.clone(), rules, progress).await;
        other.close().await;
        Ok(copied?)
    }

    /// Starts the backups that are due. Call this regularly.
    pub async fn back_up_due(&self) -> CoreResult<()> {
        let plans: Vec<BackupPlan> = self.store.records()?;
        if plans.is_empty() {
            return Ok(());
        }
        let states: Vec<PlanState> = self.store.records()?;
        let state_of = |plan: &BackupPlan, subject: &str| {
            let mut states = states.iter();
            states.find(|state| state.plan == plan.name && state.subject == subject)
        };
        let workloads = self.local_workloads()?;
        let now = Utc::now();
        let mut begun = HashSet::new();
        for plan in &plans {
            for workload in workloads.iter().filter(|w| plan.settings.select.has(w)) {
                let is_ready = plan.is_due(state_of(plan, &workload.id.to_string()), now)
                    && workload.migration.is_none()
                    && !begun.contains(&workload.id)
                    && !self.runtime.copies.is_pending(workload.id);
                if !is_ready {
                    continue;
                }
                begun.insert(workload.id);
                let job = Job {
                    repository: plan.settings.repository.clone(),
                    copy_to: plan.settings.copy_to.clone(),
                    test: plan.settings.test.clone(),
                    plan: Some(plan.name.clone()),
                };
                let auth = AuthContext::system("backup", RequestMeta::internal());
                if let Err(err) = self.begin_backup(&auth, workload, job) {
                    warn!(vmid = workload.vmid, error = %err, "failed to begin a backup");
                }
            }
            let subject = node_subject(&self.node);
            if plan.settings.host_config && plan.is_due(state_of(plan, &subject), now) {
                self.note_attempt(&plan.name, &subject, now)?;
                let stored = self.store_config(&plan.settings.repository).await;
                let failure = stored.err().map(|err| err.public_message().to_owned());
                if let Some(reason) = &failure {
                    warn!(plan = plan.name, reason, "failed to back up the settings");
                }
                self.note_result(&plan.name, &subject, now, failure.clone(), None);
                self.tell_result((&self.node, "*"), &plan.name, failure, None);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_are_due_at_their_times() -> Result<(), chrono::ParseError> {
        let at = |text: &str| -> Result<DateTime<Utc>, chrono::ParseError> {
            Ok(DateTime::parse_from_rfc3339(text)?.to_utc())
        };
        let mut plan = BackupPlan {
            name: "nightly".to_owned(),
            settings: PlanSettings {
                repository: "r".to_owned(),
                calendar: "0 2 * * *".to_owned(),
                timezone: "UTC".to_owned(),
                select: Selection::default(),
                copy_to: None,
                test: None,
                host_config: false,
                enabled: true,
            },
            since: at("2027-01-01T12:00:00Z")?,
            requested: None,
        };
        // Not for the times before the plan existed.
        assert!(!plan.is_due(None, at("2027-01-01T13:00:00Z")?));
        assert!(plan.is_due(None, at("2027-01-02T02:00:00Z")?));
        let mut state = PlanState {
            plan: "nightly".to_owned(),
            subject: "x".to_owned(),
            last_attempt: Some(at("2027-01-02T02:00:30Z")?),
            last_success: None,
            last_error: None,
            copy_error: None,
            last_test: None,
        };
        assert!(!plan.is_due(Some(&state), at("2027-01-02T03:00:00Z")?));
        assert!(plan.is_due(Some(&state), at("2027-01-03T02:01:00Z")?));
        state.last_error = Some("no space".to_owned());
        assert!(!plan.is_due(Some(&state), at("2027-01-02T02:10:00Z")?));
        assert!(plan.is_due(Some(&state), at("2027-01-02T02:31:00Z")?));
        state.last_error = None;
        plan.requested = Some(at("2027-01-02T04:00:00Z")?);
        assert!(plan.is_due(Some(&state), at("2027-01-02T04:00:01Z")?));
        plan.settings.enabled = false;
        assert!(!plan.is_due(Some(&state), at("2027-01-03T02:01:00Z")?));
        Ok(())
    }

    #[test]
    fn selections_can_have_exceptions() {
        let selection = Selection {
            projects: BTreeSet::from(["a".to_owned()]),
            vmids: BTreeSet::from([200]),
            except_vmids: BTreeSet::from([101]),
            ..Selection::default()
        };
        let mut workload = crate::backup::recovery::tests::workload();
        for (vmid, project, expected) in [
            (100, "a", true),
            (101, "a", false),
            (102, "b", false),
            (200, "b", true),
        ] {
            workload.vmid = vmid;
            workload.project_id = project.to_owned();
            assert_eq!(selection.has(&workload), expected, "{vmid}");
        }
    }
}
