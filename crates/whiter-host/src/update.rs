//! Replaces the package this program belongs to.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::process::Command;
use whiter_core::{CoreError, CoreResult};

use crate::command::{output, run};

const QUICK: Duration = Duration::from_secs(30);
const PACKAGE: &str = "whiter-ve";
const PROGRAM: &str = "/usr/bin/whiterd";
/// Outlives the service of this program, which restarts during the installation.
const UNIT: &str = "whiter-update.service";
const MAX_REASON_CHARS: usize = 600;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Installation {
    /// Nothing to tell, which is also so after a success.
    Idle,
    Running,
    Failed {
        reason: String,
    },
}

pub(crate) async fn is_packaged() -> bool {
    let is_own = std::env::current_exe().is_ok_and(|path| path == Path::new(PROGRAM));
    let mut command = Command::new("dpkg-query");
    command.args(["--show", "--showformat=${db:Status-Status}", PACKAGE]);
    let found = output(&mut command, QUICK).await;
    is_own && found.is_ok_and(|found| found.succeeded && found.stdout.trim() == "installed")
}

pub(crate) async fn install(package: &Path) -> CoreResult<()> {
    let path = package.to_str().filter(|path| path.starts_with('/'));
    let path = path.ok_or_else(|| CoreError::Validation("the path is not absolute".to_owned()))?;
    // A failure of last time would be in the way. There is none most of the time.
    let mut reset = Command::new("systemctl");
    output(reset.args(["reset-failed", UNIT]), QUICK).await?;
    let unit = format!("--unit={UNIT}");
    let args = [
        "--quiet",
        "--no-ask-password",
        "--description=Update of WhiteR VE",
        &unit,
        "--setenv=DEBIAN_FRONTEND=noninteractive",
        "--",
        "/usr/bin/apt-get",
        "install",
        "--yes",
        "--option=Dpkg::Options::=--force-confdef",
        "--option=Dpkg::Options::=--force-confold",
        "--option=DPkg::Lock::Timeout=300",
        path,
    ];
    run("systemd-run", &args, QUICK).await.map(|_| ())
}

fn understand(shown: &str) -> Option<bool> {
    let value = |name: &str| {
        let mut lines = shown.lines();
        lines.find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
    };
    match value("ActiveState")? {
        "active" | "activating" | "deactivating" | "reloading" => Some(true),
        "failed" => Some(false),
        _ => None,
    }
}

pub(crate) async fn installation() -> CoreResult<Installation> {
    let shown = run(
        "systemctl",
        &["show", "--property=ActiveState", UNIT],
        QUICK,
    )
    .await?;
    Ok(match understand(&shown) {
        Some(true) => Installation::Running,
        None => Installation::Idle,
        Some(false) => {
            let args = ["--unit", UNIT, "--output=cat", "--lines=8", "--no-pager"];
            let log = run("journalctl", &args, QUICK).await.unwrap_or_default();
            let skipped = log.trim().chars().count().saturating_sub(MAX_REASON_CHARS);
            Installation::Failed {
                reason: log.trim().chars().skip(skipped).collect(),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_of_services_are_understood() {
        assert_eq!(understand("ActiveState=active\n"), Some(true));
        assert_eq!(understand("ActiveState=failed\n"), Some(false));
        assert_eq!(understand("ActiveState=inactive\n"), None);
        assert_eq!(understand(""), None);
    }
}
