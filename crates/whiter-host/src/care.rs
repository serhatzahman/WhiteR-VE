//! Looking after the ZFS pools of a host: which disks they are made of and how those are doing,
//! and adding, replacing and removing disks, also of the pool that the host starts from.

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{Local, NaiveDateTime, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;
use whiter_core::{CoreError, CoreResult};

use crate::command::{output, run};
use crate::{pools, systemdisk};

const QUICK: Duration = Duration::from_secs(30);
/// Attaching returns when the copying has begun, not when it is done.
const SLOW: Duration = Duration::from_secs(180);
/// Groups that ZFS makes inside a pool, as opposed to disks.
const GROUPS: [&str; 7] = [
    "mirror",
    "raidz1",
    "raidz2",
    "raidz3",
    "draid",
    "replacing",
    "spare",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanKind {
    /// Reading everything to find what a disk has changed on its own.
    Scrub,
    /// Copying to a disk that has joined.
    Resilver,
}

/// The last time a pool was read through, or the one that is under way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolScan {
    pub kind: ScanKind,
    pub running: bool,
    /// How far it is, from 0 to 100.
    pub percent: Option<f32>,
    /// What it could not repair.
    pub errors: Option<u64>,
    /// When it ended, in seconds since 1970.
    pub finished: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolDisk {
    /// As the pool knows it, which is what requests take.
    pub device: String,
    pub state: String,
    pub read_errors: u64,
    pub write_errors: u64,
    pub checksum_errors: u64,
    /// What ZFS says about it, such as `resilvering` or `too many errors`.
    pub note: String,
    /// Empty for a disk that is not there.
    pub model: String,
    pub size_bytes: u64,
}

/// Disks that hold the same data, or one that stands alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolGroup {
    /// Such as `mirror-0`, or the device of a disk that stands alone.
    pub name: String,
    /// `disk`, `mirror`, `raidz1` and so on.
    pub layout: String,
    /// `data`, `log`, `cache`, `spare`, `special` or `dedup`.
    pub role: String,
    pub state: String,
    pub disks: Vec<PoolDisk>,
}

/// A ZFS pool of this host and the disks it is made of.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskPool {
    pub name: String,
    /// `ONLINE` when everything is well.
    pub state: String,
    /// What ZFS says is wrong. Empty when nothing is.
    pub problem: String,
    pub size_bytes: u64,
    pub used_bytes: u64,
    pub groups: Vec<PoolGroup>,
    pub scan: Option<PoolScan>,
    /// Data has been lost.
    pub data_errors: bool,
    /// The host starts from it.
    pub system: bool,
    /// It is read through every month.
    pub monthly_check: bool,
}

impl DiskPool {
    fn disks(&self) -> impl Iterator<Item = (&PoolGroup, &PoolDisk)> {
        self.groups
            .iter()
            .flat_map(|group| group.disks.iter().map(move |disk| (group, disk)))
    }

    /// Whether something about it needs a person.
    pub fn is_well(&self) -> bool {
        let no_errors = |disk: &PoolDisk| {
            disk.read_errors == 0 && disk.write_errors == 0 && disk.checksum_errors == 0
        };
        self.state == "ONLINE" && !self.data_errors && self.disks().all(|(_, disk)| no_errors(disk))
    }

    /// A single failed disk loses everything in it.
    pub fn is_redundant(&self) -> bool {
        let mut data = self.groups.iter().filter(|group| group.role == "data");
        data.all(|group| group.layout != "disk")
    }
}

fn is_group(name: &str) -> bool {
    let Some((kind, number)) = name.rsplit_once('-') else {
        return false;
    };
    let is_number = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
    // `draid2:4d:6c:0s-0` has its shape in the name.
    is_number && GROUPS.iter().any(|group| kind.starts_with(group))
}

/// Numbers as `zpool status` prints them, also the short ones of older versions.
fn count(text: &str) -> u64 {
    if let Ok(exact) = text.parse() {
        return exact;
    }
    let (digits, factor) = match text.chars().last() {
        Some('K') => (&text[..text.len() - 1], 1_000.0),
        Some('M') => (&text[..text.len() - 1], 1_000_000.0),
        Some('G') => (&text[..text.len() - 1], 1_000_000_000.0),
        _ => return 0,
    };
    digits
        .parse::<f64>()
        .map_or(0, |value| (value * factor) as u64)
}

/// The parts of what `zpool status` prints, by their names.
fn sections(text: &str) -> BTreeMap<&str, Vec<&str>> {
    const NAMES: [&str; 9] = [
        "pool", "state", "status", "action", "see", "scan", "remove", "config", "errors",
    ];
    let mut found: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut current = None;
    for line in text.lines() {
        let begins = line.split_once(':').and_then(|(name, rest)| {
            let name = name.trim();
            (!line.starts_with('\t') && NAMES.contains(&name)).then_some((name, rest))
        });
        match (begins, current) {
            (Some((name, rest)), _) => {
                found.entry(name).or_default().push(rest.trim());
                current = Some(name);
            }
            (None, Some(name)) => found
                .entry(name)
                .or_default()
                .push(line.strip_prefix('\t').unwrap_or(line)),
            (None, None) => {}
        }
    }
    found
}

/// When a scan ended, as ZFS prints it in the time of the host.
fn moment(text: &str) -> Option<i64> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let parsed = NaiveDateTime::parse_from_str(&words.join(" "), "%a %b %d %H:%M:%S %Y").ok()?;
    Some(Local.from_local_datetime(&parsed).earliest()?.timestamp())
}

fn understand_scan(lines: &[&str]) -> Option<PoolScan> {
    let text = lines.join(" ");
    let kind = match text.split_whitespace().next()? {
        word if word.starts_with("scrub") => ScanKind::Scrub,
        word if word.starts_with("resilver") => ScanKind::Resilver,
        _ => return None,
    };
    let running = text.contains("in progress");
    let before = |mark: &str| {
        let (head, _) = text.split_once(mark)?;
        head.split_whitespace().last().map(str::to_owned)
    };
    let percent = before("% done").or_else(|| before("%, done"));
    let percent = percent.and_then(|value| value.trim_end_matches('%').parse().ok());
    let errors = before(" errors").and_then(|value| value.parse().ok());
    let finished = match running {
        true => None,
        false => text.rsplit_once(" on ").and_then(|(_, when)| moment(when)),
    };
    Some(PoolScan {
        kind,
        running,
        percent: percent.filter(|_| running),
        errors,
        finished,
    })
}

fn understand_config(pool: &str, lines: &[&str]) -> (String, Vec<PoolGroup>) {
    let mut state = String::new();
    let mut groups: Vec<PoolGroup> = Vec::new();
    let mut role = "data";
    for line in lines {
        let depth = (line.len() - line.trim_start().len()) / 2;
        let mut words = line.split_whitespace();
        let Some(name) = words.next() else {
            continue;
        };
        if depth == 0 && name == "NAME" {
            continue;
        }
        let found = words.next().unwrap_or_default();
        let mut counts = [0; 3];
        for slot in &mut counts {
            *slot = words.next().map_or(0, count);
        }
        let note = words.collect::<Vec<_>>().join(" ");
        let note = note.trim_matches(|c| c == '(' || c == ')').to_owned();
        let disk = || PoolDisk {
            device: name.to_owned(),
            state: found.to_owned(),
            read_errors: counts[0],
            write_errors: counts[1],
            checksum_errors: counts[2],
            note: note.clone(),
            model: String::new(),
            size_bytes: 0,
        };
        match depth {
            0 if name == pool => found.clone_into(&mut state),
            0 => {
                role = match name {
                    "logs" => "log",
                    "spares" => "spare",
                    "cache" => "cache",
                    "special" => "special",
                    "dedup" => "dedup",
                    _ => "data",
                }
            }
            1 => {
                let is_disk = !is_group(name);
                let layout = match name.rsplit_once('-') {
                    Some((kind, _)) if !is_disk => kind.split(':').next().unwrap_or(kind),
                    _ => "disk",
                };
                groups.push(PoolGroup {
                    name: name.to_owned(),
                    layout: layout.to_owned(),
                    role: role.to_owned(),
                    state: found.to_owned(),
                    disks: if is_disk { vec![disk()] } else { Vec::new() },
                });
            }
            _ if !is_group(name) => {
                if let Some(group) = groups.last_mut() {
                    group.disks.push(disk());
                }
            }
            _ => {}
        }
    }
    (state, groups)
}

/// Understands what `zpool status -P -p` prints about one pool.
fn understand(text: &str) -> CoreResult<DiskPool> {
    let sections = sections(text);
    let first = |name: &str| sections.get(name).and_then(|lines| lines.first().copied());
    let name = first("pool")
        .ok_or_else(|| CoreError::Hypervisor("zpool status printed something else".to_owned()))?;
    let no_lines = Vec::new();
    let config = sections.get("config").unwrap_or(&no_lines);
    let (found, groups) = understand_config(name, config);
    let state = first("state").map_or(found, str::to_owned);
    let errors = first("errors").unwrap_or_default();
    let mut pool = DiskPool {
        name: name.to_owned(),
        state,
        problem: String::new(),
        size_bytes: 0,
        used_bytes: 0,
        groups,
        scan: sections
            .get("scan")
            .and_then(|lines| understand_scan(lines)),
        data_errors: !errors.is_empty() && !errors.starts_with("No known data errors"),
        system: false,
        monthly_check: false,
    };
    if !pool.is_well() {
        // Healthy pools only say here that a newer version could do more.
        let status = sections.get("status").map(|lines| lines.join(" "));
        pool.problem = status.unwrap_or_default();
        pool.problem = pool
            .problem
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
    }
    Ok(pool)
}

/// Adds what kind of disk each device of a pool is on. `listed` is what
/// `lsblk --json --bytes --list` prints, and `real` follows the name of a device to its file.
fn describe(pool: &mut DiskPool, listed: &str, real: impl Fn(&str) -> Option<String>) {
    let listed: Value = serde_json::from_str(listed).unwrap_or(Value::Null);
    let devices = listed.get("blockdevices").and_then(Value::as_array);
    let devices: Vec<&Value> = devices.into_iter().flatten().collect();
    let text = |device: &Value, name: &str| {
        let value = device.get(name).and_then(Value::as_str);
        value.unwrap_or_default().trim().to_owned()
    };
    let by_path = |path: &str| devices.iter().find(|device| text(device, "path") == path);
    for group in &mut pool.groups {
        for disk in &mut group.disks {
            let Some(found) = real(&disk.device).and_then(|path| by_path(&path).copied()) else {
                continue;
            };
            // A partition says nothing about the disk it is on.
            let parent = format!("/dev/{}", text(found, "pkname"));
            let whole = by_path(&parent).copied().unwrap_or(found);
            disk.model = text(whole, "model");
            disk.size_bytes = whole.get("size").and_then(Value::as_u64).unwrap_or(0);
        }
    }
}

fn follow(device: &str) -> Option<String> {
    let real = std::fs::canonicalize(device).ok()?;
    real.to_str().map(str::to_owned)
}

/// The pool that holds the root file system, if it is one of ZFS.
async fn system_pool() -> Option<String> {
    let args = ["--noheadings", "--output", "FSTYPE,SOURCE", "/"];
    let root = run("findmnt", &args, QUICK).await.ok()?;
    let mut words = root.split_ascii_whitespace();
    let dataset = words
        .next()
        .filter(|kind| *kind == "zfs")
        .and(words.next())?;
    dataset.split('/').next().map(str::to_owned)
}

fn timer(pool: &str) -> String {
    format!("zfs-scrub-monthly@{pool}.timer")
}

async fn is_checked_monthly(pool: &str) -> bool {
    let mut asked = Command::new("systemctl");
    asked.args(["is-enabled", "--quiet", &timer(pool)]);
    output(&mut asked, QUICK)
        .await
        .is_ok_and(|answer| answer.succeeded)
}

/// All ZFS pools of this host. A host without ZFS has none.
pub(crate) async fn pools() -> CoreResult<Vec<DiskPool>> {
    let mut asked = Command::new("zpool");
    asked.args(["list", "-H", "-p", "-o", "name,size,allocated"]);
    let listed = match output(&mut asked, QUICK).await {
        Ok(listed) if listed.succeeded => listed.stdout,
        Ok(_) | Err(CoreError::Unsupported(_)) => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let system = system_pool().await;
    let columns = "PATH,PKNAME,MODEL,SIZE";
    let args = ["--json", "--bytes", "--list", "--output", columns];
    let devices = run("lsblk", &args, QUICK).await.unwrap_or_default();
    let mut found = Vec::new();
    for line in listed.lines() {
        let mut words = line.split('\t');
        let Some(name) = words.next().filter(|name| !name.is_empty()) else {
            continue;
        };
        let mut number = || words.next().and_then(|text| text.parse().ok()).unwrap_or(0);
        let (size_bytes, used_bytes) = (number(), number());
        let status = run("zpool", &["status", "-P", "-p", "--", name], QUICK).await?;
        let mut pool = understand(&status)?;
        describe(&mut pool, &devices, follow);
        pool.size_bytes = size_bytes;
        pool.used_bytes = used_bytes;
        pool.system = system.as_deref() == Some(name);
        pool.monthly_check = is_checked_monthly(name).await;
        found.push(pool);
    }
    Ok(found)
}

async fn pool(name: &str) -> CoreResult<DiskPool> {
    whiter_core::validate_pool_name(name)?;
    let known = pools().await?;
    let found = known.into_iter().find(|pool| pool.name == name);
    found.ok_or_else(|| CoreError::NotFound(format!("this host has no ZFS pool called '{name}'")))
}

fn unknown_device(pool: &str, device: &str) -> CoreError {
    CoreError::NotFound(format!("the pool '{pool}' has no disk {device}"))
}

/// The group that gets another disk, and the disk in it that the new one stands beside.
fn neighbour<'a>(
    pool: &'a DiskPool,
    beside: Option<&str>,
) -> CoreResult<(&'a PoolGroup, &'a PoolDisk)> {
    let mut data = pool.disks().filter(|(group, _)| group.role == "data");
    let found = match beside {
        Some(device) => data
            .find(|(_, disk)| disk.device == device)
            .ok_or_else(|| unknown_device(&pool.name, device))?,
        None => {
            let mut groups = pool.groups.iter().filter(|group| group.role == "data");
            let only = match (groups.next(), groups.next()) {
                (Some(only), None) => only.disks.first().map(|disk| (only, disk)),
                _ => None,
            };
            only.ok_or_else(|| {
                CoreError::Validation(
                    "the pool has several groups of disks: say beside which disk the new one \
                     belongs"
                        .to_owned(),
                )
            })?
        }
    };
    if !matches!(found.0.layout.as_str(), "disk" | "mirror") {
        return Err(CoreError::Unsupported(format!(
            "only single disks and mirrors can get another disk, and {} is a {}. A failed disk of \
             it can be replaced",
            found.0.name, found.0.layout
        )));
    }
    Ok(found)
}

/// What the pool gets of a new disk: all of it, or the second partition of a disk that the host
/// can also start from.
async fn member(pool: &DiskPool, disk: &str, erase: bool) -> CoreResult<String> {
    let claimed = pools::claim(disk, erase).await?;
    match pool.system {
        true => systemdisk::prepare(&claimed.id).await,
        false => Ok(claimed.id),
    }
}

/// Makes a mirror out of a single disk, or adds a disk to a mirror. The copying goes on
/// afterwards, and the pool is only safer when that is done.
pub(crate) async fn attach(
    name: &str,
    beside: Option<&str>,
    disk: &str,
    erase: bool,
) -> CoreResult<()> {
    let pool = pool(name).await?;
    let (_, old) = neighbour(&pool, beside)?;
    let old = old.device.clone();
    let new = member(&pool, disk, erase).await?;
    let args = ["attach", "-f", "-o", "ashift=12", "--", name, &old, &new];
    run("zpool", &args, SLOW).await.map(|_| ())
}

/// Takes a disk out of a mirror. What stays is less safe.
pub(crate) async fn detach(name: &str, device: &str) -> CoreResult<()> {
    let pool = pool(name).await?;
    let found = pool.disks().find(|(_, disk)| disk.device == device);
    let (group, _) = found.ok_or_else(|| unknown_device(name, device))?;
    let others = group.disks.iter().filter(|disk| disk.device != device);
    if group.layout != "mirror" || !others.clone().any(|disk| disk.state == "ONLINE") {
        return Err(CoreError::Conflict(format!(
            "{device} cannot be taken out: only a mirror can lose a disk, and another disk of it \
             has to be well"
        )));
    }
    run("zpool", &["detach", "--", name, device], SLOW).await?;
    if pool.system {
        systemdisk::release(device).await?;
    }
    Ok(())
}

/// Puts a new disk in the place of one, which may have failed or be missing. The copying goes on
/// afterwards.
pub(crate) async fn replace(name: &str, device: &str, disk: &str, erase: bool) -> CoreResult<()> {
    let pool = pool(name).await?;
    if !pool.disks().any(|(_, known)| known.device == device) {
        return Err(unknown_device(name, device));
    }
    let new = member(&pool, disk, erase).await?;
    let args = ["replace", "-f", "-o", "ashift=12", "--", name, device, &new];
    run("zpool", &args, SLOW).await?;
    if pool.system {
        systemdisk::release(device).await?;
    }
    Ok(())
}

/// Starts reading the whole pool, or stops that.
pub(crate) async fn scrub(name: &str, stop: bool) -> CoreResult<()> {
    let pool = pool(name).await?;
    let is_running = pool.scan.as_ref().is_some_and(|scan| scan.running);
    let copies = pool
        .scan
        .is_some_and(|scan| scan.kind == ScanKind::Resilver);
    match (stop, is_running) {
        (true, false) => Ok(()),
        (true, true) if copies => Err(CoreError::Conflict(
            "the pool is copying to a new disk, which cannot be stopped".to_owned(),
        )),
        (true, true) => run("zpool", &["scrub", "-s", "--", name], QUICK)
            .await
            .map(|_| ()),
        (false, true) => Err(CoreError::Conflict(
            "the pool is being read through already".to_owned(),
        )),
        (false, false) => run("zpool", &["scrub", "--", name], QUICK)
            .await
            .map(|_| ()),
    }
}

/// Whether the pool is read through every month.
pub(crate) async fn set_monthly_check(name: &str, on: bool) -> CoreResult<()> {
    whiter_core::validate_pool_name(name)?;
    let action = if on { "enable" } else { "disable" };
    let args = [action, "--now", "--quiet", &timer(name)];
    run("systemctl", &args, QUICK).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEALTHY: &str = "  pool: rpool\n state: ONLINE\nstatus: Some supported and requested \
        features are not enabled on the pool.\n\tThe pool can still be used, but some features \
        are unavailable.\naction: Enable all features using 'zpool upgrade'.\n  scan: scrub \
        repaired 0B in 00:00:10 with 0 errors on Wed Dec 30 10:12:13 2026\nconfig:\n\n\
        \tNAME                                   STATE     READ WRITE CKSUM\n\
        \trpool                                  ONLINE       0     0     0\n\
        \t  mirror-0                             ONLINE       0     0     0\n\
        \t    /dev/disk/by-id/ata-ST2000-part2   ONLINE       0     0     0\n\
        \t    /dev/disk/by-id/nvme-980-part2     ONLINE       0     0     0\n\
        \nerrors: No known data errors\n";

    const REPLACING: &str = "  pool: tank\n state: DEGRADED\nstatus: One or more devices is \
        currently being resilvered.  The pool will\n\tcontinue to function, possibly in a \
        degraded state.\naction: Wait for the resilver to complete.\n  scan: resilver in \
        progress since Wed Dec 30 11:00:00 2026\n\t1.20G / 9.10G scanned at 120M/s, 600M / 9.10G \
        issued at 60M/s\n\t590M resilvered, 6.59% done, 00:02:21 to go\nconfig:\n\n\
        \tNAME               STATE     READ WRITE CKSUM\n\
        \ttank               DEGRADED     0     0     0\n\
        \t  mirror-0         DEGRADED     0     0     0\n\
        \t    replacing-0    DEGRADED     0     0     0\n\
        \t      /dev/sdb1    FAULTED      3   1.2K     0  too many errors\n\
        \t      /dev/sdd1    ONLINE       0     0     0  (resilvering)\n\
        \t    /dev/sdc1      ONLINE       0     0     0\n\
        \t  /dev/sde1        ONLINE       0     0     0\n\
        \tlogs\n\
        \t  /dev/sdf1        ONLINE       0     0     0\n\
        \tspares\n\
        \t  /dev/sdg1        AVAIL\n\
        \nerrors: 2 data errors, use '-v' for a list\n";

    #[test]
    fn a_healthy_mirror_is_understood() -> CoreResult<()> {
        let pool = understand(HEALTHY)?;
        assert_eq!(
            (pool.name.as_str(), pool.state.as_str()),
            ("rpool", "ONLINE")
        );
        assert!(pool.is_well() && pool.is_redundant() && !pool.data_errors);
        assert_eq!(pool.problem, "");
        let [group] = pool.groups.as_slice() else {
            return Err(CoreError::Validation("one group was expected".to_owned()));
        };
        assert_eq!(
            (group.name.as_str(), group.layout.as_str()),
            ("mirror-0", "mirror")
        );
        let devices: Vec<_> = group
            .disks
            .iter()
            .map(|disk| disk.device.as_str())
            .collect();
        assert_eq!(
            devices,
            [
                "/dev/disk/by-id/ata-ST2000-part2",
                "/dev/disk/by-id/nvme-980-part2"
            ]
        );
        let scan = pool
            .scan
            .ok_or_else(|| CoreError::Validation("no scan".to_owned()))?;
        assert_eq!(
            (scan.kind, scan.running, scan.errors),
            (ScanKind::Scrub, false, Some(0))
        );
        assert_eq!(scan.percent, None);
        let ended = Local
            .timestamp_opt(scan.finished.unwrap_or(0), 0)
            .earliest();
        let ended = ended.map(|time| time.format("%Y-%m-%d %H:%M:%S").to_string());
        assert_eq!(ended.as_deref(), Some("2026-12-30 10:12:13"));
        Ok(())
    }

    #[test]
    fn a_pool_that_copies_to_a_new_disk_is_understood() -> CoreResult<()> {
        let pool = understand(REPLACING)?;
        assert!(!pool.is_well() && !pool.is_redundant() && pool.data_errors);
        assert!(
            pool.problem
                .starts_with("One or more devices is currently being resilvered. The")
        );
        let shape = |group: &PoolGroup| {
            let disks = group.disks.len();
            (
                group.name.clone(),
                group.layout.clone(),
                group.role.clone(),
                disks,
            )
        };
        let shapes: Vec<_> = pool.groups.iter().map(shape).collect();
        let shapes: Vec<_> = shapes
            .iter()
            .map(|(name, layout, role, disks)| {
                (name.as_str(), layout.as_str(), role.as_str(), *disks)
            })
            .collect();
        assert_eq!(
            shapes,
            [
                ("mirror-0", "mirror", "data", 3),
                ("/dev/sde1", "disk", "data", 1),
                ("/dev/sdf1", "disk", "log", 1),
                ("/dev/sdg1", "disk", "spare", 1),
            ]
        );
        let failed = &pool.groups[0].disks[0];
        assert_eq!(
            (
                failed.state.as_str(),
                failed.read_errors,
                failed.write_errors
            ),
            ("FAULTED", 3, 1200)
        );
        assert_eq!(failed.note, "too many errors");
        assert_eq!(pool.groups[0].disks[1].note, "resilvering");
        let scan = pool
            .scan
            .clone()
            .ok_or_else(|| CoreError::Validation("no scan".to_owned()))?;
        assert_eq!(
            (scan.kind, scan.running, scan.finished),
            (ScanKind::Resilver, true, None)
        );
        assert_eq!(scan.percent, Some(6.59));
        // A new disk belongs beside one of a mirror or a single disk, and has to be told which.
        assert!(neighbour(&pool, None).is_err());
        let (group, _) = neighbour(&pool, Some("/dev/sde1"))?;
        assert_eq!(group.layout, "disk");
        assert!(neighbour(&pool, Some("/dev/sdf1")).is_err());
        Ok(())
    }

    #[test]
    fn disks_are_described_by_what_they_are_on() -> CoreResult<()> {
        let mut pool = understand(HEALTHY)?;
        let listed = r#"{"blockdevices": [
            {"path":"/dev/sda","pkname":null,"model":"ST2000DM008-2FR102 ","size":2000398934016},
            {"path":"/dev/sda2","pkname":"sda","model":null,"size":1999324143616},
            {"path":"/dev/nvme0n1","pkname":null,"model":"Samsung SSD 980 PRO 1TB","size":1000204886016}]}"#;
        describe(&mut pool, listed, |device| match device {
            "/dev/disk/by-id/ata-ST2000-part2" => Some("/dev/sda2".to_owned()),
            _ => None,
        });
        let [there, missing] = pool.groups[0].disks.as_slice() else {
            return Err(CoreError::Validation("two disks were expected".to_owned()));
        };
        assert_eq!(
            (there.model.as_str(), there.size_bytes),
            ("ST2000DM008-2FR102", 2_000_398_934_016)
        );
        assert_eq!((missing.model.as_str(), missing.size_bytes), ("", 0));
        let (group, disk) = neighbour(&pool, None)?;
        assert_eq!(
            (group.name.as_str(), disk.device.as_str()),
            ("mirror-0", "/dev/disk/by-id/ata-ST2000-part2")
        );
        Ok(())
    }

    #[test]
    fn groups_are_told_from_disks() {
        for name in [
            "mirror-0",
            "raidz2-1",
            "replacing-0",
            "spare-3",
            "draid2:4d:6c:0s-0",
        ] {
            assert!(is_group(name), "{name}");
        }
        for name in ["/dev/sda1", "ata-WDC-part1", "sdb", "mirror", "1234567890"] {
            assert!(!is_group(name), "{name}");
        }
        assert_eq!(
            (count("17"), count("1.2K"), count("3M"), count("-")),
            (17, 1200, 3_000_000, 0)
        );
    }
}
