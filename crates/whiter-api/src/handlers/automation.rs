//! What happens to workloads without anyone asking: restarts after failures, groups that start in
//! order, and the calendar. In a cluster the leader answers for vApps and the calendar.

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;
use uuid::Uuid;
use whiter_core::{Record, Records, SelfFencing, Workload, WorkloadStatus, validate_project_id};
use whiter_ha::{CalendarAction, Priority, ScheduledAction, VApp, VAppMember, WorkloadPolicy};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::cluster::describe_guest;
use crate::error::ApiError;
use crate::handlers::jit::{
    ACTION_CREATE_SCHEDULE, ACTION_STOP_VAPP, schedule_target, vapp_target,
};
use crate::handlers::workloads::{JitQuery, audit_target, not_found};
use crate::runtime::detached;
use crate::tasks::Task;

/// Runs a change of something that belongs to a project, audited.
async fn change_project<T, F>(
    state: AppState,
    auth: AuthContext,
    project: &str,
    action: &'static str,
    target: String,
    change: impl FnOnce(AppState) -> F + Send + 'static,
) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    let permission = require_project(&auth, project);
    state.audit_denial(&auth, project, action, &target, permission)?;
    let project = project.to_owned();
    detached(async move {
        let scope = AuditScope::begin(&state, &auth, &project, action, &target)?;
        scope.finish(change(state.clone()).await)
    })
    .await
}

/// `*` stands for what only administrators may do.
fn require_project(auth: &AuthContext, project: &str) -> Result<(), ApiError> {
    if project == "*" {
        auth.require_admin()
    } else {
        auth.require_operator_for_project(project)
    }
}

#[derive(Serialize)]
pub(crate) struct PolicyView {
    #[serde(flatten)]
    policy: WorkloadPolicy,
    /// What could keep the workload from being restarted after a failure of its host.
    warnings: Vec<String>,
}

impl AppState {
    fn accessible_workload(&self, auth: &AuthContext, vmid: u32) -> Result<Workload, ApiError> {
        self.store
            .get_workload(vmid)?
            .filter(|workload| auth.can_access_project(&workload.project_id))
            .ok_or_else(|| not_found(vmid))
    }

    pub(super) fn policy_or_default(
        &self,
        workload: &Workload,
    ) -> Result<WorkloadPolicy, ApiError> {
        let stored = self.store.record(&workload.id.to_string())?;
        Ok(stored.unwrap_or_else(|| WorkloadPolicy {
            workload: workload.id,
            vmid: workload.vmid,
            high_availability: false,
            autostart: false,
            priority: Priority::Normal,
            pinned: false,
            wanted: workload.status == WorkloadStatus::Running,
            start_order: 0,
            start_delay_secs: 0,
        }))
    }

    fn view_policy(&self, workload: &Workload) -> Result<PolicyView, ApiError> {
        let policy = self.policy_or_default(workload)?;
        let warnings = if policy.high_availability {
            self.failover_warnings(workload)?
        } else {
            Vec::new()
        };
        Ok(PolicyView { policy, warnings })
    }

    fn failover_warnings(&self, workload: &Workload) -> Result<Vec<String>, ApiError> {
        if self.cluster.is_none() {
            return Ok(vec![
                "this host is on its own, so the workload is only restarted here".to_owned(),
            ]);
        }
        let mut warnings = Vec::new();
        let views = self.node_views();
        let view = views.iter().find(|view| view.name == workload.node);
        let pools = view
            .and_then(|view| view.status.as_ref())
            .map(|status| status.pools.as_slice())
            .unwrap_or_default();
        let guest = describe_guest(workload, None, None, &[]);
        for name in guest.pools.keys() {
            let is_shared = pools.iter().any(|pool| pool.name == *name && pool.shared);
            if !is_shared {
                warnings.push(format!(
                    "pool '{name}' is only on node '{}', so the disks are lost with it",
                    workload.node
                ));
            }
        }
        if let Some(reason) = guest.stuck.filter(|_| workload.migration.is_none()) {
            warnings.push(format!("the workload {reason}"));
        }
        let settings = self.node_settings(&workload.node)?;
        if settings.self_fencing != SelfFencing::Watchdog && settings.bmc.is_none() {
            warnings.push(format!(
                "node '{}' has neither a watchdog nor a management controller, so someone has to \
                 confirm that it is off before its workloads are restarted",
                workload.node
            ));
        }
        Ok(warnings)
    }
}

pub(crate) async fn get_policy(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<PolicyView>, ApiError> {
    let workload = state.accessible_workload(&auth, vmid)?;
    Ok(Json(state.view_policy(&workload)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PolicyRequest {
    #[serde(default)]
    high_availability: bool,
    #[serde(default)]
    autostart: bool,
    #[serde(default)]
    priority: Priority,
    #[serde(default)]
    pinned: bool,
    /// Left as it is when missing, so that older clients do not reset it.
    start_order: Option<u16>,
    start_delay_secs: Option<u32>,
}

/// Any host can do this, because it must also be possible while the workload's host is down.
pub(crate) async fn put_policy(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(req): Json<PolicyRequest>,
) -> Result<Json<PolicyView>, ApiError> {
    const ACTION: &str = "workload.policy";
    let workload = state.accessible_workload(&auth, vmid)?;
    if req.priority == Priority::High {
        // It would push the workloads of other projects aside.
        let target = audit_target(&workload);
        let permission = auth.require_admin();
        state.audit_denial(&auth, &workload.project_id, ACTION, &target, permission)?;
    }
    let longest = WorkloadPolicy::MAX_START_DELAY_SECS;
    if req.start_delay_secs.is_some_and(|secs| secs > longest) {
        return Err(ApiError::BadRequest(format!(
            "the wait after a start can be {longest} seconds at most"
        )));
    }
    let project = workload.project_id.clone();
    let target = audit_target(&workload);
    let change = move |state: AppState| async move {
        let initial = state.policy_or_default(&workload)?;
        state.store.upsert_record(initial, |policy| {
            policy.high_availability = req.high_availability;
            policy.autostart = req.autostart;
            policy.priority = req.priority;
            policy.pinned = req.pinned;
            if let Some(order) = req.start_order {
                policy.start_order = order;
            }
            if let Some(secs) = req.start_delay_secs {
                policy.start_delay_secs = secs;
            }
            Ok(())
        })?;
        // Its host has forgotten the policy already if the workload was just deleted.
        let current = state.store.get_workload(vmid)?;
        if current.is_none_or(|current| current.id != workload.id) {
            state.forget_policy(workload.id)?;
            return Err(not_found(vmid));
        }
        if req.high_availability
            && state.is_local(&workload)
            && let Err(err) = state.save_host_state().await
        {
            warn!(vmid, error = %err, "failed to save the files of a workload, trying again later");
        }
        Ok(Json(state.view_policy(&workload)?))
    };
    change_project(state, auth, &project, ACTION, target, change).await
}

fn find<T: Record>(state: &AppState, id: Uuid, what: &str) -> Result<T, ApiError> {
    let found = state.store.record::<T>(&id.to_string())?;
    found.ok_or_else(|| ApiError::NotFound(format!("{what} {id} not found")))
}

/// Fails unless all of them exist and belong to the project.
fn ensure_in_project<'a>(
    state: &AppState,
    project: &str,
    vmids: impl IntoIterator<Item = &'a u32>,
) -> Result<(), ApiError> {
    for vmid in vmids {
        let workload = state.store.get_workload(*vmid)?;
        if workload.is_none_or(|workload| workload.project_id != project) {
            return Err(ApiError::BadRequest(format!(
                "there is no workload {vmid} in project '{project}'"
            )));
        }
    }
    Ok(())
}

fn find_vapp(state: &AppState, auth: &AuthContext, id: Uuid) -> Result<VApp, ApiError> {
    let app: VApp = find(state, id, "vApp")?;
    if auth.can_access_project(&app.project_id) {
        Ok(app)
    } else {
        Err(ApiError::NotFound(format!("vApp {id} not found")))
    }
}

pub(crate) async fn list_vapps(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<VApp>>, ApiError> {
    let mut apps: Vec<VApp> = state.store.records()?;
    apps.retain(|app| auth.can_access_project(&app.project_id));
    Ok(Json(apps))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VAppRequest {
    project_id: String,
    name: String,
    members: Vec<VAppMember>,
}

impl VAppRequest {
    fn into_vapp(self, id: Uuid, state: &AppState) -> Result<VApp, ApiError> {
        let app = VApp {
            id,
            project_id: self.project_id,
            name: self.name,
            members: self.members,
        };
        app.validate()?;
        let vmids: BTreeSet<u32> = app.members.iter().map(|member| member.vmid).collect();
        ensure_in_project(state, &app.project_id, &vmids)?;
        Ok(app)
    }
}

pub(crate) async fn create_vapp(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<VAppRequest>,
) -> Result<(StatusCode, Json<VApp>), ApiError> {
    let id = Uuid::new_v4();
    let project = req.project_id.clone();
    validate_project_id(&project)?;
    let change = move |state: AppState| async move {
        let app = req.into_vapp(id, &state)?;
        state.store.create_record(&app)?;
        Ok((StatusCode::CREATED, Json(app)))
    };
    let target = format!("vapp/{id}");
    change_project(state, auth, &project, "vapp.create", target, change).await
}

pub(crate) async fn put_vapp(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
    Json(req): Json<VAppRequest>,
) -> Result<Json<VApp>, ApiError> {
    let project = find_vapp(&state, &auth, id)?.project_id;
    if req.project_id != project {
        return Err(ApiError::BadRequest(
            "a vApp stays in its project".to_owned(),
        ));
    }
    let change = move |state: AppState| async move {
        let app = req.into_vapp(id, &state)?;
        let changed = state
            .store
            .change_record::<VApp>(&id.to_string(), |known| {
                known.name.clone_from(&app.name);
                known.members.clone_from(&app.members);
                Ok(())
            })?;
        Ok(Json(changed))
    };
    let target = format!("vapp/{id}");
    change_project(state, auth, &project, "vapp.update", target, change).await
}

/// Deletes the group, not the workloads in it.
pub(crate) async fn delete_vapp(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<VApp>, ApiError> {
    let app = find_vapp(&state, &auth, id)?;
    let project = app.project_id.clone();
    let change = move |state: AppState| async move {
        state.store.delete_record::<VApp>(&id.to_string())?;
        Ok(Json(app))
    };
    let target = format!("vapp/{id}");
    change_project(state, auth, &project, "vapp.delete", target, change).await
}

pub(crate) async fn start_vapp(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "vapp.start";
    let app = find_vapp(&state, &auth, id)?;
    let (project, target) = (app.project_id.clone(), format!("vapp/{id}"));
    let permission = auth.require_operator_for_project(&project);
    state.audit_denial(&auth, &project, ACTION, &target, permission)?;
    let scope = AuditScope::begin(&state, &auth, &project, ACTION, &target)?;
    let tasks = state.runtime.tasks.clone();
    Ok(tasks.spawn(scope, |_| async move { state.run_vapp(&app, true).await }))
}

/// One ticket is enough for all members.
pub(crate) async fn stop_vapp(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    let app = find_vapp(&state, &auth, id)?;
    let (project, target) = (app.project_id.clone(), format!("vapp/{id}"));
    let permission = auth.require_operator_for_project(&project);
    state.audit_denial(&auth, &project, ACTION_STOP_VAPP, &target, permission)?;
    let ticket = state.required_jit_ticket(&auth, &headers, query.jit_approval_id);
    let ticket = state.audit_denial(&auth, &project, ACTION_STOP_VAPP, &target, ticket)?;
    let mut scope = AuditScope::begin(&state, &auth, &project, ACTION_STOP_VAPP, &target)?;
    if let Some(ticket) = ticket {
        let approved = vapp_target(&app);
        let used = state.consume_jit_ticket(ticket, &auth, &project, ACTION_STOP_VAPP, &approved);
        if let Err(err) = used {
            return scope.finish(Err(err));
        }
        scope.mark_jit_approved();
    }
    let tasks = state.runtime.tasks.clone();
    Ok(tasks.spawn(scope, |_| async move { state.run_vapp(&app, false).await }))
}

#[derive(Serialize)]
pub(crate) struct ScheduleView {
    #[serde(flatten)]
    entry: ScheduledAction,
    next_run: Option<DateTime<Utc>>,
    /// In the time zone of the entry.
    next_run_local: Option<String>,
}

impl From<ScheduledAction> for ScheduleView {
    fn from(entry: ScheduledAction) -> Self {
        let calendar = entry.parsed().ok().filter(|_| entry.enabled);
        let next = calendar.and_then(|calendar| {
            let next = calendar.next_after(entry.done_until)?;
            Some((next, calendar.local(next)))
        });
        let (next_run, next_run_local) = next.unzip();
        Self {
            entry,
            next_run,
            next_run_local,
        }
    }
}

fn may_see(auth: &AuthContext, entry: &ScheduledAction) -> bool {
    if entry.project_id == "*" {
        auth.require_admin().is_ok()
    } else {
        auth.can_access_project(&entry.project_id)
    }
}

fn find_schedule(
    state: &AppState,
    auth: &AuthContext,
    id: Uuid,
) -> Result<ScheduledAction, ApiError> {
    let entry: ScheduledAction = find(state, id, "entry")?;
    if may_see(auth, &entry) {
        Ok(entry)
    } else {
        Err(ApiError::NotFound(format!("entry {id} not found")))
    }
}

pub(crate) async fn list_schedules(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<ScheduleView>>, ApiError> {
    let mut entries: Vec<ScheduledAction> = state.store.records()?;
    entries.retain(|entry| may_see(&auth, entry));
    Ok(Json(entries.into_iter().map(ScheduleView::from).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScheduleRequest {
    /// Not needed for hosts.
    #[serde(default)]
    project_id: Option<String>,
    name: String,
    /// Minute, hour, day, month, and day of the week.
    calendar: String,
    /// Such as `Europe/Istanbul`.
    timezone: String,
    action: CalendarAction,
}

/// Whether the action stops something that runs. People approve that once, when the entry is made.
fn is_destructive(action: &CalendarAction) -> bool {
    matches!(
        action,
        CalendarAction::StopWorkloads { .. }
            | CalendarAction::StopVapp { .. }
            | CalendarAction::PowerOffNode { .. }
    )
}

pub(crate) async fn create_schedule(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Json(req): Json<ScheduleRequest>,
) -> Result<(StatusCode, Json<ScheduleView>), ApiError> {
    const ACTION: &str = ACTION_CREATE_SCHEDULE;
    let now = Utc::now();
    let entry = ScheduledAction {
        id: Uuid::new_v4(),
        project_id: req.project_id.unwrap_or_else(|| "*".to_owned()),
        name: req.name,
        calendar: req.calendar,
        timezone: req.timezone,
        action: req.action,
        enabled: true,
        done_until: now,
        last_run: None,
        last_error: None,
    };
    entry.validate()?;
    let (project, target) = (entry.project_id.clone(), format!("schedule/{}", entry.id));
    let permission = require_project(&auth, &project);
    state.audit_denial(&auth, &project, ACTION, &target, permission)?;
    match &entry.action {
        CalendarAction::StartWorkloads { vmids } | CalendarAction::StopWorkloads { vmids } => {
            ensure_in_project(&state, &project, vmids)?;
        }
        CalendarAction::StartVapp { vapp } | CalendarAction::StopVapp { vapp } => {
            if find_vapp(&state, &auth, *vapp)?.project_id != project {
                return Err(ApiError::BadRequest(
                    "the vApp belongs to another project".to_owned(),
                ));
            }
        }
        CalendarAction::EnterMaintenance { node }
        | CalendarAction::LeaveMaintenance { node }
        | CalendarAction::PowerOffNode { node }
        | CalendarAction::PowerOnNode { node } => state.require_node(node)?,
        CalendarAction::SaveEnergy { .. } => {}
    }
    let ticket = if is_destructive(&entry.action) {
        let ticket = state.required_jit_ticket(&auth, &headers, query.jit_approval_id);
        state.audit_denial(&auth, &project, ACTION, &target, ticket)?
    } else {
        None
    };
    let mut scope = AuditScope::begin(&state, &auth, &project, ACTION, &target)?;
    if let Some(ticket) = ticket {
        let approved = schedule_target(&entry.name);
        let used = state.consume_jit_ticket(ticket, &auth, &project, ACTION, &approved);
        if let Err(err) = used {
            return scope.finish(Err(err));
        }
        scope.mark_jit_approved();
    }
    let created = state.store.create_record(&entry).map_err(ApiError::from);
    scope.finish(created.map(|()| (StatusCode::CREATED, Json(entry.into()))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScheduleChange {
    enabled: bool,
}

/// Everything else needs a new entry, because it may have to be approved.
pub(crate) async fn set_schedule_enabled(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
    Json(req): Json<ScheduleChange>,
) -> Result<Json<ScheduleView>, ApiError> {
    let project = find_schedule(&state, &auth, id)?.project_id;
    let change = move |state: AppState| async move {
        let now = Utc::now();
        let entry = state
            .store
            .change_record::<ScheduledAction>(&id.to_string(), |entry| {
                if req.enabled && !entry.enabled {
                    // What was missed in the meantime does not count.
                    entry.done_until = now;
                }
                entry.enabled = req.enabled;
                Ok(())
            })?;
        Ok(Json(entry.into()))
    };
    let target = format!("schedule/{id}");
    change_project(state, auth, &project, "schedule.update", target, change).await
}

pub(crate) async fn delete_schedule(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let project = find_schedule(&state, &auth, id)?.project_id;
    let change = move |state: AppState| async move {
        state
            .store
            .delete_record::<ScheduledAction>(&id.to_string())?;
        Ok(crate::cluster::done())
    };
    let target = format!("schedule/{id}");
    change_project(state, auth, &project, "schedule.delete", target, change).await
}
