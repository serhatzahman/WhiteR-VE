//! Tells people by e-mail what has happened. The whole cluster has one mail server.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use lettre::message::Mailbox;
use lettre::message::header::ContentType;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;
use tracing::warn;
use whiter_core::{CoreError, CoreResult, NoticeKind, Record, Records, Severity};
use zeroize::Zeroizing;

use crate::AppState;
use crate::auth::AuthContext;
use crate::cluster::done;
use crate::error::ApiError;
use crate::handlers::cluster::administer;

pub(crate) const KEY: &str = "mail";
const SECRET: &str = "mail";
const MAX_RECIPIENTS: usize = 20;
const MAX_PASSWORD_BYTES: usize = 500;
const TIMEOUT: Duration = Duration::from_secs(20);
/// Mails that wait for their server at the same time. More would be of no help to anybody.
const MAX_WAITING: usize = 50;
const PAUSES: [Duration; 3] = [
    Duration::from_secs(30),
    Duration::from_secs(300),
    Duration::from_secs(1800),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailSecurity {
    /// Encrypted from the beginning, usually at port 465.
    Tls,
    /// Encrypted after a greeting, usually at port 587. Nothing is sent without.
    StartTls,
    /// Only for servers in the own network, and only without a password.
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailSettings {
    pub server: String,
    pub port: u16,
    pub security: MailSecurity,
    /// Missing if the server does not want to know who sends.
    #[serde(default)]
    pub username: Option<String>,
    pub from: String,
    pub to: Vec<String>,
    /// Only what cannot wait.
    #[serde(default)]
    pub critical_only: bool,
}

impl Record for MailSettings {
    const KIND: &'static str = "mail";

    fn key(&self) -> String {
        KEY.to_owned()
    }
}

fn invalid(reason: impl Into<String>) -> CoreError {
    CoreError::Validation(reason.into())
}

fn mailbox(address: &str) -> CoreResult<Mailbox> {
    let mailbox: Result<Mailbox, _> = address.parse();
    mailbox.map_err(|_| invalid(format!("'{address}' is no e-mail address")))
}

impl MailSettings {
    fn validate(&self) -> CoreResult<()> {
        let is_host = |b: u8| b.is_ascii_alphanumeric() || b".-:".contains(&b);
        if !(1..=253).contains(&self.server.len()) || !self.server.bytes().all(is_host) {
            return Err(invalid("the server is a name or an IP address"));
        }
        if self.port == 0 {
            return Err(invalid("the port is a number from 1 to 65535"));
        }
        if self.to.is_empty() || self.to.len() > MAX_RECIPIENTS {
            return Err(invalid(format!(
                "there have to be 1 to {MAX_RECIPIENTS} recipients"
            )));
        }
        if let Some(name) = &self.username {
            if name.is_empty() || name.len() > 254 || name.contains(char::is_control) {
                return Err(invalid("the user name is not valid"));
            }
            if self.security == MailSecurity::None {
                return Err(invalid(
                    "a password is only sent through an encrypted connection",
                ));
            }
        }
        mailbox(&self.from)?;
        self.to.iter().try_for_each(|to| mailbox(to).map(|_| ()))
    }

    fn message(&self, subject: &str, body: String) -> CoreResult<Message> {
        let mut message = Message::builder()
            .from(mailbox(&self.from)?)
            .subject(subject);
        for to in &self.to {
            message = message.to(mailbox(to)?);
        }
        let message = message.header(ContentType::TEXT_PLAIN).body(body);
        message.map_err(|err| invalid(format!("the mail cannot be written: {err}")))
    }

    async fn send(&self, password: Option<&str>, message: Message) -> Result<(), String> {
        type Transport = AsyncSmtpTransport<Tokio1Executor>;
        let builder = match self.security {
            MailSecurity::Tls => Transport::relay(&self.server),
            MailSecurity::StartTls => Transport::starttls_relay(&self.server),
            MailSecurity::None => Ok(Transport::builder_dangerous(&self.server)),
        };
        let builder = builder.map_err(|err| err.to_string())?;
        let mut builder = builder.port(self.port).timeout(Some(TIMEOUT));
        if let Some(username) = &self.username {
            let password = password.ok_or("the password is missing")?;
            builder = builder.credentials(Credentials::new(username.clone(), password.to_owned()));
        }
        match tokio::time::timeout(2 * TIMEOUT, builder.build().send(message)).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(err)) => {
                let cause = std::error::Error::source(&err);
                let cause = cause.map(|cause| format!(": {cause}")).unwrap_or_default();
                Err(format!("{err}{cause}"))
            }
            Err(_) => Err("the mail server does not answer".to_owned()),
        }
    }
}

pub(crate) struct MailRuntime {
    waiting: Arc<Semaphore>,
    /// Why the last mail of this host did not arrive.
    problem: Mutex<Option<String>>,
    is_full: AtomicBool,
}

impl Default for MailRuntime {
    fn default() -> Self {
        Self {
            waiting: Arc::new(Semaphore::new(MAX_WAITING)),
            problem: Mutex::default(),
            is_full: AtomicBool::new(false),
        }
    }
}

impl MailRuntime {
    fn note(&self, problem: Option<String>) {
        *self.problem.lock().unwrap_or_else(PoisonError::into_inner) = problem;
    }
}

impl AppState {
    fn mail_password(&self) -> CoreResult<Option<Zeroizing<String>>> {
        let password = self.store.host_secret(SECRET)?;
        let password = password.and_then(|bytes| String::from_utf8(bytes.to_vec()).ok());
        Ok(password.map(Zeroizing::new))
    }

    async fn send_mail(&self, subject: &str, body: &str) -> Result<(), String> {
        let read = || -> CoreResult<_> {
            let settings: Option<MailSettings> = self.store.record(KEY)?;
            let Some(settings) = settings else {
                return Ok(None);
            };
            let message = settings.message(subject, body.to_owned())?;
            Ok(Some((settings, self.mail_password()?, message)))
        };
        match read().map_err(|err| err.to_string())? {
            Some((settings, password, message)) => {
                let password = password.as_ref().map(|password| password.as_str());
                settings.send(password, message).await
            }
            // Nobody wants mails any more.
            None => Ok(()),
        }
    }

    /// Sends a mail in the background if people want to know about this.
    pub(crate) fn mail(&self, what: &NoticeKind) -> CoreResult<()> {
        let Some(settings) = self.store.record::<MailSettings>(KEY)? else {
            return Ok(());
        };
        if settings.critical_only && what.severity() != Severity::Critical {
            return Ok(());
        }
        let runtime = &self.runtime.mail;
        let Ok(permit) = Arc::clone(&runtime.waiting).try_acquire_owned() else {
            if !runtime.is_full.swap(true, Ordering::Relaxed) {
                warn!("too many mails wait for their server, new ones are not sent");
            }
            return Ok(());
        };
        runtime.is_full.store(false, Ordering::Relaxed);
        let mark = match what.severity() {
            Severity::Good => "OK",
            Severity::Warning => "Warning",
            Severity::Critical => "Critical",
        };
        let text = what.to_string();
        let subject = format!("[{}] {mark}: {text}", self.cluster_name);
        let time = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC");
        let body = format!("{text}\n\n{time}\nWhiteR VE, {}\n", self.cluster_name);
        let state = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let mut pauses = PAUSES.iter();
            loop {
                let Err(problem) = state.send_mail(&subject, &body).await else {
                    state.runtime.mail.note(None);
                    return;
                };
                warn!(problem, "failed to send a mail");
                state.runtime.mail.note(Some(problem));
                let Some(pause) = pauses.next() else { return };
                tokio::time::sleep(*pause).await;
            }
        });
        Ok(())
    }
}

#[derive(Serialize)]
pub(crate) struct MailView {
    settings: Option<MailSettings>,
    /// Why the last mail did not arrive.
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<MailView>, ApiError> {
    auth.require_admin()?;
    let problem = &state.runtime.mail.problem;
    let problem = problem.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(Json(MailView {
        settings: state.store.record(KEY)?,
        problem: problem.clone(),
    }))
}

/// The password is never part of an answer. Without a new one, the old one stays.
pub(crate) async fn put(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(mut body): Json<Value>,
) -> Result<Json<MailView>, ApiError> {
    let malformed = |err: serde_json::Error| ApiError::BadRequest(err.to_string());
    let password = body
        .as_object_mut()
        .and_then(|body| body.remove("password"));
    let password: Option<Zeroizing<String>> = match password {
        Some(password) => serde_json::from_value(password).map_err(malformed)?,
        None => None,
    };
    let settings: MailSettings = serde_json::from_value(body).map_err(malformed)?;
    settings.validate()?;
    if password.as_ref().is_some_and(|password| {
        password.is_empty() || password.len() > MAX_PASSWORD_BYTES || password.contains('\n')
    }) {
        return Err(ApiError::BadRequest("the password is not valid".to_owned()));
    }
    let change = |state: AppState| async move {
        match (&settings.username, &password) {
            (Some(_), Some(password)) => {
                state.store.put_host_secret(SECRET, password.as_bytes())?;
            }
            (Some(_), None) => {
                let known: Option<MailSettings> = state.store.record(KEY)?;
                // Otherwise it could be sent to another server.
                let is_same = known.is_some_and(|known| {
                    (&known.server, known.port, &known.username, known.security)
                        == (
                            &settings.server,
                            settings.port,
                            &settings.username,
                            settings.security,
                        )
                });
                if !is_same {
                    return Err(ApiError::BadRequest(
                        "a new server or user name needs the password".to_owned(),
                    ));
                }
            }
            (None, _) => {
                state.store.delete_host_secret(SECRET)?;
            }
        }
        state.store.put_record(&settings)?;
        state.runtime.mail.note(None);
        Ok(Json(MailView {
            settings: Some(settings),
            problem: None,
        }))
    };
    administer(state, auth, "mail.put", "cluster".to_owned(), change).await
}

pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Value>, ApiError> {
    let change = |state: AppState| async move {
        state.store.delete_record::<MailSettings>(KEY)?;
        state.store.delete_host_secret(SECRET)?;
        state.runtime.mail.note(None);
        Ok(done())
    };
    administer(state, auth, "mail.delete", "cluster".to_owned(), change).await
}

/// Sends a mail right away, and tells why if that does not work.
pub(crate) async fn test(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Value>, ApiError> {
    let change = |state: AppState| async move {
        if state.store.record::<MailSettings>(KEY)?.is_none() {
            return Err(ApiError::NotFound("there is no mail server".to_owned()));
        }
        let subject = format!("[{}] Test", state.cluster_name);
        let body = "Notifications of WhiteR VE arrive at this address.\n";
        let result = state.send_mail(&subject, body).await;
        state.runtime.mail.note(result.clone().err());
        match result {
            Ok(()) => Ok(done()),
            Err(problem) => Err(ApiError::Conflict(problem)),
        }
    };
    administer(state, auth, "mail.test", "cluster".to_owned(), change).await
}
