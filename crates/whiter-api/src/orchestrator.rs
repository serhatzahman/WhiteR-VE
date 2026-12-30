//! What a cluster does on its own. One host, the leader, decides for all of them: it empties
//! hosts, restarts workloads of failed ones, evens out the load, saves energy, and keeps the
//! calendar. A host without a cluster decides for itself.
//!
//! All plans are in the shared state, so that a new leader can go on where the old one stopped.
//! Everything that is carried out goes through the usual endpoints of the host concerned, and is
//! audited there as done by `system:<reason>`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::http::Method;
use chrono::{TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::{error, info, warn};
use uuid::Uuid;
use whiter_core::{
    CoreError, CoreResult, HostFile, NodeView, Record, Records, StopMode, Workload, WorkloadChange,
    WorkloadSnapshots, WorkloadStatus,
};
use whiter_ha::{
    CalendarAction, DrsMode, DrsSettings, EnergyDay, Maintenance, Move, MoveReason, NodeSettings,
    Priority, ScheduledAction, Standby, VApp, WorkloadPolicy,
};
use whiter_host::{HostControl, PowerAction, PowerState};

use crate::AppState;
use crate::cluster::describe_guest;
use crate::error::ApiError;
use crate::migration::MigrateRequest;
use crate::runtime::ExpiringMap;

/// More would slow down all of them.
const MAX_MOVES: usize = 2;
const TASK_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// A host that is asked about a task and does not answer this often has failed.
const TASK_ATTEMPTS: u32 = 15;
/// What has failed is not tried again before this.
const RETRY_PAUSE: Duration = Duration::from_secs(300);
const BALANCE_INTERVAL: Duration = Duration::from_secs(60);
/// Starting a host takes a while, and so does noticing that it has started.
const WAKE_REPEAT: Duration = Duration::from_secs(180);
/// Entries of the calendar that are overdue by more than this are skipped.
const MAX_DELAY: TimeDelta = TimeDelta::hours(1);
const FENCE_TIMEOUT_SECS: u64 = 10;
/// A workload that ends this often right after its start is left alone.
const MAX_RESTARTS: u32 = 5;
const STABLE_AFTER: Duration = Duration::from_secs(600);
const ENERGY_INTERVAL: Duration = Duration::from_secs(600);

struct Restarts {
    count: u32,
    last: Instant,
}

#[derive(Default)]
struct Energy {
    watt_hours: f64,
    since: Option<Instant>,
    measured: Duration,
}

/// Forgotten when the daemon restarts, which does no harm.
pub(crate) struct Orchestrator {
    /// Everything is decided one after the other.
    turns: tokio::sync::Mutex<()>,
    moving: Mutex<BTreeSet<u32>>,
    /// What people should know, by what it is about.
    problems: Mutex<BTreeMap<String, String>>,
    paused: ExpiringMap<String, ()>,
    waking: ExpiringMap<String, ()>,
    restarts: Mutex<HashMap<Uuid, Restarts>>,
    last_balance: Mutex<Option<Instant>>,
    energy: Mutex<Energy>,
}

impl Default for Orchestrator {
    fn default() -> Self {
        Self {
            turns: tokio::sync::Mutex::default(),
            moving: Mutex::default(),
            problems: Mutex::default(),
            paused: ExpiringMap::new(RETRY_PAUSE),
            waking: ExpiringMap::new(WAKE_REPEAT),
            restarts: Mutex::default(),
            last_balance: Mutex::default(),
            energy: Mutex::default(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // No critical section leaves the data half-updated, so poisoning carries no meaning.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Orchestrator {
    pub(crate) fn problems(&self) -> Vec<String> {
        lock(&self.problems).values().cloned().collect()
    }

    pub(crate) fn moving(&self) -> Vec<u32> {
        lock(&self.moving).iter().copied().collect()
    }

    pub(crate) fn report(&self, about: &str, problem: Option<String>) {
        let mut problems = lock(&self.problems);
        match problem {
            Some(problem) => {
                if problems.get(about) != Some(&problem) {
                    warn!(about, problem, "the cluster needs attention");
                }
                problems.insert(about.to_owned(), problem);
            }
            None => {
                problems.remove(about);
            }
        }
    }

    /// Someone has started the workload, so earlier failures do not count any more.
    pub(crate) fn forget_restarts(&self, workload: Uuid) {
        lock(&self.restarts).remove(&workload);
    }

    /// Whether the workload should be started now, counting the attempt.
    fn may_restart(&self, workload: Uuid) -> bool {
        let now = Instant::now();
        let mut restarts = lock(&self.restarts);
        let entry = restarts.entry(workload).or_insert(Restarts {
            count: 0,
            last: now,
        });
        if now.duration_since(entry.last) > STABLE_AFTER {
            entry.count = 0;
        }
        // 0, 10, 20, 40, ... seconds after the one before.
        let pause = match entry.count {
            0 => Duration::ZERO,
            count => Duration::from_secs(5) * 2u32.saturating_pow(count),
        };
        if entry.count >= MAX_RESTARTS || now.duration_since(entry.last) < pause {
            return false;
        }
        entry.count += 1;
        entry.last = now;
        true
    }

    fn has_given_up(&self, workload: Uuid) -> bool {
        let restarts = lock(&self.restarts);
        restarts
            .get(&workload)
            .is_some_and(|entry| entry.count >= MAX_RESTARTS)
    }
}

/// Copy of the files a host keeps for a workload, for the case that the host fails. The files
/// themselves are a secret of the host.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HostState {
    workload: Uuid,
    sha256: String,
}

impl Record for HostState {
    const KIND: &'static str = "host_state";

    fn key(&self) -> String {
        self.workload.to_string()
    }
}

fn host_state_secret(workload: Uuid) -> String {
    format!("vmstate/{workload}")
}

/// Password of the management controller of a host.
pub(crate) fn controller_secret(node: &str) -> String {
    format!("bmc/{node}")
}

fn reason_name(reason: MoveReason) -> &'static str {
    match reason {
        MoveReason::Rule | MoveReason::Balance => "drs",
        MoveReason::Maintenance => "maintenance",
        MoveReason::SaveEnergy => "energy",
        MoveReason::Failure => "high-availability",
    }
}

fn encode<T: Serialize>(value: &T) -> Result<Value, ApiError> {
    serde_json::to_value(value).map_err(|err| ApiError::Internal(err.to_string()))
}

/// Carrying things out.
impl AppState {
    pub(crate) fn orchestrator(&self) -> &Orchestrator {
        &self.runtime.orchestrator
    }

    /// Waits for the end of a background operation on some host.
    pub(crate) async fn wait_for_task(
        &self,
        node: &str,
        task: Uuid,
        reason: &'static str,
    ) -> Result<(), ApiError> {
        #[derive(Deserialize)]
        struct Seen {
            state: String,
            error: Option<String>,
        }
        let path = format!("/api/v1/tasks/{task}");
        let mut silent = 0;
        loop {
            match self
                .call::<Seen>(node, Method::GET, &path, None, reason)
                .await
            {
                Ok(seen) if seen.state == "completed" => return Ok(()),
                Ok(Seen {
                    state,
                    error: Some(error),
                }) if state == "failed" => return Err(ApiError::Conflict(error)),
                Ok(_) => silent = 0,
                Err(ApiError::Unavailable(_)) if silent < TASK_ATTEMPTS => silent += 1,
                Err(err) => return Err(err),
            }
            tokio::time::sleep(TASK_POLL_INTERVAL).await;
        }
    }

    async fn carry_out(&self, step: &Move, allow_restart: bool) -> Result<(), ApiError> {
        #[derive(Deserialize)]
        struct Started {
            id: Uuid,
        }
        let reason = reason_name(step.reason);
        let request = encode(&MigrateRequest {
            to: step.to.clone(),
            allow_restart,
        })?;
        let path = format!("/api/v1/workloads/{}/migrate", step.vmid);
        let task: Started = self
            .call(&step.from, Method::POST, &path, Some(request), reason)
            .await?;
        self.wait_for_task(&step.from, task.id, reason).await
    }

    /// Starts to move a workload unless it or too many others are moving. Returns whether it did.
    pub(crate) fn begin_move(&self, step: Move, allow_restart: bool) -> bool {
        let about = format!("workload {}", step.vmid);
        if self.orchestrator().paused.get(&about).is_some() {
            return false;
        }
        {
            let mut moving = lock(&self.orchestrator().moving);
            if moving.len() >= MAX_MOVES || !moving.insert(step.vmid) {
                return false;
            }
        }
        let state = self.clone();
        tokio::spawn(async move {
            let (vmid, to) = (step.vmid, step.to.clone());
            info!(vmid, from = step.from, to, reason = ?step.reason, "the cluster moves a workload");
            let result = state.carry_out(&step, allow_restart).await;
            let orchestrator = state.orchestrator();
            if result.is_ok()
                && step.reason == MoveReason::Maintenance
                && let Err(err) = state.note_evacuated(&step.from, step.workload)
            {
                warn!(vmid, error = %err, "the workload will not come back by itself");
            }
            let problem = result.err().map(|err| {
                orchestrator.paused.insert(about.clone(), ());
                format!("workload {vmid} could not move to '{to}': {err}")
            });
            orchestrator.report(&about, problem);
            lock(&orchestrator.moving).remove(&vmid);
        });
        true
    }

    pub(crate) fn change_node(
        &self,
        node: &str,
        change: impl Fn(&mut NodeSettings),
    ) -> CoreResult<NodeSettings> {
        self.store
            .upsert_record(NodeSettings::new(node), |settings| {
                change(settings);
                Ok(())
            })
    }

    /// Lets a host be emptied, or used again.
    pub(crate) fn set_maintenance(
        &self,
        node: &str,
        enabled: bool,
        by: &str,
    ) -> CoreResult<NodeSettings> {
        let now = Utc::now();
        self.change_node(node, |settings| {
            if !enabled {
                if let Some(ended) = settings.maintenance.take() {
                    settings.returning = ended.evacuated;
                }
            } else if settings.maintenance.is_none() {
                settings.maintenance = Some(Maintenance {
                    since: now,
                    requested_by: by.to_owned(),
                    // They were on their way back.
                    evacuated: std::mem::take(&mut settings.returning),
                });
            }
        })
    }

    /// Empties a host and switches it off.
    pub(crate) fn request_power_off(&self, node: &str, automatic: bool) -> CoreResult<()> {
        let now = Utc::now();
        self.change_node(node, |settings| {
            settings.standby.get_or_insert(Standby {
                since: now,
                automatic,
                waking_since: None,
            });
        })
        .map(|_| ())
    }

    pub(crate) fn require_host(&self) -> Result<&std::sync::Arc<dyn HostControl>, ApiError> {
        self.host.as_ref().ok_or_else(|| {
            ApiError::Unsupported("the physical host is not managed by this daemon".to_owned())
        })
    }

    async fn control_power(
        &self,
        settings: &NodeSettings,
        action: PowerAction,
    ) -> Result<(), ApiError> {
        let node = &settings.node;
        let host = self.require_host()?;
        if let Some(bmc) = &settings.bmc {
            let password = self.controller_password(node)?;
            return Ok(host.control_power(bmc, &password, action).await?);
        }
        match (&settings.wake_on_lan, action) {
            (Some(target), PowerAction::On) => Ok(host.wake(target).await?),
            _ => Err(ApiError::Unsupported(format!(
                "node '{node}' has no management controller that could do this"
            ))),
        }
    }

    fn controller_password(&self, node: &str) -> Result<zeroize::Zeroizing<String>, ApiError> {
        let password = self.store.host_secret(&controller_secret(node))?;
        password
            .and_then(|password| String::from_utf8(password.to_vec()).ok())
            .map(zeroize::Zeroizing::new)
            .ok_or_else(|| {
                ApiError::Conflict(format!(
                    "the password of the management controller of '{node}' is not known"
                ))
            })
    }

    pub(crate) async fn power_state(&self, node: &str) -> Result<PowerState, ApiError> {
        let Some(bmc) = self.node_settings(node)?.bmc else {
            return Err(ApiError::Unsupported(format!(
                "node '{node}' has no management controller"
            )));
        };
        let password = self.controller_password(node)?;
        Ok(self
            .require_host()?
            .controller_state(&bmc, &password)
            .await?)
    }

    pub(crate) async fn power_on(&self, node: &str) -> Result<(), ApiError> {
        let settings = self.node_settings(node)?;
        self.control_power(&settings, PowerAction::On).await?;
        let now = Utc::now();
        self.change_node(node, |settings| {
            if let Some(standby) = &mut settings.standby {
                standby.waking_since = Some(now);
            }
        })?;
        Ok(())
    }

    /// Cuts the power of a host and makes sure that this has worked.
    pub(crate) async fn cut_power(&self, node: &str) -> Result<(), ApiError> {
        const ATTEMPTS: u32 = 20;
        let settings = self.node_settings(node)?;
        self.control_power(&settings, PowerAction::ForceOff).await?;
        let host = self.require_host()?;
        let password = self.controller_password(node)?;
        if let Some(bmc) = &settings.bmc {
            for _ in 0..ATTEMPTS {
                if host.controller_state(bmc, &password).await? == PowerState::Off {
                    let now = Utc::now();
                    self.change_node(node, |settings| settings.confirmed_down = Some(now))?;
                    return Ok(());
                }
                tokio::time::sleep(TASK_POLL_INTERVAL).await;
            }
        }
        Err(ApiError::Unavailable(format!(
            "node '{node}' is still on although its power was cut"
        )))
    }

    /// Starts or stops the members of a vApp in their order.
    pub(crate) async fn run_vapp(&self, app: &VApp, start: bool) -> Result<(), ApiError> {
        let mut stages = app.stages();
        if !start {
            stages.reverse();
        }
        let last = stages.len().saturating_sub(1);
        for (index, (vmids, delay)) in stages.into_iter().enumerate() {
            let members = vmids
                .into_iter()
                .map(|vmid| self.switch(vmid, &app.project_id, start, "vapp"));
            let results = futures_util::future::join_all(members).await;
            results.into_iter().collect::<Result<Vec<()>, _>>()?;
            if start && index < last {
                tokio::time::sleep(Duration::from_secs(delay.into())).await;
            }
        }
        Ok(())
    }

    /// Starts or stops a workload of a project, wherever it is.
    async fn switch(
        &self,
        vmid: u32,
        project_id: &str,
        start: bool,
        reason: &'static str,
    ) -> Result<(), ApiError> {
        let workload = self.store.get_workload(vmid)?;
        let workload = workload
            // The number may belong to someone else by now.
            .filter(|workload| workload.project_id == project_id)
            .ok_or_else(|| ApiError::NotFound(format!("workload {vmid} not found")))?;
        let (wanted, action) = if start {
            (WorkloadStatus::Running, "start")
        } else {
            (WorkloadStatus::Stopped, "stop")
        };
        if workload.status == wanted {
            return Ok(());
        }
        let path = format!("/api/v1/workloads/{vmid}/{action}");
        self.call::<Value>(&workload.node, Method::POST, &path, None, reason)
            .await
            .map(|_| ())
    }
}

/// Duties of the leader.
impl AppState {
    /// Does what is due. Call this every few seconds.
    pub async fn lead(&self) {
        let _turn = self.orchestrator().turns.lock().await;
        if !self.is_in_charge() {
            lock(&self.orchestrator().problems).clear();
            return;
        }
        let views = self.node_views();
        let log = |what: &str, result: Result<(), ApiError>| {
            if let Err(err) = result {
                warn!(what, error = %err, "the cluster could not do something");
            }
        };
        log("failover", self.fail_over(&views).await);
        log("hosts", self.look_after_hosts(&views).await);
        log("calendar", self.run_calendar());
        log("update", self.roll_update(&views).await);
        let is_due = {
            let mut last = lock(&self.orchestrator().last_balance);
            let is_due = last.is_none_or(|last| last.elapsed() > BALANCE_INTERVAL);
            if is_due {
                *last = Some(Instant::now());
            }
            is_due
        };
        if is_due {
            log("balance", self.balance(&views).await);
        }
        log("notices", self.note_views(&views).map_err(ApiError::from));
    }

    /// Tells people which hosts do not answer, and what the cluster cannot solve.
    fn note_views(&self, views: &[NodeView]) -> CoreResult<()> {
        for view in views {
            let settings = self.node_settings(&view.name)?;
            let is_meant =
                settings.standby.is_some() || settings.maintenance.is_some() || settings.left;
            if view.online {
                self.note_host(&view.name, true)?;
            } else if view.lease_expired && !is_meant {
                self.note_host(&view.name, false)?;
            }
        }
        let problems = lock(&self.orchestrator().problems).clone();
        self.note_problems(&problems)
    }

    /// Does what is due without waiting for the next time.
    pub(crate) fn lead_soon(&self) {
        let state = self.clone();
        tokio::spawn(async move { state.lead().await });
    }

    /// Whether a host that does not answer has certainly stopped its workloads.
    async fn is_fenced(&self, settings: &NodeSettings) -> bool {
        if settings.confirmed_down.is_some() || settings.left || settings.fences_itself() {
            return true;
        }
        if settings.bmc.is_none() {
            return false;
        }
        let about = format!("fence {}", settings.node);
        if self.orchestrator().waking.get(&about).is_some() {
            return false;
        }
        self.orchestrator().waking.insert(about, ());
        match self.cut_power(&settings.node).await {
            Ok(()) => {
                warn!(
                    node = settings.node,
                    "the power of a host that does not answer was cut"
                );
                true
            }
            Err(err) => {
                warn!(node = settings.node, error = %err, "failed to cut the power of a host");
                false
            }
        }
    }

    /// Gives important workloads of failed hosts to others.
    async fn fail_over(&self, views: &[NodeView]) -> Result<(), ApiError> {
        if self.cluster.is_none() {
            return Ok(());
        }
        let policies: Vec<WorkloadPolicy> = self.store.records()?;
        for view in views {
            let about = format!("failure of {}", view.name);
            if !view.lease_expired {
                self.orchestrator().report(&about, None);
                continue;
            }
            let mut lost: Vec<(Priority, Workload)> = Vec::new();
            for workload in self.store.list_workloads()? {
                let policy = policies.iter().find(|p| p.workload == workload.id);
                if let Some(policy) = policy
                    && workload.node == view.name
                    && policy.high_availability
                    && policy.wanted
                    && workload.status != WorkloadStatus::Isolated
                {
                    lost.push((policy.priority, workload));
                }
            }
            if lost.is_empty() {
                self.orchestrator().report(&about, None);
                continue;
            }
            if !self.is_fenced(&self.node_settings(&view.name)?).await {
                let problem = format!(
                    "node '{}' does not answer, but its {} important workloads may still be \
                     running there: switch it off and confirm that",
                    view.name,
                    lost.len()
                );
                self.orchestrator().report(&about, Some(problem));
                continue;
            }
            lost.sort_by_key(|(priority, workload)| (std::cmp::Reverse(*priority), workload.vmid));
            let mut problems = Vec::new();
            for (_, workload) in lost {
                if let Err(err) = self.take_over(&workload, views) {
                    problems.push(format!("workload {}: {err}", workload.vmid));
                }
            }
            let problem = (!problems.is_empty()).then(|| {
                format!(
                    "node '{}' has failed, and some workloads could not be started elsewhere: {}",
                    view.name,
                    problems.join("; ")
                )
            });
            self.orchestrator().report(&about, problem);
        }
        Ok(())
    }

    /// Assigns a workload of a failed host to another one, which will notice that and start it.
    fn take_over(&self, workload: &Workload, views: &[NodeView]) -> CoreResult<()> {
        // An unfinished move of the failed host does not matter any more.
        let settled = Workload {
            migration: None,
            status: WorkloadStatus::Running,
            ..workload.clone()
        };
        let guest = describe_guest(&settled, None, None, &self.store.list_workloads()?);
        let pools = views
            .iter()
            .filter(|view| view.online)
            .filter_map(|view| view.status.as_ref())
            .flat_map(|status| &status.pools);
        let shared: BTreeSet<&String> = pools
            .filter(|pool| pool.shared)
            .map(|pool| &pool.name)
            .collect();
        if let Some(pool) = guest.pools.keys().find(|pool| !shared.contains(pool)) {
            return Err(CoreError::Conflict(format!(
                "its disks were only on the failed host, in pool '{pool}'"
            )));
        }
        let node = self.placement()?.place(&guest)?;
        warn!(
            vmid = workload.vmid,
            from = workload.node,
            to = node,
            "restarting a workload of a failed host elsewhere"
        );
        let change = WorkloadChange::TakenOver { node };
        self.store
            .update_workload(workload.vmid, workload.id, workload.revision, change)
            .map(|_| ())
    }

    /// Empties, switches off, and wakes hosts as planned.
    async fn look_after_hosts(&self, views: &[NodeView]) -> Result<(), ApiError> {
        for view in views {
            let settings = self.node_settings(&view.name)?;
            if view.online && settings.confirmed_down.is_some() {
                self.change_node(&view.name, |settings| settings.confirmed_down = None)?;
            }
            if let Some(standby) = &settings.standby {
                self.look_after_standby(view, standby).await?;
            } else if settings.maintenance.is_some() {
                self.empty_host(&view.name, MoveReason::Maintenance)?;
            } else if view.online && !settings.returning.is_empty() {
                self.bring_back(&settings)?;
            }
        }
        Ok(())
    }

    async fn look_after_standby(&self, view: &NodeView, standby: &Standby) -> Result<(), ApiError> {
        let node = &view.name;
        let about = format!("standby of {node}");
        let orchestrator = self.orchestrator();
        if standby.waking_since.is_some() {
            if view.online {
                info!(node, "a host is back");
                orchestrator.report(&about, None);
                self.change_node(node, |settings| settings.standby = None)?;
            } else if orchestrator.waking.get(node).is_none() {
                // Asked again after a while, because the first request may have been lost.
                orchestrator.waking.insert(node.clone(), ());
                let woken = self.power_on(node).await;
                let problem = woken
                    .err()
                    .map(|err| format!("node '{node}' cannot be woken: {err}"));
                orchestrator.report(&about, problem);
            }
            return Ok(());
        }
        if !view.online || !self.empty_host(node, MoveReason::SaveEnergy)? {
            return Ok(());
        }
        if orchestrator.waking.get(node).is_some() {
            return Ok(());
        }
        orchestrator.waking.insert(node.clone(), ());
        info!(node, "switching off an empty host");
        if let Some(cluster) = &self.cluster {
            // Otherwise the others would sooner lose their majority.
            cluster.retire(node).await?;
        }
        let path = "/internal/v1/power-off";
        let reason = reason_name(MoveReason::SaveEnergy);
        let asked = self.call::<Value>(node, Method::POST, path, None, reason);
        let problem = asked.await.err();
        let problem = problem.map(|err| format!("node '{node}' does not switch off: {err}"));
        orchestrator.report(&about, problem);
        Ok(())
    }

    /// Goes on with moving workloads away. Returns whether nothing has to be moved any more.
    pub(crate) fn empty_host(&self, node: &str, reason: MoveReason) -> Result<bool, ApiError> {
        let mut placement = self.placement()?;
        let is_running = |vmid: u32, placement: &whiter_ha::Placement| {
            placement.guest(vmid).is_some_and(|guest| guest.running)
        };
        let (moves, stuck) = placement.evacuate(node, reason);
        // Those that do not run stay where they are, unless nobody asked for the host to be off.
        let is_automatic = self
            .node_settings(node)?
            .standby
            .is_some_and(|standby| standby.automatic);
        let matters = |vmid: u32| is_automatic || is_running(vmid, &placement);
        let moves: Vec<Move> = moves.into_iter().filter(|m| matters(m.vmid)).collect();
        let stuck: Vec<String> = stuck
            .into_iter()
            .filter(|stuck| matters(stuck.vmid))
            // Those that are already moving will be gone soon.
            .filter(|stuck| {
                let workload = self.store.get_workload(stuck.vmid).ok().flatten();
                workload.is_none_or(|workload| workload.migration.is_none())
            })
            .map(|stuck| format!("workload {} {}", stuck.vmid, stuck.reason))
            .collect();
        let about = format!("emptying {node}");
        let problem = (!stuck.is_empty())
            .then(|| format!("node '{node}' cannot be emptied: {}", stuck.join("; ")));
        self.orchestrator().report(&about, problem);
        let is_empty = moves.is_empty() && stuck.is_empty() && {
            let workloads = self.store.list_workloads()?;
            !workloads
                .iter()
                .any(|workload| workload.node == node && matters(workload.vmid))
        };
        for step in moves {
            self.begin_move(step, true);
        }
        Ok(is_empty)
    }

    /// Returns what was moved away for a maintenance.
    fn bring_back(&self, settings: &NodeSettings) -> Result<(), ApiError> {
        let node = &settings.node;
        let workloads = self.store.list_workloads()?;
        let placement = self.placement()?;
        let mut settled = BTreeSet::new();
        for id in &settings.returning {
            let workload = workloads.iter().find(|workload| workload.id == *id);
            let Some(workload) = workload.filter(|workload| workload.node != *node) else {
                settled.insert(*id);
                continue;
            };
            let vmid = workload.vmid;
            if workload.migration.is_some() || self.orchestrator().moving().contains(&vmid) {
                continue;
            }
            let has_failed = {
                let about = format!("workload {vmid}");
                self.orchestrator().paused.get(&about).is_some()
            };
            if has_failed || placement.check(vmid, node, true).is_err() {
                // It runs where it is now, which is good enough.
                settled.insert(*id);
                continue;
            }
            let step = Move {
                workload: *id,
                vmid,
                from: workload.node.clone(),
                to: node.clone(),
                reason: MoveReason::Balance,
            };
            self.begin_move(step, true);
        }
        if !settled.is_empty() {
            self.change_node(node, |settings| {
                settings.returning.retain(|id| !settled.contains(id));
            })?;
        }
        Ok(())
    }

    pub(crate) fn drs_settings(&self) -> CoreResult<DrsSettings> {
        let settings = self.store.record(DrsSettings::KEY)?;
        Ok(settings.unwrap_or_default())
    }

    /// What DRS would move now. Nothing if it is switched off.
    pub(crate) fn recommended_moves(&self) -> Result<Vec<Move>, ApiError> {
        self.require_cluster()?;
        let settings = self.drs_settings()?;
        if settings.mode == DrsMode::Off {
            return Ok(Vec::new());
        }
        Ok(self.placement()?.balance(&settings))
    }

    async fn balance(&self, views: &[NodeView]) -> Result<(), ApiError> {
        let settings = self.drs_settings()?;
        if settings.mode != DrsMode::Automatic || self.cluster.is_none() {
            return Ok(());
        }
        let workloads = self.store.list_workloads()?;
        let is_busy = workloads.iter().any(|w| w.migration.is_some());
        if is_busy || !self.orchestrator().moving().is_empty() {
            return Ok(());
        }
        // Without a report nothing is known about the load.
        let is_unclear = |view: &NodeView| view.online && view.status.is_none();
        if views.iter().any(is_unclear) {
            return Ok(());
        }
        for step in self.placement()?.balance(&settings) {
            self.begin_move(step, false);
        }
        if settings.save_energy {
            self.save_energy(&settings, views).await?;
        }
        Ok(())
    }

    async fn save_energy(&self, drs: &DrsSettings, views: &[NodeView]) -> Result<(), ApiError> {
        const PAUSE: &str = "saving energy";
        let placement = self.placement()?;
        let mut standby = BTreeSet::new();
        let mut candidates = BTreeSet::new();
        for view in views {
            let settings = self.node_settings(&view.name)?;
            if let Some(plan) = &settings.standby {
                if plan.waking_since.is_some() || view.online {
                    // One change at a time.
                    return Ok(());
                }
                if plan.automatic {
                    standby.insert(view.name.clone());
                }
            } else if !settings.always_on && settings.can_be_woken() && view.name != self.node {
                candidates.insert(view.name.clone());
            }
        }
        if placement.needs_more_hosts(drs) {
            if let Some(node) = standby.first() {
                info!(node, "waking a host because more capacity is needed");
                self.power_on(node).await?;
            }
            return Ok(());
        }
        let orchestrator = self.orchestrator();
        if orchestrator.paused.get(&PAUSE.to_owned()).is_some() {
            return Ok(());
        }
        let found = placement.host_to_switch_off(drs, |host| candidates.contains(host));
        if let Some((node, _)) = found {
            info!(node, "a host is not needed and will be switched off");
            orchestrator.paused.insert(PAUSE.to_owned(), ());
            self.request_power_off(&node, true)?;
        }
        Ok(())
    }

    /// Starts what the calendar has planned until now.
    fn run_calendar(&self) -> Result<(), ApiError> {
        let now = Utc::now();
        for entry in self.store.records::<ScheduledAction>()? {
            if !entry.enabled {
                continue;
            }
            let Some(due) = entry.parsed()?.next_after(entry.done_until) else {
                continue;
            };
            if due > now {
                continue;
            }
            // Before it is carried out, so that nothing ever happens twice.
            let id = entry.id.to_string();
            self.store.change_record::<ScheduledAction>(&id, |entry| {
                entry.done_until = now;
                Ok(())
            })?;
            if now - due > MAX_DELAY {
                let missed = "no host was running at the time".to_owned();
                self.note_run(&id, Some(missed))?;
                continue;
            }
            info!(name = entry.name, "carrying out an entry of the calendar");
            let state = self.clone();
            tokio::spawn(async move {
                let problem = state.perform(&entry).await.err();
                let problem = problem.map(|err| err.to_string());
                if let Some(problem) = &problem {
                    warn!(
                        name = entry.name,
                        problem, "an entry of the calendar failed"
                    );
                }
                if let Err(err) = state.note_run(&id, problem) {
                    warn!(name = entry.name, error = %err, "failed to store the outcome");
                }
            });
        }
        Ok(())
    }

    fn note_run(&self, id: &str, problem: Option<String>) -> CoreResult<()> {
        let now = Utc::now();
        self.store
            .change_record::<ScheduledAction>(id, |entry| {
                entry.last_run = Some(now);
                entry.last_error.clone_from(&problem);
                Ok(())
            })
            .map(|_| ())
    }

    async fn perform(&self, entry: &ScheduledAction) -> Result<(), ApiError> {
        const REASON: &str = "calendar";
        let project = &entry.project_id;
        match &entry.action {
            CalendarAction::StartWorkloads { vmids } => self.switch_all(vmids, project, true).await,
            CalendarAction::StopWorkloads { vmids } => self.switch_all(vmids, project, false).await,
            CalendarAction::StartVapp { vapp } | CalendarAction::StopVapp { vapp } => {
                let app: Option<VApp> = self.store.record(&vapp.to_string())?;
                let app = app
                    .filter(|app| app.project_id == *project)
                    .ok_or_else(|| ApiError::NotFound("the vApp does not exist".to_owned()))?;
                let start = matches!(entry.action, CalendarAction::StartVapp { .. });
                self.run_vapp(&app, start).await
            }
            CalendarAction::EnterMaintenance { node } => {
                Ok(self.set_maintenance(node, true, REASON).map(|_| ())?)
            }
            CalendarAction::LeaveMaintenance { node } => {
                Ok(self.set_maintenance(node, false, REASON).map(|_| ())?)
            }
            CalendarAction::PowerOffNode { node } => Ok(self.request_power_off(node, false)?),
            CalendarAction::PowerOnNode { node } => self.power_on(node).await,
            CalendarAction::SaveEnergy { enabled } => {
                self.store
                    .upsert_record(DrsSettings::default(), |settings| {
                        settings.save_energy = *enabled;
                        if *enabled {
                            settings.mode = DrsMode::Automatic;
                        }
                        Ok(())
                    })?;
                Ok(())
            }
        }
    }

    /// Goes on after a failure, so that one workload does not keep the others from changing.
    async fn switch_all(
        &self,
        vmids: &BTreeSet<u32>,
        project: &str,
        start: bool,
    ) -> Result<(), ApiError> {
        let mut problems = Vec::new();
        for vmid in vmids {
            if let Err(err) = self.switch(*vmid, project, start, "calendar").await {
                problems.push(format!("workload {vmid}: {err}"));
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(ApiError::Conflict(problems.join("; ")))
        }
    }
}

/// Duties of every host.
impl AppState {
    fn policy_of(&self, workload: Uuid) -> CoreResult<Option<WorkloadPolicy>> {
        self.store.record(&workload.to_string())
    }

    /// Remembers whether people want the workload to run. Returns what was wanted before.
    pub(crate) fn note_wanted(&self, workload: Uuid, wanted: bool) -> CoreResult<bool> {
        self.orchestrator().forget_restarts(workload);
        let Some(policy) = self.policy_of(workload)? else {
            return Ok(wanted);
        };
        if policy.wanted != wanted {
            self.store
                .change_record::<WorkloadPolicy>(&workload.to_string(), |policy| {
                    policy.wanted = wanted;
                    Ok(())
                })?;
        }
        Ok(policy.wanted)
    }

    /// Forgets everything that belongs to a deleted workload.
    pub(crate) fn forget_policy(&self, workload: Uuid) -> CoreResult<()> {
        let key = workload.to_string();
        self.store.delete_record::<WorkloadSnapshots>(&key)?;
        if self.store.delete_record::<WorkloadPolicy>(&key)?.is_some() {
            self.store.delete_record::<HostState>(&key)?;
            self.store
                .delete_host_secret(&host_state_secret(workload))?;
        }
        self.forget_replication(workload)
    }

    /// Restarts important workloads that have ended by themselves. Call this regularly.
    pub async fn keep_running(&self) -> CoreResult<()> {
        if self.runtime.ups.is_closing() {
            return Ok(());
        }
        let policies: Vec<WorkloadPolicy> = self.store.records()?;
        let mut waiting = Vec::new();
        for policy in policies.iter().filter(|p| p.high_availability && p.wanted) {
            let workload = self.store.get_workload(policy.vmid)?;
            let is_down = |workload: &Workload| {
                workload.id == policy.workload
                    && self.is_local(workload)
                    && workload.migration.is_none()
                    && matches!(
                        workload.status,
                        WorkloadStatus::Stopped | WorkloadStatus::Error
                    )
            };
            if let Some(workload) = workload.filter(is_down) {
                waiting.push((policy, workload));
            }
        }
        waiting.sort_by_key(|(policy, _)| (std::cmp::Reverse(policy.priority), policy.vmid));
        for (policy, workload) in waiting {
            if self.runtime.is_busy(policy.vmid) {
                continue;
            }
            if self.orchestrator().may_restart(policy.workload) {
                self.start_by_itself(policy.vmid, "high-availability").await;
                if self.orchestrator().has_given_up(policy.workload) {
                    error!(
                        vmid = policy.vmid,
                        "a workload keeps ending right after its start and is left alone now"
                    );
                }
            } else if self.orchestrator().has_given_up(policy.workload) {
                self.note_down(&workload);
            }
        }
        Ok(())
    }

    async fn start_by_itself(&self, vmid: u32, reason: &'static str) {
        info!(vmid, reason, "starting a workload");
        let path = format!("/api/v1/workloads/{vmid}/start");
        let node = self.node.clone();
        let started = self.call::<Value>(&node, Method::POST, &path, None, reason);
        if let Err(err) = started.await {
            warn!(vmid, error = %err, "failed to start a workload");
        }
    }

    /// Starts the workloads that shall run whenever the host does. Call this once after the host
    /// itself has started.
    pub async fn start_after_boot(&self) -> CoreResult<()> {
        while !self.has_contact() {
            tokio::time::sleep(TASK_POLL_INTERVAL).await;
        }
        let mut policies: Vec<WorkloadPolicy> = self.store.records()?;
        policies.retain(|policy| policy.autostart && policy.wanted && !policy.high_availability);
        policies.sort_by_key(WorkloadPolicy::start_key);
        for policy in policies {
            let workload = self.store.get_workload(policy.vmid)?;
            let is_down = workload.is_some_and(|workload| {
                workload.id == policy.workload
                    && self.is_local(&workload)
                    && workload.status == WorkloadStatus::Stopped
            });
            if is_down {
                self.start_by_itself(policy.vmid, "autostart").await;
                // What starts next may need this one, a database for example.
                let wait = policy
                    .start_delay_secs
                    .min(WorkloadPolicy::MAX_START_DELAY_SECS);
                tokio::time::sleep(Duration::from_secs(u64::from(wait))).await;
            }
        }
        Ok(())
    }

    /// Starts what ran when this host was shut down, as [`Self::stop_for_shutdown`] has noted it,
    /// unless it has moved, changed, or runs already.
    /// Call this once after the host itself has started.
    pub async fn start_again(&self, stopped: &str) -> CoreResult<()> {
        let stopped = stopped.lines().filter_map(|line| {
            let (vmid, id) = line.split_once(' ')?;
            Some((vmid.parse::<u32>().ok()?, id.parse::<Uuid>().ok()?))
        });
        let policies: Vec<WorkloadPolicy> = self.store.records()?;
        let policy_of = |id: Uuid| policies.iter().find(|policy| policy.workload == id);
        let mut stopped: Vec<(u32, Uuid)> = stopped.collect();
        // Those that nobody has given a place start last.
        stopped.sort_by_key(|(vmid, id)| (policy_of(*id).map(WorkloadPolicy::start_key), *vmid));
        stopped.sort_by_key(|(_, id)| policy_of(*id).is_none());
        for (vmid, id) in stopped {
            let workload = self.store.get_workload(vmid)?;
            let is_down = workload.is_some_and(|workload| {
                workload.id == id
                    && self.is_local(&workload)
                    && workload.status == WorkloadStatus::Stopped
            });
            if is_down {
                self.start_by_itself(vmid, "ran before the host was shut down")
                    .await;
                let wait = policy_of(id).map_or(0, |policy| policy.start_delay_secs);
                let wait = wait.min(WorkloadPolicy::MAX_START_DELAY_SECS);
                tokio::time::sleep(Duration::from_secs(u64::from(wait))).await;
            }
        }
        Ok(())
    }

    /// Stores what other hosts need to start the important workloads of this one.
    pub async fn save_host_state(&self) -> CoreResult<()> {
        if self.cluster.is_none() {
            return Ok(());
        }
        for policy in self.store.records::<WorkloadPolicy>()? {
            let workload = self.store.get_workload(policy.vmid)?;
            let is_mine =
                |workload: &Workload| workload.id == policy.workload && self.is_local(workload);
            if !policy.high_availability || !workload.is_some_and(|w| is_mine(&w)) {
                continue;
            }
            let files = self
                .hypervisor
                .host_files(policy.vmid, policy.workload)
                .await?;
            let content = zeroize::Zeroizing::new(
                serde_json::to_vec(&files).map_err(|err| CoreError::Storage(err.to_string()))?,
            );
            let digest = Sha256::digest(content.as_slice());
            let sha256: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
            let key = policy.workload.to_string();
            let stored: Option<HostState> = self.store.record(&key)?;
            if stored.is_none_or(|stored| stored.sha256 != sha256) {
                let secret = host_state_secret(policy.workload);
                self.store.put_host_secret(&secret, &content)?;
                self.store.put_record(&HostState {
                    workload: policy.workload,
                    sha256,
                })?;
            }
        }
        Ok(())
    }

    /// The files of a workload that another host had.
    pub(crate) fn saved_host_state(&self, workload: Uuid) -> CoreResult<Vec<HostFile>> {
        let content = self.store.host_secret(&host_state_secret(workload))?;
        let Some(content) = content else {
            return Ok(Vec::new());
        };
        serde_json::from_slice(&content)
            .map_err(|err| CoreError::Storage(format!("the saved files are damaged: {err}")))
    }

    fn guarded_workloads(&self) -> CoreResult<Vec<Workload>> {
        let policies: Vec<WorkloadPolicy> = self.store.records()?;
        let mut workloads = self.local_workloads()?;
        workloads.retain(|workload| {
            let policy = policies.iter().find(|p| p.workload == workload.id);
            policy.is_some_and(|policy| policy.high_availability)
        });
        Ok(workloads)
    }

    /// Whether other hosts may restart workloads that run here at the moment.
    pub async fn needs_guarding(&self) -> CoreResult<bool> {
        if self.cluster.is_none() {
            return Ok(false);
        }
        let running = self.hypervisor.list_running().await?;
        let guarded = self.guarded_workloads()?;
        Ok(guarded.iter().any(|w| running.contains(&w.vmid)))
    }

    /// Stops the important workloads if the other hosts will soon start them, because this one
    /// has lost contact to them. Fails if that does not work, and then the host must not go on.
    pub async fn fence(&self) -> CoreResult<()> {
        let Some(cluster) = &self.cluster else {
            return Ok(());
        };
        // After a restart of the daemon the lease it had before still counts.
        let started = self.runtime.started + cluster.lease().duration;
        let now = Instant::now();
        if cluster.lease_until().max(started) > now || !self.needs_guarding().await? {
            return Ok(());
        }
        error!("this host has lost contact to the cluster and stops its important workloads");
        self.stop_guarded().await
    }

    /// Stops all workloads that other hosts could start.
    pub async fn stop_guarded(&self) -> CoreResult<()> {
        let running = self.hypervisor.list_running().await?;
        let mut guarded = self.guarded_workloads()?;
        guarded.retain(|workload| running.contains(&workload.vmid));
        let stops = guarded.iter().map(|workload| {
            self.hypervisor.stop_workload(
                workload.vmid,
                workload.id,
                StopMode::Force,
                FENCE_TIMEOUT_SECS,
            )
        });
        let results = futures_util::future::join_all(stops).await;
        for (workload, result) in guarded.iter().zip(results) {
            if let Err(err) = result {
                error!(vmid = workload.vmid, error = %err, "failed to stop a workload");
            }
        }
        // What counts is that they are gone, whatever the reason.
        if self.needs_guarding().await? {
            return Err(CoreError::Hypervisor(
                "important workloads are still running".to_owned(),
            ));
        }
        Ok(())
    }

    /// Whether the cluster counts on this host. Always true for hosts of their own.
    pub fn has_contact(&self) -> bool {
        self.ensure_in_contact().is_ok()
    }

    /// Workloads must not start here if the others could consider this host as failed.
    pub(crate) fn ensure_in_contact(&self) -> Result<(), ApiError> {
        if self.runtime.ups.is_closing() {
            return Err(ApiError::Unavailable(
                "this host is about to switch itself off, because its battery is almost empty"
                    .to_owned(),
            ));
        }
        match &self.cluster {
            Some(cluster) if cluster.lease_until() <= Instant::now() => Err(ApiError::Unavailable(
                "this host has no contact to the cluster at the moment".to_owned(),
            )),
            _ => Ok(()),
        }
    }

    /// Adds the current power draw to the statistics. Call this regularly.
    pub fn note_power(&self) -> CoreResult<()> {
        let watts = self.runtime.last_status().and_then(|status| status.watts);
        let (watt_hours, measured) = {
            let mut energy = lock(&self.orchestrator().energy);
            let now = Instant::now();
            let elapsed = energy
                .since
                .replace(now)
                .map(|then| now.duration_since(then));
            if let (Some(watts), Some(elapsed)) = (watts, elapsed) {
                energy.watt_hours += f64::from(watts) * elapsed.as_secs_f64() / 3600.0;
                energy.measured += elapsed;
            }
            if energy.measured < ENERGY_INTERVAL {
                return Ok(());
            }
            let sum = (energy.watt_hours, energy.measured);
            energy.watt_hours = 0.0;
            energy.measured = Duration::ZERO;
            sum
        };
        let today = EnergyDay::new(&self.node, Utc::now().date_naive());
        self.store
            .upsert_record(today, |day| {
                day.add(watt_hours, measured.as_secs());
                Ok(())
            })
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workloads_that_keep_failing_are_left_alone() {
        let orchestrator = Orchestrator::default();
        let id = Uuid::new_v4();
        assert!(orchestrator.may_restart(id));
        // The next attempt has to wait.
        assert!(!orchestrator.may_restart(id));
        for _ in 1..MAX_RESTARTS {
            if let Some(entry) = lock(&orchestrator.restarts).get_mut(&id)
                && let Some(earlier) = entry.last.checked_sub(Duration::from_secs(400))
            {
                entry.last = earlier;
            }
            assert!(orchestrator.may_restart(id));
        }
        assert!(orchestrator.has_given_up(id));
        assert!(!orchestrator.may_restart(id));
        orchestrator.forget_restarts(id);
        assert!(orchestrator.may_restart(id));
    }
}
