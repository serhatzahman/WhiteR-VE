//! Health, nodes, quotas, Secrets Vault, alert rules, and the audit log.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use whiter_audit::{AuditRecord, AuditVerificationReport};
use whiter_core::{
    AlertEvent, AlertMetric, AlertRule, NodeMetricsSample, ProjectQuota, SecretEntry, SecretKind,
    evaluate_alert_rules, validate_alert_rule, validate_project_id,
};
use zeroize::Zeroizing;

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::runtime::{detached, run_blocking};

const DEFAULT_AUDIT_PAGE: usize = 100;
const MAX_AUDIT_PAGE: usize = 1000;

#[derive(Serialize)]
pub(crate) struct HealthResponse {
    status: &'static str,
    cluster: String,
    hypervisor_backend: &'static str,
    host_os_adapter: &'static str,
    version: &'static str,
}

pub(crate) async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        cluster: state.cluster_name.clone(),
        hypervisor_backend: state.hypervisor.backend_name(),
        host_os_adapter: state.host_os.adapter_name(),
        version: env!("CARGO_PKG_VERSION"),
    })
}

pub(crate) async fn list_quotas(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<ProjectQuota>>, ApiError> {
    let mut quotas = state.store.list_project_quotas()?;
    quotas.retain(|quota| auth.can_access_project(&quota.project_id));
    Ok(Json(quotas))
}

pub(crate) async fn upsert_quota(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(quota): Json<ProjectQuota>,
) -> Result<Json<ProjectQuota>, ApiError> {
    const ACTION: &str = "quota.upsert";
    validate_project_id(&quota.project_id)?;
    let target = format!("project/{}", quota.project_id);
    state.audit_denial(
        &auth,
        &quota.project_id,
        ACTION,
        &target,
        auth.require_admin(),
    )?;
    let scope = AuditScope::begin(&state, &auth, &quota.project_id, ACTION, &target)?;
    scope.finish(
        state
            .store
            .put_project_quota(&quota)
            .map(|()| Json(quota))
            .map_err(ApiError::from),
    )
}

#[derive(Deserialize)]
pub(crate) struct CreateSecretRequest {
    project_id: String,
    name: String,
    kind: SecretKind,
    secret_value: Zeroizing<String>,
}

pub(crate) async fn list_vault_secrets(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<SecretEntry>>, ApiError> {
    let mut entries = state.store.list_secrets(None)?;
    entries.retain(|entry| auth.can_access_project(&entry.project_id));
    Ok(Json(entries))
}

pub(crate) async fn put_vault_secret(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<CreateSecretRequest>,
) -> Result<(StatusCode, Json<SecretEntry>), ApiError> {
    const ACTION: &str = "vault.put";
    validate_project_id(&req.project_id)?;
    let entry = SecretEntry {
        id: Uuid::new_v4(),
        project_id: req.project_id,
        name: req.name,
        kind: req.kind,
        created_utc: Utc::now().to_rfc3339(),
    };
    let target = format!("secret/{}", entry.id);
    state.audit_denial(
        &auth,
        &entry.project_id,
        ACTION,
        &target,
        auth.require_operator_for_project(&entry.project_id),
    )?;
    let scope = AuditScope::begin(&state, &auth, &entry.project_id, ACTION, &target)?;
    detached(async move {
        let store = state.store.clone();
        let result = run_blocking(&state.runtime.crypto_permits, move || {
            store.put_secret(&entry, req.secret_value.as_bytes())?;
            Ok((StatusCode::CREATED, Json(entry)))
        })
        .await;
        scope.finish(result)
    })
    .await
}

/// Permission check for deleting an item found by id: items of other projects look nonexistent.
fn authorize_item_delete(
    state: &AppState,
    auth: &AuthContext,
    project_id: &str,
    action: &str,
    target: &str,
) -> Result<(), ApiError> {
    let permission = if auth.can_access_project(project_id) {
        auth.require_operator_for_project(project_id)
    } else {
        Err(item_not_found(target))
    };
    state.audit_denial(auth, project_id, action, target, permission)
}

fn item_not_found(target: &str) -> ApiError {
    ApiError::NotFound(format!("{target} not found"))
}

pub(crate) async fn delete_vault_secret(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<SecretEntry>, ApiError> {
    const ACTION: &str = "vault.delete";
    let target = format!("secret/{id}");
    let entry = state
        .store
        .list_secrets(None)?
        .into_iter()
        .find(|item| item.id == id)
        .ok_or_else(|| item_not_found(&target))?;
    authorize_item_delete(&state, &auth, &entry.project_id, ACTION, &target)?;
    let scope = AuditScope::begin(&state, &auth, &entry.project_id, ACTION, &target)?;
    scope.finish(match state.store.delete_secret(id) {
        Ok(Some(removed)) => Ok(Json(removed)),
        Ok(None) => Err(item_not_found(&target)),
        Err(err) => Err(err.into()),
    })
}

#[derive(Deserialize)]
pub(crate) struct CreateAlertRuleRequest {
    project_id: String,
    metric: AlertMetric,
    threshold: f32,
    duration_secs: u32,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_true() -> bool {
    true
}

fn visible_alert_rules(state: &AppState, auth: &AuthContext) -> Result<Vec<AlertRule>, ApiError> {
    let mut rules = state.store.list_alert_rules(None)?;
    rules.retain(|rule| auth.can_access_project(&rule.project_id));
    Ok(rules)
}

pub(crate) async fn list_alerts(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<AlertRule>>, ApiError> {
    visible_alert_rules(&state, &auth).map(Json)
}

pub(crate) async fn create_alert_rule(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<CreateAlertRuleRequest>,
) -> Result<(StatusCode, Json<AlertRule>), ApiError> {
    const ACTION: &str = "alert.create";
    let rule = AlertRule {
        id: Uuid::new_v4(),
        project_id: req.project_id,
        metric: req.metric,
        threshold: req.threshold,
        duration_secs: req.duration_secs,
        enabled: req.enabled,
    };
    validate_project_id(&rule.project_id)?;
    validate_alert_rule(&rule)?;
    let target = format!("alert/{}", rule.id);
    state.audit_denial(
        &auth,
        &rule.project_id,
        ACTION,
        &target,
        auth.require_operator_for_project(&rule.project_id),
    )?;
    let scope = AuditScope::begin(&state, &auth, &rule.project_id, ACTION, &target)?;
    scope.finish(
        state
            .store
            .put_alert_rule(&rule)
            .map(|()| (StatusCode::CREATED, Json(rule)))
            .map_err(ApiError::from),
    )
}

pub(crate) async fn delete_alert_rule(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<AlertRule>, ApiError> {
    const ACTION: &str = "alert.delete";
    let target = format!("alert/{id}");
    let rule = state
        .store
        .list_alert_rules(None)?
        .into_iter()
        .find(|item| item.id == id)
        .ok_or_else(|| item_not_found(&target))?;
    authorize_item_delete(&state, &auth, &rule.project_id, ACTION, &target)?;
    let scope = AuditScope::begin(&state, &auth, &rule.project_id, ACTION, &target)?;
    scope.finish(match state.store.delete_alert_rule(id) {
        Ok(Some(removed)) => Ok(Json(removed)),
        Ok(None) => Err(item_not_found(&target)),
        Err(err) => Err(err.into()),
    })
}

/// Dry run: reports which rules a caller-supplied sample would trigger. The sample is not a real
/// measurement, so nothing is broadcast, sent, or stored.
pub(crate) async fn evaluate_alerts(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(sample): Json<NodeMetricsSample>,
) -> Result<Json<Vec<AlertEvent>>, ApiError> {
    auth.require_operator()?;
    let rules = visible_alert_rules(&state, &auth)?;
    Ok(Json(evaluate_alert_rules(&rules, &sample)))
}

#[derive(Deserialize)]
pub(crate) struct AuditQuery {
    #[serde(default)]
    limit: Option<usize>,
    /// Exclusive cursor: pass `next_before_seq` of the previous page.
    #[serde(default)]
    before_seq: Option<u64>,
}

#[derive(Serialize)]
pub(crate) struct AuditResponse {
    /// Newest first.
    records: Vec<AuditRecord>,
    /// `None` on the last page.
    next_before_seq: Option<u64>,
    /// Only on the first page, because verification always reads the complete chain.
    verification: Option<AuditVerificationReport>,
    signer_pubkey_hex: String,
}

pub(crate) async fn get_audit_log(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<AuditQuery>,
) -> Result<Json<AuditResponse>, ApiError> {
    state.audit_denial(&auth, "*", "audit.read", "audit", auth.require_admin())?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_AUDIT_PAGE)
        .clamp(1, MAX_AUDIT_PAGE);
    let audit = state.audit.clone();
    tokio::task::spawn_blocking(move || {
        let records = audit.list_records(Some(limit), query.before_seq)?;
        let next_before_seq = records
            .last()
            .map(|record| record.sequence)
            .filter(|sequence| records.len() == limit && *sequence > 1);
        let verification = match query.before_seq {
            None => Some(audit.verify_chain()?),
            Some(_) => None,
        };
        Ok(Json(AuditResponse {
            records,
            next_before_seq,
            verification,
            signer_pubkey_hex: audit.verifying_key_hex(),
        }))
    })
    .await
    .map_err(|err| ApiError::Internal(format!("audit read task failed: {err}")))?
}
