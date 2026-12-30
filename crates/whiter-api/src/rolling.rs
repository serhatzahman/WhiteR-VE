//! Updating all hosts of a cluster, one after the other. The leader asks a host to install the
//! new version, waits until the host reports that version, and only then goes on with the next
//! one. Hosts can be emptied before, although workloads keep running while a host is updated.
//!
//! The plan is in the shared state, so that the next leader goes on when the leader restarts for
//! its own update. A plan that has failed stays as it is, until an administrator starts it again
//! or removes it.

use axum::Json;
use axum::extract::State;
use axum::http::Method;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{info, warn};
use whiter_core::{NodeView, Record, Records};
use whiter_ha::MoveReason;

use crate::AppState;
use crate::auth::AuthContext;
use crate::cluster::done;
use crate::error::ApiError;
use crate::handlers::cluster::administer;

const KEY: &str = "plan";
const REASON: &str = "rolling-update";
const ABOUT: &str = "update of the hosts";
const HOST_UPDATE: &str = "/api/v1/host/update";
/// Moving everything away can take long, but not forever.
const EMPTY_TIMEOUT: TimeDelta = TimeDelta::hours(2);
/// Download, installation, and restart of the daemon.
const INSTALL_TIMEOUT: TimeDelta = TimeDelta::minutes(45);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    #[default]
    Waiting,
    /// Its workloads are moving to other hosts.
    Emptying,
    Installing,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub node: String,
    #[serde(default)]
    pub state: StepState,
    /// When it got into this state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// The plan has begun a maintenance of the host, and ends it again.
    #[serde(default)]
    pub emptied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollingUpdate {
    pub version: String,
    /// Moves the workloads of a host away before it is updated, and back afterwards.
    #[serde(default)]
    pub empty_first: bool,
    pub started_by: String,
    pub started_utc: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_utc: Option<DateTime<Utc>>,
    pub steps: Vec<Step>,
}

impl Record for RollingUpdate {
    const KIND: &'static str = "rolling_update";

    fn key(&self) -> String {
        KEY.to_owned()
    }
}

/// What a host says about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Seen {
    online: bool,
    /// The version it runs. `None` if it did not answer.
    current: Option<String>,
    can_install: bool,
    /// Why its last installation did not work.
    failure: Option<String>,
    /// Whether nothing has to be moved away any more. Only asked while it is being emptied.
    is_empty: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Wait,
    Empty,
    Install,
    Done,
    Fail(String),
}

/// What to do next about the host of a step.
fn decide(plan: &RollingUpdate, step: &Step, seen: &Seen, now: DateTime<Utc>) -> Decision {
    let node = &step.node;
    let is_updated = seen.current.as_ref() == Some(&plan.version);
    let waited = step.since.map_or(TimeDelta::zero(), |since| now - since);
    match step.state {
        StepState::Done | StepState::Failed => Decision::Wait,
        _ if is_updated => Decision::Done,
        StepState::Waiting if !seen.online || seen.current.is_none() => {
            Decision::Fail(format!("node '{node}' does not answer"))
        }
        StepState::Waiting if !seen.can_install => Decision::Fail(format!(
            "node '{node}' cannot install updates by itself, because WhiteR VE was not installed \
             as a package there"
        )),
        StepState::Waiting if plan.empty_first && plan.steps.len() > 1 => Decision::Empty,
        StepState::Waiting => Decision::Install,
        StepState::Emptying if seen.is_empty => Decision::Install,
        StepState::Emptying if waited > EMPTY_TIMEOUT => Decision::Fail(format!(
            "node '{node}' could not be emptied, see the other notices for what does not move"
        )),
        StepState::Emptying => Decision::Wait,
        StepState::Installing => match &seen.failure {
            Some(failure) => Decision::Fail(format!("node '{node}' was not updated: {failure}")),
            None if waited > INSTALL_TIMEOUT => Decision::Fail(format!(
                "node '{node}' has not reported version {} in time",
                plan.version
            )),
            None => Decision::Wait,
        },
    }
}

/// The hosts in the order of their update. The one that decides comes last, because the plan
/// changes hands when it restarts.
fn order(mut nodes: Vec<String>, leader: &str) -> Vec<Step> {
    nodes.sort_by_key(|node| (node == leader, node.clone()));
    nodes.dedup();
    let step = |node| Step {
        node,
        state: StepState::Waiting,
        since: None,
        problem: None,
        emptied: false,
    };
    nodes.into_iter().map(step).collect()
}

#[derive(Deserialize)]
struct HostAnswer {
    current: String,
    #[serde(default)]
    can_install: bool,
    #[serde(default)]
    installation: Value,
}

impl AppState {
    /// Asks a host about itself. A host that does not answer is no reason to fail here.
    async fn see(&self, node: &str, views: &[NodeView]) -> Seen {
        let online =
            self.cluster.is_none() || views.iter().any(|view| view.name == node && view.online);
        if !online {
            return Seen::default();
        }
        let asked = self.call::<HostAnswer>(node, Method::GET, HOST_UPDATE, None, REASON);
        let Ok(answer) = asked.await else {
            return Seen {
                online,
                ..Seen::default()
            };
        };
        let failure = match answer.installation.get("state").and_then(Value::as_str) {
            Some("failed") => {
                let reason = answer.installation.get("reason").and_then(Value::as_str);
                Some(reason.unwrap_or("the installation failed").to_owned())
            }
            _ => None,
        };
        Seen {
            online,
            current: Some(answer.current),
            can_install: answer.can_install,
            failure,
            is_empty: false,
        }
    }

    fn change_step(
        &self,
        node: &str,
        change: impl Fn(&mut Step),
    ) -> Result<RollingUpdate, ApiError> {
        let now = Utc::now();
        let plan = self.store.change_record::<RollingUpdate>(KEY, |plan| {
            if let Some(step) = plan.steps.iter_mut().find(|step| step.node == node) {
                let before = step.state;
                change(step);
                if step.state != before {
                    step.since = Some(now);
                }
            }
            let is_done = |step: &Step| step.state == StepState::Done;
            if plan.steps.iter().all(is_done) && plan.finished_utc.is_none() {
                plan.finished_utc = Some(now);
            }
            Ok(())
        })?;
        Ok(plan)
    }

    /// Lets the host take its workloads back, if the plan has moved them away.
    fn end_emptying(&self, step: &Step) -> Result<(), ApiError> {
        if step.emptied {
            self.set_maintenance(&step.node, false, REASON)?;
        }
        Ok(())
    }

    /// Goes on with the update of the hosts. A duty of the leader.
    pub(crate) async fn roll_update(&self, views: &[NodeView]) -> Result<(), ApiError> {
        let Some(plan) = self.store.record::<RollingUpdate>(KEY)? else {
            self.orchestrator().report(ABOUT, None);
            return Ok(());
        };
        let is_open = |step: &&Step| step.state != StepState::Done;
        let Some(step) = plan.steps.iter().find(is_open) else {
            self.orchestrator().report(ABOUT, None);
            return Ok(());
        };
        if step.state == StepState::Failed {
            self.orchestrator().report(ABOUT, step.problem.clone());
            return Ok(());
        }
        self.orchestrator().report(ABOUT, None);
        let node = step.node.as_str();
        let mut seen = self.see(node, views).await;
        if step.state == StepState::Emptying {
            seen.is_empty = self.empty_host(node, MoveReason::Maintenance)?;
        }
        let decision = match decide(&plan, step, &seen, Utc::now()) {
            Decision::Install => {
                let version = Value::from(plan.version.clone());
                let body = Value::Object([("version".to_owned(), version)].into_iter().collect());
                let asked = self.call::<Value>(node, Method::POST, HOST_UPDATE, Some(body), REASON);
                match asked.await {
                    Ok(_) => Decision::Install,
                    Err(err) => Decision::Fail(format!("node '{node}' was not updated: {err}")),
                }
            }
            decision => decision,
        };
        match decision {
            Decision::Wait => {}
            Decision::Empty => {
                info!(node, "emptying a host for its update");
                let is_ours = self.node_settings(node)?.maintenance.is_none();
                self.set_maintenance(node, true, REASON)?;
                self.change_step(node, |step| {
                    step.state = StepState::Emptying;
                    step.emptied = is_ours;
                })?;
            }
            Decision::Install => {
                info!(node, version = plan.version, "a host installs an update");
                self.change_step(node, |step| step.state = StepState::Installing)?;
            }
            Decision::Done => {
                info!(node, version = plan.version, "a host is up to date");
                self.end_emptying(step)?;
                let plan = self.change_step(node, |step| {
                    step.state = StepState::Done;
                    step.emptied = false;
                })?;
                if plan.finished_utc.is_some() {
                    info!(version = plan.version, "all hosts are up to date");
                }
            }
            Decision::Fail(problem) => {
                warn!(node, problem, "the update of the hosts has stopped");
                self.end_emptying(step)?;
                self.change_step(node, |step| {
                    step.state = StepState::Failed;
                    step.emptied = false;
                    step.problem = Some(problem.clone());
                })?;
                self.orchestrator().report(ABOUT, Some(problem));
            }
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub(crate) struct NodeVersion {
    node: String,
    online: bool,
    /// What it runs. Missing if it does not answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct RollingView {
    #[serde(skip_serializing_if = "Option::is_none")]
    plan: Option<RollingUpdate>,
    nodes: Vec<NodeVersion>,
    /// The newer version that this host has found.
    #[serde(skip_serializing_if = "Option::is_none")]
    latest: Option<String>,
}

async fn view(state: &AppState) -> Result<RollingView, ApiError> {
    let views = state.node_views();
    let questions = views.iter().map(|view| async {
        let seen = state.see(&view.name, &views).await;
        NodeVersion {
            node: view.name.clone(),
            online: seen.online,
            version: seen.current,
        }
    });
    let mut nodes = futures_util::future::join_all(questions).await;
    nodes.sort_by(|a, b| a.node.cmp(&b.node));
    Ok(RollingView {
        plan: state.store.record(KEY)?,
        nodes,
        latest: state.updates.as_ref().and_then(|updates| updates.newer()),
    })
}

pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<RollingView>, ApiError> {
    auth.require_admin()?;
    Ok(Json(view(&state).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StartRequest {
    /// The one people have agreed to.
    version: String,
    #[serde(default)]
    empty_first: bool,
}

/// Starts updating all hosts, or starts again after a failure. Hosts that already run the
/// version are skipped.
pub(crate) async fn start(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(request): Json<StartRequest>,
) -> Result<Json<RollingView>, ApiError> {
    if crate::update::parse_version(&request.version).is_none() {
        return Err(ApiError::BadRequest("the version is not valid".to_owned()));
    }
    let target = format!("cluster to {}", request.version);
    let by = auth.username.clone();
    let change = move |state: AppState| async move {
        let updates = state.updates.clone().ok_or_else(|| {
            ApiError::Unsupported("this server does not look for updates".to_owned())
        })?;
        let newest = updates.newest_version().await?;
        if newest.as_ref() != Some(&request.version) {
            let version = &request.version;
            return Err(ApiError::Conflict(format!(
                "version {version} is not the newest one"
            )));
        }
        let known: Option<RollingUpdate> = state.store.record(KEY)?;
        let is_busy = known.is_some_and(|plan| {
            let has_failed = |step: &Step| step.state == StepState::Failed;
            plan.finished_utc.is_none() && !plan.steps.iter().any(has_failed)
        });
        if is_busy {
            return Err(ApiError::Conflict(
                "the hosts are being updated already".to_owned(),
            ));
        }
        let nodes = state.node_views().into_iter().map(|view| view.name);
        let plan = RollingUpdate {
            version: request.version,
            empty_first: request.empty_first,
            started_by: by,
            started_utc: Utc::now(),
            finished_utc: None,
            steps: order(nodes.collect(), &state.node),
        };
        state.store.put_record(&plan)?;
        state.lead_soon();
        Ok(Json(view(&state).await?))
    };
    administer(state, auth, "cluster.update", target, change).await
}

/// Stops going on. A host that is installing the update at this moment finishes that.
pub(crate) async fn stop(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Value>, ApiError> {
    let change = |state: AppState| async move {
        let plan: Option<RollingUpdate> = state.store.delete_record(KEY)?;
        for step in plan.iter().flat_map(|plan| &plan.steps) {
            state.end_emptying(step)?;
        }
        state.orchestrator().report(ABOUT, None);
        state.lead_soon();
        Ok(done())
    };
    administer(
        state,
        auth,
        "cluster.update_stop",
        "cluster".to_owned(),
        change,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(empty_first: bool, nodes: &[&str]) -> RollingUpdate {
        let nodes = nodes.iter().map(|node| (*node).to_owned());
        RollingUpdate {
            version: "1.2.0".to_owned(),
            empty_first,
            started_by: "admin".to_owned(),
            started_utc: Utc::now(),
            finished_utc: None,
            steps: order(nodes.collect(), "b"),
        }
    }

    fn seen(current: &str) -> Seen {
        Seen {
            online: true,
            current: Some(current.to_owned()),
            can_install: true,
            failure: None,
            is_empty: false,
        }
    }

    #[test]
    fn the_host_that_decides_comes_last() {
        let steps = plan(false, &["c", "b", "a", "a"]).steps;
        let names: Vec<&str> = steps.iter().map(|step| step.node.as_str()).collect();
        assert_eq!(names, ["a", "c", "b"]);
    }

    #[test]
    fn hosts_are_updated_step_by_step() {
        let now = Utc::now();
        let mut plan = plan(true, &["a", "b"]);
        let step = |state: StepState, minutes: i64| Step {
            node: "a".to_owned(),
            state,
            since: Some(now - TimeDelta::minutes(minutes)),
            problem: None,
            emptied: false,
        };
        let waiting = step(StepState::Waiting, 0);
        assert_eq!(
            decide(&plan, &waiting, &seen("1.1.0"), now),
            Decision::Empty
        );
        // A host that runs the version already is left alone.
        assert_eq!(decide(&plan, &waiting, &seen("1.2.0"), now), Decision::Done);
        let silent = Seen::default();
        assert!(matches!(
            decide(&plan, &waiting, &silent, now),
            Decision::Fail(_)
        ));
        let mut unpackaged = seen("1.1.0");
        unpackaged.can_install = false;
        let decision = decide(&plan, &waiting, &unpackaged, now);
        assert!(matches!(decision, Decision::Fail(problem) if problem.contains("package")));

        let emptying = step(StepState::Emptying, 10);
        assert_eq!(
            decide(&plan, &emptying, &seen("1.1.0"), now),
            Decision::Wait
        );
        let mut empty = seen("1.1.0");
        empty.is_empty = true;
        assert_eq!(decide(&plan, &emptying, &empty, now), Decision::Install);
        let stuck = step(StepState::Emptying, 121);
        assert!(matches!(
            decide(&plan, &stuck, &seen("1.1.0"), now),
            Decision::Fail(_)
        ));

        // While the daemon restarts, nobody answers.
        let installing = step(StepState::Installing, 5);
        assert_eq!(decide(&plan, &installing, &silent, now), Decision::Wait);
        assert_eq!(
            decide(&plan, &installing, &seen("1.1.0"), now),
            Decision::Wait
        );
        assert_eq!(
            decide(&plan, &installing, &seen("1.2.0"), now),
            Decision::Done
        );
        let mut broken = seen("1.1.0");
        broken.failure = Some("no space left".to_owned());
        let decision = decide(&plan, &installing, &broken, now);
        assert!(matches!(decision, Decision::Fail(problem) if problem.contains("no space left")));
        let late = step(StepState::Installing, 46);
        assert!(matches!(
            decide(&plan, &late, &seen("1.1.0"), now),
            Decision::Fail(_)
        ));

        // Nothing is moved away if people have not asked for it, or if there is nowhere to go.
        plan.empty_first = false;
        assert_eq!(
            decide(&plan, &waiting, &seen("1.1.0"), now),
            Decision::Install
        );
        let alone = super::RollingUpdate {
            steps: order(vec!["a".to_owned()], "a"),
            empty_first: true,
            ..plan
        };
        assert_eq!(
            decide(&alone, &waiting, &seen("1.1.0"), now),
            Decision::Install
        );
    }
}
