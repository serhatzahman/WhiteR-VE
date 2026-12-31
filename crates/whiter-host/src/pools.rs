//! Disks of the host that nobody uses, and making a storage pool out of one.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;
use whiter_core::{CoreError, CoreResult};

use crate::command::{output, run};

const QUICK: Duration = Duration::from_secs(20);
const SLOW: Duration = Duration::from_secs(180);
/// Less is not worth a pool, and rules out most of what is not a disk.
const MIN_BYTES: u64 = 8 << 30;
const STABLE_NAMES: &str = "/dev/disk/by-id";
/// What other storage systems put on the disks they own.
const OWNED: [&str; 2] = ["LVM2_member", "linux_raid_member"];
/// Names that ZFS keeps for the layout of a pool.
const RESERVED: [&str; 6] = ["mirror", "raidz", "draid", "spare", "log", "cache"];

/// A disk that could become a storage pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpareDisk {
    /// Path that stays the same when disks are added or taken away.
    pub id: String,
    /// Such as `sdb`.
    pub name: String,
    pub model: String,
    pub size_bytes: u64,
    /// It has turning platters, which makes it slow.
    pub rotational: bool,
    /// What is on it and would be lost, such as `2 partitions (ntfs, vfat)`. Empty for a blank
    /// disk.
    pub content: String,
}

/// A disk as `lsblk` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listed {
    disk: SpareDisk,
    /// The disk and everything on it.
    paths: Vec<String>,
}

fn flag(device: &Value, name: &str) -> bool {
    match device.get(name) {
        Some(Value::Bool(set)) => *set,
        Some(Value::String(set)) => set == "1",
        Some(Value::Number(set)) => set.as_u64() == Some(1),
        _ => false,
    }
}

fn text<'a>(device: &'a Value, name: &str) -> &'a str {
    device.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn children(device: &Value) -> impl Iterator<Item = &Value> {
    let children = device.get("children").and_then(Value::as_array);
    children.into_iter().flatten()
}

/// The device and everything on it, however deep.
fn tree(device: &Value) -> Vec<&Value> {
    let mut all = vec![device];
    for child in children(device) {
        all.extend(tree(child));
    }
    all
}

fn is_mounted(device: &Value) -> bool {
    let several = device.get("mountpoints").and_then(Value::as_array);
    let several = several.into_iter().flatten();
    let one = device.get("mountpoint");
    several.chain(one).any(|point| point.as_str().is_some())
}

/// Finds the disks that nothing uses in what `lsblk --json --bytes` prints. `pooled` are the
/// devices of the ZFS pools that are in use.
fn understand(listed: &str, pooled: &BTreeSet<String>) -> CoreResult<Vec<Listed>> {
    let listed: Value = serde_json::from_str(listed)
        .map_err(|err| CoreError::Hypervisor(format!("lsblk printed something else: {err}")))?;
    let devices = listed.get("blockdevices").and_then(Value::as_array);
    let mut spare = Vec::new();
    for device in devices.into_iter().flatten() {
        let name = text(device, "name");
        // Volumes of ZFS and network disks look like disks too.
        let is_virtual = ["zd", "nbd", "ram", "zram", "loop", "md", "dm-"]
            .iter()
            .any(|prefix| name.starts_with(prefix));
        let size_bytes = device.get("size").and_then(Value::as_u64).unwrap_or(0);
        if text(device, "type") != "disk"
            || is_virtual
            || flag(device, "ro")
            || flag(device, "rm")
            || size_bytes < MIN_BYTES
        {
            continue;
        }
        let all = tree(device);
        let in_use = all.iter().any(|part| {
            is_mounted(part)
                || OWNED.contains(&text(part, "fstype"))
                || pooled.contains(text(part, "path"))
        });
        if in_use {
            continue;
        }
        let partitions = children(device).count();
        let mut kinds: Vec<&str> = all.iter().map(|part| text(part, "fstype")).collect();
        kinds.retain(|kind| !kind.is_empty());
        kinds.sort_unstable();
        kinds.dedup();
        let content = match (partitions, kinds.is_empty()) {
            (0, true) => String::new(),
            (0, false) => kinds.join(", "),
            (1, true) => "1 partition".to_owned(),
            (count, true) => format!("{count} partitions"),
            (1, false) => format!("1 partition ({})", kinds.join(", ")),
            (count, false) => format!("{count} partitions ({})", kinds.join(", ")),
        };
        let path = text(device, "path");
        spare.push(Listed {
            disk: SpareDisk {
                id: path.to_owned(),
                name: name.to_owned(),
                model: text(device, "model").trim().to_owned(),
                size_bytes,
                rotational: flag(device, "rota"),
                content,
            },
            paths: all
                .iter()
                .map(|part| text(part, "path").to_owned())
                .collect(),
        });
    }
    Ok(spare)
}

/// The devices in what `zpool list -H -v -P -L` prints: one per line, indented, after the pools.
fn pooled_devices(listed: &str) -> BTreeSet<String> {
    let devices = listed.lines().filter_map(|line| {
        let name = line.split_whitespace().next()?;
        name.starts_with("/dev/").then(|| name.to_owned())
    });
    devices.collect()
}

/// A name for the disk that does not depend on the order in which disks are found.
fn stable_path(path: &str) -> String {
    let Ok(names) = std::fs::read_dir(STABLE_NAMES) else {
        return path.to_owned();
    };
    let mut found: Vec<String> = names
        .filter_map(Result::ok)
        .filter(|name| std::fs::canonicalize(name.path()).is_ok_and(|real| real == Path::new(path)))
        .filter_map(|name| name.path().to_str().map(str::to_owned))
        .collect();
    // Those with the model in them tell people more than a number of the manufacturer.
    found.sort_by_key(|name| {
        (
            name.contains("/wwn-") || name.contains("/nvme-eui."),
            name.clone(),
        )
    });
    found.into_iter().next().unwrap_or_else(|| path.to_owned())
}

/// The devices that the ZFS pools of this host are on. None without ZFS, because there are no
/// pools then that could own a disk.
pub(crate) async fn devices_in_use() -> BTreeSet<String> {
    let mut pools = Command::new("zpool");
    pools.args(["list", "-H", "-v", "-P", "-L"]);
    match output(&mut pools, QUICK).await {
        Ok(pools) if pools.succeeded => pooled_devices(&pools.stdout),
        _ => BTreeSet::new(),
    }
}

async fn list() -> CoreResult<Vec<Listed>> {
    let columns = "NAME,PATH,TYPE,SIZE,MODEL,ROTA,RO,RM,FSTYPE,MOUNTPOINTS";
    let args = ["--json", "--bytes", "--output", columns];
    let listed = run("lsblk", &args, QUICK).await?;
    let pooled = devices_in_use().await;
    let mut spare = understand(&listed, &pooled)?;
    for listed in &mut spare {
        listed.disk.id = stable_path(&listed.disk.id);
    }
    Ok(spare)
}

pub(crate) async fn spare_disks() -> CoreResult<Vec<SpareDisk>> {
    Ok(list()
        .await?
        .into_iter()
        .map(|listed| listed.disk)
        .collect())
}

/// ZFS has rules of its own on top of those for the names of storage pools.
fn check_name(name: &str) -> CoreResult<()> {
    whiter_core::validate_pool_name(name)?;
    let begins_with_letter = name.bytes().next().is_some_and(|b| b.is_ascii_lowercase());
    let is_reserved = RESERVED.iter().any(|reserved| name.starts_with(reserved));
    // Names like c0 once meant disks.
    let looks_like_disk =
        name.starts_with('c') && name[1..].starts_with(|c: char| c.is_ascii_digit());
    if !begins_with_letter || is_reserved || looks_like_disk {
        return Err(CoreError::Validation(format!(
            "'{name}' cannot be the name of a ZFS pool: it has to begin with a letter and must \
             not begin with mirror, raidz, draid, spare, log, cache, or c and a digit"
        )));
    }
    Ok(())
}

/// Makes sure that nothing uses a disk, and erases what is on it if that is wanted. Whatever
/// takes the disk afterwards starts with a blank one.
pub(crate) async fn claim(disk: &str, erase: bool) -> CoreResult<SpareDisk> {
    let spare = list().await?;
    let listed = spare.into_iter().find(|listed| listed.disk.id == disk);
    let listed = listed.ok_or_else(|| {
        CoreError::Validation(format!("{disk} is not a disk that is free on this host"))
    })?;
    if !listed.disk.content.is_empty() {
        if !erase {
            return Err(CoreError::Conflict(format!(
                "the disk is not empty ({}), and using it erases it",
                listed.disk.content
            )));
        }
        // The innermost first, so that nothing is found again on what contains it.
        let mut args = vec!["--all", "--force", "--quiet"];
        args.extend(listed.paths.iter().rev().map(String::as_str));
        run("wipefs", &args, QUICK).await?;
    }
    Ok(listed.disk)
}

/// Makes a ZFS pool with one dataset for disks out of a whole disk, and returns where that is in
/// the way `--storage-pool` takes it.
pub(crate) async fn create(name: &str, disk: &str, erase: bool) -> CoreResult<String> {
    check_name(name)?;
    let known = run("zpool", &["list", "-H", "-o", "name"], QUICK).await?;
    if known.lines().any(|known| known.trim() == name) {
        return Err(CoreError::Conflict(format!(
            "there is a ZFS pool called '{name}' already"
        )));
    }
    claim(disk, erase).await?;
    let mut args = vec!["create", "-f", "-o", "ashift=12", "-o", "autotrim=on"];
    for option in [
        "compression=lz4",
        "acltype=posixacl",
        "xattr=sa",
        "dnodesize=auto",
        "relatime=on",
        "mountpoint=none",
    ] {
        args.extend(["-O", option]);
    }
    args.extend([name, disk]);
    run("zpool", &args, SLOW).await?;
    let dataset = format!("{name}/disks");
    run("zfs", &["create", &dataset], QUICK).await?;
    // Finds data that the disk has changed on its own. Not every system has the timer.
    if let Err(err) = crate::care::set_monthly_check(name, true).await {
        tracing::warn!(pool = name, error = %err, "the new pool is not checked every month");
    }
    Ok(format!("zfs:{dataset}"))
}

/// Makes a ZFS pool usable that was not there when the host started, for example after going
/// back to an older boot environment. Does nothing if it is there.
pub async fn import_pool(dataset: &str) -> CoreResult<()> {
    let pool = dataset.split('/').next().unwrap_or(dataset);
    let mut known = Command::new("zpool");
    known.args(["list", "-H", "-o", "name", "--", pool]);
    if output(&mut known, QUICK).await?.succeeded {
        return Ok(());
    }
    run("zpool", &["import", "-N", "--", pool], SLOW)
        .await
        .map(|_| ())
}

/// Starts the service again in a moment, when the answer to the request is out. Guests keep
/// running.
pub(crate) async fn restart_service() -> CoreResult<()> {
    let args = [
        "--quiet",
        "--no-ask-password",
        "--on-active=2",
        // Timers wait up to a minute for others unless they are told not to.
        "--timer-property=AccuracySec=100ms",
        "--description=Restart of WhiteR VE for a new storage pool",
        "--",
        "/usr/bin/systemctl",
        "restart",
        "whiterd.service",
    ];
    run("systemd-run", &args, QUICK).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTED: &str = r#"{"blockdevices": [
      {"name":"sda","path":"/dev/sda","type":"disk","size":2000398934016,"model":"ST2000DM008-2UB1","rota":true,"ro":false,"rm":false,"fstype":null,"mountpoints":[null],
       "children":[
        {"name":"sda1","path":"/dev/sda1","type":"part","size":1073741824,"model":null,"rota":true,"ro":false,"rm":false,"fstype":"vfat","mountpoints":["/boot/efi"]},
        {"name":"sda2","path":"/dev/sda2","type":"part","size":1999324143616,"model":null,"rota":true,"ro":false,"rm":false,"fstype":"zfs_member","mountpoints":[null]}]},
      {"name":"sdb","path":"/dev/sdb","type":"disk","size":500107862016,"model":"Samsung SSD 860 ","rota":false,"ro":false,"rm":false,"fstype":null,"mountpoints":[null]},
      {"name":"sdc","path":"/dev/sdc","type":"disk","size":1000204886016,"model":"WDC WD10EZEX","rota":"1","ro":"0","rm":"0","fstype":null,"mountpoint":null,
       "children":[
        {"name":"sdc1","path":"/dev/sdc1","type":"part","size":104857600,"fstype":"vfat","mountpoint":null},
        {"name":"sdc2","path":"/dev/sdc2","type":"part","size":1000098981888,"fstype":"ntfs","mountpoint":null}]},
      {"name":"sdd","path":"/dev/sdd","type":"disk","size":250059350016,"model":"Old pool","rota":false,"ro":false,"rm":false,"fstype":null,"mountpoints":[null],
       "children":[
        {"name":"sdd1","path":"/dev/sdd1","type":"part","size":250049199616,"fstype":"zfs_member","mountpoints":[null]},
        {"name":"sdd9","path":"/dev/sdd9","type":"part","size":8388608,"fstype":null,"mountpoints":[null]}]},
      {"name":"sde","path":"/dev/sde","type":"disk","size":32000000000,"model":"USB Stick","rota":false,"ro":false,"rm":true,"fstype":null,"mountpoints":[null]},
      {"name":"sdf","path":"/dev/sdf","type":"disk","size":500107862016,"model":"LVM","rota":false,"ro":false,"rm":false,"fstype":"LVM2_member","mountpoints":[null]},
      {"name":"sdg","path":"/dev/sdg","type":"disk","size":4000000000,"model":"Small","rota":false,"ro":false,"rm":false,"fstype":null,"mountpoints":[null]},
      {"name":"zd0","path":"/dev/zd0","type":"disk","size":34359738368,"model":null,"rota":false,"ro":false,"rm":false,"fstype":null,"mountpoints":[null]},
      {"name":"sr0","path":"/dev/sr0","type":"rom","size":1073741312,"model":"QEMU DVD-ROM","rota":true,"ro":false,"rm":true,"fstype":null,"mountpoints":[null]},
      {"name":"nvme0n1","path":"/dev/nvme0n1","type":"disk","size":1000204886016,"model":"Samsung SSD 970 EVO","rota":false,"ro":false,"rm":false,"fstype":null,"mountpoints":[null],
       "children":[
        {"name":"nvme0n1p2","path":"/dev/nvme0n1p2","type":"part","size":999000000000,"fstype":"zfs_member","mountpoints":[null]}]}
    ]}"#;

    const POOLS: &str = "rpool\t1.81T\t9.1G\t1.80T\t-\t-\t0%\t0%\t1.00x\tONLINE\t-\n\
        \tmirror-0\t1.81T\t9.1G\t1.80T\t-\t-\t0%\t0.49%\t-\tONLINE\n\
        \t/dev/sda2\t1.82T\t-\t-\t-\t-\t-\t-\t-\tONLINE\n\
        \t/dev/nvme0n1p2\t930G\t-\t-\t-\t-\t-\t-\t-\tONLINE\n";

    #[test]
    fn only_disks_that_nothing_uses_are_spare() -> CoreResult<()> {
        let pooled = pooled_devices(POOLS);
        assert_eq!(
            pooled.iter().map(String::as_str).collect::<Vec<_>>(),
            ["/dev/nvme0n1p2", "/dev/sda2"]
        );
        let spare = understand(LISTED, &pooled)?;
        let names: Vec<_> = spare.iter().map(|one| one.disk.name.as_str()).collect();
        // The disks of the system, sticks, volumes, and what LVM owns are left out. A disk of a
        // pool that is not in use can be erased.
        assert_eq!(names, ["sdb", "sdc", "sdd"]);
        let [blank, windows, old] = spare.as_slice() else {
            return Err(CoreError::Validation(
                "three disks were expected".to_owned(),
            ));
        };
        assert_eq!(blank.disk.content, "");
        assert_eq!(blank.disk.model, "Samsung SSD 860");
        assert!(!blank.disk.rotational);
        assert_eq!(blank.paths, ["/dev/sdb"]);
        assert_eq!(windows.disk.content, "2 partitions (ntfs, vfat)");
        assert!(windows.disk.rotational);
        assert_eq!(windows.paths, ["/dev/sdc", "/dev/sdc1", "/dev/sdc2"]);
        assert_eq!(old.disk.content, "2 partitions (zfs_member)");
        Ok(())
    }

    #[test]
    fn pools_need_names_that_zfs_takes() {
        for name in ["tank", "ssd", "fast-2", "data"] {
            assert!(check_name(name).is_ok(), "{name}");
        }
        for name in [
            "", "2fast", "-a", "mirror", "raidz1", "log", "spare2", "c0", "Tank", "a b",
        ] {
            assert!(check_name(name).is_err(), "{name}");
        }
    }
}
