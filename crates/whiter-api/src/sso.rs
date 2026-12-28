//! Signing in with an account of somebody else, such as a company or Google (OpenID Connect).
//!
//! The browser goes to the provider and comes back here. The program that has begun waits for the
//! result with a ticket nobody else knows. If that program is not the page in the same browser,
//! people compare a code first.

mod oidc;
mod page;

use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use chrono::Utc;
use rand::RngCore;
use rand::rngs::OsRng;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;
use whiter_audit::{AuditDraft, AuditOutcome};
use whiter_core::{
    CoreError, CoreResult, Record, Records, UserAccount, UserRole, hash_password_argon2id,
    normalize_username, validate_project_id,
};
use zeroize::Zeroizing;

use self::oidc::{Identity, Proof, Provider};
use self::page::Language;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::cluster::done;
use crate::error::ApiError;
use crate::handlers::accounts::LoginResponse;
use crate::handlers::cluster::administer;
use crate::runtime::{ExpiringMap, detached, run_blocking};
use crate::{AppState, RequestMeta};

const KEY: &str = "sso";
const SECRET: &str = "sso";
const CALLBACK: &str = "/api/v1/auth/sso/callback";
const COOKIE: &str = "whiter_sso";
/// People may have to look for their phone first.
const TIME_TO_SIGN_IN: Duration = Duration::from_secs(600);
/// Everybody can begin a sign-in, so they are counted.
const MAX_ATTEMPTS: usize = 2000;
const MAX_ATTEMPTS_PER_CLIENT: usize = 30;
const MAX_DOMAINS: usize = 50;
const MAX_SECRET_BYTES: usize = 1000;
/// Letters and digits that cannot be mistaken for each other.
const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// Length of the part of a ticket that names the attempt.
const ID_CHARS: usize = 32;

/// What people get who sign in for the first time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewUsers {
    pub role: UserRole,
    pub allowed_projects: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SsoSettings {
    /// Shown on the button.
    pub name: String,
    pub issuer: String,
    pub client_id: String,
    /// Where browsers reach this server, such as `https://ve.example.com`.
    pub address: String,
    /// Only e-mail addresses of these domains may sign in. Empty for all.
    #[serde(default)]
    pub domains: Vec<String>,
    /// For providers that check addresses but do not say so.
    #[serde(default)]
    pub trust_emails: bool,
    /// Without it, only people who already have an account can sign in.
    #[serde(default)]
    pub new_users: Option<NewUsers>,
}

impl Record for SsoSettings {
    const KIND: &'static str = "sso";

    fn key(&self) -> String {
        KEY.to_owned()
    }
}

/// Connects somebody at the provider with a user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SsoLink {
    pub id: String,
    pub issuer: String,
    pub username: String,
    #[serde(default)]
    pub email: Option<String>,
    pub created_utc: String,
}

impl Record for SsoLink {
    const KIND: &'static str = "sso_link";

    fn key(&self) -> String {
        self.id.clone()
    }
}

fn link_id(issuer: &str, subject: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(issuer.trim_end_matches('/').as_bytes());
    digest.update([0]);
    digest.update(subject.as_bytes());
    hex::encode(digest.finalize())
}

fn invalid(reason: impl Into<String>) -> CoreError {
    CoreError::Validation(reason.into())
}

fn safe_url(text: &str, what: &str) -> CoreResult<Url> {
    let url = Url::parse(text).ok().filter(|url| {
        oidc::is_safe(url)
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    });
    url.filter(|_| text.len() <= 500)
        .ok_or_else(|| invalid(format!("{what} has to begin with https://")))
}

impl SsoSettings {
    fn validate(&mut self) -> CoreResult<()> {
        let is_text = |text: &str, max: usize| {
            !text.trim().is_empty()
                && text.chars().count() <= max
                && !text.contains(char::is_control)
        };
        if !is_text(&self.name, 40) {
            return Err(invalid("the name has to have 1 to 40 characters"));
        }
        if !is_text(&self.client_id, 300) {
            return Err(invalid("the client ID is not valid"));
        }
        safe_url(&self.issuer, "the address of the sign-in service")?;
        let address = safe_url(&self.address, "the address of this server")?;
        if address.path() != "/" {
            return Err(invalid("the address of this server has no path"));
        }
        self.address = address.origin().ascii_serialization();
        if self.domains.len() > MAX_DOMAINS {
            return Err(invalid(format!(
                "at most {MAX_DOMAINS} domains are allowed"
            )));
        }
        for domain in &mut self.domains {
            *domain = domain.trim().to_lowercase();
            let is_domain = |b: u8| b.is_ascii_alphanumeric() || b".-".contains(&b);
            if !(1..=253).contains(&domain.len()) || !domain.bytes().all(is_domain) {
                return Err(invalid(format!("'{domain}' is no domain")));
            }
        }
        if let Some(new_users) = &self.new_users {
            // Otherwise everybody with an account at Google would get one here.
            if self.domains.is_empty() {
                return Err(invalid(
                    "new people can only get an account if the domains are limited",
                ));
            }
            if new_users.role == UserRole::Admin {
                return Err(invalid("new people cannot become administrators"));
            }
            if new_users.allowed_projects.is_empty() {
                return Err(invalid("new people need at least one project"));
            }
            let projects = new_users.allowed_projects.iter();
            projects
                .filter(|name| *name != "*")
                .try_for_each(|name| validate_project_id(name))?;
        }
        Ok(())
    }

    fn redirect_uri(&self) -> String {
        format!("{}{CALLBACK}", self.address)
    }

    /// The address that says who somebody is, if it can be believed.
    fn email_of(&self, identity: &Identity) -> Option<String> {
        let email = identity.email.as_deref()?;
        let is_known = identity.is_email_verified || self.trust_emails;
        let email = normalize_username(email).ok().filter(|_| is_known)?;
        let (name, domain) = email.rsplit_once('@')?;
        (!name.is_empty() && !domain.is_empty()).then_some(email)
    }

    fn admits(&self, email: Option<&str>) -> bool {
        let domain = email.and_then(|email| email.rsplit_once('@'));
        self.domains.is_empty()
            || domain.is_some_and(|(_, domain)| self.domains.iter().any(|known| known == domain))
    }
}

#[derive(Clone)]
enum Progress {
    /// The person is at the provider.
    Away,
    /// The answer of the provider is being checked.
    Checking,
    /// The code still has to be compared.
    Identified(Identity),
    Done(String),
    Failed(String),
}

pub(crate) struct Attempt {
    client: Option<IpAddr>,
    settings: SsoSettings,
    provider: Provider,
    proof: Proof,
    /// Together with the id, this is the ticket.
    secret: String,
    /// Known only to the browser if the page in it has begun.
    cookie: Option<String>,
    code: String,
    /// Who wants to connect an account they have already.
    link_to: Option<AuthContext>,
    progress: Mutex<Progress>,
}

impl Attempt {
    fn progress(&self) -> Progress {
        let progress = self.progress.lock();
        progress.unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn set(&self, progress: Progress) {
        *self.progress.lock().unwrap_or_else(PoisonError::into_inner) = progress;
    }

    /// Goes on if the attempt is where it should be, so that nothing is done twice.
    fn advance<T>(&self, take: impl FnOnce(&Progress) -> Option<T>) -> Option<T> {
        let mut progress = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
        let taken = take(&progress)?;
        *progress = Progress::Checking;
        Some(taken)
    }
}

pub(crate) struct SsoRuntime {
    attempts: ExpiringMap<String, Arc<Attempt>>,
}

impl Default for SsoRuntime {
    fn default() -> Self {
        Self {
            attempts: ExpiringMap::new(TIME_TO_SIGN_IN),
        }
    }
}

fn random_hex<const N: usize>() -> String {
    let mut bytes = [0u8; N];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn random_code() -> String {
    let mut bytes = [0u8; 8];
    OsRng.fill_bytes(&mut bytes);
    let mut code: String = bytes
        .iter()
        .map(|b| char::from(CODE_ALPHABET[usize::from(b % 32)]))
        .collect();
    code.insert(4, '-');
    code
}

/// Tickets name the host that knows them: `<secret>.<node>`.
fn split(ticket: &str) -> Option<(&str, &str)> {
    let (secret, _) = ticket.split_once('.')?;
    secret.split_at_checked(ID_CHARS)
}

fn unknown() -> ApiError {
    ApiError::NotFound("the sign-in is not known or took too long".to_owned())
}

#[derive(Serialize)]
pub(crate) struct Begun {
    /// Where the browser has to go.
    url: String,
    ticket: String,
    /// Has to be shown. Missing if the browser has proved to be the same one.
    code: Option<String>,
    expires_in_secs: u64,
}

#[derive(Deserialize)]
pub(crate) struct TicketQuery {
    #[serde(default)]
    ticket: String,
}

#[derive(Deserialize)]
pub(crate) struct Returned {
    #[serde(default)]
    state: String,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

impl AppState {
    fn sso_settings(&self) -> CoreResult<Option<SsoSettings>> {
        self.store.record(KEY)
    }

    async fn begin_sso(
        &self,
        request: &RequestMeta,
        headers: &HeaderMap,
        link_to: Option<AuthContext>,
    ) -> Result<Response, ApiError> {
        let settings = self.sso_settings()?;
        let settings = settings
            .ok_or_else(|| ApiError::NotFound("no sign-in service is set up".to_owned()))?;
        let client = request.client.map(|client| client.ip().to_canonical());
        let attempts = &self.runtime.sso.attempts;
        if attempts.count(|_| true) >= MAX_ATTEMPTS
            || attempts.count(|attempt| attempt.client == client) >= MAX_ATTEMPTS_PER_CLIENT
        {
            return Err(ApiError::TooManyRequests {
                retry_after_secs: 60,
            });
        }
        let provider = Provider::discover(&settings.issuer).await;
        let provider = provider.map_err(ApiError::Unavailable)?;
        let origin = headers.get(header::ORIGIN);
        let is_page = origin.is_some_and(|origin| origin == settings.address.as_str());
        let (id, secret) = (random_hex::<16>(), random_hex::<32>());
        let attempt = Attempt {
            client,
            proof: Proof {
                nonce: random_hex::<32>(),
                verifier: random_hex::<32>(),
            },
            secret,
            cookie: is_page.then(random_hex::<32>),
            code: random_code(),
            link_to,
            progress: Mutex::new(Progress::Away),
            settings,
            provider,
        };
        let state = format!("{id}.{}", self.node);
        let settings = &attempt.settings;
        let url = attempt
            .provider
            .sign_in_url(settings, &state, &attempt.proof);
        let mut response = Json(Begun {
            url: url.into(),
            ticket: format!("{id}{}.{}", attempt.secret, self.node),
            code: (!is_page).then(|| attempt.code.clone()),
            expires_in_secs: TIME_TO_SIGN_IN.as_secs(),
        })
        .into_response();
        let headers = response.headers_mut();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Some(cookie) = &attempt.cookie {
            let secure = if settings.address.starts_with("https:") {
                "; Secure"
            } else {
                ""
            };
            let age = TIME_TO_SIGN_IN.as_secs();
            let cookie = format!(
                "{COOKIE}={cookie}; Path=/api/v1/auth/sso; Max-Age={age}; HttpOnly; \
                 SameSite=Lax{secure}"
            );
            if let Ok(cookie) = HeaderValue::from_str(&cookie) {
                headers.insert(header::SET_COOKIE, cookie);
            }
        }
        attempts.insert(id, Arc::new(attempt));
        Ok(response)
    }

    /// Finds the user somebody is, or makes them one.
    async fn user_of(
        &self,
        attempt: &Attempt,
        identity: &Identity,
        request: &RequestMeta,
    ) -> Result<String, ApiError> {
        let settings = &attempt.settings;
        // The administrator may have changed their mind in the meantime.
        if self.sso_settings()?.as_ref() != Some(settings) {
            return Err(ApiError::Conflict(
                "the settings of the sign-in service have changed".to_owned(),
            ));
        }
        let email = settings.email_of(identity);
        if !settings.admits(email.as_deref()) {
            return Err(ApiError::Forbidden(
                "this account does not belong to a permitted domain".to_owned(),
            ));
        }
        let id = link_id(&settings.issuer, &identity.subject);
        let known: Option<SsoLink> = self.store.record(&id)?;
        let link = |username: &str| SsoLink {
            id: id.clone(),
            issuer: settings.issuer.clone(),
            username: username.to_owned(),
            email: email.clone(),
            created_utc: Utc::now().to_rfc3339(),
        };
        if let Some(auth) = &attempt.link_to {
            return self.connect_sso(auth, known, link(&auth.username));
        }
        if let Some(known) = known {
            return Ok(known.username);
        }
        let Some(email) = &email else {
            return Err(ApiError::Forbidden(
                "the sign-in service does not confirm an e-mail address; sign in with your \
                 password and connect the account first"
                    .to_owned(),
            ));
        };
        let user = match self.store.get_user(email)? {
            Some(user) => user,
            None => self.create_sso_user(settings, email, request).await?,
        };
        let links: Vec<SsoLink> = self.store.records()?;
        let is_taken =
            |link: &SsoLink| link.username == user.username && link.issuer == settings.issuer;
        // An address can be given to somebody else, an account here cannot.
        if links.iter().any(is_taken) {
            return Err(ApiError::Forbidden(
                "this user is already connected with another account".to_owned(),
            ));
        }
        self.store.put_record(&link(&user.username))?;
        Ok(user.username)
    }

    fn connect_sso(
        &self,
        auth: &AuthContext,
        known: Option<SsoLink>,
        link: SsoLink,
    ) -> Result<String, ApiError> {
        let target = format!("user/{}", auth.username);
        let scope = AuditScope::begin(self, auth, "*", "user.sso_connect", &target)?;
        let connect = || {
            let user = self.store.get_user(&auth.username)?;
            if !user.is_some_and(|user| !user.disabled && user.token_version == auth.token_version)
            {
                return Err(ApiError::Unauthorized(
                    "the session has ended in the meantime".to_owned(),
                ));
            }
            if known.is_some_and(|known| known.username != auth.username) {
                return Err(ApiError::Conflict(
                    "this account is already connected with another user".to_owned(),
                ));
            }
            self.store.put_record(&link)?;
            Ok(auth.username.clone())
        };
        let connected = connect();
        scope.finish(connected)
    }

    async fn create_sso_user(
        &self,
        settings: &SsoSettings,
        email: &str,
        request: &RequestMeta,
    ) -> Result<UserAccount, ApiError> {
        let new_users = settings.new_users.clone().ok_or_else(|| {
            ApiError::Forbidden(format!(
                "there is no user '{email}'; ask an administrator for one"
            ))
        })?;
        let (store, username) = (self.store.clone(), email.to_owned());
        let user = run_blocking(&self.runtime.crypto_permits, move || {
            // Nobody knows this password. An administrator can set another one.
            let password = Zeroizing::new(random_hex::<32>());
            let user = UserAccount {
                id: Uuid::new_v4(),
                username,
                password_hash: hash_password_argon2id(&password)?,
                role: new_users.role,
                allowed_projects: new_users.allowed_projects,
                totp_secret_encrypted: None,
                created_utc: Utc::now().to_rfc3339(),
                disabled: false,
                must_change_password: false,
                token_version: 0,
                last_totp_counter: None,
            };
            store.create_user_checked(&user)?;
            Ok(user)
        })
        .await?;
        self.append_audit(AuditDraft {
            actor: user.username.clone(),
            project_id: "*".to_owned(),
            action: "user.create".to_owned(),
            target: format!("user/{}", user.username),
            via_mcp: false,
            jit_approved: false,
            outcome: AuditOutcome::Succeeded,
            request_id: Some(request.request_id.clone()),
            source_ip: request.source_ip(),
        })?;
        Ok(user)
    }

    async fn settle_sso(
        &self,
        attempt: &Attempt,
        identity: Identity,
        request: &RequestMeta,
    ) -> Result<(), String> {
        let user = self.user_of(attempt, &identity, request).await;
        match user {
            Ok(username) => {
                attempt.set(Progress::Done(username));
                Ok(())
            }
            Err(err) => {
                let reason = err.public_message().to_owned();
                tracing::warn!(error = %err, "refused a sign-in through the sign-in service");
                attempt.set(Progress::Failed(reason.clone()));
                Err(reason)
            }
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Offer {
    /// The name of the service, if there is one.
    name: Option<String>,
}

/// Tells programs whether there is anything to offer. This has to work before a sign-in.
pub(crate) async fn offer(State(state): State<AppState>) -> Result<Json<Offer>, ApiError> {
    let settings = state.sso_settings()?;
    Ok(Json(Offer {
        name: settings.map(|settings| settings.name),
    }))
}

pub(crate) async fn start(
    State(state): State<AppState>,
    request: RequestMeta,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    state.begin_sso(&request, &headers, None).await
}

/// Connects the account at the provider with the one that is signed in.
pub(crate) async fn start_link(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    auth.require_person()?;
    let request = auth.request.clone();
    state.begin_sso(&request, &headers, Some(auth)).await
}

fn cookie_of(headers: &HeaderMap) -> Option<&str> {
    let cookies = headers.get_all(header::COOKIE).into_iter();
    let mut cookies = cookies
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='));
    cookies.find_map(|(name, value)| (name == COOKIE).then_some(value))
}

/// The browser comes back from the provider.
pub(crate) async fn callback(
    State(state): State<AppState>,
    request: RequestMeta,
    headers: HeaderMap,
    Query(returned): Query<Returned>,
) -> Response {
    let language = Language::of(&headers);
    let id = returned.state.split_once('.').map(|(id, _)| id.to_owned());
    let attempt = id.and_then(|id| state.runtime.sso.attempts.get(&id));
    let Some(attempt) = attempt else {
        return page::failed(language, unknown().public_message());
    };
    if let Some(expected) = &attempt.cookie {
        let is_same = cookie_of(&headers)
            .is_some_and(|cookie| bool::from(cookie.as_bytes().ct_eq(expected.as_bytes())));
        if !is_same {
            return page::failed(language, "the sign-in has begun in another browser");
        }
    }
    let is_away = |progress: &Progress| matches!(progress, Progress::Away).then_some(());
    if attempt.advance(is_away).is_none() {
        return page::failed(language, "this sign-in has already been used");
    }
    let work = detached(async move {
        let identity = match (&returned.code, &returned.error) {
            (Some(code), None) => {
                let secret = state.store.host_secret(SECRET).map_err(|err| {
                    tracing::warn!(error = %err, "failed to read the secret for sign-ins");
                    "the server cannot read its settings".to_owned()
                });
                match secret {
                    Ok(secret) => {
                        let secret = secret.as_deref();
                        let secret = secret.and_then(|secret| std::str::from_utf8(secret).ok());
                        let (settings, proof) = (&attempt.settings, &attempt.proof);
                        let provider = &attempt.provider;
                        provider.identify(settings, secret, code, proof).await
                    }
                    Err(reason) => Err(reason),
                }
            }
            (_, Some(error)) if error == "access_denied" => {
                Err("the sign-in was cancelled".to_owned())
            }
            _ => Err("the sign-in service has refused".to_owned()),
        };
        let identity = match identity {
            Ok(identity) => identity,
            Err(reason) => {
                tracing::warn!(reason, "a sign-in through the sign-in service has failed");
                attempt.set(Progress::Failed(reason.clone()));
                return Ok(page::failed(language, &reason));
            }
        };
        if attempt.cookie.is_some() {
            let settled = state.settle_sso(&attempt, identity, &request).await;
            // The page tells what went wrong, in its own words.
            let _ = settled;
            return Ok(Redirect::to("/").into_response());
        }
        let link_to = attempt.link_to.as_ref().map(|auth| auth.username.clone());
        let name = link_to.or_else(|| identity.email.clone());
        let name = name.unwrap_or_else(|| identity.subject.clone());
        attempt.set(Progress::Identified(identity));
        let ticket = format!("{CALLBACK}?state={}", returned.state);
        Ok(page::confirm(language, &attempt.code, &name, &ticket))
    });
    work.await.unwrap_or_else(IntoResponse::into_response)
}

/// The person has compared the codes.
pub(crate) async fn confirm(
    State(state): State<AppState>,
    request: RequestMeta,
    headers: HeaderMap,
    Query(returned): Query<Returned>,
) -> Response {
    let language = Language::of(&headers);
    let id = returned.state.split_once('.').map(|(id, _)| id.to_owned());
    let attempt = id.and_then(|id| state.runtime.sso.attempts.get(&id));
    let Some(attempt) = attempt else {
        return page::failed(language, unknown().public_message());
    };
    let identity = attempt.advance(|progress| match progress {
        Progress::Identified(identity) => Some(identity.clone()),
        _ => None,
    });
    let Some(identity) = identity else {
        return page::failed(language, "this sign-in has already been used");
    };
    let work = detached(async move { Ok(state.settle_sso(&attempt, identity, &request).await) });
    match work.await {
        Ok(Ok(())) => page::done(language),
        Ok(Err(reason)) => page::failed(language, &reason),
        Err(err) => err.into_response(),
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Finished {
    Waiting { status: &'static str },
    SignedIn(Box<LoginResponse>),
}

/// Programs ask here until the browser is done.
pub(crate) async fn finish(
    State(state): State<AppState>,
    request: RequestMeta,
    Query(query): Query<TicketQuery>,
) -> Result<(StatusCode, Json<Finished>), ApiError> {
    let attempts = &state.runtime.sso.attempts;
    let (id, secret) = split(&query.ticket).ok_or_else(unknown)?;
    let attempt = attempts.get(&id.to_owned()).ok_or_else(unknown)?;
    if !bool::from(secret.as_bytes().ct_eq(attempt.secret.as_bytes())) {
        return Err(unknown());
    }
    let username = match attempt.progress() {
        Progress::Done(username) => username,
        Progress::Failed(reason) => {
            attempts.take(&id.to_owned());
            state.runtime.counters.auth_failure();
            return Err(ApiError::Forbidden(reason));
        }
        _ => {
            let waiting = Finished::Waiting { status: "waiting" };
            return Ok((StatusCode::ACCEPTED, Json(waiting)));
        }
    };
    // Whoever takes it is the only one.
    if attempts.take(&id.to_owned()).is_none() {
        return Err(unknown());
    }
    if attempt.link_to.is_some() {
        let connected = Finished::Waiting {
            status: "connected",
        };
        return Ok((StatusCode::OK, Json(connected)));
    }
    let user = state.store.get_user(&username)?;
    let Some(user) = user.filter(|user| !user.disabled) else {
        state.runtime.counters.auth_failure();
        state.audit_login(&username, &request, false, false)?;
        return Err(ApiError::Forbidden("this user is disabled".to_owned()));
    };
    state.audit_login(&user.username, &request, false, true)?;
    let answer = LoginResponse::new(&state, &user)?;
    Ok((StatusCode::OK, Json(Finished::SignedIn(Box::new(answer)))))
}

#[derive(Serialize)]
pub(crate) struct SettingsView {
    settings: Option<SsoSettings>,
    /// Has to be entered at the provider.
    redirect_uri: Option<String>,
}

impl SettingsView {
    fn new(settings: Option<SsoSettings>) -> Json<Self> {
        Json(Self {
            redirect_uri: settings.as_ref().map(SsoSettings::redirect_uri),
            settings,
        })
    }
}

pub(crate) async fn get_settings(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<SettingsView>, ApiError> {
    auth.require_admin()?;
    Ok(SettingsView::new(state.sso_settings()?))
}

/// The secret is never part of an answer. Without a new one, the old one stays.
pub(crate) async fn put_settings(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(mut body): Json<Value>,
) -> Result<Json<SettingsView>, ApiError> {
    let malformed = |err: serde_json::Error| ApiError::BadRequest(err.to_string());
    let secret = body
        .as_object_mut()
        .and_then(|body| body.remove("client_secret"));
    let secret: Option<Zeroizing<String>> = match secret {
        Some(secret) => serde_json::from_value(secret).map_err(malformed)?,
        None => None,
    };
    let mut settings: SsoSettings = serde_json::from_value(body).map_err(malformed)?;
    settings.validate()?;
    if secret.as_ref().is_some_and(|secret| {
        secret.is_empty()
            || secret.len() > MAX_SECRET_BYTES
            || !secret.bytes().all(|b| b.is_ascii_graphic())
    }) {
        return Err(ApiError::BadRequest("the secret is not valid".to_owned()));
    }
    let change = move |state: AppState| async move {
        let provider = Provider::discover(&settings.issuer).await;
        provider.map_err(ApiError::Unavailable)?;
        if let Some(secret) = &secret {
            state.store.put_host_secret(SECRET, secret.as_bytes())?;
        } else {
            let known = state.sso_settings()?;
            // Otherwise it could be sent to another server.
            let is_same = known.is_some_and(|known| {
                (&known.issuer, &known.client_id) == (&settings.issuer, &settings.client_id)
            });
            if !is_same {
                // Some programs have none, PKCE protects them.
                state.store.delete_host_secret(SECRET)?;
            }
        }
        state.store.put_record(&settings)?;
        Ok(SettingsView::new(Some(settings)))
    };
    administer(state, auth, "sso.put", "cluster".to_owned(), change).await
}

pub(crate) async fn delete_settings(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Value>, ApiError> {
    let change = |state: AppState| async move {
        state.store.delete_record::<SsoSettings>(KEY)?;
        state.store.delete_host_secret(SECRET)?;
        Ok(done())
    };
    administer(state, auth, "sso.delete", "cluster".to_owned(), change).await
}

/// Administrators see the connections of everybody.
pub(crate) async fn list_links(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<SsoLink>>, ApiError> {
    let sees_all = auth.require_admin().is_ok();
    let mut links: Vec<SsoLink> = state.store.records()?;
    links.retain(|link| sees_all || link.username == auth.username);
    links.sort_by(|a, b| a.username.cmp(&b.username));
    Ok(Json(links))
}

pub(crate) async fn delete_link(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    auth.require_person()?;
    let link: Option<SsoLink> = state.store.record(&id)?;
    let is_visible =
        |link: &SsoLink| link.username == auth.username || auth.require_admin().is_ok();
    let link = link
        .filter(is_visible)
        .ok_or_else(|| ApiError::NotFound("there is no such connection".to_owned()))?;
    let target = format!("user/{}", link.username);
    let scope = AuditScope::begin(&state, &auth, "*", "user.sso_disconnect", &target)?;
    let deleted = state.store.delete_record::<SsoLink>(&id);
    scope.finish(deleted.map(|_| done()).map_err(ApiError::from))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> SsoSettings {
        SsoSettings {
            name: "Google".to_owned(),
            issuer: "https://accounts.google.com".to_owned(),
            client_id: "client".to_owned(),
            address: "https://ve.example.com/".to_owned(),
            domains: vec!["Example.com".to_owned()],
            trust_emails: false,
            new_users: None,
        }
    }

    #[test]
    fn settings_are_checked() {
        let mut fine = settings();
        assert!(fine.validate().is_ok());
        assert_eq!(fine.domains, ["example.com"]);
        assert_eq!(
            fine.redirect_uri(),
            "https://ve.example.com/api/v1/auth/sso/callback"
        );
        let operators = NewUsers {
            role: UserRole::Operator,
            allowed_projects: vec!["home".to_owned()],
        };
        let changes: [fn(&mut SsoSettings, NewUsers); 7] = [
            |s, _| s.issuer = "http://accounts.example.com".to_owned(),
            |s, _| s.address = "https://ve.example.com/ui".to_owned(),
            |s, _| s.address = "https://user:pass@ve.example.com".to_owned(),
            |s, _| s.name = "  ".to_owned(),
            |s, _| s.domains = vec!["a b".to_owned()],
            |s, new| {
                s.domains.clear();
                s.new_users = Some(new);
            },
            |s, new| {
                s.new_users = Some(NewUsers {
                    role: UserRole::Admin,
                    ..new
                });
            },
        ];
        for (index, change) in changes.into_iter().enumerate() {
            let mut settings = settings();
            change(&mut settings, operators.clone());
            assert!(settings.validate().is_err(), "change {index}");
        }
    }

    #[test]
    fn only_confirmed_addresses_of_the_domains_count() {
        let mut settings = settings();
        assert!(settings.validate().is_ok());
        let mut identity = Identity {
            subject: "1".to_owned(),
            email: Some("Ayse@Example.com".to_owned()),
            is_email_verified: false,
        };
        assert_eq!(settings.email_of(&identity), None);
        settings.trust_emails = true;
        let email = settings.email_of(&identity);
        assert_eq!(email.as_deref(), Some("ayse@example.com"));
        assert!(settings.admits(email.as_deref()));
        for email in [None, Some("a@evil.com"), Some("a@evil-example.com")] {
            assert!(!settings.admits(email));
        }
        identity.email = Some("nobody".to_owned());
        assert_eq!(settings.email_of(&identity), None);
    }

    #[test]
    fn tickets_name_their_attempt() {
        let ticket = format!("{}{}.node-1", "a".repeat(ID_CHARS), "b".repeat(64));
        let expected = ("a".repeat(ID_CHARS), "b".repeat(64));
        assert_eq!(
            split(&ticket).map(|(id, secret)| (id.to_owned(), secret.to_owned())),
            Some(expected)
        );
        assert_eq!(split("short.node"), None);
        assert_eq!(random_code().len(), 9);
    }
}
