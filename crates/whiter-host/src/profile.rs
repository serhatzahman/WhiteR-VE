//! Desired settings of a host, written in TOML and shared by all hosts that shall be the same.
//!
//! ```toml
//! timezone = "Europe/Istanbul"
//!
//! [packages]
//! installed = ["chrony"]
//! removed = ["cups"]
//!
//! [services]
//! enabled = ["chrony"]
//! disabled = ["bluetooth"]
//!
//! [modules]
//! load = ["nbd"]
//!
//! [sysctl]
//! "vm.swappiness" = "10"
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use whiter_core::{CoreError, CoreResult, Record};

use crate::command::{output, run};

const QUICK: Duration = Duration::from_secs(60);
const INSTALL: Duration = Duration::from_secs(1800);
const MAX_ENTRIES: usize = 200;
/// Files that only this module writes.
const SYSCTL_FILE: &str = "/etc/sysctl.d/90-whiter-profile.conf";
const MODULES_FILE: &str = "/etc/modules-load.d/whiter-profile.conf";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Packages {
    installed: BTreeSet<String>,
    removed: BTreeSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Services {
    enabled: BTreeSet<String>,
    disabled: BTreeSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Modules {
    load: BTreeSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Settings {
    timezone: Option<String>,
    packages: Packages,
    services: Services,
    modules: Modules,
    sysctl: BTreeMap<String, String>,
}

/// A profile as people write it, stored for the whole cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostProfile {
    pub name: String,
    pub toml: String,
}

impl Record for HostProfile {
    const KIND: &'static str = "host_profile";

    fn key(&self) -> String {
        self.name.clone()
    }
}

/// Something that is not as the profile wants it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deviation {
    /// Such as `package chrony`.
    pub setting: String,
    pub wanted: String,
    pub found: String,
}

fn invalid(message: String) -> CoreError {
    CoreError::Validation(message)
}

fn is_word(text: &str, extra: &str) -> bool {
    let is_allowed = |c: char| c.is_ascii_alphanumeric() || extra.contains(c);
    (1..=100).contains(&text.len())
        && text.chars().all(is_allowed)
        && text.starts_with(|c: char| c.is_ascii_alphanumeric())
}

impl HostProfile {
    /// Checks everything, because it becomes arguments of programs and content of files.
    fn settings(&self) -> CoreResult<Settings> {
        if !is_word(&self.name, "-_.") {
            return Err(invalid(
                "names of profiles have letters, digits, dots, hyphens, and underscores".to_owned(),
            ));
        }
        let settings: Settings = toml::from_str(&self.toml)
            .map_err(|err| invalid(format!("the profile is not valid: {err}")))?;
        let ensure = |what: &str, text: &str, extra: &str| {
            if is_word(text, extra) {
                Ok(())
            } else {
                Err(invalid(format!("'{text}' is not a valid {what}")))
            }
        };
        let packages = &settings.packages;
        for package in packages.installed.iter().chain(&packages.removed) {
            ensure("package name", package, "+-.:")?;
        }
        let services = &settings.services;
        for service in services.enabled.iter().chain(&services.disabled) {
            ensure("service name", service, "-_.@")?;
        }
        for module in &settings.modules.load {
            ensure("module name", module, "-_")?;
        }
        for (key, value) in &settings.sysctl {
            ensure("kernel setting", key, "._-/")?;
            let is_line = value.chars().all(|c| !c.is_control());
            if key.contains("..") || value.len() > 200 || value.is_empty() || !is_line {
                return Err(invalid(format!("the value of '{key}' is not valid")));
            }
        }
        if let Some(timezone) = &settings.timezone {
            ensure("time zone", timezone, "/_+-")?;
        }
        if let Some(name) = packages.installed.intersection(&packages.removed).next() {
            return Err(invalid(format!("package {name} cannot be both")));
        }
        if let Some(name) = services.enabled.intersection(&services.disabled).next() {
            return Err(invalid(format!("service {name} cannot be both")));
        }
        let entries = packages.installed.len()
            + packages.removed.len()
            + services.enabled.len()
            + services.disabled.len()
            + settings.modules.load.len()
            + settings.sysctl.len();
        if entries > MAX_ENTRIES {
            return Err(invalid(format!(
                "a profile can have {MAX_ENTRIES} entries at most"
            )));
        }
        Ok(settings)
    }

    pub fn validate(&self) -> CoreResult<()> {
        self.settings().map(|_| ())
    }
}

fn deviation(setting: String, wanted: &str, found: &str) -> Option<Deviation> {
    (wanted != found).then(|| Deviation {
        setting,
        wanted: wanted.to_owned(),
        found: found.to_owned(),
    })
}

async fn package_state(name: &str) -> CoreResult<&'static str> {
    let mut command = tokio::process::Command::new("dpkg-query");
    command.args(["--show", "--showformat=${db:Status-Status}", "--", name]);
    let answer = output(&mut command, QUICK).await?;
    let is_installed = answer.succeeded && answer.stdout == "installed";
    Ok(if is_installed { "installed" } else { "removed" })
}

async fn service_state(name: &str) -> CoreResult<&'static str> {
    let mut command = tokio::process::Command::new("systemctl");
    command.args(["is-enabled", "--quiet", "--", name]);
    let is_enabled = output(&mut command, QUICK).await?.succeeded;
    Ok(if is_enabled { "enabled" } else { "disabled" })
}

/// Values with several parts are separated by tabs in some places and by spaces in others.
fn normalize(value: &str) -> String {
    value.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

fn sysctl_value(key: &str) -> String {
    let path = Path::new("/proc/sys").join(key.replace('.', "/"));
    std::fs::read_to_string(path).map_or_else(|_| "unknown".to_owned(), |text| normalize(&text))
}

fn is_loaded(module: &str) -> bool {
    Path::new("/sys/module")
        .join(module.replace('-', "_"))
        .exists()
}

pub(crate) async fn check(profile: &HostProfile) -> CoreResult<Vec<Deviation>> {
    let settings = profile.settings()?;
    let mut deviations = Vec::new();
    if let Some(timezone) = &settings.timezone {
        let args = ["show", "--property=Timezone", "--value"];
        let found = run("timedatectl", &args, QUICK).await?;
        deviations.extend(deviation("timezone".to_owned(), timezone, found.trim()));
    }
    let packages = &settings.packages;
    for (names, wanted) in [
        (&packages.installed, "installed"),
        (&packages.removed, "removed"),
    ] {
        for name in names {
            let found = package_state(name).await?;
            deviations.extend(deviation(format!("package {name}"), wanted, found));
        }
    }
    let services = &settings.services;
    for (names, wanted) in [
        (&services.enabled, "enabled"),
        (&services.disabled, "disabled"),
    ] {
        for name in names {
            let found = service_state(name).await?;
            deviations.extend(deviation(format!("service {name}"), wanted, found));
        }
    }
    for module in &settings.modules.load {
        let found = if is_loaded(module) {
            "loaded"
        } else {
            "missing"
        };
        deviations.extend(deviation(format!("module {module}"), "loaded", found));
    }
    for (key, value) in &settings.sysctl {
        let found = sysctl_value(key);
        deviations.extend(deviation(
            format!("sysctl {key}"),
            &normalize(value),
            &found,
        ));
    }
    // Things may be right at the moment without staying so.
    for (path, content) in files(&settings) {
        let found = std::fs::read_to_string(path).unwrap_or_default();
        if found != content {
            deviations.push(Deviation {
                setting: format!("file {path}"),
                wanted: "as in the profile".to_owned(),
                found: "different".to_owned(),
            });
        }
    }
    Ok(deviations)
}

fn files(settings: &Settings) -> [(&'static str, String); 2] {
    let sysctl = settings.sysctl.iter();
    let sysctl: String = sysctl
        .map(|(key, value)| format!("{key} = {value}\n"))
        .collect();
    let modules = settings.modules.load.iter();
    let modules: String = modules.map(|module| format!("{module}\n")).collect();
    [(SYSCTL_FILE, sysctl), (MODULES_FILE, modules)]
}

async fn install(action: &str, names: &BTreeSet<String>) -> CoreResult<()> {
    let mut wrong = Vec::new();
    for name in names {
        let wanted = if action == "install" {
            "installed"
        } else {
            "removed"
        };
        if package_state(name).await? != wanted {
            wrong.push(name.as_str());
        }
    }
    if wrong.is_empty() {
        return Ok(());
    }
    let mut command = tokio::process::Command::new("apt-get");
    command
        .args(["--assume-yes", "--no-install-recommends", action, "--"])
        .args(wrong)
        .env("DEBIAN_FRONTEND", "noninteractive");
    crate::command::run_command(&mut command, INSTALL)
        .await
        .map(|_| ())
}

/// Makes the host what the profile describes. Returns what still differs, if anything does.
pub(crate) async fn apply(profile: &HostProfile) -> CoreResult<Vec<Deviation>> {
    let settings = profile.settings()?;
    if check(profile).await?.is_empty() {
        return Ok(Vec::new());
    }
    install("remove", &settings.packages.removed).await?;
    install("install", &settings.packages.installed).await?;
    for (path, content) in files(&settings) {
        let failed =
            |err: std::io::Error| CoreError::Hypervisor(format!("failed to write {path}: {err}"));
        if content.is_empty() {
            match tokio::fs::remove_file(path).await {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(failed(err)),
                _ => {}
            }
        } else {
            tokio::fs::write(path, content).await.map_err(failed)?;
        }
    }
    for module in &settings.modules.load {
        run("modprobe", &["--", module], QUICK).await?;
    }
    if !settings.sysctl.is_empty() {
        run("sysctl", &["--quiet", "--load", SYSCTL_FILE], QUICK).await?;
    }
    if let Some(timezone) = &settings.timezone {
        run("timedatectl", &["set-timezone", timezone], QUICK).await?;
    }
    for (action, names) in [
        ("enable", &settings.services.enabled),
        ("disable", &settings.services.disabled),
    ] {
        for name in names {
            run("systemctl", &[action, "--now", "--", name], QUICK).await?;
        }
    }
    check(profile).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(toml: &str) -> HostProfile {
        HostProfile {
            name: "standard".to_owned(),
            toml: toml.to_owned(),
        }
    }

    #[test]
    fn profiles_are_parsed_and_checked() -> CoreResult<()> {
        let good = profile(
            "timezone = \"Europe/Istanbul\"\n[packages]\ninstalled = [\"chrony\"]\n\
             [modules]\nload = [\"nbd\"]\n[sysctl]\n\"vm.swappiness\" = \"10\"\n",
        );
        let settings = good.settings()?;
        let [(_, sysctl), (_, modules)] = files(&settings);
        assert_eq!(sysctl, "vm.swappiness = 10\n");
        assert_eq!(modules, "nbd\n");
        for bad in [
            "[packages]\ninstalled = [\"-y\"]",
            "[packages]\ninstalled = [\"a b\"]",
            "[packages]\ninstalled = [\"a\"]\nremoved = [\"a\"]",
            "[services]\nenabled = [\"../x\"]",
            "[sysctl]\n\"kernel/../x\" = \"1\"",
            "[sysctl]\n\"vm.x\" = \"1\\nkernel.y = 2\"",
            "timezone = \"--help\"",
            "[unknown]\nx = 1",
            "not toml",
        ] {
            assert!(profile(bad).validate().is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn values_are_compared_without_their_spacing() {
        assert_eq!(normalize("4096\t16384  4194304\n"), "4096 16384 4194304");
        assert!(deviation("x".to_owned(), "1", "1").is_none());
    }
}
