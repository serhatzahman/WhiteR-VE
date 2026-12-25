//! Shells in containers, and serial consoles and screens of virtual machines. Opening one is a
//! guarded action that yields a single-use ticket, and the WebSockets at `/api/v1/terminal` and
//! `/api/v1/display` accept nothing but such a ticket.
//!
//! Binary frames carry what is typed and shown. For a screen that is the remote framebuffer
//! protocol. A text frame changes the size of a terminal: `{"cols": 120, "rows": 40}`.

use std::time::Duration;

use axum::Json;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::HeaderMap;
use axum::http::request::Parts;
use axum::response::Response;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::OwnedSemaphorePermit;
use uuid::Uuid;
use whiter_core::{
    TerminalInput, TerminalRequest, TerminalSession, Workload, WorkloadKind, WorkloadStatus,
    validate_terminal_size,
};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::jit::{ACTION_EXEC, jit_target};
use crate::handlers::workloads::{JitQuery, audit_target, load_operable, not_found};
use crate::runtime::{Console, ConsoleTicket, WS_TICKET_TTL};
use crate::telemetry::{
    CLOSE_TIMEOUT, SESSION_CHECK_INTERVAL, WsTicketResponse, session_from_ticket, ticket_of,
    time_until,
};

/// Larger pastes have to be split by the client.
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// A client that does not read for so long is gone.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

fn default_cols() -> u16 {
    80
}

fn default_rows() -> u16 {
    24
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenTerminalRequest {
    /// Service of a stack. Can be left out if there is only one.
    #[serde(default)]
    service: Option<String>,
    #[serde(default = "default_cols")]
    cols: u16,
    #[serde(default = "default_rows")]
    rows: u16,
    #[serde(default)]
    jit_approval_id: Option<Uuid>,
}

/// Uses up a JIT approval and issues a ticket for one terminal.
pub(crate) async fn create_terminal_ticket(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Path(vmid): Path<u32>,
    Json(req): Json<OpenTerminalRequest>,
) -> Result<Json<WsTicketResponse>, ApiError> {
    validate_terminal_size(req.cols, req.rows)?;
    let workload = load_operable(&state, &auth, vmid, ACTION_EXEC)?;
    ensure_can_open(&state, &workload, req.service.as_deref()).await?;
    let approval = req.jit_approval_id.or(query.jit_approval_id);
    let console = Console::Terminal(TerminalRequest {
        service: req.service,
        cols: req.cols,
        rows: req.rows,
    });
    issue_ticket(&state, &auth, &headers, approval, &workload, console)
}

/// Like [`create_terminal_ticket`]. Whoever has the keyboard of a VM can do as much in it.
pub(crate) async fn create_display_ticket(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Path(vmid): Path<u32>,
) -> Result<Json<WsTicketResponse>, ApiError> {
    let workload = load_operable(&state, &auth, vmid, ACTION_EXEC)?;
    if workload.kind != WorkloadKind::KvmVm {
        return Err(ApiError::Conflict(
            "only virtual machines have a screen".to_owned(),
        ));
    }
    ensure_can_open(&state, &workload, None).await?;
    let approval = query.jit_approval_id;
    issue_ticket(
        &state,
        &auth,
        &headers,
        approval,
        &workload,
        Console::Display,
    )
}

fn issue_ticket(
    state: &AppState,
    auth: &AuthContext,
    headers: &HeaderMap,
    approval: Option<Uuid>,
    workload: &Workload,
    console: Console,
) -> Result<Json<WsTicketResponse>, ApiError> {
    let project = &workload.project_id;
    let target = console_target(workload, &console);
    let mut scope = AuditScope::begin(state, auth, project, ACTION_EXEC, &target)?;
    let authorized = state
        .required_jit_ticket(auth, headers, approval)
        .and_then(|ticket| {
            let Some(ticket) = ticket else {
                return Ok(());
            };
            let target = jit_target(workload.id, None);
            state.consume_jit_ticket(ticket, auth, project, ACTION_EXEC, &target)?;
            scope.mark_jit_approved();
            Ok(())
        });
    scope.finish(authorized)?;

    let ticket = Uuid::new_v4();
    let permission = ConsoleTicket {
        session: auth.session(),
        vmid: workload.vmid,
        workload_id: workload.id,
        console,
    };
    state.runtime.console_tickets.insert(ticket, permission);
    Ok(Json(WsTicketResponse {
        ticket: state.ticket_text(ticket),
        expires_in_secs: WS_TICKET_TTL.as_secs(),
    }))
}

/// Finds mistakes before they cost an approval. `service` ends up in the audit log.
async fn ensure_can_open(
    state: &AppState,
    workload: &Workload,
    service: Option<&str>,
) -> Result<(), ApiError> {
    let problem = match (workload.kind, service) {
        (WorkloadKind::KvmVm | WorkloadKind::LxcCt, Some(_)) => "only stacks have services",
        _ if !matches!(
            workload.status,
            WorkloadStatus::Running | WorkloadStatus::Isolated
        ) =>
        {
            "the workload is not running"
        }
        _ => {
            if let Some(service) = service {
                let id = workload.id;
                let services = state.hypervisor.service_status(workload.vmid, id).await?;
                if !services.iter().any(|known| known.name == service) {
                    return Err(ApiError::NotFound("no such service".to_owned()));
                }
            }
            return Ok(());
        }
    };
    Err(ApiError::Conflict(problem.to_owned()))
}

fn console_target(workload: &Workload, console: &Console) -> String {
    let workload = audit_target(workload);
    match console {
        Console::Terminal(TerminalRequest {
            service: Some(service),
            ..
        }) => format!("{workload}/{service}"),
        Console::Terminal(_) | Console::Display => workload,
    }
}

/// Caller with a valid ticket. Extracted before the upgrade, like for telemetry.
pub(crate) struct TicketHolder {
    auth: AuthContext,
    ticket: ConsoleTicket,
}

impl FromRequestParts<AppState> for TicketHolder {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let known = ticket_of(parts).map(|id| state.runtime.console_tickets.take(&id));
        let Some(Some(ticket)) = known else {
            state.runtime.counters.auth_failure();
            return Err(ApiError::Unauthorized(
                "consoles need a valid ticket".to_owned(),
            ));
        };
        let auth = session_from_ticket(parts, state, ticket.session.clone()).await?;
        Ok(Self { auth, ticket })
    }
}

pub(crate) async fn ws_terminal(
    State(state): State<AppState>,
    holder: TicketHolder,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    match holder.ticket.console {
        Console::Terminal(_) => open_console(state, holder, ws, "workload.terminal").await,
        Console::Display => Err(wrong_ticket()),
    }
}

pub(crate) async fn ws_display(
    State(state): State<AppState>,
    holder: TicketHolder,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    match holder.ticket.console {
        Console::Display => open_console(state, holder, ws, "workload.display").await,
        Console::Terminal(_) => Err(wrong_ticket()),
    }
}

fn wrong_ticket() -> ApiError {
    ApiError::BadRequest("the ticket is for another kind of console".to_owned())
}

async fn open_console(
    state: AppState,
    TicketHolder { auth, ticket }: TicketHolder,
    ws: WebSocketUpgrade,
    action: &'static str,
) -> Result<Response, ApiError> {
    let vmid = ticket.vmid;
    let workload = load_operable(&state, &auth, vmid, action)?;
    if workload.id != ticket.workload_id {
        return Err(not_found(vmid));
    }
    let permit = state
        .runtime
        .console_permits
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::Conflict("too many consoles are open".to_owned()))?;
    let target = console_target(&workload, &ticket.console);
    // The second record tells when the console was closed.
    let scope = AuditScope::begin(&state, &auth, &workload.project_id, action, &target)?;
    let hypervisor = &state.hypervisor;
    let opened = match &ticket.console {
        Console::Terminal(request) => hypervisor.open_terminal(vmid, workload.id, request).await,
        Console::Display => hypervisor.open_display(vmid, workload.id).await,
    };
    let session = match opened {
        Ok(session) => session,
        Err(err) => return scope.finish(Err(err.into())),
    };
    let console = OpenConsole {
        state,
        auth,
        workload,
        scope,
        _permit: permit,
    };
    Ok(ws
        .max_message_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| console.serve(socket, session)))
}

struct OpenConsole {
    state: AppState,
    auth: AuthContext,
    workload: Workload,
    scope: AuditScope,
    _permit: OwnedSemaphorePermit,
}

enum End {
    Disconnected,
    SessionEnded,
    AccessRevoked,
}

impl OpenConsole {
    async fn serve(mut self, socket: WebSocket, session: TerminalSession) {
        let lifetime = time_until(self.auth.token_expires_at);
        let (mut sender, mut receiver) = socket.split();
        let relay = self.relay(&mut sender, &mut receiver, session);
        let (code, reason) = match tokio::time::timeout(lifetime, relay).await {
            Ok(End::SessionEnded) => (close_code::NORMAL, "the other side has ended it"),
            Ok(End::AccessRevoked) => (close_code::POLICY, "access revoked"),
            Err(_) => (close_code::POLICY, "token expired"),
            Ok(End::Disconnected) => (close_code::NORMAL, ""),
        };
        let close = Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        }));
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, sender.send(close)).await;
        // How it ended does not matter, so there is nothing to report but the time.
        let _ = self.scope.finish(Ok(()));
    }

    async fn relay(
        &mut self,
        sender: &mut SplitSink<WebSocket, Message>,
        receiver: &mut SplitStream<WebSocket>,
        mut session: TerminalSession,
    ) -> End {
        let mut access_check = tokio::time::interval(SESSION_CHECK_INTERVAL);
        loop {
            tokio::select! {
                incoming = receiver.next() => {
                    let input = match incoming {
                        Some(Ok(Message::Binary(data))) => TerminalInput::Data(data.into()),
                        Some(Ok(Message::Text(text))) => match parse_size(&text) {
                            Some((cols, rows)) => TerminalInput::Resize { cols, rows },
                            None => continue,
                        },
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                        Some(Ok(Message::Close(_)) | Err(_)) | None => return End::Disconnected,
                    };
                    // A program that does not read must not keep the connection from ending.
                    match tokio::time::timeout(SEND_TIMEOUT, session.input.send(input)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => return End::SessionEnded,
                        Err(_) => return End::Disconnected,
                    }
                }
                output = session.output.recv() => {
                    let Some(data) = output else {
                        return End::SessionEnded;
                    };
                    let sent = sender.send(Message::Binary(data.into()));
                    if !matches!(tokio::time::timeout(SEND_TIMEOUT, sent).await, Ok(Ok(()))) {
                        return End::Disconnected;
                    }
                }
                _ = access_check.tick() => {
                    if !self.is_still_allowed() {
                        return End::AccessRevoked;
                    }
                }
            }
        }
    }

    fn is_still_allowed(&mut self) -> bool {
        let Ok(auth) = self.auth.refresh(&self.state) else {
            return false;
        };
        self.auth = auth;
        let current = self.state.store.get_workload(self.workload.vmid);
        current.is_ok_and(|current| {
            current.is_some_and(|current| {
                current.id == self.workload.id
                    && self
                        .auth
                        .require_operator_for_project(&current.project_id)
                        .is_ok()
            })
        })
    }
}

fn parse_size(text: &str) -> Option<(u16, u16)> {
    #[derive(Deserialize)]
    struct Size {
        cols: u16,
        rows: u16,
    }
    let Size { cols, rows } = serde_json::from_str(text).ok()?;
    validate_terminal_size(cols, rows).ok()?;
    Some((cols, rows))
}
