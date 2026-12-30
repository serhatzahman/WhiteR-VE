//! Just-In-Time approval tickets for destructive operations.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use uuid::Uuid;
use whiter_core::{CoreError, JitApproval, JitApprovalStatus, NoticeKind, Records};
use whiter_ha::VApp;

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::{AuthContext, HEADER_JIT_APPROVAL};
use crate::error::ApiError;

pub(crate) const ACTION_DELETE: &str = "workload.delete";
pub(crate) const ACTION_STOP: &str = "workload.stop";
pub(crate) const ACTION_ISOLATE: &str = "workload.isolate";
/// Detaching a disk, which destroys its content.
pub(crate) const ACTION_DETACH: &str = "workload.detach";
/// Loses what the workload has written since then.
pub(crate) const ACTION_RESTORE_SNAPSHOT: &str = "workload.restore_snapshot";
pub(crate) const ACTION_DELETE_SNAPSHOT: &str = "workload.delete_snapshot";
/// Opening a shell in a container.
pub(crate) const ACTION_EXEC: &str = "workload.exec";

/// Stopping all members of a vApp.
pub(crate) const ACTION_STOP_VAPP: &str = "vapp.stop";
/// Making an entry in the calendar that stops something.
pub(crate) const ACTION_CREATE_SCHEDULE: &str = "schedule.create";
/// Switching a host off or restarting it.
pub(crate) const ACTION_POWER_OFF: &str = "node.power_off";
pub(crate) const ACTION_REMOVE_NODE: &str = "node.remove";
/// Claiming that a host is off, after which its workloads start elsewhere.
pub(crate) const ACTION_CONFIRM_DOWN: &str = "node.confirm_down";

/// Deleting the copies of a workload of another site.
pub(crate) const ACTION_DELETE_REPLICA: &str = "replica.delete";

pub(crate) const ACTION_DELETE_BACKUP: &str = "backup.delete";
/// Forgetting the key without which nobody can read the backups.
pub(crate) const ACTION_FORGET_REPOSITORY: &str = "backup.forget_repository";

const TARGET_PREFIX: &str = "workload:";

pub(crate) fn node_target(node: &str) -> String {
    format!("node:{node}")
}

pub(crate) fn replica_target(source: &str, workload: Uuid) -> String {
    format!("replica:{source}/{workload}")
}

pub(crate) fn backup_target(repository: &str, workload: Uuid, point: Uuid) -> String {
    format!("backup:{repository}/{workload}/{point}")
}

pub(crate) fn repository_target(name: &str) -> String {
    format!("repository:{name}")
}

pub(crate) fn vapp_target(app: &VApp) -> String {
    format!("vapp:{}", app.id)
}

/// Uses the name, because the entry does not exist when the ticket is requested.
pub(crate) fn schedule_target(name: &str) -> String {
    format!("schedule:{name}")
}

/// Ticket target naming one workload, or one of its devices. It uses the UUID because a `vmid` can
/// be reused by another workload while the ticket is still valid.
pub(crate) fn jit_target(workload_id: Uuid, device_id: Option<&str>) -> String {
    match device_id {
        Some(device) => format!("{TARGET_PREFIX}{workload_id}/{device}"),
        None => format!("{TARGET_PREFIX}{workload_id}"),
    }
}

impl AppState {
    /// Returns the ticket the caller supplied for a destructive operation, or `None` if tickets
    /// are not required.
    pub(crate) fn required_jit_ticket(
        &self,
        auth: &AuthContext,
        headers: &HeaderMap,
        explicit: Option<Uuid>,
    ) -> Result<Option<Uuid>, ApiError> {
        if !self.require_jit_for_destructive || auth.is_system {
            return Ok(None);
        }
        let from_header = headers
            .get(HEADER_JIT_APPROVAL)
            .map(|value| {
                value
                    .to_str()
                    .ok()
                    .and_then(|text| Uuid::parse_str(text).ok())
                    .ok_or_else(|| {
                        ApiError::BadRequest("invalid X-WhiteR-Jit-Approval UUID".to_owned())
                    })
            })
            .transpose()?;
        explicit.or(from_header).map(Some).ok_or_else(|| {
            ApiError::JitApprovalRequired(
                "this operation requires an approved JIT ticket".to_owned(),
            )
        })
    }

    /// Uses up `ticket` for `action` on `target`.
    pub(crate) fn consume_jit_ticket(
        &self,
        ticket: Uuid,
        auth: &AuthContext,
        project_id: &str,
        action: &str,
        target: &str,
    ) -> Result<(), ApiError> {
        self.store
            .consume_jit_approval(
                ticket,
                &auth.username,
                project_id,
                action,
                target,
                &Utc::now().to_rfc3339(),
            )
            .map_err(|err| match err {
                CoreError::NotFound(msg) => ApiError::JitApprovalRequired(msg),
                other => other.into(),
            })?;
        self.runtime.counters.jit_consumption();
        Ok(())
    }
}

#[derive(Deserialize)]
pub(crate) struct CreateJitRequest {
    project_id: String,
    action: String,
    /// `workload:<uuid>`, `workload:<uuid>/<disk id>` for detaching a disk, or
    /// `workload:<uuid>/<name>` for restoring or deleting a snapshot. Also `vapp:<uuid>`,
    /// `schedule:<name>`, or with the project `*` `node:<name>`, `replica:<source>/<uuid>`,
    /// `repository:<name>`, and `backup:<repository>/<workload uuid>/<backup uuid>`.
    target: String,
    #[serde(default = "default_jit_ttl")]
    ttl_secs: u64,
}

impl AppState {
    /// Makes sure that the ticket is about something that exists in its project.
    fn checked_target(&self, req: &CreateJitRequest) -> Result<String, ApiError> {
        let invalid = |expected: &str| {
            ApiError::BadRequest(format!("JIT target for {} must be {expected}", req.action))
        };
        let (kind, rest) = req.target.split_once(':').unwrap_or_default();
        let project = req.project_id.as_str();
        match req.action.as_str() {
            ACTION_POWER_OFF | ACTION_REMOVE_NODE | ACTION_CONFIRM_DOWN => {
                if kind != "node" || project != "*" {
                    return Err(invalid("node:<name> in the project '*'"));
                }
                self.require_node(rest)?;
                Ok(node_target(rest))
            }
            ACTION_DELETE_REPLICA => {
                let parts = rest.split_once('/').filter(|_| kind == "replica");
                let parts = parts.and_then(|(source, id)| Some((source, id.parse().ok()?)));
                let (source, id) = parts
                    .filter(|_| project == "*")
                    .ok_or_else(|| invalid("replica:<source>/<uuid> in the project '*'"))?;
                whiter_backup::validate_name(source)?;
                Ok(replica_target(source, id))
            }
            ACTION_DELETE_BACKUP => {
                let mut parts = rest.split('/');
                let names = (parts.next(), parts.next(), parts.next(), parts.next());
                let ids = |workload: &str, point: &str| {
                    Some((workload.parse().ok()?, point.parse().ok()?))
                };
                let found = match names {
                    (Some(repository), Some(workload), Some(point), None) => {
                        ids(workload, point).map(|(workload, point)| (repository, workload, point))
                    }
                    _ => None,
                };
                let (repository, workload, point) = found
                    .filter(|_| kind == "backup" && project == "*")
                    .ok_or_else(|| {
                        invalid("backup:<repository>/<uuid>/<uuid> in the project '*'")
                    })?;
                self.repository(repository)?;
                Ok(backup_target(repository, workload, point))
            }
            ACTION_FORGET_REPOSITORY => {
                if kind != "repository" || project != "*" {
                    return Err(invalid("repository:<name> in the project '*'"));
                }
                self.repository(rest)?;
                Ok(repository_target(rest))
            }
            ACTION_CREATE_SCHEDULE => {
                if kind != "schedule" || rest.is_empty() || rest.len() > 256 {
                    return Err(invalid("schedule:<name>"));
                }
                Ok(schedule_target(rest))
            }
            ACTION_STOP_VAPP => {
                let id = Uuid::parse_str(rest).ok().filter(|_| kind == "vapp");
                let id = id.ok_or_else(|| invalid("vapp:<uuid>"))?;
                let app: Option<VApp> = self.store.record(&id.to_string())?;
                app.filter(|app| app.project_id == project)
                    .map(|app| vapp_target(&app))
                    .ok_or_else(|| {
                        ApiError::NotFound(format!("vApp {id} not found in project {project}"))
                    })
            }
            ACTION_DELETE
            | ACTION_STOP
            | ACTION_ISOLATE
            | ACTION_EXEC
            | ACTION_DETACH
            | ACTION_RESTORE_SNAPSHOT
            | ACTION_DELETE_SNAPSHOT => self.checked_workload_target(req),
            _ => Err(ApiError::BadRequest(format!(
                "JIT action must be {ACTION_DELETE}, {ACTION_STOP}, {ACTION_ISOLATE}, \
                 {ACTION_EXEC}, {ACTION_DETACH}, {ACTION_RESTORE_SNAPSHOT}, \
                 {ACTION_DELETE_SNAPSHOT}, {ACTION_STOP_VAPP}, {ACTION_CREATE_SCHEDULE}, \
                 {ACTION_POWER_OFF}, {ACTION_REMOVE_NODE}, {ACTION_CONFIRM_DOWN}, \
                 {ACTION_DELETE_REPLICA}, {ACTION_DELETE_BACKUP}, or {ACTION_FORGET_REPOSITORY}"
            ))),
        }
    }

    /// Names instead of ids, for people who are only told about it.
    fn describe_target(&self, target: &str) -> Result<String, ApiError> {
        let (kind, rest) = target.split_once(':').unwrap_or_default();
        if kind == "vapp" {
            let app: Option<VApp> = self.store.record(rest)?;
            return Ok(app.map_or_else(|| rest.to_owned(), |app| app.name));
        }
        let workloads = self.store.list_workloads()?;
        let known = workloads.iter().find_map(|workload| {
            let (_, part) = rest.split_once(&workload.id.to_string())?;
            let name = format!("{} ({})", workload.name, workload.vmid);
            Some(match part.strip_prefix('/') {
                // A disk or a snapshot.
                Some(part) if kind == "workload" => format!("{name}, {part}"),
                _ => name,
            })
        });
        Ok(known.unwrap_or_else(|| rest.to_owned()))
    }

    fn checked_workload_target(&self, req: &CreateJitRequest) -> Result<String, ApiError> {
        let target = req.target.strip_prefix(TARGET_PREFIX).unwrap_or_default();
        let is_detach = req.action == ACTION_DETACH;
        let is_snapshot = [ACTION_RESTORE_SNAPSHOT, ACTION_DELETE_SNAPSHOT]
            .iter()
            .any(|action| req.action == *action);
        // A disk or a snapshot.
        let (workload_id, part) = match target.split_once('/') {
            Some((id, part)) if is_detach || is_snapshot => (id, Some(part)),
            _ => (target, None),
        };
        let workload_id = Uuid::parse_str(workload_id)
            .ok()
            .filter(|_| part.is_some() == (is_detach || is_snapshot))
            .ok_or_else(|| {
                ApiError::BadRequest(format!(
                    "JIT target must be {TARGET_PREFIX}<uuid>, followed by /<disk id> for \
                     {ACTION_DETACH}, or by /<name> for {ACTION_RESTORE_SNAPSHOT} and \
                     {ACTION_DELETE_SNAPSHOT}"
                ))
            })?;
        let workload = self
            .store
            .list_workloads()?
            .into_iter()
            .find(|w| w.id == workload_id && w.project_id == req.project_id)
            .ok_or_else(|| {
                ApiError::NotFound(format!(
                    "workload {workload_id} not found in project {}",
                    req.project_id
                ))
            })?;
        if let Some(name) = part.filter(|_| is_snapshot) {
            self.snapshots_of(workload_id)?.find(name)?;
        }
        if let Some(device) = part.filter(|_| is_detach)
            && workload.vm_config().device(device).is_none()
        {
            return Err(ApiError::NotFound(format!(
                "workload {workload_id} has no such device"
            )));
        }
        Ok(jit_target(workload_id, part))
    }
}

fn default_jit_ttl() -> u64 {
    300
}

/// Lists tickets of accessible projects, showing overdue ones as expired.
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<JitApproval>>, ApiError> {
    let now = Utc::now();
    let mut approvals = state.store.list_jit_approvals()?;
    approvals.retain(|approval| auth.can_access_project(&approval.project_id));
    for approval in &mut approvals {
        approval.self_approval = state.allow_self_approve_breakglass;
        let open = matches!(
            approval.status,
            JitApprovalStatus::Pending | JitApprovalStatus::Approved
        );
        let overdue =
            DateTime::parse_from_rfc3339(&approval.expires_utc).is_ok_and(|expires| expires <= now);
        if open && overdue {
            approval.status = JitApprovalStatus::Expired;
        }
    }
    Ok(Json(approvals))
}

pub(crate) async fn create(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<CreateJitRequest>,
) -> Result<(StatusCode, Json<JitApproval>), ApiError> {
    const ACTION: &str = "jit.request";
    let is_global = req.project_id == "*";
    if !is_global {
        whiter_core::validate_project_id(&req.project_id)?;
    }
    let id = Uuid::new_v4();
    let audit_target = format!("jit/{id}");
    let permission = if is_global {
        auth.require_admin()
    } else {
        auth.require_operator_for_project(&req.project_id)
    };
    state.audit_denial(&auth, &req.project_id, ACTION, &audit_target, permission)?;
    let target = state.checked_target(&req)?;

    let now = Utc::now();
    let ttl_secs = i64::try_from(req.ttl_secs.clamp(30, 3600)).unwrap_or(300);
    let approval = JitApproval {
        id,
        requested_by: auth.username.clone(),
        project_id: req.project_id,
        action: req.action,
        target,
        status: JitApprovalStatus::Pending,
        approved_by: None,
        created_utc: now.to_rfc3339(),
        expires_utc: (now + Duration::seconds(ttl_secs)).to_rfc3339(),
        self_approval: state.allow_self_approve_breakglass,
    };
    let scope = AuditScope::begin(&state, &auth, &approval.project_id, ACTION, &audit_target)?;
    let described = state.describe_target(&approval.target)?;
    let created = state.store.create_jit_approval(&approval);
    scope.finish(created.map_err(ApiError::from))?;
    let waiting = NoticeKind::ApprovalWaiting {
        ticket: id,
        requested_by: approval.requested_by.clone(),
        action: approval.action.clone(),
        target: described,
        expires_utc: approval.expires_utc.clone(),
    };
    state.note(&approval.project_id, &waiting);
    Ok((StatusCode::CREATED, Json(approval)))
}

pub(crate) async fn approve(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<JitApproval>, ApiError> {
    let approval = load_for_decision(&state, &auth, id, "jit.approve")?;
    let breakglass = state.allow_self_approve_breakglass && approval.requested_by == auth.username;
    let action = if breakglass {
        "jit.breakglass_approve"
    } else {
        "jit.approve"
    };
    let mut scope = AuditScope::begin(
        &state,
        &auth,
        &approval.project_id,
        action,
        &format!("jit/{id}"),
    )?;
    let result = state
        .store
        .transition_jit_approval(
            id,
            JitApprovalStatus::Pending,
            JitApprovalStatus::Approved,
            &auth.username,
            state.allow_self_approve_breakglass,
            &Utc::now().to_rfc3339(),
        )
        .map(Json)
        .map_err(ApiError::from);
    if result.is_ok() {
        scope.mark_jit_approved();
    }
    scope.finish(result)
}

/// Rejects a pending ticket or revokes an approved one that has not been used.
pub(crate) async fn deny(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<JitApproval>, ApiError> {
    const ACTION: &str = "jit.deny";
    let approval = load_for_decision(&state, &auth, id, ACTION)?;
    let expected_from = match approval.status {
        JitApprovalStatus::Approved => JitApprovalStatus::Approved,
        _ => JitApprovalStatus::Pending,
    };
    let scope = AuditScope::begin(
        &state,
        &auth,
        &approval.project_id,
        ACTION,
        &format!("jit/{id}"),
    )?;
    scope.finish(
        state
            .store
            .transition_jit_approval(
                id,
                expected_from,
                JitApprovalStatus::Denied,
                &auth.username,
                false,
                &Utc::now().to_rfc3339(),
            )
            .map(Json)
            .map_err(ApiError::from),
    )
}

fn load_for_decision(
    state: &AppState,
    auth: &AuthContext,
    id: Uuid,
    action: &str,
) -> Result<JitApproval, ApiError> {
    state.audit_denial(
        auth,
        "*",
        action,
        &format!("jit/{id}"),
        auth.require_admin().and_then(|()| auth.require_person()),
    )?;
    state
        .store
        .get_jit_approval(id)?
        .ok_or_else(|| ApiError::NotFound(format!("JIT approval {id} not found")))
}
