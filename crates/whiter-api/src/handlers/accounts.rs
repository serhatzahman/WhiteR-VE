//! Login, password change, TOTP enrollment, and user administration.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use chrono::Utc;
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use whiter_core::{
    CoreError, UserAccount, UserPublicView, UserRole, hash_password_argon2id, normalize_username,
    validate_project_id, verify_password_argon2id, verify_totp_code_with_counter,
};
use zeroize::Zeroizing;

use crate::audit::AuditScope;
use crate::auth::{AuthContext, PasswordChangeAuth, is_via_mcp, unix_now};
use crate::error::ApiError;
use crate::runtime::{LoginKey, TOTP_ENROLLMENT_TTL, detached, run_blocking};
use crate::{AppState, RequestMeta};

const TOTP_SECRET_BYTES: usize = 20;
/// Audited in place of names that cannot belong to an account and may be arbitrary input.
const INVALID_USERNAME: &str = "(invalid)";

fn invalid_credentials() -> ApiError {
    ApiError::Unauthorized("invalid credentials".to_owned())
}

#[derive(Deserialize)]
pub(crate) struct LoginRequest {
    username: String,
    password: Zeroizing<String>,
    #[serde(default)]
    totp_code: Option<Zeroizing<String>>,
}

#[derive(Serialize)]
pub(crate) struct LoginResponse {
    access_token: String,
    token_type: &'static str,
    expires_in_secs: u64,
    user: UserPublicView,
}

impl LoginResponse {
    /// Lets somebody in whose identity has been proved.
    pub(crate) fn new(state: &AppState, user: &UserAccount) -> Result<Self, ApiError> {
        let (access_token, expires_in_secs) = state.jwt.issue_token(user)?;
        Ok(Self {
            access_token,
            token_type: "Bearer",
            expires_in_secs,
            user: UserPublicView::from(user),
        })
    }
}

pub(crate) async fn login(
    State(state): State<AppState>,
    request: RequestMeta,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let username = normalize_username(&req.username).ok();
    let key = LoginKey::new(request.client.map(|addr| addr.ip()), username.as_deref());
    state
        .runtime
        .login_limiter
        .begin(&key)
        .inspect_err(|_| state.runtime.counters.auth_failure())?;

    let via_mcp = is_via_mcp(&headers);
    let audited_name = username.clone().unwrap_or(INVALID_USERNAME.to_owned());
    let (check_state, name, req) = (state.clone(), username.clone(), Arc::new(req));
    let own = Arc::clone(&req);
    let verified = run_blocking(&state.runtime.login_permits, move || {
        verify_login(&check_state, name.as_deref(), &own)
    })
    .await?;
    let verified = match (verified, &username) {
        (None, Some(name)) => {
            // Somebody whose password a directory knows, if there is one.
            let known = state.directory_login(name, &req.password, &request).await?;
            match known {
                Some(user) => second_factor(&state, user, req.totp_code.as_ref())?,
                None => None,
            }
        }
        (verified, _) => verified,
    };
    let Some(user) = verified else {
        state.runtime.counters.auth_failure();
        state.audit_login(&audited_name, &request, via_mcp, false)?;
        return Err(invalid_credentials());
    };
    state.runtime.login_limiter.reset(&key);
    state.audit_login(&user.username, &request, via_mcp, true)?;

    Ok(Json(LoginResponse::new(&state, &user)?))
}

/// Returns `None` for every kind of wrong credential. The caller must not report which one it
/// was, and the password hash is computed even if there is no usable account.
fn verify_login(
    state: &AppState,
    username: Option<&str>,
    req: &LoginRequest,
) -> Result<Option<UserAccount>, ApiError> {
    let user = match username {
        Some(name) => state.store.get_user(name)?.filter(|user| !user.disabled),
        None => None,
    };
    let hash = user
        .as_ref()
        .map_or(state.runtime.dummy_password_hash.as_str(), |user| {
            user.password_hash.as_str()
        });
    let password_matches = verify_password_argon2id(&req.password, hash)?;
    let Some(user) = user.filter(|_| password_matches) else {
        return Ok(None);
    };
    second_factor(state, user, req.totp_code.as_ref())
}

/// Checks the code of people who have a second factor. `None` if it is missing or wrong.
fn second_factor(
    state: &AppState,
    user: UserAccount,
    code: Option<&Zeroizing<String>>,
) -> Result<Option<UserAccount>, ApiError> {
    let Some(secret) = state.store.decrypt_user_totp(&user)? else {
        return Ok(Some(user));
    };
    let Some(code) = code else {
        return Ok(None);
    };
    let Some(counter) = verify_totp_code_with_counter(&secret, code, unix_now())? else {
        return Ok(None);
    };
    match state
        .store
        .record_totp_used_counter(&user.username, counter)
    {
        Ok(()) => Ok(Some(user)),
        Err(CoreError::Unauthorized(_)) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Re-checks the caller's password, throttled like a login so that a stolen token cannot be used
/// to guess it.
pub(crate) async fn verify_current_password(
    state: &AppState,
    auth: &AuthContext,
    password: Zeroizing<String>,
) -> Result<(), ApiError> {
    let key = LoginKey::new(
        auth.request.client.map(|addr| addr.ip()),
        Some(&auth.username),
    );
    state.runtime.login_limiter.begin(&key)?;
    let store = state.store.clone();
    let username = auth.username.clone();
    let matches = run_blocking(&state.runtime.crypto_permits, move || {
        let user = store.get_user(&username)?.ok_or_else(invalid_credentials)?;
        Ok(verify_password_argon2id(&password, &user.password_hash)?)
    })
    .await?;
    if !matches {
        state.runtime.counters.auth_failure();
        return Err(invalid_credentials());
    }
    state.runtime.login_limiter.reset(&key);
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChangePasswordRequest {
    current_password: Zeroizing<String>,
    new_password: Zeroizing<String>,
}

/// Changes the caller's password. All tokens issued before, including the one used here, stop
/// working.
pub(crate) async fn change_password(
    State(state): State<AppState>,
    PasswordChangeAuth(auth): PasswordChangeAuth,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<Json<UserPublicView>, ApiError> {
    let target = format!("user/{}", auth.username);
    let scope = AuditScope::begin(&state, &auth, "*", "user.password_change", &target)?;
    detached(async move { scope.finish(apply_password_change(&state, &auth, req).await) }).await
}

async fn apply_password_change(
    state: &AppState,
    auth: &AuthContext,
    req: ChangePasswordRequest,
) -> Result<Json<UserPublicView>, ApiError> {
    if *req.new_password == *req.current_password {
        return Err(ApiError::BadRequest(
            "new password must differ from the current one".to_owned(),
        ));
    }
    verify_current_password(state, auth, req.current_password).await?;
    let store = state.store.clone();
    let username = auth.username.clone();
    let new_password = req.new_password;
    let user = run_blocking(&state.runtime.crypto_permits, move || {
        let hash = hash_password_argon2id(&new_password)?;
        Ok(store.update_user_password(&username, hash, true)?)
    })
    .await?;
    Ok(Json(UserPublicView::from(&user)))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnrollTotpRequest {
    /// Required to replace an existing TOTP secret.
    #[serde(default)]
    current_password: Option<Zeroizing<String>>,
}

#[derive(Serialize)]
pub(crate) struct EnrollTotpResponse {
    secret_base32: Zeroizing<String>,
    expires_in_secs: u64,
}

/// Generates a TOTP secret. It only takes effect once `confirm_totp` has seen a valid code.
pub(crate) async fn enroll_totp(
    State(state): State<AppState>,
    auth: AuthContext,
    body: Option<Json<EnrollTotpRequest>>,
) -> Result<Json<EnrollTotpResponse>, ApiError> {
    let req = body.map(|Json(value)| value).unwrap_or_default();
    let target = format!("user/{}", auth.username);
    auth.require_person()?;
    let scope = AuditScope::begin(&state, &auth, "*", "user.totp_enroll", &target)?;
    detached(async move { scope.finish(begin_totp_enrollment(&state, auth, req).await) }).await
}

async fn begin_totp_enrollment(
    state: &AppState,
    auth: AuthContext,
    req: EnrollTotpRequest,
) -> Result<Json<EnrollTotpResponse>, ApiError> {
    let already_enrolled = state
        .store
        .get_user(&auth.username)?
        .is_some_and(|user| user.totp_secret_encrypted.is_some());
    if already_enrolled {
        let password = req.current_password.ok_or_else(|| {
            ApiError::Forbidden("replacing TOTP requires current_password".to_owned())
        })?;
        verify_current_password(state, &auth, password).await?;
    }
    let secret_base32 = generate_totp_secret();
    state
        .runtime
        .totp_enrollments
        .insert(auth.username, secret_base32.clone());
    Ok(Json(EnrollTotpResponse {
        secret_base32,
        expires_in_secs: TOTP_ENROLLMENT_TTL.as_secs(),
    }))
}

#[derive(Deserialize)]
pub(crate) struct ConfirmTotpRequest {
    code: Zeroizing<String>,
}

/// Activates the pending TOTP secret. Existing tokens stop working, and the code used here cannot
/// be used again to log in.
pub(crate) async fn confirm_totp(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<ConfirmTotpRequest>,
) -> Result<Json<UserPublicView>, ApiError> {
    let target = format!("user/{}", auth.username);
    auth.require_person()?;
    let scope = AuditScope::begin(&state, &auth, "*", "user.totp_confirm", &target)?;
    detached(async move { scope.finish(activate_totp(&state, auth.username, req).await) }).await
}

async fn activate_totp(
    state: &AppState,
    username: String,
    req: ConfirmTotpRequest,
) -> Result<Json<UserPublicView>, ApiError> {
    let secret = state
        .runtime
        .totp_enrollments
        .get(&username)
        .ok_or_else(|| ApiError::Conflict("no pending TOTP enrollment".to_owned()))?;
    let counter = verify_totp_code_with_counter(&secret, &req.code, unix_now())?
        .ok_or_else(|| ApiError::BadRequest("invalid TOTP code".to_owned()))?;
    let store = state.store.clone();
    let account = username.clone();
    let user = run_blocking(&state.runtime.crypto_permits, move || {
        let user = store.set_user_totp(&account, &secret)?;
        store.record_totp_used_counter(&account, counter)?;
        Ok(user)
    })
    .await?;
    state.runtime.totp_enrollments.take(&username);
    Ok(Json(UserPublicView::from(&user)))
}

fn generate_totp_secret() -> Zeroizing<String> {
    let mut bytes = Zeroizing::new([0u8; TOTP_SECRET_BYTES]);
    OsRng.fill_bytes(bytes.as_mut());
    encode_base32(bytes.as_ref())
}

/// Unpadded RFC 4648 base32.
fn encode_base32(bytes: &[u8]) -> Zeroizing<String> {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = Zeroizing::new(String::with_capacity(bytes.len().div_ceil(5) * 8));
    for chunk in bytes.chunks(5) {
        let mut group = [0u8; 8];
        group[3..3 + chunk.len()].copy_from_slice(chunk);
        let bits = u64::from_be_bytes(group);
        for index in 0..(chunk.len() * 8).div_ceil(5) {
            let value = (bits >> (35 - 5 * index)) & 0x1f;
            out.push(char::from(ALPHABET[value as usize]));
        }
    }
    out
}

#[derive(Deserialize)]
// Rejects the former `totp_secret_base32` instead of silently creating an account without MFA.
#[serde(deny_unknown_fields)]
pub(crate) struct CreateUserRequest {
    username: String,
    password: Zeroizing<String>,
    role: UserRole,
    allowed_projects: Vec<String>,
    #[serde(default)]
    must_change_password: bool,
}

pub(crate) async fn create_user(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<CreateUserRequest>,
) -> Result<(StatusCode, Json<UserPublicView>), ApiError> {
    const ACTION: &str = "user.create";
    let username = normalize_username(&req.username)?;
    let target = format!("user/{username}");
    let permission = auth.require_admin().and_then(|()| auth.require_person());
    state.audit_denial(&auth, "*", ACTION, &target, permission)?;
    for project in req.allowed_projects.iter().filter(|name| *name != "*") {
        validate_project_id(project)?;
    }

    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    detached(async move {
        let store = state.store.clone();
        let result = run_blocking(&state.runtime.crypto_permits, move || {
            let user = UserAccount {
                id: Uuid::new_v4(),
                username,
                password_hash: hash_password_argon2id(&req.password)?,
                role: req.role,
                allowed_projects: req.allowed_projects,
                totp_secret_encrypted: None,
                created_utc: Utc::now().to_rfc3339(),
                disabled: false,
                must_change_password: req.must_change_password,
                token_version: 0,
                last_totp_counter: None,
            };
            store.create_user_checked(&user)?;
            Ok((StatusCode::CREATED, Json(UserPublicView::from(&user))))
        })
        .await;
        scope.finish(result)
    })
    .await
}

pub(crate) async fn list_users(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<UserPublicView>>, ApiError> {
    auth.require_admin()?;
    auth.require_person()?;
    let mut users = state.store.list_users()?;
    users.sort_by(|a, b| a.username.cmp(&b.username));
    Ok(Json(users.iter().map(UserPublicView::from).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UserAccess {
    role: UserRole,
    allowed_projects: Vec<String>,
    #[serde(default)]
    disabled: bool,
}

/// Begins a change of somebody else's account. One's own could otherwise be the last one that can
/// change anything.
fn begin_user_change(
    state: &AppState,
    auth: &AuthContext,
    action: &'static str,
    username: &str,
) -> Result<AuditScope, ApiError> {
    let target = format!("user/{username}");
    let permission = auth.require_admin().and_then(|()| auth.require_person());
    state.audit_denial(auth, "*", action, &target, permission)?;
    if username == auth.username {
        return Err(ApiError::Conflict(
            "administrators cannot change their own account here".to_owned(),
        ));
    }
    AuditScope::begin(state, auth, "*", action, &target)
}

pub(crate) async fn put_user(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(username): Path<String>,
    Json(access): Json<UserAccess>,
) -> Result<Json<UserPublicView>, ApiError> {
    let username = normalize_username(&username)?;
    for project in access.allowed_projects.iter().filter(|name| *name != "*") {
        validate_project_id(project)?;
    }
    let scope = begin_user_change(&state, &auth, "user.change", &username)?;
    let (role, projects) = (access.role, access.allowed_projects);
    let changed = state
        .store
        .set_user_access(&username, role, projects, access.disabled);
    scope.finish(
        changed
            .map(|user| Json(UserPublicView::from(&user)))
            .map_err(ApiError::from),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResetUserRequest {
    password: Zeroizing<String>,
    /// For people who have lost their phone.
    #[serde(default)]
    forget_second_factor: bool,
}

/// Gives somebody a password for one login, after which they have to choose their own.
pub(crate) async fn reset_user(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(username): Path<String>,
    Json(req): Json<ResetUserRequest>,
) -> Result<Json<UserPublicView>, ApiError> {
    let username = normalize_username(&username)?;
    let scope = begin_user_change(&state, &auth, "user.reset", &username)?;
    detached(async move {
        let store = state.store.clone();
        let result = run_blocking(&state.runtime.crypto_permits, move || {
            let hash = hash_password_argon2id(&req.password)?;
            Ok(store.reset_user(&username, hash, req.forget_second_factor)?)
        })
        .await;
        let result = result.and_then(|user| {
            if req.forget_second_factor {
                state.forget_passkeys(&user.username)?;
            }
            Ok(user)
        });
        scope.finish(result.map(|user| Json(UserPublicView::from(&user))))
    })
    .await
}

pub(crate) async fn disable_user(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(username): Path<String>,
) -> Result<Json<UserPublicView>, ApiError> {
    const ACTION: &str = "user.disable";
    let username = normalize_username(&username)?;
    let target = format!("user/{username}");
    let permission = auth.require_admin().and_then(|()| auth.require_person());
    state.audit_denial(&auth, "*", ACTION, &target, permission)?;
    if username == auth.username {
        return Err(ApiError::Conflict(
            "administrators cannot disable their own account".to_owned(),
        ));
    }
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    scope.finish(
        state
            .store
            .set_user_disabled(&username, true)
            .map(|user| Json(UserPublicView::from(&user)))
            .map_err(ApiError::from),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_matches_rfc4648_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "MY"),
            ("fo", "MZXQ"),
            ("foo", "MZXW6"),
            ("foob", "MZXW6YQ"),
            ("fooba", "MZXW6YTB"),
            ("foobar", "MZXW6YTBOI"),
        ] {
            assert_eq!(encode_base32(input.as_bytes()).as_str(), expected);
        }
        assert!(whiter_core::validate_totp_secret_base32(&generate_totp_secret()).is_ok());
    }
}
