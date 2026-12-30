//! Signing in with the name and password that a directory knows, such as Active Directory or
//! OpenLDAP.
//!
//! People type both into the usual form. Accounts that were made here keep their own passwords:
//! the directory is only asked about names that have no account yet, or whose account it made.
//! Passwords travel over TLS only.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use axum::Json;
use axum::extract::State;
use chrono::Utc;
use ldap3::{LdapConnAsync, LdapConnSettings, Scope, SearchEntry, ldap_escape};
use rand::RngCore;
use rand::rngs::OsRng;
use reqwest::Url;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use rustls::{ClientConfig, RootCertStore};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;
use uuid::Uuid;
use whiter_audit::{AuditDraft, AuditOutcome};
use whiter_core::{
    CoreError, CoreResult, Record, Records, UserAccount, UserRole, hash_password_argon2id,
    validate_project_id,
};
use zeroize::Zeroizing;

use crate::auth::AuthContext;
use crate::cluster::done;
use crate::error::ApiError;
use crate::handlers::cluster::administer;
use crate::runtime::run_blocking;
use crate::sso::NewUsers;
use crate::{AppState, RequestMeta};

const KEY: &str = "directory";
const SECRET: &str = "directory";
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_NAME_CHARS: usize = 500;
const MAX_PASSWORD_BYTES: usize = 500;
const MAX_CERTIFICATE_BYTES: usize = 32 * 1024;
/// "The password is wrong" in the words of the protocol.
const INVALID_CREDENTIALS: u32 = 49;
const GROUPS: &str = "memberOf";

fn default_attribute() -> String {
    "sAMAccountName".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectorySettings {
    /// `ldaps://dc.example.org`, or `ldap://` for servers that switch to TLS after connecting.
    pub url: String,
    /// Where the people are, such as `dc=example,dc=org`.
    pub base_dn: String,
    /// Who looks for them. Without it, the directory has to answer anybody.
    #[serde(default)]
    pub bind_dn: Option<String>,
    /// What holds the name that people type: `sAMAccountName` in Active Directory, `uid` in
    /// most others.
    #[serde(default = "default_attribute")]
    pub user_attribute: String,
    /// Its direct members are administrators here.
    #[serde(default)]
    pub admin_group: Option<String>,
    /// What everybody else gets. Without it, only the group above can sign in.
    #[serde(default)]
    pub new_users: Option<NewUsers>,
    /// The certificate that has signed the one of the server, as PEM, if no public authority
    /// has done that.
    #[serde(default)]
    pub ca_certificate: Option<String>,
}

impl Record for DirectorySettings {
    const KIND: &'static str = "directory";

    fn key(&self) -> String {
        KEY.to_owned()
    }
}

/// Marks an account that the directory has made, and whose password only it knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryUser {
    pub username: String,
    /// Administrator because of the group, and for no longer than that.
    #[serde(default)]
    pub admin_by_group: bool,
    pub created_utc: String,
}

impl Record for DirectoryUser {
    const KIND: &'static str = "directory_user";

    fn key(&self) -> String {
        self.username.clone()
    }
}

fn invalid(reason: impl Into<String>) -> CoreError {
    CoreError::Validation(reason.into())
}

fn certificates(pem: &str) -> CoreResult<Vec<CertificateDer<'static>>> {
    let found: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(pem.as_bytes()).collect();
    match found {
        Ok(found) if !found.is_empty() => Ok(found),
        _ => Err(invalid("the certificate is not valid PEM")),
    }
}

impl DirectorySettings {
    fn validate(&self) -> CoreResult<()> {
        let url = Url::parse(&self.url).map_err(|_| invalid("the address is not a URL"))?;
        if !matches!(url.scheme(), "ldap" | "ldaps") || url.host_str().is_none() {
            return Err(invalid("the address begins with ldaps:// or ldap://"));
        }
        let is_name = |name: &str| {
            !name.is_empty()
                && name.chars().count() <= MAX_NAME_CHARS
                && !name.chars().any(char::is_control)
        };
        let names = [
            Some(&self.base_dn),
            self.bind_dn.as_ref(),
            self.admin_group.as_ref(),
        ];
        if !names.into_iter().flatten().all(|name| is_name(name)) {
            return Err(invalid("a name in the directory is empty or too long"));
        }
        // The directory tells the groups of somebody by their full names. A short name would
        // never match, and nobody would notice before an administrator is locked out.
        if self
            .admin_group
            .as_ref()
            .is_some_and(|group| !group.contains('='))
        {
            return Err(invalid(
                "name the group of administrators in full, such as CN=VE \
                 Admins,OU=Groups,DC=example,DC=org",
            ));
        }
        let is_plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
        if !(1..=64).contains(&self.user_attribute.len())
            || !self.user_attribute.bytes().all(is_plain)
        {
            return Err(invalid("the attribute has letters, digits, and hyphens"));
        }
        if let Some(new_users) = &self.new_users {
            for project in new_users
                .allowed_projects
                .iter()
                .filter(|name| *name != "*")
            {
                validate_project_id(project)?;
            }
        }
        if self.admin_group.is_none() && self.new_users.is_none() {
            return Err(invalid(
                "nobody could sign in: name a group of administrators, or what new users get",
            ));
        }
        if let Some(pem) = &self.ca_certificate {
            if pem.len() > MAX_CERTIFICATE_BYTES {
                return Err(invalid("the certificate is too long"));
            }
            certificates(pem)?;
        }
        Ok(())
    }

    /// What somebody with these groups may do here. `None` if nothing.
    fn access_of(&self, groups: &[String]) -> Option<(UserRole, Vec<String>, bool)> {
        let is_admin = self.admin_group.as_ref().is_some_and(|wanted| {
            groups
                .iter()
                .any(|group| group.trim().eq_ignore_ascii_case(wanted.trim()))
        });
        if is_admin {
            return Some((UserRole::Admin, vec!["*".to_owned()], true));
        }
        let new_users = self.new_users.clone()?;
        Some((new_users.role, new_users.allowed_projects, false))
    }
}

/// Somebody the directory knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Their full name in the directory.
    pub dn: String,
    /// Full names of the groups they are direct members of.
    pub groups: Vec<String>,
}

/// What signing in needs from a directory. Problems are told in words for administrators.
#[async_trait]
pub trait Directory: Send + Sync {
    /// `None` unless exactly one entry has this name.
    async fn find(
        &self,
        settings: &DirectorySettings,
        bind_password: Option<&str>,
        username: &str,
    ) -> Result<Option<Found>, String>;

    /// Whether this is the password of the entry `dn`.
    async fn sign_in(
        &self,
        settings: &DirectorySettings,
        dn: &str,
        password: &str,
    ) -> Result<bool, String>;
}

/// A directory that speaks LDAP.
pub(crate) struct LdapDirectory;

#[allow(
    deprecated,
    reason = "ring lacks post-quantum key exchange, but is the workspace's only TLS provider"
)]
fn crypto_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

async fn connect(settings: &DirectorySettings) -> Result<ldap3::Ldap, String> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(pem) = &settings.ca_certificate {
        for certificate in certificates(pem).map_err(|err| err.to_string())? {
            roots.add(certificate).map_err(|err| err.to_string())?;
        }
    }
    let config = ClientConfig::builder_with_provider(Arc::new(crypto_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|err| err.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connection = LdapConnSettings::new()
        .set_conn_timeout(TIMEOUT)
        .set_config(Arc::new(config))
        // Never a password over a line that anybody can read.
        .set_starttls(settings.url.starts_with("ldap://"));
    let (connection, mut ldap) = LdapConnAsync::with_settings(connection, &settings.url)
        .await
        .map_err(|err| format!("cannot reach the directory: {err}"))?;
    tokio::spawn(async move {
        let _ = connection.drive().await;
    });
    ldap.with_timeout(TIMEOUT);
    Ok(ldap)
}

#[async_trait]
impl Directory for LdapDirectory {
    async fn find(
        &self,
        settings: &DirectorySettings,
        bind_password: Option<&str>,
        username: &str,
    ) -> Result<Option<Found>, String> {
        let mut ldap = connect(settings).await?;
        if let Some(dn) = &settings.bind_dn {
            let bound = ldap
                .simple_bind(dn, bind_password.unwrap_or_default())
                .await;
            let bound = bound.and_then(|result| result.success());
            bound.map_err(|err| format!("the directory does not accept {dn}: {err}"))?;
        }
        let filter = format!("({}={})", settings.user_attribute, ldap_escape(username));
        let found = ldap
            .with_timeout(TIMEOUT)
            .search(&settings.base_dn, Scope::Subtree, &filter, vec![GROUPS])
            .await
            .and_then(|result| result.success())
            .map_err(|err| format!("the directory cannot look for people: {err}"))?;
        let _ = ldap.unbind().await;
        let (mut entries, _) = found;
        let (Some(entry), true) = (entries.pop(), entries.is_empty()) else {
            return Ok(None);
        };
        // The library gives up on answers it cannot read.
        let entry = std::panic::catch_unwind(move || SearchEntry::construct(entry))
            .map_err(|_| "the directory has sent an answer that cannot be read".to_owned())?;
        let groups = entry
            .attrs
            .iter()
            .find_map(|(name, values)| name.eq_ignore_ascii_case(GROUPS).then(|| values.clone()));
        Ok(Some(Found {
            dn: entry.dn,
            groups: groups.unwrap_or_default(),
        }))
    }

    async fn sign_in(
        &self,
        settings: &DirectorySettings,
        dn: &str,
        password: &str,
    ) -> Result<bool, String> {
        // Without a password, directories let everybody in as nobody.
        if password.is_empty() || dn.is_empty() {
            return Ok(false);
        }
        let mut ldap = connect(settings).await?;
        let result = ldap.simple_bind(dn, password).await;
        let _ = ldap.unbind().await;
        match result {
            Ok(result) if result.rc == 0 => Ok(true),
            Ok(result) if result.rc == INVALID_CREDENTIALS => Ok(false),
            Ok(result) => Err(format!(
                "the directory refuses to check a password: {result}"
            )),
            Err(err) => Err(format!("the directory cannot check a password: {err}")),
        }
    }
}

#[derive(Default)]
pub(crate) struct DirectoryRuntime {
    /// Why the directory could not be asked the last time.
    problem: Mutex<Option<String>>,
}

impl DirectoryRuntime {
    fn note(&self, problem: Option<String>) {
        *self.problem.lock().unwrap_or_else(PoisonError::into_inner) = problem;
    }
}

fn random_password() -> Zeroizing<String> {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    Zeroizing::new(hex::encode(bytes))
}

impl AppState {
    fn directory(&self) -> Arc<dyn Directory> {
        match &self.directory {
            Some(directory) => Arc::clone(directory),
            None => Arc::new(LdapDirectory),
        }
    }

    fn directory_password(&self) -> CoreResult<Option<Zeroizing<String>>> {
        let password = self.store.host_secret(SECRET)?;
        let password = password.and_then(|bytes| String::from_utf8(bytes.to_vec()).ok());
        Ok(password.map(Zeroizing::new))
    }

    /// Asks the directory about somebody whose password is not one of this cluster. `None` for
    /// everything that is wrong with the name or the password. The second factor is not checked
    /// here.
    pub(crate) async fn directory_login(
        &self,
        username: &str,
        password: &str,
        request: &RequestMeta,
    ) -> Result<Option<UserAccount>, ApiError> {
        let Some(settings) = self.store.record::<DirectorySettings>(KEY)? else {
            return Ok(None);
        };
        if password.is_empty() || password.len() > MAX_PASSWORD_BYTES {
            return Ok(None);
        }
        let local = self.store.get_user(username)?;
        let link: Option<DirectoryUser> = self.store.record(username)?;
        // An account that was made here keeps its own password, whatever the directory says
        // about somebody of the same name.
        let is_own = local.is_some() && link.is_none();
        if is_own || local.as_ref().is_some_and(|user| user.disabled) {
            return Ok(None);
        }
        let directory = self.directory();
        let bind_password = self.directory_password()?;
        let bind_password = bind_password.as_ref().map(|password| password.as_str());
        let asked = async {
            let Some(found) = directory.find(&settings, bind_password, username).await? else {
                return Ok(None);
            };
            let is_right = directory.sign_in(&settings, &found.dn, password).await?;
            Ok::<_, String>(is_right.then_some(found))
        };
        let found = match asked.await {
            Ok(found) => {
                self.runtime.directory.note(None);
                found
            }
            Err(problem) => {
                warn!(problem, "the directory could not be asked");
                self.runtime.directory.note(Some(problem));
                None
            }
        };
        let Some(found) = found else {
            return Ok(None);
        };
        let Some((role, projects, by_group)) = settings.access_of(&found.groups) else {
            return Err(ApiError::Forbidden(
                "the directory knows you, but nobody has let you into this cluster yet; ask an \
                 administrator"
                    .to_owned(),
            ));
        };
        let user = match local {
            None => {
                self.create_directory_user(username, role, projects, request)
                    .await?
            }
            Some(user) => {
                let was_by_group = link.as_ref().is_some_and(|link| link.admin_by_group);
                // What administrators have changed by hand stays, except for the role that
                // comes and goes with the group.
                let changes =
                    (by_group && user.role != UserRole::Admin) || (was_by_group && !by_group);
                match changes {
                    true => self
                        .store
                        .set_user_access(username, role, projects, false)?,
                    false => user,
                }
            }
        };
        let link = DirectoryUser {
            username: user.username.clone(),
            admin_by_group: by_group,
            created_utc: link.map_or_else(|| Utc::now().to_rfc3339(), |link| link.created_utc),
        };
        self.store.put_record(&link)?;
        Ok(Some(user))
    }

    async fn create_directory_user(
        &self,
        username: &str,
        role: UserRole,
        allowed_projects: Vec<String>,
        request: &RequestMeta,
    ) -> Result<UserAccount, ApiError> {
        let (store, username) = (self.store.clone(), username.to_owned());
        let user = run_blocking(&self.runtime.crypto_permits, move || {
            // Nobody knows this password. The directory has the one that counts.
            let password = random_password();
            let user = UserAccount {
                id: Uuid::new_v4(),
                username,
                password_hash: hash_password_argon2id(&password)?,
                role,
                allowed_projects,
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
}

#[derive(Serialize)]
pub(crate) struct DirectoryView {
    settings: Option<DirectorySettings>,
    /// Why the directory could not be asked the last time.
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<DirectoryView>, ApiError> {
    auth.require_admin()?;
    let problem = &state.runtime.directory.problem;
    let problem = problem.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(Json(DirectoryView {
        settings: state.store.record(KEY)?,
        problem: problem.clone(),
    }))
}

/// The password is never part of an answer. Without a new one, the old one stays.
pub(crate) async fn put(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(mut body): Json<Value>,
) -> Result<Json<DirectoryView>, ApiError> {
    let malformed = |err: serde_json::Error| ApiError::BadRequest(err.to_string());
    let password = body
        .as_object_mut()
        .and_then(|body| body.remove("bind_password"));
    let password: Option<Zeroizing<String>> = match password {
        Some(password) => serde_json::from_value(password).map_err(malformed)?,
        None => None,
    };
    let settings: DirectorySettings = serde_json::from_value(body).map_err(malformed)?;
    settings.validate()?;
    if password.as_ref().is_some_and(|password| {
        password.is_empty() || password.len() > MAX_PASSWORD_BYTES || password.contains('\n')
    }) {
        return Err(ApiError::BadRequest("the password is not valid".to_owned()));
    }
    let change = |state: AppState| async move {
        match (&settings.bind_dn, &password) {
            (Some(_), Some(password)) => {
                state.store.put_host_secret(SECRET, password.as_bytes())?;
            }
            (Some(_), None) => {
                let known: Option<DirectorySettings> = state.store.record(KEY)?;
                // Otherwise it could be sent to another server.
                let is_same = known.is_some_and(|known| {
                    (&known.url, &known.bind_dn) == (&settings.url, &settings.bind_dn)
                });
                if !is_same {
                    return Err(ApiError::BadRequest(
                        "a new address or name needs the password".to_owned(),
                    ));
                }
            }
            (None, _) => {
                state.store.delete_host_secret(SECRET)?;
            }
        }
        state.store.put_record(&settings)?;
        state.runtime.directory.note(None);
        Ok(Json(DirectoryView {
            settings: Some(settings),
            problem: None,
        }))
    };
    administer(state, auth, "directory.put", "cluster".to_owned(), change).await
}

/// People who signed in through the directory keep their accounts, but cannot sign in any more
/// until an administrator gives them a password.
pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Value>, ApiError> {
    let change = |state: AppState| async move {
        state.store.delete_record::<DirectorySettings>(KEY)?;
        state.store.delete_host_secret(SECRET)?;
        state.runtime.directory.note(None);
        Ok(done())
    };
    administer(
        state,
        auth,
        "directory.delete",
        "cluster".to_owned(),
        change,
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestRequest {
    username: String,
}

#[derive(Serialize)]
pub(crate) struct TestResult {
    found: bool,
    /// What they would be here: `admin`, `operator`, `read_only`, or nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<UserRole>,
    groups: Vec<String>,
}

/// Looks for somebody in the directory, which shows whether the settings work. No password of
/// theirs is needed.
pub(crate) async fn test(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(request): Json<TestRequest>,
) -> Result<Json<TestResult>, ApiError> {
    let change = |state: AppState| async move {
        let Some(settings) = state.store.record::<DirectorySettings>(KEY)? else {
            return Err(ApiError::NotFound("there is no directory".to_owned()));
        };
        let username = whiter_core::normalize_username(&request.username)?;
        let password = state.directory_password()?;
        let password = password.as_ref().map(|password| password.as_str());
        let found = state.directory().find(&settings, password, &username).await;
        state.runtime.directory.note(found.clone().err());
        let found = found.map_err(ApiError::Conflict)?;
        let access = found
            .as_ref()
            .and_then(|found| settings.access_of(&found.groups));
        Ok(Json(TestResult {
            found: found.is_some(),
            role: access.map(|(role, _, _)| role),
            groups: found.map(|found| found.groups).unwrap_or_default(),
        }))
    };
    administer(state, auth, "directory.test", "cluster".to_owned(), change).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> DirectorySettings {
        DirectorySettings {
            url: "ldaps://dc.example.org".to_owned(),
            base_dn: "dc=example,dc=org".to_owned(),
            bind_dn: Some("cn=reader,dc=example,dc=org".to_owned()),
            user_attribute: default_attribute(),
            admin_group: Some("CN=VE Admins,OU=Groups,DC=example,DC=org".to_owned()),
            new_users: None,
            ca_certificate: None,
        }
    }

    #[test]
    fn settings_are_checked() {
        assert!(settings().validate().is_ok());
        let changed = |change: fn(&mut DirectorySettings)| {
            let mut settings = settings();
            change(&mut settings);
            settings.validate().is_err()
        };
        assert!(changed(|s| s.url = "https://dc.example.org".to_owned()));
        assert!(changed(|s| s.url = "dc.example.org".to_owned()));
        assert!(changed(|s| s.base_dn = String::new()));
        assert!(changed(|s| s.bind_dn = Some("cn=a\nb".to_owned())));
        assert!(changed(|s| s.user_attribute = "uid)(cn=*".to_owned()));
        assert!(changed(|s| s.admin_group = None));
        assert!(changed(|s| s.admin_group = Some("VE Admins".to_owned())));
        assert!(changed(
            |s| s.ca_certificate = Some("not a certificate".to_owned())
        ));
        assert!(!changed(|s| s.url = "ldap://dc.example.org:389".to_owned()));
        assert!(!changed(|s| s.user_attribute = "uid".to_owned()));
    }

    #[test]
    fn groups_decide_what_people_may_do() {
        let mut settings = settings();
        let admins = ["cn=ve admins,ou=groups,dc=example,dc=org".to_owned()];
        let others = ["CN=Staff,OU=Groups,DC=example,DC=org".to_owned()];
        let access = settings.access_of(&admins);
        assert_eq!(access, Some((UserRole::Admin, vec!["*".to_owned()], true)));
        // Without a place for everybody else, they stay outside.
        assert_eq!(settings.access_of(&others), None);
        assert_eq!(settings.access_of(&[]), None);

        settings.new_users = Some(NewUsers {
            role: UserRole::ReadOnly,
            allowed_projects: vec!["office".to_owned()],
        });
        let access = settings.access_of(&others);
        assert_eq!(
            access,
            Some((UserRole::ReadOnly, vec!["office".to_owned()], false))
        );
        assert_eq!(
            settings.access_of(&admins).map(|access| access.0),
            Some(UserRole::Admin)
        );
    }
}
