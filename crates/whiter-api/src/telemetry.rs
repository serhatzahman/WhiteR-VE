//! Live WebSocket telemetry stream (`/api/v1/ws`) backed by `tokio::sync::broadcast`.
//!
//! Clients authenticate with `Authorization: Bearer <jwt>` or with a single-use ticket from
//! `POST /api/v1/ws/ticket`. Tokens are not accepted in the URL, where they would end up in logs.

use std::time::Duration;

use axum::Json;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{FromRequestParts, Query, State};
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum::response::Response;
use chrono::Utc;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;
use tracing::debug;
use uuid::Uuid;
use whiter_audit::AuditOutcome;
use whiter_core::{
    AlertEvent, ClusterNode, Notice, UserRole, Workload, WorkloadStatus, WorkloadUsage,
};

use crate::AppState;
use crate::auth::{AuthContext, Session, is_via_mcp, reject_pending_password_change};
use crate::error::ApiError;
use crate::network::Flow;
use crate::notices;
use crate::request::RequestMeta;
use crate::runtime::WS_TICKET_TTL;

/// How often an open connection checks that its account is still valid.
pub(crate) const SESSION_CHECK_INTERVAL: Duration = Duration::from_secs(5);
pub(crate) const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound for one connection, which keeps the deadline arithmetic in range.
const MAX_CONNECTION_SECS: u64 = 30 * 24 * 3600;

/// Structured telemetry frame emitted on `/api/v1/ws`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TelemetryEvent {
    ClusterSnapshot {
        cluster: String,
        timestamp_utc: String,
        nodes: Vec<ClusterNode>,
        workloads_total: usize,
        workloads_running: usize,
        /// Of the workloads that have been measured.
        #[serde(default)]
        usage: Vec<WorkloadUsage>,
    },
    WorkloadCreated {
        workload: Box<Workload>,
    },
    WorkloadStateChanged {
        vmid: u32,
        project_id: String,
        status: WorkloadStatus,
    },
    WorkloadDeleted {
        vmid: u32,
        project_id: String,
    },
    AlertTriggered {
        event: AlertEvent,
    },
    /// Something that people should hear about.
    NoticeAdded {
        notice: Notice,
    },
    /// Only sent to clients that connect with `?flows=true`.
    FlowObserved {
        flow: Flow,
    },
    AuditAppended {
        sequence: u64,
        actor: String,
        project_id: String,
        action: String,
        target: String,
        jit_approved: bool,
        outcome: AuditOutcome,
    },
}

/// Builds a cluster-wide snapshot frame from current `redb` state.
pub fn build_cluster_snapshot(state: &AppState) -> Result<TelemetryEvent, ApiError> {
    snapshot(state, None)
}

/// Builds the snapshot `viewer` may see: only workloads in accessible projects, and only the nodes
/// those run on. Without a viewer, or for one with access to all projects, nothing is filtered.
fn snapshot(state: &AppState, viewer: Option<&AuthContext>) -> Result<TelemetryEvent, ApiError> {
    let mut nodes = state.nodes()?;
    let mut workloads = state.store.list_workloads()?;
    if let Some(auth) = viewer.filter(|auth| !auth.has_global_scope()) {
        workloads.retain(|w| auth.can_access_project(&w.project_id));
        nodes.retain(|node| workloads.iter().any(|w| w.node == node.name));
    }
    let statuses = state
        .node_views()
        .into_iter()
        .filter_map(|view| view.status);
    let mut usage: Vec<WorkloadUsage> = statuses.flat_map(|status| status.usage).collect();
    usage.retain(|usage| workloads.iter().any(|w| w.vmid == usage.vmid));
    Ok(TelemetryEvent::ClusterSnapshot {
        cluster: state.cluster_name.clone(),
        timestamp_utc: Utc::now().to_rfc3339(),
        nodes,
        workloads_total: workloads.len(),
        workloads_running: workloads
            .iter()
            .filter(|w| w.status == WorkloadStatus::Running)
            .count(),
        usage,
    })
}

#[derive(Serialize)]
pub(crate) struct WsTicketResponse {
    pub(crate) ticket: String,
    pub(crate) expires_in_secs: u64,
}

/// Issues a ticket for clients that cannot set headers on the WebSocket handshake.
pub(crate) async fn create_ws_ticket(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Json<WsTicketResponse> {
    let ticket = Uuid::new_v4();
    state.runtime.ws_tickets.insert(ticket, auth.session());
    Json(WsTicketResponse {
        ticket: state.ticket_text(ticket),
        expires_in_secs: WS_TICKET_TTL.as_secs(),
    })
}

#[derive(Deserialize)]
pub(crate) struct WsQuery {
    ticket: Option<String>,
    /// Adds the decisions of the firewall, of which there can be many.
    #[serde(default)]
    flows: bool,
}

/// The ticket in the URL of a handshake.
pub(crate) fn ticket_of(parts: &Parts) -> Option<Uuid> {
    let Query(query) = Query::<WsQuery>::try_from_uri(&parts.uri).ok()?;
    // The name of the host that issued it follows after a dot.
    let ticket = query.ticket?;
    let id = ticket.split_once('.').map_or(ticket.as_str(), |(id, _)| id);
    Uuid::parse_str(id).ok()
}

/// Checks that the account behind a ticket is still what it was.
pub(crate) async fn session_from_ticket(
    parts: &mut Parts,
    state: &AppState,
    ticket: Session,
) -> Result<AuthContext, ApiError> {
    let Ok(request) = RequestMeta::from_request_parts(parts, state).await;
    let (auth, must_change_password) =
        AuthContext::from_session(state, ticket, is_via_mcp(&parts.headers), request)?;
    reject_pending_password_change(must_change_password)?;
    Ok(auth)
}

/// Authenticated WebSocket caller. Extracted before the upgrade, so unauthenticated requests get
/// a 401 whether or not they are valid handshakes.
pub(crate) struct WsSession(AuthContext);

impl FromRequestParts<AppState> for WsSession {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if parts.headers.contains_key(AUTHORIZATION) {
            return AuthContext::from_request_parts(parts, state)
                .await
                .map(Self);
        }
        let unauthorized = || {
            ApiError::Unauthorized(
                "WebSocket requires an Authorization header or a valid ticket".to_owned(),
            )
        };
        let ticket = ticket_of(parts).ok_or_else(unauthorized)?;
        let Some(session) = state.runtime.ws_tickets.take(&ticket) else {
            state.runtime.counters.auth_failure();
            return Err(unauthorized());
        };
        session_from_ticket(parts, state, session).await.map(Self)
    }
}

pub(crate) async fn ws_telemetry(
    State(state): State<AppState>,
    WsSession(auth): WsSession,
    Query(query): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let events = Events {
        telemetry: state.telemetry_tx.subscribe(),
        flows: query
            .flows
            .then(|| state.runtime.network.flow_tx.subscribe()),
    };
    let initial_snapshot = snapshot(&state, Some(&auth))?;
    Ok(ws.on_upgrade(move |socket| handle_socket(socket, state, auth, initial_snapshot, events)))
}

/// Flows have a channel of their own, so that they cannot push anything else out.
struct Events {
    telemetry: Receiver<TelemetryEvent>,
    flows: Option<Receiver<Flow>>,
}

impl Events {
    async fn next(&mut self) -> Result<TelemetryEvent, RecvError> {
        let flow = async {
            match &mut self.flows {
                Some(flows) => flows.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            event = self.telemetry.recv() => event,
            flow = flow => flow.map(|flow| TelemetryEvent::FlowObserved { flow }),
        }
    }
}

async fn handle_socket(
    socket: WebSocket,
    state: AppState,
    auth: AuthContext,
    initial_snapshot: TelemetryEvent,
    events: Events,
) {
    let lifetime = time_until(auth.token_expires_at);
    let (mut sender, mut receiver) = socket.split();
    // The timeout also covers sends that stall because the client stopped reading.
    let end = tokio::time::timeout(
        lifetime,
        stream_events(
            &mut sender,
            &mut receiver,
            &state,
            auth,
            initial_snapshot,
            events,
        ),
    )
    .await;
    let reason = match end {
        Ok(StreamEnd::Disconnected) => return,
        Ok(StreamEnd::SessionRevoked) => "session revoked",
        Err(_) => "token expired",
    };
    let close = Message::Close(Some(CloseFrame {
        code: close_code::POLICY,
        reason: reason.into(),
    }));
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, sender.send(close)).await;
}

enum StreamEnd {
    Disconnected,
    SessionRevoked,
}

async fn stream_events(
    sender: &mut SplitSink<WebSocket, Message>,
    receiver: &mut SplitStream<WebSocket>,
    state: &AppState,
    mut auth: AuthContext,
    initial_snapshot: TelemetryEvent,
    mut events: Events,
) -> StreamEnd {
    if !send_event(sender, &initial_snapshot).await {
        return StreamEnd::Disconnected;
    }
    let mut session_check = tokio::time::interval(SESSION_CHECK_INTERVAL);
    loop {
        tokio::select! {
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => return StreamEnd::Disconnected,
                    // Pings are answered by the WebSocket implementation.
                    Some(Ok(_)) => {}
                    Some(Err(err)) => {
                        debug!(error = %err, "websocket client receive error");
                        return StreamEnd::Disconnected;
                    }
                }
            }
            _ = session_check.tick() => {
                match auth.refresh(state) {
                    Ok(current) => auth = current,
                    Err(_) => return StreamEnd::SessionRevoked,
                }
            }
            event = events.next() => {
                let event = match event {
                    // The broadcast snapshot covers the whole cluster.
                    Ok(TelemetryEvent::ClusterSnapshot { .. }) if !auth.has_global_scope() => {
                        match snapshot(state, Some(&auth)) {
                            Ok(scoped) => scoped,
                            Err(err) => {
                                debug!(error = %err, "failed to build scoped snapshot");
                                continue;
                            }
                        }
                    }
                    Ok(event) if event_visible_to(&event, &auth) => event,
                    Ok(_) => continue,
                    Err(RecvError::Lagged(skipped)) => {
                        debug!(skipped, user = %auth.username, "websocket telemetry receiver lagged");
                        continue;
                    }
                    Err(RecvError::Closed) => return StreamEnd::Disconnected,
                };
                if !send_event(sender, &event).await {
                    return StreamEnd::Disconnected;
                }
            }
        }
    }
}

/// Returns `false` once the connection is unusable.
async fn send_event(sender: &mut SplitSink<WebSocket, Message>, event: &TelemetryEvent) -> bool {
    match serde_json::to_string(event) {
        Ok(json) => sender.send(Message::Text(json.into())).await.is_ok(),
        Err(err) => {
            debug!(error = %err, "failed to serialize telemetry event");
            true
        }
    }
}

pub(crate) fn time_until(unix_secs: u64) -> Duration {
    let now = Duration::from_millis(u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0));
    Duration::from_secs(unix_secs)
        .saturating_sub(now)
        .min(Duration::from_secs(MAX_CONNECTION_SECS))
}

fn event_visible_to(event: &TelemetryEvent, auth: &AuthContext) -> bool {
    match event {
        TelemetryEvent::ClusterSnapshot { .. } => auth.has_global_scope(),
        TelemetryEvent::WorkloadCreated { workload } => {
            auth.can_access_project(&workload.project_id)
        }
        TelemetryEvent::WorkloadStateChanged { project_id, .. }
        | TelemetryEvent::WorkloadDeleted { project_id, .. } => auth.can_access_project(project_id),
        TelemetryEvent::FlowObserved { flow } => auth.can_access_project(&flow.project_id),
        TelemetryEvent::AlertTriggered { event } => auth.can_access_project(&event.project_id),
        TelemetryEvent::NoticeAdded { notice } => notices::is_for(notice, auth),
        TelemetryEvent::AuditAppended { .. } => auth.role == UserRole::Admin,
    }
}
