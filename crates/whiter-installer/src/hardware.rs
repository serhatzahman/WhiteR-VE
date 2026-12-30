//! What the host has: disks, network cards, and firmware.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::Deserialize;

use crate::tools::Tools;

/// The system, its updates, and some room for workloads.
pub const MIN_DISK_BYTES: u64 = 16 * 1000 * 1000 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disk {
    /// Such as `/dev/sda`.
    pub path: String,
    pub bytes: u64,
    pub model: String,
    pub serial: String,
    /// Names of file systems that would be lost.
    pub contents: Vec<String>,
}

impl Disk {
    pub fn describe(&self) -> String {
        let mut text = format!("{} GB", self.bytes / 1_000_000_000);
        for part in [&self.model, &self.serial] {
            if !part.is_empty() {
                text.push_str("  ");
                text.push_str(part);
            }
        }
        if !self.contents.is_empty() {
            text.push_str(&format!("  [{}]", self.contents.join(", ")));
        }
        text
    }
}

#[derive(Deserialize)]
struct Blocks {
    blockdevices: Vec<Block>,
}

#[derive(Deserialize)]
struct Block {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    size: u64,
    model: Option<String>,
    serial: Option<String>,
    fstype: Option<String>,
    label: Option<String>,
    #[serde(default)]
    ro: bool,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    #[serde(default)]
    children: Vec<Block>,
}

impl Block {
    fn is_in_use(&self) -> bool {
        self.mountpoints.iter().any(Option::is_some) || self.children.iter().any(Self::is_in_use)
    }

    fn collect_contents(&self, found: &mut Vec<String>) {
        if let Some(kind) = &self.fstype {
            let text = match &self.label {
                Some(label) => format!("{kind} {label}"),
                None => kind.clone(),
            };
            if !found.contains(&text) {
                found.push(text);
            }
        }
        for child in &self.children {
            child.collect_contents(found);
        }
    }
}

fn parse_disks(json: &str) -> anyhow::Result<Vec<Disk>> {
    let blocks: Blocks = serde_json::from_str(json).context("unexpected answer of lsblk")?;
    let trimmed = |text: &Option<String>| text.as_deref().unwrap_or_default().trim().to_owned();
    let is_virtual = |path: &str| {
        ["/dev/zram", "/dev/nbd", "/dev/ram", "/dev/fd"]
            .iter()
            .any(|prefix| path.starts_with(prefix))
    };
    Ok(blocks
        .blockdevices
        .iter()
        // The installation medium is in use, unless it was copied to the memory.
        .filter(|block| {
            block.kind == "disk" && !block.ro && !block.is_in_use() && !is_virtual(&block.path)
        })
        .filter(|block| block.size >= MIN_DISK_BYTES)
        .map(|block| {
            let mut contents = Vec::new();
            block.collect_contents(&mut contents);
            Disk {
                path: block.path.clone(),
                bytes: block.size,
                model: trimmed(&block.model),
                serial: trimmed(&block.serial),
                contents,
            }
        })
        .collect())
}

/// Disks that the system could be installed on.
pub async fn disks(tools: &Tools) -> anyhow::Result<Vec<Disk>> {
    let columns = "PATH,TYPE,SIZE,MODEL,SERIAL,FSTYPE,LABEL,RO,MOUNTPOINTS";
    let args = ["--json", "--bytes", "--tree", "--output", columns];
    parse_disks(&tools.run("lsblk", &args).await?)
}

/// Finds the disks that were asked for, whatever kind of path was used.
pub fn select(known: &[Disk], wanted: &[String]) -> anyhow::Result<Vec<Disk>> {
    let mut found: Vec<Disk> = Vec::new();
    for path in wanted {
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
        let disk = known.iter().find(|disk| Path::new(&disk.path) == real);
        let disk = disk
            .with_context(|| format!("{path} does not exist, is in use, or has less than 16 GB"))?;
        if found.contains(disk) {
            anyhow::bail!("{path} was given twice");
        }
        found.push(disk.clone());
    }
    Ok(found)
}

/// Path of a partition of a disk.
pub fn partition(disk: &str, number: u8) -> String {
    if disk.ends_with(|c: char| c.is_ascii_digit()) {
        format!("{disk}p{number}")
    } else {
        format!("{disk}{number}")
    }
}

/// A name that stays the same when disks are connected in another order, and that tells which one
/// has failed.
pub fn stable_path(device: &str) -> String {
    let real = Path::new(device);
    for dir in ["/dev/disk/by-id", "/dev/disk/by-partuuid"] {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|link| std::fs::canonicalize(link).is_ok_and(|target| target == real))
            .filter_map(|link| link.to_str().map(str::to_owned))
            .collect();
        // Names with the model and the serial number come first.
        names.sort_by_key(|name| {
            let is_number = ["/wwn-", "/nvme-eui.", "/nvme-nvme.", "/nvme-uuid.", "/lvm-"]
                .iter()
                .any(|prefix| name.contains(prefix));
            (is_number, name.clone())
        });
        if let Some(name) = names.into_iter().next() {
            return name;
        }
    }
    device.to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkCard {
    pub name: String,
    pub mac: String,
    pub has_cable: bool,
    pub driver: String,
}

/// Wired network cards below `/sys/class/net`.
pub fn network_cards(sys: &Path) -> Vec<NetworkCard> {
    let read = |path: PathBuf| {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        text.trim().to_owned()
    };
    let mut cards: Vec<_> = std::fs::read_dir(sys)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let dir = entry.path();
            // Only real cards have a device, and 1 is Ethernet.
            if !dir.join("device").exists()
                || dir.join("wireless").exists()
                || dir.join("phy80211").exists()
                || read(dir.join("type")) != "1"
            {
                return None;
            }
            let driver = std::fs::canonicalize(dir.join("device/driver")).unwrap_or_default();
            Some(NetworkCard {
                name: entry.file_name().to_str()?.to_owned(),
                mac: read(dir.join("address")),
                has_cable: read(dir.join("carrier")) == "1",
                driver: driver
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect();
    cards.sort_by(|a, b| (!a.has_cable, &a.name).cmp(&(!b.has_cable, &b.name)));
    cards
}

/// Cards tell whether a cable is there only while they are switched on.
pub async fn switch_on_network_cards(tools: &Tools) {
    let cards = network_cards(Path::new("/sys/class/net"));
    for card in &cards {
        let args = ["link", "set", "dev", &card.name, "up"];
        tools.attempt("ip", &args).await;
    }
    if !cards.is_empty() {
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    }
}

/// Address with its length and gateway that the network has given to this card for now.
pub async fn current_address(tools: &Tools, card: &str) -> Option<(String, Option<IpAddr>)> {
    let args = [
        "-json", "-4", "address", "show", "scope", "global", "dev", card,
    ];
    let addresses = tools.run("ip", &args).await.ok()?;
    let args = ["-json", "-4", "route", "show", "default", "dev", card];
    let routes = tools.run("ip", &args).await.unwrap_or_default();
    parse_address(&addresses, &routes)
}

fn parse_address(addresses: &str, routes: &str) -> Option<(String, Option<IpAddr>)> {
    let addresses: serde_json::Value = serde_json::from_str(addresses).ok()?;
    let found = addresses.pointer("/0/addr_info/0")?;
    let address = found.get("local")?.as_str()?;
    let length = found.get("prefixlen")?.as_u64()?;
    let routes: serde_json::Value = serde_json::from_str(routes).unwrap_or_default();
    let gateway = routes
        .pointer("/0/gateway")
        .and_then(|gateway| gateway.as_str()?.parse().ok());
    Some((format!("{address}/{length}"), gateway))
}

pub fn has_uefi() -> bool {
    Path::new("/sys/firmware/efi/efivars").is_dir()
}

/// The module for ZFS is not signed by anybody the firmware knows.
pub fn has_secure_boot() -> bool {
    let variable = "/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c";
    // Four bytes with attributes come first.
    std::fs::read(variable).is_ok_and(|content| content.get(4) == Some(&1))
}

pub fn memory_bytes() -> u64 {
    let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let kib = text
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))
        .and_then(|rest| rest.trim().strip_suffix("kB"))
        .and_then(|number| number.trim().parse::<u64>().ok());
    kib.unwrap_or(0) * 1024
}

/// Whether virtual machines can run. Computers are often sold with that switched off, and the
/// kernel then has no device for it.
pub fn can_virtualize() -> bool {
    Path::new("/dev/kvm").exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = r#"{"blockdevices": [
        {"path":"/dev/loop0","type":"loop","size":1200000000,"model":null,"serial":null,
         "fstype":"squashfs","label":null,"ro":true,"mountpoints":["/run/live/rootfs"]},
        {"path":"/dev/sda","type":"disk","size":1000204886016,"model":"Samsung SSD 870 ",
         "serial":"S5Y1","fstype":null,"label":null,"ro":false,"mountpoints":[null],"children":[
            {"path":"/dev/sda1","type":"part","size":104857600,"model":null,"serial":null,
             "fstype":"vfat","label":null,"ro":false,"mountpoints":[null]},
            {"path":"/dev/sda2","type":"part","size":1000000000000,"model":null,"serial":null,
             "fstype":"ntfs","label":"Photos","ro":false,"mountpoints":[null]}]},
        {"path":"/dev/sdb","type":"disk","size":32000000000,"model":"Stick","serial":null,
         "fstype":"iso9660","label":"WHITER_VE","ro":false,"mountpoints":[null],"children":[
            {"path":"/dev/sdb1","type":"part","size":1300000000,"model":null,"serial":null,
             "fstype":"iso9660","label":"WHITER_VE","ro":false,"mountpoints":["/run/live/medium"]}]},
        {"path":"/dev/sdc","type":"disk","size":8000000000,"model":"Small","serial":null,
         "fstype":null,"label":null,"ro":false,"mountpoints":[null]},
        {"path":"/dev/zram0","type":"disk","size":32000000000,"model":null,"serial":null,
         "fstype":null,"label":null,"ro":false,"mountpoints":[null]}]}"#;

    #[test]
    fn only_free_disks_are_offered() -> anyhow::Result<()> {
        let disks = parse_disks(ANSWER)?;
        let texts: Vec<_> = disks.iter().map(Disk::describe).collect();
        assert_eq!(
            texts,
            ["1000 GB  Samsung SSD 870  S5Y1  [vfat, ntfs Photos]"]
        );
        let wanted = |paths: &[&str]| {
            let paths: Vec<_> = paths.iter().map(|path| (*path).to_owned()).collect();
            select(&disks, &paths).map(|disks| disks.len())
        };
        assert_eq!(wanted(&["/dev/sda"])?, 1);
        assert!(wanted(&["/dev/sdb"]).is_err());
        assert!(wanted(&["/dev/sda", "/dev/sda"]).is_err());
        Ok(())
    }

    #[test]
    fn current_addresses_are_read() {
        let addresses = r#"[{"ifname":"eno1","addr_info":[
            {"family":"inet","local":"192.168.7.20","prefixlen":24,"scope":"global"}]}]"#;
        let routes = r#"[{"dst":"default","gateway":"192.168.7.254","dev":"eno1"}]"#;
        assert_eq!(
            parse_address(addresses, routes),
            Some((
                "192.168.7.20/24".to_owned(),
                Some(IpAddr::from([192, 168, 7, 254]))
            ))
        );
        assert_eq!(
            parse_address(addresses, "[]"),
            Some(("192.168.7.20/24".to_owned(), None))
        );
        assert_eq!(parse_address("[{}]", ""), None);
    }

    #[test]
    fn partitions_are_named() {
        assert_eq!(partition("/dev/sda", 1), "/dev/sda1");
        assert_eq!(partition("/dev/nvme0n1", 2), "/dev/nvme0n1p2");
    }

    #[test]
    fn cards_with_a_cable_come_first() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        for (name, kind, carrier, is_real) in [
            ("eno1", "1", "0", true),
            ("eno2", "1", "1", true),
            ("br0", "1", "1", false),
            ("ib0", "32", "1", true),
        ] {
            let card = dir.path().join(name);
            std::fs::create_dir_all(card.join(if is_real { "device" } else { "bridge" }))?;
            std::fs::write(card.join("type"), format!("{kind}\n"))?;
            std::fs::write(card.join("carrier"), format!("{carrier}\n"))?;
            std::fs::write(card.join("address"), "02:00:00:00:00:01\n")?;
        }
        let names: Vec<_> = network_cards(dir.path())
            .into_iter()
            .map(|card| card.name)
            .collect();
        assert_eq!(names, ["eno2", "eno1"]);
        Ok(())
    }
}
