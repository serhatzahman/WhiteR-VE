//! Access tokens for programs, such as `whiter-mcp`, the Terraform provider, and scripts.
//!
//! A token acts for the account that made it, but can be limited to less than the account may
//! do. It can never decide about approvals, make other tokens, or change accounts. It ends when
//! the password of the account changes.

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use subtle::ConstantTimeEq;
use uuid::Uuid;
use whiter_backup::Digest;
use whiter_core::{Record, Records, UserRole, validate_project_id};
use zeroize::Zeroizing;

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::{AuthContext, Session};
use crate::cluster::done;
use crate::error::ApiError;
use crate::request::RequestMeta;

const PREFIX: &str = "whiter_";
const SECRET_BYTES: usize = 32;
const MAX_DAYS: u16 = 366;
const MAX_NAME_CHARS: usize = 64;

/// The most a token can be used for. The role of the account still applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TokenScope {
    /// Only hears about what happens. For phones, which can get lost.
    Notices,
    ReadOnly,
    Operator,
    Admin,
}

impl TokenScope {
    fn limit(self, role: UserRole) -> UserRole {
        match (self, role) {
            (Self::Admin, role) => role,
            (Self::Operator, UserRole::Admin | UserRole::Operator) => UserRole::Operator,
            _ => UserRole::ReadOnly,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct AccessToken {
    id: Uuid,
    name: String,
    username: String,
    scope: TokenScope,
    /// Only these projects of the account. All of them if this is empty.
    #[serde(default)]
    projects: BTreeSet<String>,
    /// For a language model. Everything it does is marked as such in the audit log.
    mcp: bool,
    created_utc: DateTime<Utc>,
    expires_utc: DateTime<Utc>,
    /// Version of the account when the token was made.
    account_version: u64,
    secret_sha256: Digest,
}

impl Record for AccessToken {
    const KIND: &'static str = "access_token";

    fn key(&self) -> String {
        self.id.to_string()
    }
}

/// Whether this is an access token, and not that of a session.
pub(crate) fn is_access_token(text: &str) -> bool {
    text.starts_with(PREFIX)
}

fn invalid() -> ApiError {
    ApiError::Unauthorized("invalid or expired bearer token".to_owned())
}

fn parse(text: &str) -> Option<(Uuid, &str)> {
    let (id, secret) = text.strip_prefix(PREFIX)?.split_once('_')?;
    Some((id.parse().ok()?, secret))
}

impl AppState {
    fn known_token(&self, id: Uuid) -> Result<AccessToken, ApiError> {
        let token: Option<AccessToken> = self.store.record(&id.to_string())?;
        token
            .filter(|token| token.expires_utc > Utc::now())
            .ok_or_else(invalid)
    }

    /// Finds the token a client has presented.
    pub(crate) fn check_token(&self, text: &str) -> Result<AccessToken, ApiError> {
        let (id, secret) = parse(text).ok_or_else(invalid)?;
        let token = self.known_token(id)?;
        let hash = Digest::of(secret.as_bytes());
        let is_right = bool::from(hash.as_ref().ct_eq(token.secret_sha256.as_ref()));
        is_right.then_some(token).ok_or_else(invalid)
    }
}

impl AccessToken {
    /// Whether the token can be used for the request at all.
    fn allows(&self, method: &Method, path: &str) -> bool {
        if self.scope != TokenScope::Notices {
            return true;
        }
        let own = |id: &str| id.parse() == Ok(self.id);
        match path.strip_prefix("/api/v1/") {
            Some("notices") => *method == Method::GET,
            Some(rest) => {
                *method == Method::DELETE && rest.strip_prefix("auth/tokens/").is_some_and(own)
            }
            None => false,
        }
    }

    pub(crate) fn session(&self) -> Session {
        Session {
            username: self.username.clone(),
            token_version: self.account_version,
            token_expires_at: u64::try_from(self.expires_utc.timestamp()).unwrap_or(0),
            access_token: Some(self.id),
        }
    }
}

impl AuthContext {
    /// Takes away what the access token does not allow. Fails if it was deleted.
    pub(crate) fn limit(&mut self, state: &AppState, id: Uuid) -> Result<(), ApiError> {
        let token = state.known_token(id)?;
        if token.username != self.username {
            return Err(invalid());
        }
        let has_everything = self.has_global_scope();
        self.role = token.scope.limit(self.role);
        if !token.projects.is_empty() {
            let projects = token.projects.into_iter();
            let own = std::mem::take(&mut self.allowed_projects);
            self.allowed_projects = projects
                .filter(|project| has_everything || own.contains(project))
                .collect();
            // Administrators see every project.
            if self.role == UserRole::Admin {
                self.role = UserRole::Operator;
            }
        } else if has_everything {
            self.allowed_projects = vec!["*".to_owned()];
        }
        self.via_mcp |= token.mcp;
        Ok(())
    }

    /// For decisions that a program must not make, even if it has the rights of a person.
    pub(crate) fn require_person(&self) -> Result<(), ApiError> {
        if self.access_token.is_none() && !self.via_mcp && !self.is_system {
            return Ok(());
        }
        Err(ApiError::Forbidden(
            "a person has to do this after logging in, not a program with an access token"
                .to_owned(),
        ))
    }
}

#[derive(Serialize)]
pub(crate) struct TokenView {
    id: Uuid,
    name: String,
    username: String,
    scope: TokenScope,
    projects: BTreeSet<String>,
    mcp: bool,
    created_utc: DateTime<Utc>,
    expires_utc: DateTime<Utc>,
}

impl From<AccessToken> for TokenView {
    fn from(token: AccessToken) -> Self {
        Self {
            id: token.id,
            name: token.name,
            username: token.username,
            scope: token.scope,
            projects: token.projects,
            mcp: token.mcp,
            created_utc: token.created_utc,
            expires_utc: token.expires_utc,
        }
    }
}

/// Own tokens, or those of everyone for administrators.
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<TokenView>>, ApiError> {
    let mut tokens: Vec<AccessToken> = state.store.records()?;
    tokens.retain(|token| token.username == auth.username || auth.role == UserRole::Admin);
    Ok(Json(tokens.into_iter().map(TokenView::from).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TokenRequest {
    name: String,
    scope: TokenScope,
    #[serde(default)]
    projects: BTreeSet<String>,
    #[serde(default)]
    mcp: bool,
    #[serde(default = "default_days")]
    days: u16,
}

fn default_days() -> u16 {
    90
}

#[derive(Serialize)]
pub(crate) struct TokenCreated {
    #[serde(flatten)]
    view: TokenView,
    /// Only shown now.
    token: Zeroizing<String>,
}

pub(crate) async fn create(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<TokenRequest>,
) -> Result<(StatusCode, Json<TokenCreated>), ApiError> {
    const ACTION: &str = "token.create";
    let is_plain = |c: char| !c.is_control();
    let length = req.name.trim().chars().count();
    if !(1..=MAX_NAME_CHARS).contains(&length) || !req.name.chars().all(is_plain) {
        return Err(ApiError::BadRequest(format!(
            "a token needs a name of up to {MAX_NAME_CHARS} characters"
        )));
    }
    if !(1..=MAX_DAYS).contains(&req.days) {
        return Err(ApiError::BadRequest(format!(
            "a token can be valid for up to {MAX_DAYS} days"
        )));
    }
    for project in &req.projects {
        validate_project_id(project)?;
    }
    let id = Uuid::new_v4();
    let target = format!("token/{id}");
    state.audit_denial(&auth, "*", ACTION, &target, auth.require_person())?;
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    let mut secret = Zeroizing::new([0u8; SECRET_BYTES]);
    OsRng.fill_bytes(secret.as_mut());
    let secret = Zeroizing::new(hex::encode(secret.as_ref()));
    let now = Utc::now();
    let token = AccessToken {
        id,
        name: req.name.trim().to_owned(),
        username: auth.username.clone(),
        scope: req.scope,
        projects: req.projects,
        mcp: req.mcp,
        created_utc: now,
        expires_utc: now + Duration::days(i64::from(req.days)),
        account_version: auth.token_version,
        secret_sha256: Digest::of(secret.as_bytes()),
    };
    let text = Zeroizing::new(format!("{PREFIX}{}_{}", id.simple(), *secret));
    let created = state.store.create_record(&token);
    scope.finish(created.map_err(ApiError::from))?;
    let created = TokenCreated {
        view: token.into(),
        token: text,
    };
    Ok((StatusCode::CREATED, Json(created)))
}

/// Also possible with the token itself, so that a program can end its own access.
pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    const ACTION: &str = "token.delete";
    let target = format!("token/{id}");
    let known: Option<AccessToken> = state.store.record(&id.to_string())?;
    let is_own = |token: &AccessToken| match auth.access_token {
        Some(own) => own == token.id,
        None => token.username == auth.username || auth.role == UserRole::Admin,
    };
    let found = known
        .filter(is_own)
        .ok_or_else(|| ApiError::NotFound("there is no such token".to_owned()));
    state.audit_denial(&auth, "*", ACTION, &target, found)?;
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    let deleted = state.store.delete_record::<AccessToken>(&id.to_string());
    scope
        .finish(deleted.map_err(ApiError::from))
        .map(|_| done())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolCall {
    tool: String,
    #[serde(default)]
    target: Option<String>,
}

/// Notes in the audit log what a language model is about to do, including what it only reads.
pub(crate) async fn note_tool_call(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(call): Json<ToolCall>,
) -> Result<Json<Value>, ApiError> {
    if !auth.via_mcp {
        return Err(ApiError::BadRequest(
            "this is only for calls that come from a language model".to_owned(),
        ));
    }
    let is_plain = |text: &str, max: usize| {
        !text.is_empty() && text.len() <= max && !text.chars().any(char::is_control)
    };
    let is_name = |name: &str| {
        is_plain(name, 64) && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    };
    let target = call.target.as_deref().unwrap_or("cluster");
    if !is_name(&call.tool) || !is_plain(target, 256) {
        return Err(ApiError::BadRequest("a strange call of a tool".to_owned()));
    }
    let action = format!("mcp.{}", call.tool);
    let scope = AuditScope::begin(&state, &auth, "*", &action, target)?;
    scope.finish(Ok(done()))
}

/// Who a request comes from, if it has an access token.
pub(crate) fn authenticate(
    state: &AppState,
    text: &str,
    (method, path): (&Method, &str),
    via_mcp: bool,
    request: RequestMeta,
) -> Result<(AuthContext, bool), ApiError> {
    let token = state.check_token(text)?;
    if !token.allows(method, path) {
        return Err(ApiError::Forbidden(
            "this access token can only be used to hear about what happens".to_owned(),
        ));
    }
    let session = token.session();
    AuthContext::from_session(state, session, via_mcp, request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_never_adds_rights() {
        use UserRole::{Admin, Operator, ReadOnly};
        for (scope, role, expected) in [
            (TokenScope::Admin, Admin, Admin),
            (TokenScope::Admin, ReadOnly, ReadOnly),
            (TokenScope::Operator, Admin, Operator),
            (TokenScope::Operator, ReadOnly, ReadOnly),
            (TokenScope::ReadOnly, Admin, ReadOnly),
            (TokenScope::Notices, Admin, ReadOnly),
        ] {
            assert_eq!(scope.limit(role), expected);
        }
    }

    #[test]
    fn tokens_are_told_from_sessions() {
        let id = Uuid::new_v4();
        let text = format!("{PREFIX}{}_secret", id.simple());
        assert!(is_access_token(&text));
        assert_eq!(parse(&text), Some((id, "secret")));
        for wrong in ["eyJhbGciOi.x.y", "whiter_", "whiter_x_y", "home.123"] {
            assert_eq!(parse(wrong), None, "{wrong}");
        }
    }
}
