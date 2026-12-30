//! What an administrator looks after: people, shared folders, e-mails, batteries, and versions.

use serde_json::Value;
use whiter_client::{
    ApiRequest, HostUpdate, Installation, MailSettings, MailState, Method, ShareState, SsoLink,
    UpsState, UserPublicView,
};
use whiter_core::{ShareAccount, UpsSettings, UpsSource, UpsStatus};

use crate::cluster::{all, visible};
use crate::models::{Role, User};
use crate::{BridgeError, Cluster};

const EVERY_PROJECT: &str = "*";

/// Folder of a host that applications and network drives use.
#[derive(Debug, Clone, uniffi::Record)]
pub struct SharedFolder {
    pub host: String,
    pub name: String,
    pub project: String,
    pub path: String,
    /// Nobody can open it as a network drive if there are none.
    pub accounts: Vec<String>,
    pub read_only: bool,
    /// Numbers of the workloads that use it.
    pub used_by: Vec<u32>,
}

impl From<ShareState> for SharedFolder {
    fn from(known: ShareState) -> Self {
        Self {
            path: known.share.path.display().to_string(),
            host: known.share.node,
            name: known.share.name,
            project: known.share.project_id,
            accounts: known.share.accounts,
            read_only: known.share.read_only,
            used_by: known.used_by,
        }
    }
}

/// Name with a password for the network drives of a host.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DriveAccount {
    pub host: String,
    pub name: String,
}

impl From<ShareAccount> for DriveAccount {
    fn from(account: ShareAccount) -> Self {
        Self {
            host: account.node,
            name: account.name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum MailSecurity {
    Tls,
    StartTls,
    Unprotected,
}

impl MailSecurity {
    fn of(name: &str) -> Self {
        match name {
            "tls" => Self::Tls,
            "start_tls" => Self::StartTls,
            _ => Self::Unprotected,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Tls => "tls",
            Self::StartTls => "start_tls",
            Self::Unprotected => "none",
        }
    }
}

/// How notices are sent as e-mails.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MailRules {
    pub server: String,
    pub port: u16,
    pub security: MailSecurity,
    pub username: Option<String>,
    pub sender: String,
    pub recipients: Vec<String>,
    pub critical_only: bool,
}

impl From<MailSettings> for MailRules {
    fn from(known: MailSettings) -> Self {
        Self {
            security: MailSecurity::of(&known.security),
            server: known.server,
            port: known.port,
            username: known.username,
            sender: known.from,
            recipients: known.to,
            critical_only: known.critical_only,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Mail {
    pub rules: Option<MailRules>,
    /// Why the last one did not arrive.
    pub problem: Option<String>,
}

impl From<MailState> for Mail {
    fn from(known: MailState) -> Self {
        Self {
            rules: known.settings.map(Into::into),
            problem: known.problem,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum BatterySource {
    /// The device is connected to the host. The driver is one of Network UPS Tools.
    Usb { driver: String },
    /// Another computer watches it with Network UPS Tools.
    Server { address: String, name: String },
}

/// When a host switches itself off.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct BatteryRules {
    pub source: BatterySource,
    pub after_minutes: Option<u32>,
    pub min_charge_pct: u8,
    pub cut_outlets: bool,
}

impl From<UpsSettings> for BatteryRules {
    fn from(known: UpsSettings) -> Self {
        Self {
            source: match known.source {
                UpsSource::Usb { driver } => BatterySource::Usb { driver },
                UpsSource::Server { address, name } => BatterySource::Server { address, name },
            },
            after_minutes: known.after_secs.map(|secs| secs.div_ceil(60)),
            min_charge_pct: known.min_charge_pct,
            cut_outlets: known.cut_outlets,
        }
    }
}

impl BatteryRules {
    fn body(self) -> Value {
        let source = match self.source {
            BatterySource::Usb { driver } => {
                object([("kind", "usb".into()), ("driver", driver.into())])
            }
            BatterySource::Server { address, name } => object([
                ("kind", "server".into()),
                ("address", address.into()),
                ("name", name.into()),
            ]),
        };
        let after = self.after_minutes.map(|minutes| minutes.saturating_mul(60));
        object([
            ("source", source),
            ("after_secs", after.into()),
            ("min_charge_pct", self.min_charge_pct.into()),
            ("cut_outlets", self.cut_outlets.into()),
        ])
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct BatteryState {
    pub on_battery: bool,
    pub needs_replacement: bool,
    pub charge_pct: Option<u8>,
    pub minutes_left: Option<u32>,
    pub load_pct: Option<u8>,
    pub model: Option<String>,
}

impl From<UpsStatus> for BatteryState {
    fn from(status: UpsStatus) -> Self {
        Self {
            on_battery: status.on_battery,
            needs_replacement: status.needs_battery,
            charge_pct: status.charge_pct,
            minutes_left: status.runtime_secs.map(|secs| secs / 60),
            load_pct: status.load_pct,
            model: status.model,
        }
    }
}

/// The battery that a host relies on when the power fails.
#[derive(Debug, Clone, uniffi::Record)]
pub struct Battery {
    pub rules: Option<BatteryRules>,
    pub state: Option<BatteryState>,
    /// Why nothing is known about it.
    pub problem: Option<String>,
}

impl From<UpsState> for Battery {
    fn from(known: UpsState) -> Self {
        Self {
            rules: known.settings.map(Into::into),
            state: known.status.map(Into::into),
            problem: known.problem,
        }
    }
}

/// Which version of the server a host has.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ServerVersion {
    pub current: String,
    /// Only if it is newer.
    pub latest: Option<String>,
    /// What is new in it.
    pub page: Option<String>,
    pub checked_utc: Option<String>,
    /// Whether the host can install it by itself.
    pub can_install: bool,
    pub is_installing: bool,
    /// Why the check or the installation has failed.
    pub problem: Option<String>,
}

impl From<HostUpdate> for ServerVersion {
    fn from(known: HostUpdate) -> Self {
        let is_installing = known.installation == Installation::Running;
        let failure = match known.installation {
            Installation::Failed { reason } => Some(reason),
            Installation::Idle | Installation::Running => None,
        };
        Self {
            current: known.current,
            latest: known.latest,
            page: known.page,
            checked_utc: known.checked_utc,
            can_install: known.can_install,
            is_installing,
            problem: failure.or(known.problem),
        }
    }
}

/// Account of somebody else, such as Google, that opens the one of a user.
#[derive(Debug, Clone, uniffi::Record)]
pub struct ConnectedAccount {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
}

impl From<SsoLink> for ConnectedAccount {
    fn from(link: SsoLink) -> Self {
        Self {
            id: link.id,
            username: link.username,
            email: link.email,
        }
    }
}

/// What somebody may do, and where.
#[derive(Debug, Clone, uniffi::Record)]
pub struct Rights {
    pub role: Role,
    /// `*` stands for all of them. Administrators see everything anyway.
    pub projects: Vec<String>,
}

impl Rights {
    fn parts(self) -> [(&'static str, Value); 2] {
        let (role, projects) = match self.role {
            Role::Admin => ("admin", vec![EVERY_PROJECT.to_owned()]),
            Role::Operator => ("operator", self.projects),
            Role::ReadOnly => ("read_only", self.projects),
        };
        [("role", role.into()), ("allowed_projects", projects.into())]
    }
}

/// Changes of what this file is about. It has no `Debug` because it contains passwords.
#[derive(Clone, uniffi::Enum)]
pub enum Upkeep {
    AddUser {
        username: String,
        /// Has to be changed at the first login.
        password: String,
        rights: Rights,
    },
    ChangeUser {
        username: String,
        rights: Rights,
        disabled: bool,
    },
    ResetPassword {
        username: String,
        password: String,
        /// For somebody who has lost their phone.
        forget_second_factor: bool,
    },
    Disconnect {
        id: String,
    },
    /// Makes a new one, or changes the one with this name.
    SaveFolder {
        /// Without it, this is about the host that is connected.
        host: Option<String>,
        name: String,
        project: String,
        /// Without it, the host makes a new folder.
        path: Option<String>,
        /// Lets everybody on the host write in it.
        open: bool,
        accounts: Vec<String>,
        read_only: bool,
    },
    /// Its files stay.
    DeleteFolder {
        host: String,
        name: String,
    },
    SaveDriveAccount {
        host: Option<String>,
        name: String,
        password: String,
    },
    DeleteDriveAccount {
        host: String,
        name: String,
    },
    SaveMail {
        rules: MailRules,
        /// Without it, the present one stays.
        password: Option<String>,
    },
    TestMail,
    DeleteMail,
    SaveBattery {
        host: Option<String>,
        rules: BatteryRules,
    },
    DeleteBattery {
        host: Option<String>,
    },
    /// The server asks where new versions come from, and does so once a day by itself.
    CheckVersion {
        host: Option<String>,
    },
    /// The server starts again with it. Workloads go on.
    InstallVersion {
        host: Option<String>,
        version: String,
    },
    /// Takes a workload out of the recycle bin.
    RestoreDeleted {
        vmid: u32,
    },
    /// Reads a pool through to find what is damaged, or ends that.
    CheckPool {
        host: Option<String>,
        pool: String,
        stop: bool,
    },
    /// Whether the host reads a pool through every month by itself.
    CheckPoolMonthly {
        host: Option<String>,
        pool: String,
        monthly: bool,
    },
}

fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::from_iter(fields)
}

fn mail_body(rules: MailRules, password: Option<String>) -> Value {
    let mut body = vec![
        ("server", rules.server.into()),
        ("port", rules.port.into()),
        ("security", rules.security.name().into()),
        ("username", rules.username.into()),
        ("from", rules.sender.into()),
        ("to", rules.recipients.into()),
        ("critical_only", rules.critical_only.into()),
    ];
    body.extend(password.map(|password| ("password", Value::from(password))));
    Value::from_iter(body)
}

impl Upkeep {
    pub(crate) fn request(self) -> ApiRequest {
        let put = |path: &[&str], body| ApiRequest::new(Method::PUT, path).body(body);
        let post = |path: &[&str], body| ApiRequest::new(Method::POST, path).body(body);
        let delete = |path: &[&str]| ApiRequest::new(Method::DELETE, path);
        match self {
            Self::AddUser {
                username,
                password,
                rights,
            } => {
                let [role, projects] = rights.parts();
                let body = object([
                    ("username", username.into()),
                    ("password", password.into()),
                    role,
                    projects,
                    ("must_change_password", true.into()),
                ]);
                post(&["auth", "users"], body)
            }
            Self::ChangeUser {
                username,
                rights,
                disabled,
            } => {
                let [role, projects] = rights.parts();
                let body = object([role, projects, ("disabled", disabled.into())]);
                put(&["auth", "users", &username], body)
            }
            Self::ResetPassword {
                username,
                password,
                forget_second_factor,
            } => {
                let body = object([
                    ("password", password.into()),
                    ("forget_second_factor", forget_second_factor.into()),
                ]);
                post(&["auth", "users", &username, "reset"], body)
            }
            Self::Disconnect { id } => delete(&["auth", "sso", "links", &id]),
            Self::SaveFolder {
                host,
                name,
                project,
                path,
                open,
                accounts,
                read_only,
            } => {
                let body = object([
                    ("project_id", project.into()),
                    ("path", path.into()),
                    ("open", open.into()),
                    ("accounts", accounts.into()),
                    ("read_only", read_only.into()),
                ]);
                put(&["shares", &name], body).on(host.as_deref())
            }
            Self::DeleteFolder { host, name } => delete(&["shares", &name]).on(Some(&host)),
            Self::SaveDriveAccount {
                host,
                name,
                password,
            } => {
                let body = object([("password", password.into())]);
                put(&["share-accounts", &name], body).on(host.as_deref())
            }
            Self::DeleteDriveAccount { host, name } => {
                delete(&["share-accounts", &name]).on(Some(&host))
            }
            Self::SaveMail { rules, password } => {
                put(&["notices", "mail"], mail_body(rules, password))
            }
            Self::TestMail => ApiRequest::new(Method::POST, &["notices", "mail", "test"]),
            Self::DeleteMail => delete(&["notices", "mail"]),
            Self::SaveBattery { host, rules } => {
                put(&["host", "ups"], rules.body()).on(host.as_deref())
            }
            Self::DeleteBattery { host } => delete(&["host", "ups"]).on(host.as_deref()),
            Self::CheckVersion { host } => {
                let request = ApiRequest::get(&["host", "update"]).query("refresh", "true");
                request.on(host.as_deref())
            }
            Self::InstallVersion { host, version } => {
                let body = object([("version", version.into())]);
                post(&["host", "update"], body).on(host.as_deref())
            }
            Self::RestoreDeleted { vmid } => {
                let path = ["workloads", &vmid.to_string(), "restore-deleted"];
                ApiRequest::new(Method::POST, &path)
            }
            Self::CheckPool { host, pool, stop } => {
                let body = object([("stop", stop.into())]);
                post(&["host", "pools", &pool, "scrub"], body).on(host.as_deref())
            }
            Self::CheckPoolMonthly {
                host,
                pool,
                monthly,
            } => {
                let body = object([("monthly", monthly.into())]);
                put(&["host", "pools", &pool, "check"], body).on(host.as_deref())
            }
        }
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Cluster {
    /// Only administrators may see them.
    pub async fn users(&self) -> Result<Vec<User>, BridgeError> {
        let users: Vec<UserPublicView> = self.read(&["auth", "users"]).await?;
        Ok(all(users))
    }

    /// Those of everybody for administrators, and otherwise only the own ones.
    pub async fn connected_accounts(&self) -> Result<Vec<ConnectedAccount>, BridgeError> {
        let links: Vec<SsoLink> = visible(self.read(&["auth", "sso", "links"]).await)?;
        Ok(all(links))
    }

    pub async fn folders(&self) -> Result<Vec<SharedFolder>, BridgeError> {
        let shares: Vec<ShareState> = self.read(&["shares"]).await?;
        Ok(all(shares))
    }

    pub async fn drive_accounts(&self) -> Result<Vec<DriveAccount>, BridgeError> {
        let accounts: Vec<ShareAccount> = visible(self.read(&["share-accounts"]).await)?;
        Ok(all(accounts))
    }

    pub async fn mail(&self) -> Result<Mail, BridgeError> {
        let mail: MailState = self.read(&["notices", "mail"]).await?;
        Ok(mail.into())
    }

    pub async fn battery(&self, host: Option<String>) -> Result<Battery, BridgeError> {
        let ups: UpsState = self.read_on(host.as_deref(), &["host", "ups"]).await?;
        Ok(ups.into())
    }

    pub async fn version(&self, host: Option<String>) -> Result<ServerVersion, BridgeError> {
        let path = ["host", "update"];
        let update: HostUpdate = self.read_on(host.as_deref(), &path).await?;
        Ok(update.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn administrators_see_every_project() {
        let rights = |role| Rights {
            role,
            projects: vec!["web".to_owned()],
        };
        let [_, (_, projects)] = rights(Role::Admin).parts();
        assert_eq!(projects, Value::from(vec!["*"]));
        let [(_, role), (_, projects)] = rights(Role::ReadOnly).parts();
        assert_eq!(role, "read_only");
        assert_eq!(projects, Value::from(vec!["web"]));
    }

    #[test]
    fn the_present_password_stays_unless_there_is_another_one() {
        let rules = MailRules {
            server: "smtp.example.com".to_owned(),
            port: 465,
            security: MailSecurity::Tls,
            username: None,
            sender: "whiter@example.com".to_owned(),
            recipients: vec!["you@example.com".to_owned()],
            critical_only: false,
        };
        assert!(mail_body(rules.clone(), None).get("password").is_none());
        let body = mail_body(rules, Some("secret".to_owned()));
        assert_eq!(body.get("password"), Some(&Value::from("secret")));
    }

    #[test]
    fn times_on_the_battery_stay_the_same() {
        let rules = BatteryRules {
            source: BatterySource::Usb {
                driver: "usbhid-ups".to_owned(),
            },
            after_minutes: Some(5),
            min_charge_pct: 30,
            cut_outlets: false,
        };
        let Value::Object(mut body) = rules.clone().body() else {
            unreachable!("it is an object");
        };
        assert_eq!(body.get("after_secs"), Some(&Value::from(300)));
        body.insert("node".to_owned(), "pve-01".into());
        let known: Result<UpsSettings, _> = serde_json::from_value(Value::Object(body));
        assert_eq!(known.ok().map(BatteryRules::from), Some(rules));
    }
}
