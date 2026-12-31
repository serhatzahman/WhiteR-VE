//! Updates of the operating system that wait to be installed. They are installed into a copy of
//! the system, a boot environment, so this only counts them.

use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::process::Command;
use whiter_core::{CoreError, CoreResult};

use crate::command::{output, run_command};

const LOOK: Duration = Duration::from_secs(120);
const FETCH: Duration = Duration::from_secs(300);
const LISTS: &str = "/var/lib/apt/lists";
/// More than these are only counted.
const MAX_PACKAGES: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPackage {
    pub name: String,
    /// The version that would be installed.
    pub version: String,
    /// It comes from the archive for security updates.
    pub security: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemUpdates {
    /// Packages that have a newer version, or that a newer version needs.
    pub pending: u32,
    /// Those of them that close security holes.
    pub security: u32,
    /// The first of them, those for security before the others.
    pub packages: Vec<PendingPackage>,
    /// When the host last asked what there is, as Unix time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lists_from: Option<u64>,
}

/// The packages in what `apt-get --simulate dist-upgrade` prints. A line is
/// `Inst libssl3t64 [3.5.1-1] (3.5.4-1~deb13u1 Debian-Security:13/stable-security [amd64])`, and
/// a package that is new on the host has no old version.
pub(crate) fn pending_in(printed: &str) -> SystemUpdates {
    let mut found: Vec<PendingPackage> = Vec::new();
    for line in printed.lines() {
        let Some(rest) = line.strip_prefix("Inst ") else {
            continue;
        };
        let Some((name, rest)) = rest.split_once(' ') else {
            continue;
        };
        let Some((_, new)) = rest.split_once('(') else {
            continue;
        };
        let (version, origin) = new.split_once(' ').unwrap_or((new, ""));
        found.push(PendingPackage {
            name: name.to_owned(),
            version: version.trim_end_matches(')').to_owned(),
            security: origin.to_ascii_lowercase().contains("security"),
        });
    }
    let count = |packages: usize| u32::try_from(packages).unwrap_or(u32::MAX);
    let pending = count(found.len());
    let security = count(found.iter().filter(|package| package.security).count());
    found.sort_by(|a, b| b.security.cmp(&a.security).then(a.name.cmp(&b.name)));
    found.truncate(MAX_PACKAGES);
    SystemUpdates {
        pending,
        security,
        packages: found,
        lists_from: None,
    }
}

/// When something in a directory changed last.
fn changed(directory: &Path) -> Option<u64> {
    let changed = std::fs::metadata(directory).ok()?.modified().ok()?;
    Some(changed.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

fn apt() -> Command {
    let mut apt = Command::new("apt-get");
    // The words of the output are read, so they have to be English.
    apt.env("LC_ALL", "C")
        .env("DEBIAN_FRONTEND", "noninteractive");
    apt
}

/// Counts what an update would install, without changing anything.
pub(crate) async fn look() -> CoreResult<SystemUpdates> {
    let mut apt = apt();
    apt.args(["--simulate", "--quiet", "--option", "Debug::NoLocking=true"]);
    apt.arg("dist-upgrade");
    let simulated = output(&mut apt, LOOK).await?;
    if !simulated.succeeded {
        return Err(CoreError::Unavailable(format!(
            "the updates of the operating system could not be counted: {}",
            simulated.stderr.trim()
        )));
    }
    let mut updates = pending_in(&simulated.stdout);
    let lists = Path::new(LISTS);
    // Fetching empties `partial` even if nothing is new.
    updates.lists_from = changed(&lists.join("partial")).max(changed(lists));
    Ok(updates)
}

/// Asks the archives what there is. This needs the network.
pub(crate) async fn refresh() -> CoreResult<()> {
    let mut apt = apt();
    apt.args(["--quiet", "update"]);
    run_command(&mut apt, FETCH)
        .await
        .map(|_| ())
        .map_err(|err| {
            CoreError::Unavailable(format!(
                "the archives of the operating system could not be asked: {err}"
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_updates_are_counted() {
        let printed = "Reading package lists...\n\
            Building dependency tree...\n\
            The following packages will be upgraded:\n  base-files libssl3t64 openssl\n\
            3 upgraded, 1 newly installed, 0 to remove and 0 not upgraded.\n\
            Inst base-files [13.8+deb13u1] (13.8+deb13u2 Debian:13.2/stable [amd64])\n\
            Inst libssl3t64 [3.5.1-1] (3.5.4-1~deb13u1 Debian-Security:13/stable-security [amd64])\n\
            Inst openssl [3.5.1-1] (3.5.4-1~deb13u1 Debian-Security:13/stable-security [amd64])\n\
            Inst linux-image-6.12.57+deb13-amd64 (6.12.57-1 Debian:13.2/stable [amd64])\n\
            Conf base-files (13.8+deb13u2 Debian:13.2/stable [amd64])\n\
            Inst broken\n";
        let updates = pending_in(printed);
        assert_eq!((updates.pending, updates.security), (4, 2));
        let names: Vec<&str> = updates
            .packages
            .iter()
            .map(|one| one.name.as_str())
            .collect();
        // Those for security come first.
        assert_eq!(
            names,
            [
                "libssl3t64",
                "openssl",
                "base-files",
                "linux-image-6.12.57+deb13-amd64"
            ]
        );
        let first = updates.packages.first();
        assert_eq!(
            first.map(|one| one.version.as_str()),
            Some("3.5.4-1~deb13u1")
        );
        let last = updates.packages.last();
        assert_eq!(last.map(|one| one.version.as_str()), Some("6.12.57-1"));

        let nothing = pending_in("0 upgraded, 0 newly installed, 0 to remove.\n");
        assert_eq!(nothing, SystemUpdates::default());
        let many: String = (0..100)
            .map(|at| format!("Inst pkg{at} [1] (2 Debian:13/stable [amd64])\n"))
            .collect();
        let many = pending_in(&many);
        assert_eq!((many.pending, many.packages.len()), (100, MAX_PACKAGES));
    }
}
