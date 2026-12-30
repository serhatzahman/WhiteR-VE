//! The network cards that connect the bridge of the workloads with the rest of the world: one
//! card, or several as one bond that survives the loss of a cable or a switch.
//!
//! systemd-networkd does the work. A change that takes the host off the network is taken back.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use whiter_core::{CoreError, CoreResult};

use crate::command::run;

const SETTINGS: &str = "/etc/systemd/network";
const CARDS: &str = "/sys/class/net";
const BOND: &str = "bond0";
const BRIDGE: &str = "vmbr0";
const BOND_DEVICE: &str = "05-bond0.netdev";
const BOND_MEMBERS: &str = "15-bond0.network";
const UPLINK: &str = "20-uplink.network";
const MAX_CARDS: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(30);
/// How long the bridge may take to have a connection again.
const PATIENCE: Duration = Duration::from_secs(25);
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// How often systemd-networkd is asked again about a card it does not know at that moment.
const ASK_AGAIN: u32 = 6;

/// How the cards of a bond share the work.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BondMode {
    /// One card works, the others wait. Needs nothing from the switch.
    #[default]
    ActiveBackup,
    /// All cards work together. The switch has to be set up for LACP on these ports.
    Lacp,
    /// All cards work together without help of the switch.
    Balance,
}

impl BondMode {
    fn setting(self) -> &'static str {
        match self {
            Self::ActiveBackup => "active-backup",
            Self::Lacp => "802.3ad",
            Self::Balance => "balance-alb",
        }
    }

    fn of(setting: &str) -> Option<Self> {
        [Self::ActiveBackup, Self::Lacp, Self::Balance]
            .into_iter()
            .find(|mode| mode.setting() == setting)
    }
}

/// A network card of the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkCard {
    pub name: String,
    /// The address it was made with, which a bond does not change.
    pub mac: String,
    /// `None` without a cable.
    pub speed_mbps: Option<u32>,
    pub connected: bool,
    /// Whether the bridge of the workloads uses it.
    pub uplink: bool,
}

/// What connects the bridge of the workloads with the network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Uplink {
    pub cards: Vec<NetworkCard>,
    /// `None` with a single card.
    pub mode: Option<BondMode>,
}

/// Names of network cards are parts of file contents.
fn validate_card(name: &str) -> CoreResult<()> {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
    if (1..=15).contains(&name.len()) && name.bytes().all(is_plain) && !name.starts_with('.') {
        return Ok(());
    }
    Err(CoreError::Validation(format!(
        "'{name}' is not the name of a network card"
    )))
}

fn validate_mac(mac: &str) -> CoreResult<()> {
    let parts: Vec<&str> = mac.split(':').collect();
    let is_hex = |part: &&str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_hexdigit());
    if parts.len() == 6 && parts.iter().all(is_hex) {
        return Ok(());
    }
    Err(CoreError::Validation(format!(
        "'{mac}' is not the address of a network card"
    )))
}

/// Checks what a person has chosen against the cards of the host and returns their addresses.
pub fn choose(cards: &[NetworkCard], names: &[String]) -> CoreResult<Vec<String>> {
    let invalid = |reason: String| Err(CoreError::Validation(reason));
    if names.is_empty() || names.len() > MAX_CARDS {
        return invalid(format!(
            "between 1 and {MAX_CARDS} network cards can be used"
        ));
    }
    let mut macs = Vec::new();
    for name in names {
        validate_card(name)?;
        let Some(card) = cards.iter().find(|card| card.name == *name) else {
            return invalid(format!("this host has no network card {name}"));
        };
        validate_mac(&card.mac)?;
        if macs.contains(&card.mac) {
            return invalid(format!("{name} was chosen twice"));
        }
        macs.push(card.mac.clone());
    }
    Ok(macs)
}

const VLANS: &str = "# Workloads can use every VLAN that the switch sends here.\n\
                     [BridgeVLAN]\nVLAN=1\nPVID=1\nEgressUntagged=1\n\n\
                     [BridgeVLAN]\nVLAN=2-4094\n";

/// The files of systemd-networkd for these cards, by name. `None` stands for a file that must
/// not exist. `bridge_mac` keeps the address of the host what it was.
pub fn files(
    macs: &[String],
    mode: BondMode,
    bridge_mac: &str,
) -> Vec<(&'static str, Option<String>)> {
    if let [mac] = macs {
        let uplink = format!(
            "[Match]\nPermanentMACAddress={mac}\nType=ether\nKind=!*\n\n\
             [Network]\nBridge={BRIDGE}\n\n{VLANS}"
        );
        return vec![
            (BOND_DEVICE, None),
            (BOND_MEMBERS, None),
            (UPLINK, Some(uplink)),
        ];
    }
    let details = match mode {
        BondMode::ActiveBackup => "",
        BondMode::Lacp => "LACPTransmitRate=fast\nTransmitHashPolicy=layer3+4\n",
        BondMode::Balance => "",
    };
    let device = format!(
        "[NetDev]\nName={BOND}\nKind=bond\nMACAddress={bridge_mac}\n\n\
         [Bond]\nMode={}\nMIIMonitorSec=0.1\n{details}",
        mode.setting()
    );
    let members = format!(
        "[Match]\nPermanentMACAddress={}\nType=ether\nKind=!*\n\n[Network]\nBond={BOND}\n",
        macs.join(" ")
    );
    let uplink = format!("[Match]\nName={BOND}\n\n[Network]\nBridge={BRIDGE}\n\n{VLANS}");
    vec![
        (BOND_DEVICE, Some(device)),
        (BOND_MEMBERS, Some(members)),
        (UPLINK, Some(uplink)),
    ]
}

/// Value of a setting in a file of systemd-networkd.
fn setting<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == name).then_some(value.trim())
    })
}

/// What the files in `dir` say: the addresses of the cards of the uplink, and how they share.
pub fn read_settings(dir: &Path) -> (Vec<String>, Option<BondMode>) {
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    let device = read(BOND_DEVICE);
    let mode = setting(&device, "Mode").and_then(BondMode::of);
    let source = match mode {
        Some(_) => read(BOND_MEMBERS),
        None => read(UPLINK),
    };
    let macs = setting(&source, "PermanentMACAddress").or_else(|| setting(&source, "MACAddress"));
    let macs = macs.unwrap_or_default().split_whitespace();
    (macs.map(str::to_lowercase).collect(), mode)
}

fn attribute(card: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(card.join(name)).ok()?;
    Some(text.trim().to_owned())
}

/// The network cards below `dir`, which is `/sys/class/net` on a host.
pub fn read_cards(dir: &Path, uplink: &[String]) -> Vec<NetworkCard> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut cards: Vec<NetworkCard> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry.file_name().to_str()?.to_owned();
            // Bridges, bonds, and the cards of workloads have no device behind them. Wireless
            // cards cannot be part of a bridge.
            let is_card = path.join("device").exists() && !path.join("wireless").exists();
            if !is_card || validate_card(&name).is_err() {
                return None;
            }
            // A bond gives all its cards the same address, and remembers their own.
            let mac = attribute(&path, "bonding_slave/perm_hwaddr")
                .or_else(|| attribute(&path, "address"))?
                .to_lowercase();
            let speed = attribute(&path, "speed").and_then(|speed| speed.parse::<u32>().ok());
            Some(NetworkCard {
                uplink: uplink.contains(&mac),
                connected: attribute(&path, "carrier").as_deref() == Some("1"),
                speed_mbps: speed.filter(|speed| *speed > 0),
                name,
                mac,
            })
        })
        .collect();
    cards.sort_by(|a, b| a.name.cmp(&b.name));
    cards
}

/// What the host uses now.
pub(crate) fn current() -> Uplink {
    let (macs, mode) = read_settings(Path::new(SETTINGS));
    Uplink {
        cards: read_cards(Path::new(CARDS), &macs),
        mode,
    }
}

fn io_error(action: &str, path: &Path) -> impl FnOnce(std::io::Error) -> CoreError {
    let path = path.display().to_string();
    let action = action.to_owned();
    move |err| CoreError::Hypervisor(format!("failed to {action} {path}: {err}"))
}

fn write_files(dir: &Path, files: &[(&'static str, Option<String>)]) -> CoreResult<()> {
    for (name, content) in files {
        let path = dir.join(name);
        match content {
            Some(content) => std::fs::write(&path, content).map_err(io_error("write", &path))?,
            None => match std::fs::remove_file(&path) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                    return Err(io_error("remove", &path)(err));
                }
                _ => {}
            },
        }
    }
    Ok(())
}

/// Lets systemd-networkd read its files again and use them for the cards. `leaving` are the
/// cards that the files do not name any more.
async fn reload(cards: &[String], leaving: &[String], has_bond: bool) -> CoreResult<()> {
    run("networkctl", &["reload"], TIMEOUT).await?;
    if !has_bond && Path::new(CARDS).join(BOND).exists() {
        run("ip", &["link", "delete", BOND], TIMEOUT).await?;
    }
    // systemd-networkd leaves a card alone that no file is about, and such a card would stay in
    // the bridge or the bond until the host starts again. The bridge would look connected
    // through a card that is gone after the next start.
    for card in leaving {
        if Path::new(CARDS).join(card).join("master").exists() {
            run("ip", &["link", "set", "dev", card, "nomaster"], TIMEOUT).await?;
        }
    }
    let args = reconfigure(cards, leaving, has_bond);
    let mut asked = 0;
    // systemd-networkd forgets a card for a moment when it leaves a bridge, and then says
    // that it does not know it.
    loop {
        match run("networkctl", &args, TIMEOUT).await {
            Ok(_) => return Ok(()),
            Err(err) if asked == ASK_AGAIN => return Err(err),
            Err(_) => asked += 1,
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

/// What systemd-networkd is asked to set up again: the cards that stay or come. No file is
/// about a card that leaves, so there is nothing to set up on it.
fn reconfigure<'a>(cards: &'a [String], leaving: &[String], has_bond: bool) -> Vec<&'a str> {
    let staying = cards.iter().filter(|card| !leaving.contains(card));
    let mut args = vec!["reconfigure"];
    args.extend(staying.map(String::as_str));
    if has_bond {
        args.push(BOND);
    }
    args
}

async fn bridge_is_connected() -> bool {
    let carrier = PathBuf::from(CARDS).join(BRIDGE).join("carrier");
    let mut waited = Duration::ZERO;
    // The first moments still show the state from before the change.
    tokio::time::sleep(LOOK_EVERY * 4).await;
    while waited < PATIENCE {
        if std::fs::read_to_string(&carrier).is_ok_and(|text| text.trim() == "1") {
            return true;
        }
        tokio::time::sleep(LOOK_EVERY).await;
        waited += LOOK_EVERY;
    }
    false
}

/// The cards that are used now but not wanted, and those that are wanted but not used now.
fn changes(used: &[String], wanted: &[String]) -> (Vec<String>, Vec<String>) {
    let only_in = |these: &[String], others: &[String]| -> Vec<String> {
        let kept = these.iter().filter(|card| !others.contains(card));
        kept.cloned().collect()
    };
    (only_in(used, wanted), only_in(wanted, used))
}

/// Connects the bridge through these cards. If the bridge has no connection afterwards,
/// everything is as it was before, and the change fails.
pub(crate) async fn change(names: &[String], mode: BondMode) -> CoreResult<()> {
    let dir = Path::new(SETTINGS);
    let before = current();
    let macs = choose(&before.cards, names)?;
    let bridge_mac = attribute(&Path::new(CARDS).join(BRIDGE), "address")
        .ok_or_else(|| CoreError::Conflict(format!("this host has no bridge {BRIDGE}")))?;
    validate_mac(&bridge_mac)?;
    let wanted = files(&macs, mode, &bridge_mac);
    let read = |name: &'static str| (name, std::fs::read_to_string(dir.join(name)).ok());
    let old: Vec<(&'static str, Option<String>)> =
        wanted.iter().map(|(name, _)| read(name)).collect();
    let was_bond = before.mode.is_some();
    // Cards that leave the uplink have to learn about it too.
    let used = before.cards.iter().filter(|card| card.uplink);
    let used: Vec<String> = used.map(|card| card.name.clone()).collect();
    let (leaving, coming) = changes(&used, names);
    let mut touched: Vec<String> = names.to_vec();
    touched.extend(leaving.iter().cloned());

    write_files(dir, &wanted)?;
    let applied = reload(&touched, &leaving, macs.len() > 1).await;
    if applied.is_ok() && bridge_is_connected().await {
        return Ok(());
    }
    write_files(dir, &old)?;
    reload(&touched, &coming, was_bond).await?;
    Err(match applied {
        Err(err) => err,
        Ok(()) => CoreError::Conflict(
            "the network did not come back with these cards, so the host uses what it had before"
                .to_owned(),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "52:54:00:aa:00:01";
    const SECOND: &str = "52:54:00:aa:00:02";

    fn card(name: &str, mac: &str) -> NetworkCard {
        NetworkCard {
            name: name.to_owned(),
            mac: mac.to_owned(),
            speed_mbps: Some(1000),
            connected: true,
            uplink: false,
        }
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn content<'a>(files: &'a [(&'static str, Option<String>)], name: &str) -> Option<&'a str> {
        let file = files.iter().find(|(known, _)| *known == name);
        file.and_then(|(_, content)| content.as_deref())
    }

    #[test]
    fn two_cards_become_a_bond_below_the_bridge() {
        let macs = [FIRST.to_owned(), SECOND.to_owned()];
        let made = files(&macs, BondMode::Lacp, FIRST);
        let device = content(&made, BOND_DEVICE).unwrap_or_default();
        assert!(device.contains("Name=bond0\nKind=bond\n"));
        assert!(device.contains(&format!("MACAddress={FIRST}\n")));
        assert!(device.contains("Mode=802.3ad\n") && device.contains("LACPTransmitRate=fast\n"));
        let members = content(&made, BOND_MEMBERS).unwrap_or_default();
        assert!(members.contains(&format!("PermanentMACAddress={FIRST} {SECOND}\n")));
        assert!(members.ends_with("[Network]\nBond=bond0\n"));
        let uplink = content(&made, UPLINK).unwrap_or_default();
        assert!(uplink.starts_with("[Match]\nName=bond0\n\n[Network]\nBridge=vmbr0\n"));
        assert!(uplink.contains("VLAN=2-4094\n"));

        let backup = files(&macs, BondMode::ActiveBackup, FIRST);
        let device = content(&backup, BOND_DEVICE).unwrap_or_default();
        assert!(device.contains("Mode=active-backup\n") && !device.contains("LACP"));
    }

    #[test]
    fn one_card_needs_no_bond() {
        let made = files(&[SECOND.to_owned()], BondMode::Lacp, FIRST);
        assert_eq!(content(&made, BOND_DEVICE), None);
        assert_eq!(content(&made, BOND_MEMBERS), None);
        let uplink = content(&made, UPLINK).unwrap_or_default();
        assert!(uplink.starts_with(&format!(
            "[Match]\nPermanentMACAddress={SECOND}\nType=ether\nKind=!*\n\n[Network]\nBridge=vmbr0\n"
        )));
    }

    #[test]
    fn settings_are_read_back_as_they_were_written() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        // What the installer writes.
        std::fs::write(
            dir.path().join(UPLINK),
            format!(
                "[Match]\nMACAddress={FIRST}\nType=ether\nKind=!*\n\n[Network]\nBridge=vmbr0\n"
            ),
        )?;
        assert_eq!(read_settings(dir.path()), (vec![FIRST.to_owned()], None));

        let macs = vec![FIRST.to_owned(), SECOND.to_owned()];
        let made = files(&macs, BondMode::Balance, FIRST);
        write_files(dir.path(), &made).map_err(std::io::Error::other)?;
        assert_eq!(read_settings(dir.path()), (macs, Some(BondMode::Balance)));

        let single = files(&[SECOND.to_owned()], BondMode::default(), FIRST);
        write_files(dir.path(), &single).map_err(std::io::Error::other)?;
        assert!(!dir.path().join(BOND_DEVICE).exists());
        assert_eq!(read_settings(dir.path()), (vec![SECOND.to_owned()], None));
        Ok(())
    }

    #[test]
    fn cards_that_are_not_wanted_any_more_leave() {
        let used = names(&["eno1", "eno2"]);
        let wanted = names(&["eno2", "eno3"]);
        let (leaving, coming) = changes(&used, &wanted);
        assert_eq!(leaving, names(&["eno1"]));
        // These leave again if the host has no connection through the wanted cards.
        assert_eq!(coming, names(&["eno3"]));
        assert_eq!(changes(&used, &used), (Vec::new(), Vec::new()));

        let touched = names(&["eno2", "eno3", "eno1"]);
        assert_eq!(
            reconfigure(&touched, &leaving, true),
            ["reconfigure", "eno2", "eno3", BOND]
        );
        // Back to what the host had: the card that came leaves, the old one is set up again.
        assert_eq!(
            reconfigure(&touched, &coming, false),
            ["reconfigure", "eno2", "eno1"]
        );
    }

    #[test]
    fn only_cards_of_the_host_can_be_chosen() {
        let cards = [card("enp1s0", FIRST), card("enp2s0", SECOND)];
        assert_eq!(
            choose(&cards, &names(&["enp2s0", "enp1s0"])).ok(),
            Some(vec![SECOND.to_owned(), FIRST.to_owned()])
        );
        assert!(choose(&cards, &names(&[])).is_err());
        assert!(choose(&cards, &names(&["enp9s0"])).is_err());
        assert!(choose(&cards, &names(&["enp1s0", "enp1s0"])).is_err());
        assert!(choose(&cards, &names(&["../etc"])).is_err());
    }

    #[test]
    fn cards_are_found_with_their_own_addresses() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        for (name, is_card, address) in [
            ("enp1s0", true, FIRST),
            ("enp2s0", true, FIRST),
            ("vmbr0", false, FIRST),
            ("wlan0", true, "52:54:00:aa:00:09"),
        ] {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path)?;
            std::fs::write(path.join("address"), format!("{address}\n"))?;
            std::fs::write(path.join("carrier"), "1\n")?;
            std::fs::write(path.join("speed"), "2500\n")?;
            if is_card {
                std::fs::create_dir(path.join("device"))?;
            }
        }
        std::fs::create_dir(dir.path().join("wlan0/wireless"))?;
        // In a bond, the second card has the address of the first.
        std::fs::create_dir(dir.path().join("enp2s0/bonding_slave"))?;
        std::fs::write(
            dir.path().join("enp2s0/bonding_slave/perm_hwaddr"),
            format!("{SECOND}\n"),
        )?;
        std::fs::write(dir.path().join("enp2s0/carrier"), "0\n")?;
        std::fs::write(dir.path().join("enp2s0/speed"), "-1\n")?;

        let cards = read_cards(dir.path(), &[SECOND.to_owned()]);
        let names: Vec<&str> = cards.iter().map(|card| card.name.as_str()).collect();
        assert_eq!(names, ["enp1s0", "enp2s0"]);
        assert_eq!((cards[0].mac.as_str(), cards[0].uplink), (FIRST, false));
        assert_eq!((cards[1].mac.as_str(), cards[1].uplink), (SECOND, true));
        assert_eq!(
            (cards[0].speed_mbps, cards[0].connected),
            (Some(2500), true)
        );
        assert_eq!((cards[1].speed_mbps, cards[1].connected), (None, false));
        Ok(())
    }
}
