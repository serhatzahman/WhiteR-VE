//! Sends what people did and what happened to a log server, as RFC 5424 says. The whole cluster
//! has one, and every host sends what it has seen itself.

use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tracing::warn;
use whiter_audit::AuditOutcome;
use whiter_core::{CoreError, CoreResult, NoticeKind, Record, Records, Severity};

use crate::AppState;
use crate::auth::AuthContext;
use crate::cluster::done;
use crate::error::ApiError;
use crate::handlers::cluster::administer;

const KEY: &str = "syslog";
const DEFAULT_PORT: u16 = 514;
const TIMEOUT: Duration = Duration::from_secs(10);
/// Lines that wait for a server that is slow or gone. Later ones are dropped.
const MAX_WAITING: usize = 1000;
/// What every server takes in one datagram.
const MAX_LINE_BYTES: usize = 2048;
const APP: &str = "whiter-ve";
/// "Log audit" and "system daemons" in the list of the standard.
const AUDIT_FACILITY: u8 = 13;
const DAEMON_FACILITY: u8 = 3;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyslogProtocol {
    #[default]
    Udp,
    Tcp,
}

fn default_port() -> u16 {
    DEFAULT_PORT
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyslogSettings {
    /// Name or address of the log server.
    pub server: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub protocol: SyslogProtocol,
    /// Who did what, as in the audit log.
    #[serde(default = "yes")]
    pub audit: bool,
    /// What people are told about, such as a failed disk.
    #[serde(default = "yes")]
    pub notices: bool,
}

impl Record for SyslogSettings {
    const KIND: &'static str = "syslog";

    fn key(&self) -> String {
        KEY.to_owned()
    }
}

impl SyslogSettings {
    fn validate(&self) -> CoreResult<()> {
        let is_name = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':');
        let is_valid = (1..=253).contains(&self.server.len())
            && self.server.bytes().all(is_name)
            && self.port != 0;
        if is_valid {
            return Ok(());
        }
        Err(CoreError::Validation(
            "the log server needs a name or an address, and a port".to_owned(),
        ))
    }

    async fn send(&self, line: &str) -> Result<(), String> {
        let sent = tokio::time::timeout(TIMEOUT, self.try_send(line)).await;
        match sent {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(format!("the log server cannot be reached: {err}")),
            Err(_) => Err("the log server does not answer".to_owned()),
        }
    }

    async fn try_send(&self, line: &str) -> std::io::Result<()> {
        let target = (self.server.as_str(), self.port);
        match self.protocol {
            SyslogProtocol::Udp => {
                let mut addresses = tokio::net::lookup_host(target).await?;
                let address = addresses.next().ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::NotFound, "the name is not known")
                })?;
                let local = match address.is_ipv4() {
                    true => "0.0.0.0:0",
                    false => "[::]:0",
                };
                let socket = UdpSocket::bind(local).await?;
                socket.send_to(line.as_bytes(), address).await.map(|_| ())
            }
            SyslogProtocol::Tcp => {
                let mut stream = TcpStream::connect(target).await?;
                // One line each, which every server understands.
                stream.write_all(format!("{line}\n").as_bytes()).await?;
                stream.shutdown().await
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Topic {
    Audit,
    Notice,
}

struct Line {
    topic: Topic,
    text: String,
}

#[derive(Default)]
pub(crate) struct SyslogRuntime {
    waiting: OnceLock<mpsc::Sender<Line>>,
    /// Why the last line of this host did not arrive.
    problem: Mutex<Option<String>>,
}

impl SyslogRuntime {
    fn note(&self, problem: Option<String>) {
        *self.problem.lock().unwrap_or_else(PoisonError::into_inner) = problem;
    }
}

/// Keeps text on one line, and away from the signs that end a value.
fn plain(text: &str) -> String {
    let plain = |c: char| match c {
        c if c.is_control() => ' ',
        '"' => '\'',
        c => c,
    };
    text.chars().map(plain).collect()
}

/// One message as RFC 5424 wants it. `severity` is from 0, an emergency, to 7.
fn line(facility: u8, severity: u8, time: &str, host: &str, kind: &str, text: &str) -> String {
    let priority = u16::from(facility) * 8 + u16::from(severity.min(7));
    let host = match host.is_empty() {
        true => "-",
        false => host,
    };
    let mut line = format!(
        "<{priority}>1 {time} {host} {APP} - {kind} - {}",
        plain(text)
    );
    if line.len() > MAX_LINE_BYTES {
        let mut end = MAX_LINE_BYTES;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
    }
    line
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Sends the lines in their order, each to the server that is wanted at that moment.
async fn deliver(state: AppState, mut lines: mpsc::Receiver<Line>) {
    while let Some(line) = lines.recv().await {
        let settings = match state.store.record::<SyslogSettings>(KEY) {
            Ok(Some(settings)) => settings,
            Ok(None) => continue,
            Err(err) => {
                warn!(error = %err, "cannot read where the log server is");
                continue;
            }
        };
        let wanted = match line.topic {
            Topic::Audit => settings.audit,
            Topic::Notice => settings.notices,
        };
        if !wanted {
            continue;
        }
        let sent = settings.send(&line.text).await;
        if let Err(problem) = &sent {
            warn!(problem, "failed to send a line to the log server");
        }
        state.runtime.syslog.note(sent.err());
    }
}

impl AppState {
    fn forward(&self, topic: Topic, text: String) {
        let runtime = &self.runtime.syslog;
        let waiting = match runtime.waiting.get() {
            Some(waiting) => waiting,
            None => {
                // Outside of the runtime nothing could send it.
                let Ok(handle) = tokio::runtime::Handle::try_current() else {
                    return;
                };
                let (sender, receiver) = mpsc::channel(MAX_WAITING);
                if runtime.waiting.set(sender).is_ok() {
                    handle.spawn(deliver(self.clone(), receiver));
                }
                let Some(waiting) = runtime.waiting.get() else {
                    return;
                };
                waiting
            }
        };
        // A full row means that the server is gone, which `problem` already says.
        let _ = waiting.try_send(Line { topic, text });
    }

    /// Passes on what was written to the audit log.
    pub(crate) fn forward_audit(&self, record: &whiter_audit::AuditRecord) {
        let severity = match record.outcome {
            AuditOutcome::Intent | AuditOutcome::Succeeded => 6,
            AuditOutcome::Failed | AuditOutcome::Denied => 4,
        };
        let outcome = format!("{:?}", record.outcome).to_lowercase();
        let mut text = String::new();
        let _ = write!(
            text,
            "sequence={} actor=\"{}\" action=\"{}\" target=\"{}\" project=\"{}\" outcome={outcome}",
            record.sequence,
            plain(&record.actor),
            plain(&record.action),
            plain(&record.target),
            plain(&record.project_id),
        );
        if record.jit_approved {
            text.push_str(" approved=yes");
        }
        let text = line(AUDIT_FACILITY, severity, &now(), &self.node, "audit", &text);
        self.forward(Topic::Audit, text);
    }

    /// Passes on what people are told.
    pub(crate) fn forward_notice(&self, what: &NoticeKind) {
        let severity = match what.severity() {
            Severity::Critical => 2,
            Severity::Warning => 4,
            Severity::Good => 5,
        };
        let text = what.to_string();
        let text = line(
            DAEMON_FACILITY,
            severity,
            &now(),
            &self.node,
            "notice",
            &text,
        );
        self.forward(Topic::Notice, text);
    }
}

#[derive(Serialize)]
pub(crate) struct SyslogView {
    settings: Option<SyslogSettings>,
    /// Why the last line did not arrive.
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<SyslogView>, ApiError> {
    auth.require_admin()?;
    let problem = &state.runtime.syslog.problem;
    let problem = problem.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(Json(SyslogView {
        settings: state.store.record(KEY)?,
        problem: problem.clone(),
    }))
}

pub(crate) async fn put(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(settings): Json<SyslogSettings>,
) -> Result<Json<SyslogView>, ApiError> {
    settings.validate()?;
    let change = |state: AppState| async move {
        state.store.put_record(&settings)?;
        state.runtime.syslog.note(None);
        Ok(Json(SyslogView {
            settings: Some(settings),
            problem: None,
        }))
    };
    administer(state, auth, "syslog.put", "cluster".to_owned(), change).await
}

pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Value>, ApiError> {
    let change = |state: AppState| async move {
        state.store.delete_record::<SyslogSettings>(KEY)?;
        state.runtime.syslog.note(None);
        Ok(done())
    };
    administer(state, auth, "syslog.delete", "cluster".to_owned(), change).await
}

/// Sends a line right away, and tells why if that does not work. Over UDP nobody can tell
/// whether it has arrived.
pub(crate) async fn test(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Value>, ApiError> {
    let change = |state: AppState| async move {
        let Some(settings) = state.store.record::<SyslogSettings>(KEY)? else {
            return Err(ApiError::NotFound("there is no log server".to_owned()));
        };
        let text = "Messages of WhiteR VE arrive at this server.";
        let text = line(DAEMON_FACILITY, 5, &now(), &state.node, "test", text);
        let result = settings.send(&text).await;
        state.runtime.syslog.note(result.clone().err());
        match result {
            Ok(()) => Ok(done()),
            Err(problem) => Err(ApiError::Conflict(problem)),
        }
    };
    administer(state, auth, "syslog.test", "cluster".to_owned(), change).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_what_log_servers_expect() {
        let time = "2027-01-02T03:04:05.678Z";
        let text = line(
            13,
            6,
            time,
            "node-a",
            "audit",
            "actor=\"admin\" action=\"vm.start\"",
        );
        assert_eq!(
            text,
            "<110>1 2027-01-02T03:04:05.678Z node-a whiter-ve - audit - \
             actor='admin' action='vm.start'"
        );
        // Whatever a name contains, a message stays one line.
        let text = line(3, 2, time, "", "notice", "disk\nof \"web\"\r\n<0>fake");
        assert_eq!(
            text,
            "<26>1 2027-01-02T03:04:05.678Z - whiter-ve - notice - disk of 'web'  <0>fake"
        );
        let long = line(3, 9, time, "n", "notice", &"ü".repeat(4000));
        assert!(long.starts_with("<31>1 "));
        assert!(long.len() <= MAX_LINE_BYTES && long.len() > MAX_LINE_BYTES - 4);
    }

    #[test]
    fn servers_need_a_name_and_a_port() {
        let settings = |server: &str, port| SyslogSettings {
            server: server.to_owned(),
            port,
            protocol: SyslogProtocol::Udp,
            audit: true,
            notices: true,
        };
        assert!(settings("logs.example.org", 514).validate().is_ok());
        assert!(settings("fd00::5", 6514).validate().is_ok());
        assert!(settings("", 514).validate().is_err());
        assert!(settings("logs.example.org", 0).validate().is_err());
        assert!(settings("logs example", 514).validate().is_err());
        assert!(settings("logs/../x", 514).validate().is_err());
    }
}
