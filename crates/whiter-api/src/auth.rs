//! JWT issuance/verification and RBAC request extractor for `whiter-api`.

use axum::extract::FromRequestParts;
use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use chrono::Utc;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use whiter_core::{UserAccount, UserRole};

use crate::AppState;
use crate::cluster::SystemCall;
use crate::error::ApiError;
use crate::request::RequestMeta;
use crate::tokens;

pub const HEADER_VIA_MCP: &str = "x-whiter-via-mcp";
pub const HEADER_JIT_APPROVAL: &str = "x-whiter-jit-approval";

/// Minimum HS256 key length: 256 bits, matching the hash output size.
pub const MIN_JWT_SECRET_BYTES: usize = 32;

/// HS256 JWT signing and verification configuration.
pub struct JwtConfig {
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
    issuer: String,
    ttl_secs: u64,
}

impl JwtConfig {
    pub fn new(secret: &str, issuer: impl Into<String>, ttl_secs: u64) -> Result<Self, ApiError> {
        if secret.len() < MIN_JWT_SECRET_BYTES {
            return Err(ApiError::BadRequest(format!(
                "JWT secret must be at least {MIN_JWT_SECRET_BYTES} bytes"
            )));
        }
        if ttl_secs == 0 {
            return Err(ApiError::BadRequest(
                "JWT ttl_secs must be greater than zero".to_owned(),
            ));
        }
        Ok(Self {
            encoding_key: EncodingKey::from_secret(secret.as_bytes()),
            decoding_key: DecodingKey::from_secret(secret.as_bytes()),
            issuer: issuer.into(),
            ttl_secs,
        })
    }

    pub fn issue_token(&self, user: &UserAccount) -> Result<(String, u64), ApiError> {
        let now = unix_now();
        let claims = JwtClaims {
            sub: user.username.clone(),
            ver: user.token_version,
            iss: self.issuer.clone(),
            iat: now,
            exp: now.saturating_add(self.ttl_secs),
            jti: Uuid::new_v4().to_string(),
        };
        let token = encode(&Header::new(Algorithm::HS256), &claims, &self.encoding_key)
            .map_err(|err| ApiError::Internal(format!("failed to issue JWT: {err}")))?;
        Ok((token, self.ttl_secs))
    }

    pub fn verify_token(&self, token: &str) -> Result<JwtClaims, ApiError> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_issuer(&[self.issuer.as_str()]);
        // This host both issues and verifies tokens, so there is no clock skew to tolerate.
        validation.leeway = 0;
        decode::<JwtClaims>(token, &self.decoding_key, &validation)
            .ok()
            .map(|data| data.claims)
            // The library still accepts a token during the second in which it expires.
            .filter(|claims| claims.exp > unix_now())
            .ok_or_else(|| ApiError::Unauthorized("invalid or expired bearer token".to_owned()))
    }
}

/// Signed JWT payload. Role and project scope are deliberately absent: they are read from the
/// stored account on every request, so revoking them takes effect immediately.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JwtClaims {
    pub sub: String,
    /// `UserAccount::token_version` at issue time; a different stored value revokes the token.
    pub ver: u64,
    pub iss: String,
    pub iat: u64,
    pub exp: u64,
    pub jti: String,
}

/// Authenticated caller context injected into handlers.
///
/// As an extractor it rejects accounts that still have to change their password; only
/// [`PasswordChangeAuth`] accepts those.
#[derive(Debug, Clone)]
pub struct AuthContext {
    pub username: String,
    pub role: UserRole,
    pub allowed_projects: Vec<String>,
    pub via_mcp: bool,
    pub token_version: u64,
    /// Unix time at which the bearer token behind this context expires.
    pub token_expires_at: u64,
    /// Set if a program uses the account through one.
    pub access_token: Option<Uuid>,
    pub request: RequestMeta,
    /// The cluster acts on its own. What it does was approved when it was set up, so it needs no
    /// JIT tickets.
    pub is_system: bool,
}

/// What a token or a ticket stands for.
#[derive(Debug, Clone)]
pub(crate) struct Session {
    pub(crate) username: String,
    pub(crate) token_version: u64,
    pub(crate) token_expires_at: u64,
    pub(crate) access_token: Option<Uuid>,
}

impl AuthContext {
    /// Loads the current account for a session and rejects it if the account was disabled or its
    /// credentials changed since the token was issued.
    pub(crate) fn from_session(
        state: &AppState,
        session: Session,
        via_mcp: bool,
        request: RequestMeta,
    ) -> Result<(Self, bool), ApiError> {
        let user = state
            .store
            .get_user(&session.username)?
            .filter(|user| !user.disabled && user.token_version == session.token_version)
            .ok_or_else(|| ApiError::Unauthorized("invalid or expired bearer token".to_owned()))?;
        let must_change_password = user.must_change_password;
        let mut auth = Self {
            username: user.username,
            role: user.role,
            allowed_projects: user.allowed_projects,
            via_mcp,
            token_version: session.token_version,
            token_expires_at: session.token_expires_at,
            access_token: session.access_token,
            request,
            is_system: false,
        };
        if let Some(token) = session.access_token {
            auth.limit(state, token)?;
        }
        Ok((auth, must_change_password))
    }

    /// For what the cluster does on its own, such as moving workloads off a host.
    pub(crate) fn system(reason: &str, request: RequestMeta) -> Self {
        Self {
            username: format!("system:{reason}"),
            role: UserRole::Admin,
            allowed_projects: vec!["*".to_owned()],
            via_mcp: false,
            token_version: 0,
            token_expires_at: 0,
            access_token: None,
            request,
            is_system: true,
        }
    }

    pub(crate) fn session(&self) -> Session {
        Session {
            username: self.username.clone(),
            token_version: self.token_version,
            token_expires_at: self.token_expires_at,
            access_token: self.access_token,
        }
    }

    /// Re-reads the account, so long-lived connections notice revocation and scope changes.
    pub(crate) fn refresh(&self, state: &AppState) -> Result<Self, ApiError> {
        let (auth, must_change_password) =
            Self::from_session(state, self.session(), self.via_mcp, self.request.clone())?;
        reject_pending_password_change(must_change_password)?;
        Ok(auth)
    }

    pub fn require_admin(&self) -> Result<(), ApiError> {
        if self.role == UserRole::Admin {
            Ok(())
        } else {
            Err(ApiError::Forbidden(
                "admin role required for this operation".to_owned(),
            ))
        }
    }

    pub fn require_operator(&self) -> Result<(), ApiError> {
        match self.role {
            UserRole::Admin | UserRole::Operator => Ok(()),
            UserRole::ReadOnly => Err(ApiError::Forbidden(
                "read-only role cannot perform this operation".to_owned(),
            )),
        }
    }

    /// Whether the caller sees every project, and therefore cluster-wide data.
    pub fn has_global_scope(&self) -> bool {
        self.role == UserRole::Admin || self.allowed_projects.iter().any(|allowed| allowed == "*")
    }

    pub fn can_access_project(&self, project_id: &str) -> bool {
        self.has_global_scope()
            || self
                .allowed_projects
                .iter()
                .any(|allowed| allowed == project_id)
    }

    pub fn require_operator_for_project(&self, project_id: &str) -> Result<(), ApiError> {
        self.require_operator()?;
        if self.can_access_project(project_id) {
            Ok(())
        } else {
            Err(ApiError::Forbidden(format!(
                "operator access denied for project '{project_id}'"
            )))
        }
    }
}

impl FromRequestParts<AppState> for AuthContext {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let (auth, must_change_password) = authenticate(parts, state).await?;
        reject_pending_password_change(must_change_password)?;
        Ok(auth)
    }
}

/// Like [`AuthContext`], but also accepts accounts that must change their password first.
pub struct PasswordChangeAuth(pub AuthContext);

impl FromRequestParts<AppState> for PasswordChangeAuth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let (auth, _) = authenticate(parts, state).await?;
        if auth.access_token.is_some() {
            auth.require_person()?;
        }
        Ok(Self(auth))
    }
}

async fn authenticate(
    parts: &mut Parts,
    state: &AppState,
) -> Result<(AuthContext, bool), ApiError> {
    let Ok(request) = RequestMeta::from_request_parts(parts, state).await;
    if let Some(SystemCall(reason)) = parts.extensions.get() {
        return Ok((AuthContext::system(reason, request), false));
    }
    let token = extract_bearer_token(&parts.headers)?;
    let via_mcp = is_via_mcp(&parts.headers);
    let result = if tokens::is_access_token(token) {
        let call = (&parts.method, parts.uri.path());
        tokens::authenticate(state, token, call, via_mcp, request)
    } else {
        state.jwt.verify_token(token).and_then(|claims| {
            let session = Session {
                username: claims.sub,
                token_version: claims.ver,
                token_expires_at: claims.exp,
                access_token: None,
            };
            AuthContext::from_session(state, session, via_mcp, request)
        })
    };
    if matches!(result, Err(ApiError::Unauthorized(_))) {
        state.runtime.counters.auth_failure();
    }
    result
}

pub(crate) fn reject_pending_password_change(must_change: bool) -> Result<(), ApiError> {
    if must_change {
        return Err(ApiError::Forbidden(
            "password change required: call POST /api/v1/auth/password first".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn is_via_mcp(headers: &HeaderMap) -> bool {
    headers
        .get(HEADER_VIA_MCP)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
}

pub fn extract_bearer_token(headers: &HeaderMap) -> Result<&str, ApiError> {
    let header_value = headers
        .get(AUTHORIZATION)
        .ok_or_else(|| ApiError::Unauthorized("missing Authorization header".to_owned()))?;
    let raw = header_value
        .to_str()
        .map_err(|_| ApiError::Unauthorized("invalid Authorization header encoding".to_owned()))?;
    let token = raw
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::Unauthorized("expected Bearer token".to_owned()))?;
    Ok(token)
}

pub(crate) fn unix_now() -> u64 {
    u64::try_from(Utc::now().timestamp()).unwrap_or(0)
}
