//! Plans for the day on which a site is lost: which copies become workloads on this host, in
//! which order they start, and how long each one gets before the next one follows.
//!
//! A plan can be tried out at any time. The workloads of a test are copies with a name and an
//! identity of their own, which reach nobody: network cards of virtual machines lead nowhere,
//! containers have none, and Compose stacks stay stopped because their ports would be open on the
//! host. With a bridge for tests, the workloads of a test reach each other and nothing else, if
//! that bridge has no way out. One call removes what a test has made.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{info, warn};
use uuid::Uuid;
use whiter_backup::{Shelf, validate_name};
use whiter_core::{
    CoreError, CoreResult, NicNetwork, Progress, Record, Records, Workload, WorkloadStatus,
    validate_interface_name, validate_pool_name, validate_project_id, validate_vmid,
    validate_workload,
};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::cluster::done;
use crate::copies::{NewIdentity, Placement, blocking, now_text};
use crate::error::ApiError;
use crate::handlers::cluster::administer;
use crate::tasks::Task;

const REASON: &str = "recovery-plan";
const MAX_PLANS: usize = 50;
const MAX_STEPS: usize = 200;
const MAX_DELAY_SECS: u32 = 3600;
const MAX_NAME_CHARS: usize = 80;
/// Longest name of a workload.
const MAX_WORKLOAD_NAME: usize = 63;
const TEST_SUFFIX: &str = "-test";

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryStep {
    /// The source that the copy came from.
    pub source: String,
    pub workload: Uuid,
    /// Number of the workload on this host.
    pub vmid: u32,
    /// Lower ones come first. Equal ones keep the order of the list.
    #[serde(default)]
    pub order: u16,
    /// Time for the workload to become useful before the next one follows.
    #[serde(default)]
    pub delay_secs: u32,
    /// Whether it is started. Otherwise it is only made.
    #[serde(default = "yes")]
    pub start: bool,
    /// Which storage pool to use instead of each one of the source. Others keep their name.
    #[serde(default)]
    pub pools: BTreeMap<String, String>,
    /// The same for bridges.
    #[serde(default)]
    pub networks: BTreeMap<String, String>,
}

/// A workload that a plan has made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recovered {
    pub vmid: u32,
    pub id: Uuid,
    pub name: String,
    pub started: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryRun {
    pub test: bool,
    pub by: String,
    pub started_utc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_utc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    #[serde(default)]
    pub made: Vec<Recovered>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryPlan {
    pub id: Uuid,
    pub name: String,
    /// The project that gets the workloads.
    pub project_id: String,
    /// Where the network cards of a test are connected. Without it they lead nowhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_bridge: Option<String>,
    pub steps: Vec<RecoveryStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<RecoveryRun>,
}

impl Record for RecoveryPlan {
    const KIND: &'static str = "recovery_plan";

    fn key(&self) -> String {
        self.id.to_string()
    }
}

fn invalid(reason: &str) -> CoreError {
    CoreError::Validation(reason.to_owned())
}

impl RecoveryPlan {
    fn validate(&self) -> CoreResult<()> {
        let length = self.name.chars().count();
        if length == 0 || length > MAX_NAME_CHARS || self.name.chars().any(char::is_control) {
            return Err(invalid("the plan needs a name of up to 80 characters"));
        }
        validate_project_id(&self.project_id)?;
        if let Some(bridge) = &self.test_bridge {
            validate_interface_name(bridge)?;
        }
        if self.steps.is_empty() || self.steps.len() > MAX_STEPS {
            return Err(invalid("a plan has between 1 and 200 workloads"));
        }
        let (mut numbers, mut workloads) = (BTreeSet::new(), BTreeSet::new());
        for step in &self.steps {
            validate_name(&step.source)?;
            validate_vmid(step.vmid)?;
            if step.delay_secs > MAX_DELAY_SECS {
                return Err(invalid("a workload gets up to an hour before the next one"));
            }
            for (from, to) in &step.pools {
                validate_pool_name(from)?;
                validate_pool_name(to)?;
            }
            for (from, to) in &step.networks {
                validate_interface_name(from)?;
                validate_interface_name(to)?;
            }
            if !numbers.insert(step.vmid) || !workloads.insert(step.workload) {
                return Err(invalid("a workload or a number is in the plan twice"));
            }
        }
        Ok(())
    }

    /// The steps in the order in which they are carried out.
    fn ordered(&self) -> Vec<RecoveryStep> {
        let mut steps = self.steps.clone();
        steps.sort_by_key(|step| step.order);
        steps
    }
}

/// Name of the copy that a test makes of a workload.
fn test_name(name: &str) -> String {
    let keep = MAX_WORKLOAD_NAME - TEST_SUFFIX.len();
    let short: String = name.chars().take(keep).collect();
    format!("{}{TEST_SUFFIX}", short.trim_end_matches('-'))
}

/// Takes a workload off every network but the one for tests. Returns whether it may run.
fn cut_off(workload: &mut Workload, bridge: Option<&str>) -> bool {
    for nic in workload.vm.iter_mut().flat_map(|vm| &mut vm.nics) {
        nic.network = match bridge {
            Some(bridge) => NicNetwork::Bridge {
                bridge: bridge.to_owned(),
                vlan: None,
            },
            None => NicNetwork::Isolated,
        };
    }
    if let Some(container) = &mut workload.container {
        match bridge {
            Some(bridge) => {
                for nic in &mut container.nics {
                    bridge.clone_into(&mut nic.bridge);
                    nic.vlan = None;
                }
            }
            None => container.nics.clear(),
        }
    }
    // The services of a stack listen on the host itself.
    workload.stack.is_none()
}

fn no_such_plan() -> ApiError {
    ApiError::NotFound("there is no such plan".to_owned())
}

/// Ends the mark of a plan that is being carried out.
struct Running {
    state: AppState,
    plan: Uuid,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.state.recovering().remove(&self.plan);
    }
}

impl AppState {
    /// Plans that are being carried out.
    fn recovering(&self) -> MutexGuard<'_, BTreeSet<Uuid>> {
        // No critical section leaves the data half-updated, so poisoning carries no meaning.
        let recovering = self.runtime.recovering.lock();
        recovering.unwrap_or_else(PoisonError::into_inner)
    }

    fn is_recovering(&self, plan: Uuid) -> bool {
        self.recovering().contains(&plan)
    }

    fn recovery_plan(&self, id: Uuid) -> Result<RecoveryPlan, ApiError> {
        let plan = self.store.record::<RecoveryPlan>(&id.to_string())?;
        plan.ok_or_else(no_such_plan)
    }

    fn note_plan_run(&self, plan: Uuid, run: &RecoveryRun) -> CoreResult<()> {
        let key = plan.to_string();
        let changed = self.store.change_record::<RecoveryPlan>(&key, |plan| {
            plan.last_run = Some(run.clone());
            Ok(())
        });
        changed.map(|_| ())
    }

    async fn recover_step(
        &self,
        plan: &RecoveryPlan,
        step: &RecoveryStep,
        test: bool,
        progress: &Progress,
    ) -> Result<Recovered, ApiError> {
        let store = self.require_replicas()?;
        let (reader, source, id) = (Arc::clone(&store), step.source.clone(), step.workload);
        let point = blocking(move || reader.point(&source, id, None)).await?;
        let copy_as = test.then(|| NewIdentity {
            id: Uuid::new_v4(),
            name: Some(test_name(&point.workload.name)),
        });
        let placement = Placement {
            vmid: step.vmid,
            project_id: plan.project_id.clone(),
            pools: step.pools.clone(),
            networks: step.networks.clone(),
            copy_as,
        };
        let mut offer = placement.offer(&point, &self.node)?;
        let mut may_run = true;
        if test {
            may_run = cut_off(&mut offer.workload, plan.test_bridge.as_deref());
            validate_workload(&offer.workload)?;
        }
        let shelf = Shelf {
            store,
            source: step.source.clone(),
        };
        let workload = self.restore(offer, &point, &shelf, progress).await?;
        let started = step.start && may_run;
        if started {
            let path = format!("/api/v1/workloads/{}/start", workload.vmid);
            let asked = self.call::<Value>(&self.node, Method::POST, &path, None, REASON);
            asked.await?;
        }
        Ok(Recovered {
            vmid: workload.vmid,
            id: workload.id,
            name: workload.name,
            started,
        })
    }

    async fn recover(
        &self,
        plan: RecoveryPlan,
        mut run: RecoveryRun,
        progress: &Progress,
    ) -> Result<RecoveryRun, ApiError> {
        let steps = plan.ordered();
        let mut failure = None;
        for (index, step) in steps.iter().enumerate() {
            match self.recover_step(&plan, step, run.test, progress).await {
                Ok(made) => {
                    info!(plan = %plan.id, vmid = made.vmid, "a plan has made a workload");
                    let wait = made.started && index + 1 < steps.len();
                    run.made.push(made);
                    self.note_plan_run(plan.id, &run)?;
                    if wait {
                        tokio::time::sleep(Duration::from_secs(step.delay_secs.into())).await;
                    }
                }
                Err(err) => {
                    warn!(plan = %plan.id, vmid = step.vmid, error = %err, "a plan has stopped");
                    run.problem = Some(format!("workload {}: {err}", step.vmid));
                    failure = Some(err);
                    break;
                }
            }
        }
        run.finished_utc = Some(now_text());
        self.note_plan_run(plan.id, &run)?;
        match failure {
            Some(err) => Err(err),
            None => Ok(run),
        }
    }

    /// Stops and removes what a test has made. Returns what could not be removed.
    async fn remove_plan_test(&self, made: &[Recovered]) -> Result<Vec<Recovered>, ApiError> {
        let mut left = Vec::new();
        for made in made {
            let workload = self.store.get_workload(made.vmid)?;
            // The number may belong to something else by now.
            let Some(workload) = workload.filter(|workload| workload.id == made.id) else {
                continue;
            };
            let vmid = workload.vmid;
            let removed = async {
                if workload.status != WorkloadStatus::Stopped {
                    // Nothing in a copy that is thrown away is worth waiting for.
                    let force = [("force".to_owned(), Value::from(true))];
                    let body = Some(Value::Object(force.into_iter().collect()));
                    let path = format!("/api/v1/workloads/{vmid}/stop");
                    let asked = self.call::<Value>(&self.node, Method::POST, &path, body, REASON);
                    asked.await?;
                }
                let path = format!("/api/v1/workloads/{vmid}");
                let asked = self.call::<Value>(&self.node, Method::DELETE, &path, None, REASON);
                asked.await.map(|_| ())
            };
            if let Err(err) = removed.await {
                warn!(vmid, error = %err, "what a test has made could not be removed");
                left.push(made.clone());
            }
        }
        Ok(left)
    }
}

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<RecoveryPlan>>, ApiError> {
    auth.require_admin()?;
    let mut plans = state.store.records::<RecoveryPlan>()?;
    plans.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    Ok(Json(plans))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanRequest {
    name: String,
    project_id: String,
    #[serde(default)]
    test_bridge: Option<String>,
    steps: Vec<RecoveryStep>,
}

impl PlanRequest {
    fn plan(self, id: Uuid, last_run: Option<RecoveryRun>) -> CoreResult<RecoveryPlan> {
        let plan = RecoveryPlan {
            id,
            name: self.name.trim().to_owned(),
            project_id: self.project_id,
            test_bridge: self.test_bridge,
            steps: self.steps,
            last_run,
        };
        plan.validate()?;
        Ok(plan)
    }
}

pub(crate) async fn create(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(request): Json<PlanRequest>,
) -> Result<(StatusCode, Json<RecoveryPlan>), ApiError> {
    let change = |state: AppState| async move {
        let plan = request.plan(Uuid::new_v4(), None)?;
        if state.store.records::<RecoveryPlan>()?.len() >= MAX_PLANS {
            return Err(ApiError::Conflict("there are too many plans".to_owned()));
        }
        state.store.create_record(&plan)?;
        Ok((StatusCode::CREATED, Json(plan)))
    };
    administer(state, auth, "recovery.plan", "new".to_owned(), change).await
}

pub(crate) async fn put(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
    Json(request): Json<PlanRequest>,
) -> Result<Json<RecoveryPlan>, ApiError> {
    let change = move |state: AppState| async move {
        let known = state.recovery_plan(id)?;
        let plan = request.plan(id, known.last_run)?;
        state.store.put_record(&plan)?;
        Ok(Json(plan))
    };
    administer(state, auth, "recovery.plan", format!("plan/{id}"), change).await
}

/// Forgets the plan. What it has made stays.
pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let change = move |state: AppState| async move {
        if state.is_recovering(id) {
            return Err(ApiError::Conflict(
                "the plan is being carried out".to_owned(),
            ));
        }
        let plan = state.store.delete_record::<RecoveryPlan>(&id.to_string())?;
        plan.map(|_| done()).ok_or_else(no_such_plan)
    };
    let target = format!("plan/{id}");
    administer(state, auth, "recovery.plan_delete", target, change).await
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunRequest {
    /// Tries the plan out with copies that reach nobody.
    #[serde(default)]
    test: bool,
}

/// Carries a plan out: every copy becomes a workload and starts, in the order of the plan.
pub(crate) async fn run(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
    Json(request): Json<RunRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    let action = match request.test {
        true => "recovery.test",
        false => "recovery.run",
    };
    let target = format!("plan/{id}");
    state.audit_denial(&auth, "*", action, &target, auth.require_admin())?;
    let plan = state.recovery_plan(id)?;
    state.require_replicas()?;
    let leftovers = plan.last_run.as_ref().filter(|run| run.test);
    if leftovers.is_some_and(|run| !run.made.is_empty()) {
        return Err(ApiError::Conflict(
            "remove what the last test has made first".to_owned(),
        ));
    }
    if state.is_recovering(id) {
        return Err(ApiError::Conflict(
            "the plan is being carried out".to_owned(),
        ));
    }
    let scope = AuditScope::begin(&state, &auth, &plan.project_id, action, &target)?;
    state.recovering().insert(id);
    let running = Running {
        state: state.clone(),
        plan: id,
    };
    let first = RecoveryRun {
        test: request.test,
        by: auth.username.clone(),
        started_utc: now_text(),
        finished_utc: None,
        problem: None,
        made: Vec::new(),
    };
    let tasks = state.runtime.tasks.clone();
    Ok(tasks.spawn(scope, |progress| async move {
        let _running = running;
        state.note_plan_run(id, &first)?;
        state.recover(plan, first, &progress).await
    }))
}

/// Stops and removes the workloads of the last test.
pub(crate) async fn clean_up(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<RecoveryPlan>, ApiError> {
    let change = move |state: AppState| async move {
        if state.is_recovering(id) {
            return Err(ApiError::Conflict(
                "the plan is being carried out".to_owned(),
            ));
        }
        let plan = state.recovery_plan(id)?;
        let Some(mut run) = plan.last_run.filter(|run| run.test) else {
            return Err(ApiError::Conflict(
                "the plan has not been tried out".to_owned(),
            ));
        };
        run.made = state.remove_plan_test(&run.made).await?;
        state.note_plan_run(id, &run)?;
        Ok(Json(state.recovery_plan(id)?))
    };
    let target = format!("plan/{id}");
    administer(state, auth, "recovery.test_clean_up", target, change).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(vmid: u32, order: u16) -> RecoveryStep {
        RecoveryStep {
            source: "office".to_owned(),
            workload: Uuid::new_v4(),
            vmid,
            order,
            delay_secs: 30,
            start: true,
            pools: BTreeMap::new(),
            networks: BTreeMap::new(),
        }
    }

    fn plan(steps: Vec<RecoveryStep>) -> RecoveryPlan {
        RecoveryPlan {
            id: Uuid::new_v4(),
            name: "Office".to_owned(),
            project_id: "prod-core".to_owned(),
            test_bridge: None,
            steps,
            last_run: None,
        }
    }

    #[test]
    fn plans_are_checked_and_ordered() {
        let good = plan(vec![step(300, 2), step(301, 1), step(302, 2), step(303, 0)]);
        assert!(good.validate().is_ok());
        let order: Vec<u32> = good.ordered().iter().map(|step| step.vmid).collect();
        assert_eq!(order, [303, 301, 300, 302]);

        let change = |change: fn(&mut RecoveryPlan)| {
            let mut plan = good.clone();
            change(&mut plan);
            plan.validate().is_err()
        };
        assert!(change(|plan| plan.name.clear()));
        assert!(change(|plan| plan.steps.clear()));
        assert!(change(|plan| plan.project_id = "../x".to_owned()));
        assert!(change(|plan| plan.test_bridge = Some("a b".to_owned())));
        assert!(change(|plan| plan.steps[0].vmid = 5));
        assert!(change(|plan| plan.steps[0].delay_secs = 3601));
        assert!(change(|plan| plan.steps[0].source = "Up".to_owned()));
        assert!(change(|plan| plan.steps[1].vmid = 300));
        assert!(change(
            |plan| plan.steps[1].workload = plan.steps[0].workload
        ));
    }

    #[test]
    fn names_of_tests_stay_valid() {
        assert_eq!(test_name("web"), "web-test");
        let long = "a".repeat(63);
        let name = test_name(&long);
        assert_eq!(name.len(), 63);
        assert!(name.ends_with("-test"));
        assert_eq!(test_name("a-"), "a-test");
    }
}
