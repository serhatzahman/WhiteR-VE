//! Settings of the cluster, its hosts, and its workloads, which all hosts share.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use whiter_core::{
    CoreError, CoreResult, Record, SelfFencing, validate_ip_address, validate_node_name,
    validate_project_id, validate_vmid,
};

const MAX_NAME: usize = 64;
const MAX_MEMBERS: usize = 256;
const MAX_DELAY_SECS: u32 = 3600;

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Validation(message.into())
}

/// Checks a name people have given something.
pub(crate) fn validate_label(name: &str) -> CoreResult<()> {
    let is_allowed = |c: char| c.is_alphanumeric() || " ._-".contains(c);
    if name.trim() != name || name.is_empty() || name.chars().count() > MAX_NAME {
        return Err(invalid(format!(
            "names must have 1 to {MAX_NAME} characters and no spaces around them"
        )));
    }
    if !name.chars().all(is_allowed) {
        return Err(invalid(
            "names can only contain letters, digits, spaces, dots, hyphens, and underscores",
        ));
    }
    Ok(())
}

fn validate_mac(mac: &str) -> CoreResult<[u8; 6]> {
    let mut bytes = [0u8; 6];
    let mut parts = mac.split(':');
    for byte in &mut bytes {
        *byte = parts
            .next()
            .filter(|part| part.len() == 2 && part.chars().all(|c| c.is_ascii_hexdigit()))
            .and_then(|part| u8::from_str_radix(part, 16).ok())
            .ok_or_else(|| invalid("MAC addresses look like 52:54:00:12:34:56"))?;
    }
    if parts.next().is_some() {
        return Err(invalid("MAC addresses look like 52:54:00:12:34:56"));
    }
    Ok(bytes)
}

/// Why and since when a host takes no workloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Maintenance {
    pub since: DateTime<Utc>,
    pub requested_by: String,
    /// Workloads that were moved away and will come back.
    #[serde(default)]
    pub evacuated: BTreeSet<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BmcProtocol {
    Ipmi,
    Redfish,
}

/// Management controller of a host. Its password is a host secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bmc {
    pub protocol: BmcProtocol,
    /// IP address or name.
    pub address: String,
    pub username: String,
    /// SHA-256 fingerprint of the certificate in hex, for Redfish controllers with a certificate
    /// that no public authority has issued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_sha256: Option<String>,
}

impl Bmc {
    pub fn validate(&self) -> CoreResult<()> {
        // It becomes an argument of a program and part of an address.
        let host_ok =
            validate_ip_address(&self.address).is_ok() || validate_node_name(&self.address).is_ok();
        if !host_ok || self.address.starts_with('-') {
            return Err(invalid("the address of the controller is not valid"));
        }
        let user_ok = !self.username.is_empty()
            && self.username.len() <= 32
            && !self.username.starts_with('-')
            && self
                .username
                .chars()
                .all(|c| c.is_ascii_graphic() && c != ':');
        if !user_ok {
            return Err(invalid("the user name of the controller is not valid"));
        }
        if let Some(pin) = &self.certificate_sha256 {
            let is_pin = pin.len() == 64 && pin.chars().all(|c| c.is_ascii_hexdigit());
            if !is_pin {
                return Err(invalid("the fingerprint must have 64 hexadecimal digits"));
            }
        }
        Ok(())
    }
}

/// How to wake a host over the network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WakeOnLan {
    pub mac: String,
    /// Broadcast address of the network the host is in.
    #[serde(default = "everyone")]
    pub broadcast: Ipv4Addr,
}

fn everyone() -> Ipv4Addr {
    Ipv4Addr::BROADCAST
}

impl WakeOnLan {
    pub fn mac_bytes(&self) -> CoreResult<[u8; 6]> {
        validate_mac(&self.mac)
    }
}

/// A host that is switched off on purpose, or is about to be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standby {
    pub since: DateTime<Utc>,
    /// Chosen by the cluster, which wakes the host again when it is needed. Hosts that people
    /// have switched off stay off.
    #[serde(default)]
    pub automatic: bool,
    /// Set when the host is needed again.
    #[serde(default)]
    pub waking_since: Option<DateTime<Utc>>,
}

/// What operators and the cluster itself have decided about a host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSettings {
    pub node: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<Maintenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bmc: Option<Bmc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_on_lan: Option<WakeOnLan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<Standby>,
    /// Never switched off to save energy.
    #[serde(default)]
    pub always_on: bool,
    /// Workloads that come back after a maintenance.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub returning: BTreeSet<Uuid>,
    /// Reported by the host itself when its daemon starts.
    #[serde(default)]
    pub self_fencing: SelfFencing,
    /// The daemon was stopped on purpose while workloads went on, so the host does not stop them
    /// by itself for the time being.
    #[serde(default)]
    pub unguarded: bool,
    /// It has stopped its workloads and switched itself off.
    #[serde(default)]
    pub left: bool,
    /// Someone has made sure that the host does not run any more. Cleared when it reports again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_down: Option<DateTime<Utc>>,
}

impl NodeSettings {
    pub fn new(node: &str) -> Self {
        Self {
            node: node.to_owned(),
            ..Self::default()
        }
    }

    pub fn takes_workloads(&self) -> bool {
        self.maintenance.is_none() && self.standby.is_none()
    }

    /// Whether the host has certainly stopped its workloads once its lease has expired.
    pub fn fences_itself(&self) -> bool {
        self.self_fencing == SelfFencing::Watchdog && !self.unguarded
    }

    /// Whether the host can be switched on again from another one.
    pub fn can_be_woken(&self) -> bool {
        self.bmc.is_some() || self.wake_on_lan.is_some()
    }
}

impl Record for NodeSettings {
    const KIND: &'static str = "node_settings";

    fn key(&self) -> String {
        self.node.clone()
    }
}

/// Which workloads are restarted first after a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
}

/// How the cluster looks after one workload. Without a record it leaves the workload alone, except
/// that it moves it when the host has to be emptied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadPolicy {
    pub workload: Uuid,
    pub vmid: u32,
    /// Keep it running: restart it if it ends, and on another host if this one fails.
    #[serde(default)]
    pub high_availability: bool,
    /// Start it after a restart of the host if it was running before.
    #[serde(default)]
    pub autostart: bool,
    #[serde(default)]
    pub priority: Priority,
    /// Never moved to balance load or save energy.
    #[serde(default)]
    pub pinned: bool,
    /// Whether it was last started rather than stopped by someone.
    #[serde(default)]
    pub wanted: bool,
    /// Place in the row of workloads that start after the host has. Lower numbers start earlier,
    /// and those without a number, which is 0, start last.
    #[serde(default)]
    pub start_order: u16,
    /// How long the host waits after starting this one before it starts the next.
    #[serde(default)]
    pub start_delay_secs: u32,
}

impl WorkloadPolicy {
    /// The longest wait that [`Self::start_delay_secs`] can ask for.
    pub const MAX_START_DELAY_SECS: u32 = MAX_DELAY_SECS;

    /// Sorts the workloads into the order in which a host starts them by itself.
    pub fn start_key(&self) -> (std::cmp::Reverse<Priority>, bool, u16, u32) {
        (
            std::cmp::Reverse(self.priority),
            self.start_order == 0,
            self.start_order,
            self.vmid,
        )
    }
}

impl Record for WorkloadPolicy {
    const KIND: &'static str = "workload_policy";

    fn key(&self) -> String {
        self.workload.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    /// On the same host.
    Together,
    /// On different hosts.
    Apart,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacementRule {
    pub id: Uuid,
    pub name: String,
    pub kind: RuleKind,
    pub vmids: BTreeSet<u32>,
}

impl PlacementRule {
    pub fn validate(&self) -> CoreResult<()> {
        validate_label(&self.name)?;
        if self.vmids.len() < 2 || self.vmids.len() > MAX_MEMBERS {
            return Err(invalid(format!(
                "a rule needs 2 to {MAX_MEMBERS} workloads"
            )));
        }
        self.vmids.iter().try_for_each(|vmid| validate_vmid(*vmid))
    }
}

impl Record for PlacementRule {
    const KIND: &'static str = "placement_rule";

    fn key(&self) -> String {
        self.id.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrsMode {
    /// Nothing is suggested.
    Off,
    /// Suggestions wait for someone to apply them.
    #[default]
    Manual,
    Automatic,
}

/// How the cluster spreads its load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrsSettings {
    #[serde(default)]
    pub mode: DrsMode,
    /// 1 only evens out large differences, 5 even small ones.
    #[serde(default = "default_sensitivity")]
    pub sensitivity: u8,
    /// Empty hosts when the others can take their workloads, and switch them off.
    #[serde(default)]
    pub save_energy: bool,
    /// Hosts that always stay on.
    #[serde(default = "default_min_hosts")]
    pub min_hosts: u8,
}

fn default_sensitivity() -> u8 {
    3
}

fn default_min_hosts() -> u8 {
    3
}

impl Default for DrsSettings {
    fn default() -> Self {
        Self {
            mode: DrsMode::default(),
            sensitivity: default_sensitivity(),
            save_energy: false,
            min_hosts: default_min_hosts(),
        }
    }
}

impl DrsSettings {
    pub const KEY: &'static str = "cluster";

    pub fn validate(&self) -> CoreResult<()> {
        if !(1..=5).contains(&self.sensitivity) {
            return Err(invalid("the sensitivity must be between 1 and 5"));
        }
        if self.min_hosts == 0 {
            return Err(invalid("at least one host has to stay on"));
        }
        if self.save_energy && self.mode != DrsMode::Automatic {
            return Err(invalid("saving energy needs the automatic mode"));
        }
        Ok(())
    }

    /// Difference of the load of the hosts, from 0 to 1, that is left alone.
    pub(crate) fn tolerance(&self) -> f64 {
        match self.sensitivity {
            0 | 1 => 0.35,
            2 => 0.25,
            3 => 0.18,
            4 => 0.12,
            _ => 0.06,
        }
    }
}

impl Record for DrsSettings {
    const KIND: &'static str = "drs_settings";

    fn key(&self) -> String {
        Self::KEY.to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VAppMember {
    pub vmid: u32,
    /// Members with the same number start together, after those with lower ones.
    #[serde(default)]
    pub order: u16,
    /// Time to wait after this member has started before the next group does.
    #[serde(default)]
    pub start_delay_secs: u32,
}

/// Workloads that belong together, such as a database and the servers that use it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VApp {
    pub id: Uuid,
    pub project_id: String,
    pub name: String,
    pub members: Vec<VAppMember>,
}

impl VApp {
    pub fn validate(&self) -> CoreResult<()> {
        validate_project_id(&self.project_id)?;
        validate_label(&self.name)?;
        if self.members.is_empty() || self.members.len() > MAX_MEMBERS {
            return Err(invalid(format!("a vApp needs 1 to {MAX_MEMBERS} members")));
        }
        let mut seen = BTreeSet::new();
        for member in &self.members {
            validate_vmid(member.vmid)?;
            if !seen.insert(member.vmid) {
                return Err(invalid(format!("workload {} is listed twice", member.vmid)));
            }
            if member.start_delay_secs > MAX_DELAY_SECS {
                return Err(invalid(format!(
                    "delays can be {MAX_DELAY_SECS} seconds at most"
                )));
            }
        }
        Ok(())
    }

    /// Groups in the order in which they start, each with the time to wait after it. They stop in
    /// the opposite order.
    pub fn stages(&self) -> Vec<(Vec<u32>, u32)> {
        let mut stages: BTreeMap<u16, (Vec<u32>, u32)> = BTreeMap::new();
        for member in &self.members {
            let (vmids, delay) = stages.entry(member.order).or_default();
            vmids.push(member.vmid);
            *delay = (*delay).max(member.start_delay_secs);
        }
        stages.into_values().collect()
    }
}

impl Record for VApp {
    const KIND: &'static str = "vapp";

    fn key(&self) -> String {
        self.id.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn members_start_in_groups() -> CoreResult<()> {
        let member = |vmid, order, start_delay_secs| VAppMember {
            vmid,
            order,
            start_delay_secs,
        };
        let mut app = VApp {
            id: Uuid::nil(),
            project_id: "prod-core".to_owned(),
            name: "Web shop".to_owned(),
            members: vec![member(103, 9, 0), member(101, 1, 5), member(102, 1, 30)],
        };
        app.validate()?;
        assert_eq!(app.stages(), [(vec![101, 102], 30), (vec![103], 0)]);
        app.members.push(member(101, 3, 0));
        assert!(app.validate().is_err());
        app.members.clear();
        assert!(app.validate().is_err());
        Ok(())
    }

    #[test]
    fn controllers_cannot_smuggle_options() {
        let bmc = |address: &str, username: &str| Bmc {
            protocol: BmcProtocol::Ipmi,
            address: address.to_owned(),
            username: username.to_owned(),
            certificate_sha256: None,
        };
        assert!(bmc("192.0.2.4", "ADMIN").validate().is_ok());
        assert!(bmc("bmc-1.lan", "ADMIN").validate().is_ok());
        for (address, username) in [
            ("-H", "ADMIN"),
            ("192.0.2.4", "-P"),
            ("a/b", "x"),
            ("192.0.2.4", ""),
            ("192.0.2.4", "a:b"),
        ] {
            assert!(bmc(address, username).validate().is_err(), "{address}");
        }
        let wake = |mac: &str| WakeOnLan {
            mac: mac.to_owned(),
            broadcast: everyone(),
        };
        assert!(wake("52:54:00:12:34:56").mac_bytes().is_ok());
        assert!(wake("52:54:00:12:34").mac_bytes().is_err());
        assert!(wake("52:54:00:12:34:56:78").mac_bytes().is_err());
        assert!(wake("52:54:00:12:34:+6").mac_bytes().is_err());
    }

    #[test]
    fn settings_are_checked() {
        let drs = DrsSettings::default();
        assert!(drs.validate().is_ok());
        let saving = DrsSettings {
            save_energy: true,
            ..drs.clone()
        };
        assert!(saving.validate().is_err());
        assert!(
            DrsSettings {
                sensitivity: 6,
                ..drs
            }
            .validate()
            .is_err()
        );
        for name in ["", " a", "a\n", "<b>"] {
            assert!(validate_label(name).is_err(), "{name:?}");
        }
        assert!(validate_label("Küçük sunucu 1").is_ok());
    }
}
