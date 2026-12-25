//! Hosts of the cluster, and how it spreads workloads and saves energy. In a cluster the leader
//! answers all of this.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, Days, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use whiter_core::{Records, validate_node_name};
use whiter_ha::{
    Bmc, DrsSettings, EnergyDay, EnergyPrice, Move, NodeSettings, PlacementRule, RuleKind,
    WakeOnLan,
};
use whiter_host::{PowerAction, PowerState};
use zeroize::Zeroizing;

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::cluster::{NodeInfo, done};
use crate::error::ApiError;
use crate::handlers::jit::{
    ACTION_CONFIRM_DOWN, ACTION_POWER_OFF, ACTION_REMOVE_NODE, node_target,
};
use crate::handlers::workloads::JitQuery;
use crate::orchestrator::controller_secret;
use crate::runtime::detached;

const DEFAULT_ENERGY_DAYS: u32 = 30;
const MAX_ENERGY_DAYS: u32 = 800;

/// Runs a change that only administrators can make, audited.
pub(crate) async fn administer<T, F>(
    state: AppState,
    auth: AuthContext,
    action: &'static str,
    target: String,
    change: impl FnOnce(AppState) -> F + Send + 'static,
) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    state.audit_denial(&auth, "*", action, &target, auth.require_admin())?;
    detached(async move {
        let scope = AuditScope::begin(&state, &auth, "*", action, &target)?;
        scope.finish(change(state.clone()).await)
    })
    .await
}

/// Like [`administer`], but uses up an approved ticket first.
pub(crate) async fn administer_approved<T, F>(
    state: AppState,
    auth: AuthContext,
    action: &'static str,
    target: String,
    (headers, query, approved_target): (&HeaderMap, &JitQuery, String),
    change: impl FnOnce(AppState) -> F + Send + 'static,
) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    state.audit_denial(&auth, "*", action, &target, auth.require_admin())?;
    let ticket = state.required_jit_ticket(&auth, headers, query.jit_approval_id);
    let ticket = state.audit_denial(&auth, "*", action, &target, ticket)?;
    detached(async move {
        let mut scope = AuditScope::begin(&state, &auth, "*", action, &target)?;
        if let Some(ticket) = ticket {
            let used = state.consume_jit_ticket(ticket, &auth, "*", action, &approved_target);
            if let Err(err) = used {
                return scope.finish(Err(err));
            }
            scope.mark_jit_approved();
        }
        scope.finish(change(state.clone()).await)
    })
    .await
}

impl AppState {
    /// Fails if the host is not a member.
    pub(crate) fn require_node(&self, name: &str) -> Result<(), ApiError> {
        validate_node_name(name)?;
        let views = self.node_views();
        if views.iter().any(|view| view.name == name) {
            Ok(())
        } else {
            Err(ApiError::NotFound("there is no such node".to_owned()))
        }
    }

    fn is_online(&self, name: &str) -> bool {
        let views = self.node_views();
        views.iter().any(|view| view.name == name && view.online)
    }
}

/// Hosts with something the caller may see.
pub(crate) async fn list_nodes(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<NodeInfo>>, ApiError> {
    let mut nodes = state.node_infos()?;
    if !auth.has_global_scope() {
        let mut workloads = state.store.list_workloads()?;
        workloads.retain(|workload| auth.can_access_project(&workload.project_id));
        nodes.retain(|info| workloads.iter().any(|w| w.node == info.node.name));
    }
    Ok(Json(nodes))
}

#[derive(Serialize)]
pub(crate) struct ClusterView {
    name: String,
    /// Absent if this host is on its own.
    id: Option<Uuid>,
    leader: Option<String>,
    /// Hosts that take part in decisions, and how many of them may fail.
    voters: usize,
    tolerated_failures: usize,
    nodes: Vec<NodeInfo>,
    /// Workloads that the cluster is moving at the moment.
    moving: Vec<u32>,
    /// What needs the attention of people.
    problems: Vec<String>,
}

pub(crate) async fn overview(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<ClusterView>, ApiError> {
    auth.require_admin()?;
    let views = state.node_views();
    let voters: Vec<bool> = views
        .iter()
        .filter(|view| view.voter)
        .map(|view| view.online)
        .collect();
    let online = voters.iter().filter(|online| **online).count();
    let majority = voters.len() / 2 + 1;
    Ok(Json(ClusterView {
        name: state.cluster_name.clone(),
        id: state.cluster.as_ref().map(|cluster| cluster.cluster_id()),
        leader: state.cluster.as_ref().and_then(|cluster| cluster.leader()),
        voters: voters.len(),
        tolerated_failures: online.saturating_sub(majority),
        nodes: state.node_infos()?,
        moving: state.runtime.orchestrator.moving(),
        problems: state.runtime.orchestrator.problems(),
    }))
}

#[derive(Serialize)]
pub(crate) struct Invitation {
    token: Zeroizing<String>,
}

/// Creates a token with which one host can join.
pub(crate) async fn invite(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<(StatusCode, Json<Invitation>), ApiError> {
    let change = |state: AppState| async move {
        let token = state.require_cluster()?.invite()?;
        let token = Zeroizing::new(token.to_string());
        Ok((StatusCode::CREATED, Json(Invitation { token })))
    };
    administer(state, auth, "cluster.invite", "cluster".to_owned(), change).await
}

#[derive(Deserialize)]
pub(crate) struct RemoveQuery {
    /// Forgets the workloads of a host that is gone for good.
    #[serde(default)]
    forget_workloads: bool,
    #[serde(default)]
    jit_approval_id: Option<Uuid>,
}

pub(crate) async fn remove_node(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    headers: HeaderMap,
    Query(query): Query<RemoveQuery>,
) -> Result<Json<Value>, ApiError> {
    state.require_node(&name)?;
    let jit = JitQuery {
        jit_approval_id: query.jit_approval_id,
    };
    let node = name.clone();
    let change = move |state: AppState| async move {
        let cluster = state.require_cluster()?;
        if query.forget_workloads {
            if state.is_online(&name) {
                return Err(ApiError::Conflict(format!(
                    "node '{name}' still runs, so its workloads have to be moved or deleted"
                )));
            }
            for workload in state.store.list_workloads()? {
                if workload.node == name {
                    let project = &workload.project_id;
                    state
                        .store
                        .delete_workload_if(workload.vmid, workload.id, project)?;
                    state.forget_policy(workload.id)?;
                }
            }
        }
        cluster.remove_member(&name).await?;
        state.store.delete_record::<NodeSettings>(&name)?;
        state.store.delete_host_secret(&controller_secret(&name))?;
        Ok(done())
    };
    let ticket = (&headers, &jit, node_target(&node));
    administer_approved(
        state,
        auth,
        ACTION_REMOVE_NODE,
        format!("node/{node}"),
        ticket,
        change,
    )
    .await
}

pub(crate) async fn get_settings(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<NodeSettings>, ApiError> {
    auth.require_admin()?;
    state.require_node(&name)?;
    Ok(Json(state.node_settings(&name)?))
}

/// How a host can be switched on and off.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SettingsRequest {
    #[serde(default)]
    bmc: Option<Bmc>,
    /// Kept if it is left out.
    #[serde(default)]
    bmc_password: Option<Zeroizing<String>>,
    #[serde(default)]
    wake_on_lan: Option<WakeOnLan>,
    /// Never switched off to save energy.
    #[serde(default)]
    always_on: bool,
}

pub(crate) async fn put_settings(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(req): Json<SettingsRequest>,
) -> Result<Json<NodeSettings>, ApiError> {
    /// Controllers with IPMI do not accept more.
    const MAX_PASSWORD_BYTES: usize = 128;
    state.require_node(&name)?;
    if let Some(bmc) = &req.bmc {
        bmc.validate()?;
    }
    if let Some(wake) = &req.wake_on_lan {
        wake.mac_bytes()?;
    }
    if let Some(password) = &req.bmc_password {
        let is_line = password.chars().all(|c| !c.is_control());
        if password.is_empty() || password.len() > MAX_PASSWORD_BYTES || !is_line {
            return Err(ApiError::BadRequest(
                "the password of the controller is not valid".to_owned(),
            ));
        }
        if req.bmc.is_none() {
            return Err(ApiError::BadRequest(
                "a password needs a controller".to_owned(),
            ));
        }
    }
    let target = format!("node/{name}");
    let change = move |state: AppState| async move {
        let secret = controller_secret(&name);
        match (&req.bmc, &req.bmc_password) {
            (Some(_), Some(password)) => {
                state.store.put_host_secret(&secret, password.as_bytes())?;
            }
            (Some(_), None) if state.store.host_secret(&secret)?.is_none() => {
                return Err(ApiError::BadRequest(
                    "the controller needs a password".to_owned(),
                ));
            }
            (Some(bmc), None) => {
                // Otherwise it could be sent to another address.
                let known = state.node_settings(&name)?.bmc;
                if known.as_ref() != Some(bmc) {
                    return Err(ApiError::BadRequest(
                        "the password is needed again when the controller changes".to_owned(),
                    ));
                }
            }
            (None, _) => {
                state.store.delete_host_secret(&secret)?;
            }
        }
        let settings = state.change_node(&name, |settings| {
            settings.bmc.clone_from(&req.bmc);
            settings.wake_on_lan.clone_from(&req.wake_on_lan);
            settings.always_on = req.always_on;
        })?;
        Ok(Json(settings))
    };
    administer(state, auth, "node.configure", target, change).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MaintenanceRequest {
    enabled: bool,
}

/// Lets the cluster empty a host, or use it again. Everything that was moved away comes back.
pub(crate) async fn set_maintenance(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(req): Json<MaintenanceRequest>,
) -> Result<Json<NodeSettings>, ApiError> {
    state.require_node(&name)?;
    let target = format!("node/{name}");
    let by = auth.username.clone();
    let change = move |state: AppState| async move {
        let settings = state.set_maintenance(&name, req.enabled, &by)?;
        state.lead_soon();
        Ok(Json(settings))
    };
    administer(state, auth, "node.maintenance", target, change).await
}

#[derive(Serialize)]
pub(crate) struct PowerView {
    state: PowerState,
}

/// What the management controller of a host says.
pub(crate) async fn get_power(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<PowerView>, ApiError> {
    auth.require_admin()?;
    state.require_node(&name)?;
    let state = state.power_state(&name).await?;
    Ok(Json(PowerView { state }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PowerRequest {
    action: PowerAction,
}

/// Switches a host on, empties it and switches it off, or cuts its power.
pub(crate) async fn set_power(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Json(req): Json<PowerRequest>,
) -> Result<Json<NodeSettings>, ApiError> {
    state.require_node(&name)?;
    let node = name.clone();
    let action = req.action;
    let change = move |state: AppState| async move {
        match action {
            PowerAction::On if state.is_online(&name) => {
                state.change_node(&name, |settings| settings.standby = None)?;
            }
            PowerAction::On => state.power_on(&name).await?,
            PowerAction::Off => {
                state.require_host()?;
                if state.cluster.is_none() {
                    return Err(ApiError::Conflict(
                        "nothing can switch this host off but itself, see /api/v1/host/power"
                            .to_owned(),
                    ));
                }
                state.request_power_off(&name, false)?;
                state.lead_soon();
            }
            PowerAction::ForceOff => {
                if name == state.node {
                    return Err(ApiError::Conflict(
                        "the host that leads the cluster cannot cut its own power".to_owned(),
                    ));
                }
                state.cut_power(&name).await?;
                state.lead_soon();
            }
        }
        Ok(Json(state.node_settings(&name)?))
    };
    if action == PowerAction::On {
        let target = format!("node/{node}");
        return administer(state, auth, "node.power_on", target, change).await;
    }
    let ticket = (&headers, &query, node_target(&node));
    administer_approved(
        state,
        auth,
        ACTION_POWER_OFF,
        format!("node/{node}"),
        ticket,
        change,
    )
    .await
}

/// Lets the cluster restart the workloads of a host elsewhere, because someone has made sure that
/// the host is off.
pub(crate) async fn confirm_down(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
) -> Result<Json<NodeSettings>, ApiError> {
    state.require_node(&name)?;
    let node = name.clone();
    let change = move |state: AppState| async move {
        state.require_cluster()?;
        let views = state.node_views();
        if !views.iter().any(|v| v.name == name && v.lease_expired) {
            return Err(ApiError::Conflict(format!(
                "node '{name}' was still there a moment ago"
            )));
        }
        let now = Utc::now();
        let settings = state.change_node(&name, |settings| settings.confirmed_down = Some(now))?;
        state.lead_soon();
        Ok(Json(settings))
    };
    let ticket = (&headers, &query, node_target(&node));
    administer_approved(
        state,
        auth,
        ACTION_CONFIRM_DOWN,
        format!("node/{node}"),
        ticket,
        change,
    )
    .await
}

/// Switches this host off. Only the leader asks for that, after it has emptied the host.
pub(crate) async fn power_off_now(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Value>, ApiError> {
    if !auth.is_system {
        return Err(ApiError::NotFound("not found".to_owned()));
    }
    tracing::warn!("the cluster switches this host off");
    let target = format!("node/{}", state.node);
    let change = |state: AppState| async move {
        state.require_host()?.shut_down().await?;
        Ok(done())
    };
    administer(state, auth, ACTION_POWER_OFF, target, change).await
}

pub(crate) async fn get_drs(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<DrsSettings>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.drs_settings()?))
}

pub(crate) async fn put_drs(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(settings): Json<DrsSettings>,
) -> Result<Json<DrsSettings>, ApiError> {
    settings.validate()?;
    let change = |state: AppState| async move {
        state.store.put_record(&settings)?;
        Ok(Json(settings))
    };
    administer(state, auth, "drs.configure", "cluster".to_owned(), change).await
}

pub(crate) async fn recommendations(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<Move>>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.recommended_moves()?))
}

/// Starts what is recommended now, and returns it.
pub(crate) async fn apply_recommendations(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<(StatusCode, Json<Vec<Move>>), ApiError> {
    let change = |state: AppState| async move {
        let mut moves = state.recommended_moves()?;
        moves.retain(|step| state.begin_move(step.clone(), false));
        Ok((StatusCode::ACCEPTED, Json(moves)))
    };
    administer(state, auth, "drs.apply", "cluster".to_owned(), change).await
}

pub(crate) async fn list_rules(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<PlacementRule>>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.store.records()?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuleRequest {
    name: String,
    kind: RuleKind,
    vmids: std::collections::BTreeSet<u32>,
}

pub(crate) async fn create_rule(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<RuleRequest>,
) -> Result<(StatusCode, Json<PlacementRule>), ApiError> {
    let rule = PlacementRule {
        id: Uuid::new_v4(),
        name: req.name,
        kind: req.kind,
        vmids: req.vmids,
    };
    rule.validate()?;
    let target = format!("rule/{}", rule.id);
    let change = |state: AppState| async move {
        state.store.create_record(&rule)?;
        Ok((StatusCode::CREATED, Json(rule)))
    };
    administer(state, auth, "drs.create_rule", target, change).await
}

pub(crate) async fn delete_rule(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<PlacementRule>, ApiError> {
    let change = move |state: AppState| async move {
        let deleted = state
            .store
            .delete_record::<PlacementRule>(&id.to_string())?;
        deleted
            .map(Json)
            .ok_or_else(|| ApiError::NotFound(format!("rule {id} not found")))
    };
    administer(state, auth, "drs.delete_rule", format!("rule/{id}"), change).await
}

#[derive(Deserialize)]
pub(crate) struct EnergyQuery {
    #[serde(default)]
    days: Option<u32>,
}

#[derive(Serialize)]
struct EnergyUse {
    node: String,
    day: NaiveDate,
    kwh: f64,
    /// Less than a day if the host was off or its power draw was not known for a while.
    measured_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost: Option<f64>,
}

#[derive(Serialize)]
pub(crate) struct EnergyView {
    price: Option<EnergyPrice>,
    since: NaiveDate,
    /// Current power draw of all hosts that can measure it.
    watts: Option<f32>,
    kwh: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost: Option<f64>,
    days: Vec<EnergyUse>,
}

pub(crate) async fn energy(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<EnergyQuery>,
) -> Result<Json<EnergyView>, ApiError> {
    auth.require_admin()?;
    let days = query.days.unwrap_or(DEFAULT_ENERGY_DAYS);
    let now: DateTime<Utc> = Utc::now();
    let since = Some(days.clamp(1, MAX_ENERGY_DAYS) - 1)
        .and_then(|days| now.date_naive().checked_sub_days(Days::new(days.into())))
        .unwrap_or_default();
    let price: Option<EnergyPrice> = state.store.record(EnergyPrice::KEY)?;
    let cost = |kwh: f64| price.as_ref().map(|price| price.per_kwh * kwh);
    let mut used: Vec<EnergyDay> = state.store.records()?;
    used.retain(|day| day.day >= since);
    used.sort_by(|a, b| (a.day, &a.node).cmp(&(b.day, &b.node)));
    // The sum of nothing is -0.0, which people would see as such.
    let kwh = used.iter().map(EnergyDay::kwh).sum::<f64>() + 0.0;
    let views = state.node_views();
    let watts: Vec<f32> = views
        .iter()
        .filter(|view| view.online)
        .filter_map(|view| view.status.as_ref()?.watts)
        .collect();
    let days = used.iter().map(|day| EnergyUse {
        node: day.node.clone(),
        day: day.day,
        kwh: day.kwh(),
        measured_secs: day.measured_secs,
        cost: cost(day.kwh()),
    });
    Ok(Json(EnergyView {
        since,
        watts: (!watts.is_empty()).then(|| watts.iter().sum()),
        kwh,
        cost: cost(kwh),
        days: days.collect(),
        price,
    }))
}

pub(crate) async fn put_energy_price(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(price): Json<EnergyPrice>,
) -> Result<Json<EnergyPrice>, ApiError> {
    price.validate()?;
    let change = |state: AppState| async move {
        state.store.put_record(&price)?;
        Ok(Json(price))
    };
    administer(state, auth, "energy.price", "cluster".to_owned(), change).await
}
