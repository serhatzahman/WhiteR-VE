//! Applications that can be installed with a few answers.
//!
//! Each one is a Compose file like any other, together with what people have to decide. Once
//! installed it is an ordinary stack that can be changed freely.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use whiter_core::{
    CoreError, CoreResult, validate_secret_name, validate_share_name, validate_variable_name,
};
use zeroize::Zeroizing;

use crate::compose::Stack;

const BUILT_IN: [&str; 19] = [
    include_str!("../apps/nextcloud.yaml"),
    include_str!("../apps/immich.yaml"),
    include_str!("../apps/jellyfin.yaml"),
    include_str!("../apps/home-assistant.yaml"),
    include_str!("../apps/pi-hole.yaml"),
    include_str!("../apps/adguard-home.yaml"),
    include_str!("../apps/vaultwarden.yaml"),
    include_str!("../apps/paperless-ngx.yaml"),
    include_str!("../apps/navidrome.yaml"),
    include_str!("../apps/audiobookshelf.yaml"),
    include_str!("../apps/syncthing.yaml"),
    include_str!("../apps/freshrss.yaml"),
    include_str!("../apps/stirling-pdf.yaml"),
    include_str!("../apps/n8n.yaml"),
    include_str!("../apps/uptime-kuma.yaml"),
    include_str!("../apps/grafana.yaml"),
    include_str!("../apps/gitea.yaml"),
    include_str!("../apps/wordpress.yaml"),
    include_str!("../apps/minecraft.yaml"),
];
/// Remembers in the Compose file where a stack comes from.
const MARK: &str = "x-whiter-app";
const MIN_PASSWORD: usize = 10;
const MAX_VALUE: usize = 200;
const FIRST_PORT: u16 = 1024;

/// A text in both languages of the apps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Words {
    pub en: String,
    pub tr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppCategory {
    Files,
    Photos,
    Media,
    Home,
    Security,
    Documents,
    News,
    Websites,
    Development,
    Monitoring,
    Automation,
    Games,
    Other,
}

/// Something of the application that other devices can reach.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppLink {
    /// Setting with the port.
    pub port: String,
    /// What it is, unless it is the application itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Words>,
    /// Only `http` and `https` can be opened in a browser.
    #[serde(default = "http")]
    pub scheme: String,
    #[serde(default)]
    pub path: String,
}

fn http() -> String {
    "http".to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppSettingKind {
    Text,
    /// Address of a website, beginning with `https://`.
    Address,
    /// Port of the host.
    Port,
    /// IPv4 address of the host in its network, for services that need a well-known port.
    HostAddress,
    Timezone,
    Choice,
    /// Has to be accepted with `true`.
    Agreement,
    /// Shared folder of the host that takes the place of the volume with the same name in lowercase
    /// letters. Without one, the application keeps the volume to itself.
    Share,
    /// Chosen by the user and kept in the vault.
    Password,
    /// Chosen by the server and kept in the vault. Nobody has to know it.
    Generated,
}

impl AppSettingKind {
    pub fn is_secret(self) -> bool {
        matches!(self, Self::Password | Self::Generated)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppSetting {
    /// Variable of the Compose file, or name of the secret.
    pub name: String,
    /// Missing for what nobody is asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<Words>,
    pub kind: AppSettingKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Of a [`AppSettingKind::Choice`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// What an [`AppSettingKind::Agreement`] is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub id: String,
    pub name: String,
    pub category: AppCategory,
    pub about: Words,
    pub website: String,
    pub vcpus: u16,
    pub memory_mib: u64,
    pub disk_gib: u32,
    #[serde(default)]
    pub links: Vec<AppLink>,
    #[serde(default)]
    pub settings: Vec<AppSetting>,
    /// What to do after the installation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Words>,
    pub compose: String,
}

/// A stack that is ready to be created.
pub struct PreparedApp {
    pub compose: String,
    pub variables: BTreeMap<String, String>,
    /// Belong into the vault.
    pub secrets: BTreeMap<String, Zeroizing<String>>,
}

fn invalid(reason: impl Into<String>) -> CoreError {
    CoreError::Validation(reason.into())
}

fn is_web_address(text: &str) -> bool {
    text.strip_prefix("https://").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_graphic() && !b"\"'<>\\`".contains(&b))
    })
}

/// How the Compose file of an application lists the volume that a shared folder can replace.
fn own_volume(setting: &str) -> String {
    format!(" {}: {{}}", setting.to_ascii_lowercase())
}

impl AppSetting {
    fn check(&self, value: &str) -> CoreResult<()> {
        let name = &self.name;
        if value.trim().is_empty() || value.len() > MAX_VALUE || value.contains(char::is_control) {
            return Err(invalid(format!(
                "'{name}' needs 1 to {MAX_VALUE} characters on one line"
            )));
        }
        let problem = match self.kind {
            AppSettingKind::Text | AppSettingKind::Generated => None,
            AppSettingKind::Share => return validate_share_name(value),
            AppSettingKind::Address => {
                (!is_web_address(value)).then_some("has to begin with https://".to_owned())
            }
            AppSettingKind::Port => (!value.parse::<u16>().is_ok_and(|port| port >= FIRST_PORT))
                .then(|| format!("has to be a port from {FIRST_PORT} to 65535")),
            AppSettingKind::HostAddress => (!value
                .parse::<Ipv4Addr>()
                .is_ok_and(|address| !address.is_unspecified() && !address.is_loopback()))
            .then_some("has to be an address such as 192.168.1.10".to_owned()),
            AppSettingKind::Timezone => (!value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_+-".contains(&b)))
            .then_some("has to be a time zone such as Europe/Istanbul".to_owned()),
            AppSettingKind::Choice => (!self.options.iter().any(|option| option == value))
                .then(|| format!("has to be one of {}", self.options.join(", "))),
            AppSettingKind::Agreement => (value != "true").then(|| {
                let url = self.url.as_deref().unwrap_or_default();
                format!("has to be accepted with 'true', see {url}")
            }),
            AppSettingKind::Password => (value.chars().count() < MIN_PASSWORD)
                .then(|| format!("needs at least {MIN_PASSWORD} characters")),
        };
        match problem {
            Some(problem) => Err(invalid(format!("'{name}' {problem}"))),
            None => Ok(()),
        }
    }
}

impl App {
    /// Combines the application with what somebody has decided. `generate` makes secrets that
    /// nobody has to know.
    pub fn prepare(
        &self,
        mut values: BTreeMap<String, Zeroizing<String>>,
        mut generate: impl FnMut() -> Zeroizing<String>,
    ) -> CoreResult<PreparedApp> {
        let mut variables = BTreeMap::new();
        let mut secrets = BTreeMap::new();
        let mut compose = format!("{MARK}: {}\n{}", self.id, self.compose);
        for setting in &self.settings {
            let name = setting.name.clone();
            let given = values.remove(&name);
            if setting.kind == AppSettingKind::Share {
                let own = own_volume(&name);
                // Only the list of volumes has it like this.
                if compose.matches(&own).count() != 1 {
                    return Err(invalid(format!("'{name}' needs a volume '{own}'")));
                }
                if let Some(folder) = given.filter(|folder| !folder.is_empty()) {
                    setting.check(&folder)?;
                    let volume = own.trim_end_matches("{}");
                    let shared = format!("{volume}{{ external: true, name: {} }}", *folder);
                    compose = compose.replace(&own, &shared);
                    variables.insert(name, folder.to_string());
                }
                continue;
            }
            if setting.kind == AppSettingKind::Generated {
                if given.is_some() {
                    return Err(invalid(format!("'{name}' is chosen by the server")));
                }
                secrets.insert(name, generate());
                continue;
            }
            let default = setting.default.clone().map(Zeroizing::new);
            let value = given
                .filter(|value| !value.is_empty())
                .or(default)
                .ok_or_else(|| invalid(format!("'{name}' is missing")))?;
            setting.check(&value)?;
            if setting.kind.is_secret() {
                secrets.insert(name, value);
            } else {
                variables.insert(name, value.to_string());
            }
        }
        if let Some(name) = values.keys().next() {
            let id = &self.id;
            return Err(invalid(format!("{id} has no setting '{name}'")));
        }
        Stack::parse(&compose, &variables)?;
        Ok(PreparedApp {
            compose,
            variables,
            secrets,
        })
    }

    fn validate(&self) -> CoreResult<()> {
        let is_id = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if self.id.is_empty() || !self.id.bytes().all(is_id) {
            return Err(invalid(
                "id must consist of lowercase letters, digits, and '-'",
            ));
        }
        if self.vcpus == 0 || self.memory_mib < 64 || self.disk_gib == 0 {
            return Err(invalid("vcpus, memory_mib, and disk_gib are too small"));
        }
        if !is_web_address(&self.website) {
            return Err(invalid("website has to begin with https://"));
        }
        let mut values = BTreeMap::new();
        let mut names = BTreeSet::new();
        for setting in &self.settings {
            let name = &setting.name;
            validate_variable_name(name)?;
            validate_secret_name(name)?;
            if !names.insert(name.as_str()) {
                return Err(invalid(format!("the setting '{name}' exists twice")));
            }
            if (setting.kind == AppSettingKind::Generated) != setting.label.is_none() {
                return Err(invalid(format!(
                    "'{name}' needs a label if, and only if, somebody is asked"
                )));
            }
            if setting.kind == AppSettingKind::Agreement
                && !setting.url.as_deref().is_some_and(is_web_address)
            {
                return Err(invalid(format!("'{name}' needs a url")));
            }
            if let Some(default) = &setting.default {
                setting.check(default)?;
            }
            let example = match setting.kind {
                AppSettingKind::Generated => continue,
                AppSettingKind::Agreement => "true",
                AppSettingKind::Password => "an example",
                AppSettingKind::HostAddress => "192.0.2.10",
                AppSettingKind::Timezone => "Etc/UTC",
                AppSettingKind::Share => "films",
                _ => setting.default.as_deref().unwrap_or("https://example.com"),
            };
            values.insert(name.clone(), Zeroizing::new(example.to_owned()));
        }
        for link in &self.links {
            let is_port = |setting: &AppSetting| {
                setting.name == link.port && setting.kind == AppSettingKind::Port
            };
            let is_scheme = link.scheme.bytes().all(|b| b.is_ascii_lowercase());
            let is_path = link.path.is_empty() || is_web_address(&format!("https://{}", link.path));
            if !self.settings.iter().any(is_port) || !is_scheme || !is_path {
                return Err(invalid(format!("the link to '{}' is wrong", link.port)));
            }
        }
        let prepared = self.prepare(values, || Zeroizing::new("generated".to_owned()))?;
        let stack = Stack::parse(&prepared.compose, &prepared.variables)?;
        let secrets: BTreeSet<String> = prepared.secrets.into_keys().collect();
        if stack.secrets != secrets {
            return Err(invalid(
                "the services do not use exactly the secrets of the settings",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct AppCatalog {
    apps: Vec<App>,
}

impl AppCatalog {
    /// Applications in the YAML file `own` are added to the built-in ones and replace those with
    /// the same id.
    pub fn open(own: Option<&Path>) -> CoreResult<Self> {
        let malformed = |err: serde_yaml_ng::Error| invalid(format!("invalid application: {err}"));
        let mut apps = BUILT_IN
            .iter()
            .map(|text| serde_yaml_ng::from_str(text).map_err(malformed))
            .collect::<CoreResult<Vec<App>>>()?;
        if let Some(path) = own {
            let text = std::fs::read_to_string(path)
                .map_err(|err| invalid(format!("failed to read {}: {err}", path.display())))?;
            let own: Vec<App> = serde_yaml_ng::from_str(&text).map_err(malformed)?;
            apps.retain(|app| own.iter().all(|new| new.id != app.id));
            apps.extend(own);
        }
        for app in &apps {
            app.validate()
                .map_err(|err| invalid(format!("application '{}': {err}", app.id)))?;
        }
        Ok(Self { apps })
    }

    pub fn apps(&self) -> &[App] {
        &self.apps
    }

    pub fn app(&self, id: &str) -> Option<&App> {
        self.apps.iter().find(|app| app.id == id)
    }
}

/// Id of the application a Compose file was made from.
pub fn origin(compose: &str) -> Option<&str> {
    let line = compose.lines().next()?;
    let id = line.strip_prefix(MARK)?.strip_prefix(':')?.trim();
    (!id.is_empty()).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// What stacks may use unless the administrator allows more.
    const REGISTRIES: [&str; 4] = ["docker.io", "ghcr.io", "quay.io", "lscr.io"];

    fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, Zeroizing<String>> {
        let owned = |text: &str| Zeroizing::new(text.to_owned());
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), owned(value)))
            .collect()
    }

    fn secret() -> Zeroizing<String> {
        Zeroizing::new("0123456789abcdef".to_owned())
    }

    #[test]
    fn every_built_in_application_is_complete() -> TestResult {
        let catalog = AppCatalog::open(None)?;
        let mut ports = BTreeSet::new();
        for app in catalog.apps() {
            for setting in &app.settings {
                if setting.kind == AppSettingKind::Port {
                    // So that several fit on one host without any changes.
                    assert!(ports.insert(setting.default.clone()), "{}", app.id);
                }
            }
            let examples = app.settings.iter().filter_map(|setting| {
                let value = match setting.kind {
                    AppSettingKind::Password => "long enough",
                    AppSettingKind::Agreement => "true",
                    AppSettingKind::Timezone => "Europe/Istanbul",
                    AppSettingKind::HostAddress => "192.168.1.10",
                    _ => return None,
                };
                Some((setting.name.as_str(), value))
            });
            let prepared = app.prepare(values(&examples.collect::<Vec<_>>()), secret)?;
            assert_eq!(origin(&prepared.compose), Some(app.id.as_str()));
            let stack = Stack::parse(&prepared.compose, &prepared.variables)?;
            for service in &stack.services {
                let registry = service.image.registry();
                assert!(REGISTRIES.contains(&registry), "{}: {registry}", app.id);
                assert_ne!(service.restart, crate::compose::RestartPolicy::No);
            }
        }
        assert_eq!(catalog.apps().len(), BUILT_IN.len());
        Ok(())
    }

    #[test]
    fn answers_are_checked() -> TestResult {
        let catalog = AppCatalog::open(None)?;
        let nextcloud = catalog.app("nextcloud").ok_or("nextcloud is missing")?;
        let password = ("admin_password", "correct horse");
        let good = nextcloud.prepare(values(&[password, ("PORT", "9000")]), secret)?;
        assert_eq!(good.variables.get("PORT").map(String::as_str), Some("9000"));
        let names: Vec<&str> = good.secrets.keys().map(String::as_str).collect();
        assert_eq!(names, ["admin_password", "database_password"]);
        assert!(!good.compose.contains("correct horse"));
        for wrong in [
            values(&[]),
            values(&[("admin_password", "short")]),
            values(&[password, ("PORT", "80")]),
            values(&[password, ("PORT", "8080:80")]),
            values(&[password, ("ADMIN_USER", "a\nb")]),
            values(&[password, ("database_password", "mine")]),
            values(&[password, ("OTHER", "x")]),
        ] {
            assert!(nextcloud.prepare(wrong, secret).is_err());
        }
        let minecraft = catalog.app("minecraft").ok_or("minecraft is missing")?;
        assert!(minecraft.prepare(values(&[]), secret).is_err());
        assert!(
            minecraft
                .prepare(values(&[("EULA", "true"), ("MOTD", "${PORT} $x")]), secret)
                .is_ok()
        );
        Ok(())
    }

    #[test]
    fn own_applications_are_added() -> TestResult {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("apps.yaml");
        let own = "- id: grafana\n  name: Ours\n  category: other\n  about: { en: a, tr: b }\n  \
                   website: https://example.com\n  vcpus: 1\n  memory_mib: 256\n  disk_gib: 1\n  \
                   compose: |\n    services: { web: { image: \"docker.io/library/nginx:1\" } }\n";
        std::fs::write(&file, own)?;
        let catalog = AppCatalog::open(Some(&file))?;
        assert_eq!(catalog.apps().len(), BUILT_IN.len());
        let app = catalog.app("grafana").ok_or("grafana is missing")?;
        assert_eq!(app.name, "Ours");
        for (from, to) in [
            ("services", "servers"),
            ("vcpus: 1", "vcpus: 0"),
            ("id: grafana", "id: Graf ana"),
            ("https://", "file://"),
            ("name: Ours", "name: Ours\n  links: [{ port: PORT }]"),
            ("name: Ours", "name: Ours\n  icon: x"),
        ] {
            std::fs::write(&file, own.replace(from, to))?;
            assert!(AppCatalog::open(Some(&file)).is_err(), "{to}");
        }
        Ok(())
    }

    #[test]
    fn stacks_of_people_have_no_origin() {
        assert_eq!(origin("services: {}"), None);
        assert_eq!(origin(""), None);
        assert_eq!(origin("x-whiter-app:\n"), None);
    }
}
