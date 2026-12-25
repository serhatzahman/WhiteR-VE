//! Finds hosts for workloads. All functions look at one consistent picture of the cluster and
//! only suggest, so nothing here can go wrong halfway.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use whiter_core::{CoreError, CoreResult, WorkloadKind};

use crate::settings::{DrsSettings, PlacementRule, Priority, RuleKind};

/// Share of the memory of a host that is kept for the host itself.
const HOST_SHARE: f64 = 0.05;
const MIN_HOST_MEMORY_MIB: u64 = 512;
/// A host is only switched off if the rest stays below this load.
const SAVING_LIMIT: f64 = 0.70;
/// Above this load a further host is switched on.
const WAKE_LIMIT: f64 = 0.85;
/// One round never moves more than this.
const MAX_MOVES: usize = 4;

/// Storage pool of a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPool {
    pub name: String,
    pub available_bytes: u64,
    /// The other hosts see the same content.
    pub shared: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Host {
    pub name: String,
    pub cpus: u16,
    pub memory_mib: u64,
    /// Load of all CPUs from 0 to 100.
    pub cpu_pct: f32,
    /// Can be given workloads: online and neither in maintenance nor switched off.
    pub available: bool,
    pub runs_vms: bool,
    pub runs_containers: bool,
    pub cpu_signature: String,
    pub pools: Vec<HostPool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Guest {
    pub id: Uuid,
    pub vmid: u32,
    pub kind: WorkloadKind,
    pub host: String,
    pub running: bool,
    pub vcpus: u16,
    pub memory_mib: u64,
    /// In percent of one CPU.
    pub cpu_pct: f32,
    /// Bytes in each pool.
    pub pools: BTreeMap<String, u64>,
    /// Uses features that only hosts with the same CPU have.
    pub needs_same_cpu: bool,
    /// Why it can run nowhere else, such as a device of its host.
    pub stuck: Option<String>,
    /// Can move without anyone noticing.
    pub moves_live: bool,
    pub pinned: bool,
    pub priority: Priority,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveReason {
    Rule,
    Balance,
    Maintenance,
    SaveEnergy,
    Failure,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Move {
    pub workload: Uuid,
    pub vmid: u32,
    pub from: String,
    pub to: String,
    pub reason: MoveReason,
}

/// A workload no other host can take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stuck {
    pub vmid: u32,
    pub reason: String,
}

/// Load of a host from 0 to 1.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Load {
    pub cpu: f64,
    /// Memory promised to running workloads.
    pub memory: f64,
}

impl Load {
    /// The scarcer resource decides.
    fn pressure(self) -> f64 {
        self.cpu.max(self.memory)
    }
}

/// Picture of the cluster that moves can be tried out in.
#[derive(Debug, Clone)]
pub struct Placement {
    hosts: BTreeMap<String, Host>,
    guests: BTreeMap<u32, Guest>,
    rules: Vec<PlacementRule>,
}

impl Placement {
    pub fn new(hosts: Vec<Host>, guests: Vec<Guest>, rules: Vec<PlacementRule>) -> Self {
        let hosts = hosts.into_iter().map(|host| (host.name.clone(), host));
        let guests = guests.into_iter().map(|guest| (guest.vmid, guest));
        Self {
            hosts: hosts.collect(),
            guests: guests.collect(),
            rules,
        }
    }

    /// Leaves a host out that has turned out to be unusable.
    pub fn exclude(&mut self, host: &str) {
        self.hosts.remove(host);
    }

    pub fn guest(&self, vmid: u32) -> Option<&Guest> {
        self.guests.get(&vmid)
    }

    fn guests_on<'a>(&'a self, host: &'a str) -> impl Iterator<Item = &'a Guest> {
        self.guests.values().filter(move |guest| guest.host == host)
    }

    fn usable_memory(host: &Host) -> u64 {
        let reserve = (host.memory_mib as f64 * HOST_SHARE) as u64;
        host.memory_mib
            .saturating_sub(reserve.max(MIN_HOST_MEMORY_MIB))
    }

    fn promised_memory(&self, host: &str) -> u64 {
        self.guests_on(host)
            .filter(|guest| guest.running)
            .map(|guest| guest.memory_mib)
            .sum()
    }

    pub fn load(&self, name: &str) -> Load {
        let Some(host) = self.hosts.get(name) else {
            return Load::default();
        };
        let capacity = f64::from(host.cpus.max(1)) * 100.0;
        let guests: f64 = self
            .guests_on(name)
            .filter(|guest| guest.running)
            .map(|guest| f64::from(guest.cpu_pct))
            .sum();
        Load {
            cpu: guests / capacity,
            memory: self.promised_memory(name) as f64 / Self::usable_memory(host).max(1) as f64,
        }
    }

    /// Rules that would be broken with the workload on `host`.
    fn broken_rules(&self, vmid: u32, host: &str) -> usize {
        let is_there = |other: &u32| {
            let other = self.guests.get(other);
            other.is_some_and(|other| other.host == host)
        };
        let rules = self.rules.iter().filter(|rule| rule.vmids.contains(&vmid));
        rules
            .map(|rule| {
                let mut others = rule
                    .vmids
                    .iter()
                    .filter(|other| **other != vmid && self.guests.contains_key(other));
                match rule.kind {
                    RuleKind::Apart => usize::from(others.any(is_there)),
                    RuleKind::Together => usize::from(!others.all(is_there)),
                }
            })
            .sum()
    }

    /// Why `host` cannot take the workload, apart from rules.
    fn obstacle(&self, guest: &Guest, host: &Host) -> Option<&'static str> {
        let runs_kind = match guest.kind {
            WorkloadKind::KvmVm => host.runs_vms,
            WorkloadKind::LxcCt | WorkloadKind::OciCompose => host.runs_containers,
        };
        if !runs_kind {
            return Some("cannot run this kind of workload");
        }
        let same_cpu = self
            .hosts
            .get(&guest.host)
            .is_none_or(|current| current.cpu_signature == host.cpu_signature);
        // A workload that is not running starts with whatever CPU it finds.
        if guest.running && guest.moves_live && guest.needs_same_cpu && !same_cpu {
            return Some("has a different CPU");
        }
        for (name, bytes) in &guest.pools {
            let Some(pool) = host.pools.iter().find(|pool| pool.name == *name) else {
                return Some("does not have the storage pool");
            };
            if !pool.shared && pool.available_bytes < *bytes {
                return Some("does not have enough storage");
            }
        }
        let needed = if guest.running { guest.memory_mib } else { 0 };
        if self.promised_memory(&host.name) + needed > Self::usable_memory(host) {
            return Some("does not have enough memory");
        }
        None
    }

    /// Finds the best host other than `except` and the current one.
    fn best_host(&self, guest: &Guest, except: &BTreeSet<&str>) -> Result<String, String> {
        if let Some(reason) = &guest.stuck {
            return Err(reason.clone());
        }
        let mut obstacles = Vec::new();
        let candidates = self.hosts.values().filter(|host| {
            if !host.available || host.name == guest.host || except.contains(host.name.as_str()) {
                return false;
            }
            match self.obstacle(guest, host) {
                Some(obstacle) => {
                    obstacles.push(format!("{} {obstacle}", host.name));
                    false
                }
                None => true,
            }
        });
        let mut ranked: Vec<(usize, f64, &Host)> = candidates
            .map(|host| {
                let load = self.load_with(host, guest).pressure();
                (self.broken_rules(guest.vmid, &host.name), load, host)
            })
            .collect();
        ranked.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        match ranked.first() {
            Some((_, _, host)) => Ok(host.name.clone()),
            None if obstacles.is_empty() => Err("no other host is available".to_owned()),
            None => Err(obstacles.join(", ")),
        }
    }

    fn load_with(&self, host: &Host, guest: &Guest) -> Load {
        let load = self.load(&host.name);
        if !guest.running {
            return load;
        }
        let capacity = f64::from(host.cpus.max(1)) * 100.0;
        Load {
            cpu: load.cpu + f64::from(guest.cpu_pct) / capacity,
            memory: load.memory + guest.memory_mib as f64 / Self::usable_memory(host).max(1) as f64,
        }
    }

    fn apply(&mut self, vmid: u32, to: &str) {
        let Some(guest) = self.guests.get_mut(&vmid) else {
            return;
        };
        let from = std::mem::replace(&mut guest.host, to.to_owned());
        let needs = guest.pools.clone();
        for (host, takes) in [(from.as_str(), false), (to, true)] {
            let pools = self.hosts.get_mut(host).map(|host| &mut host.pools);
            for pool in pools.into_iter().flatten().filter(|pool| !pool.shared) {
                let bytes = needs.get(&pool.name).copied().unwrap_or(0);
                pool.available_bytes = if takes {
                    pool.available_bytes.saturating_sub(bytes)
                } else {
                    pool.available_bytes.saturating_add(bytes)
                };
            }
        }
    }

    fn move_to(&mut self, guest: &Guest, to: String, reason: MoveReason) -> Move {
        self.apply(guest.vmid, &to);
        Move {
            workload: guest.id,
            vmid: guest.vmid,
            from: guest.host.clone(),
            to,
            reason,
        }
    }

    /// Finds a host for a workload that does not exist yet or whose host has failed. The host in
    /// `guest` is not considered.
    pub fn place(&self, guest: &Guest) -> CoreResult<String> {
        self.best_host(guest, &BTreeSet::new()).map_err(|reason| {
            CoreError::Conflict(format!("no host can take this workload: {reason}"))
        })
    }

    /// Whether the workload can run on `to` with the CPU it has at the moment.
    pub fn has_right_cpu(&self, vmid: u32, to: &str) -> bool {
        let signature = |host: &str| self.hosts.get(host).map(|host| &host.cpu_signature);
        self.guests
            .get(&vmid)
            .is_none_or(|guest| !guest.needs_same_cpu || signature(&guest.host) == signature(to))
    }

    /// Checks a host someone has chosen. A workload that `restarts` does not depend on its CPU.
    pub fn check(&self, vmid: u32, to: &str, restarts: bool) -> CoreResult<()> {
        let missing = |what: String| CoreError::NotFound(format!("{what} not found"));
        let guest = self
            .guests
            .get(&vmid)
            .ok_or_else(|| missing(format!("workload {vmid}")))?;
        let host = self
            .hosts
            .get(to)
            .ok_or_else(|| missing("node".to_owned()))?;
        let problem = if guest.host == to {
            Some("already has this workload".to_owned())
        } else if !host.available {
            Some("does not take workloads at the moment".to_owned())
        } else {
            let mut guest = guest.clone();
            guest.needs_same_cpu &= !restarts;
            let obstacle = self.obstacle(&guest, host).map(str::to_owned);
            obstacle.or_else(|| {
                let broken = self.broken_rules(vmid, to) > self.broken_rules(vmid, &guest.host);
                broken.then(|| "would break a placement rule".to_owned())
            })
        };
        match (&guest.stuck, problem) {
            (Some(reason), _) => Err(CoreError::Conflict(reason.clone())),
            (None, Some(problem)) => Err(CoreError::Conflict(format!("node '{to}' {problem}"))),
            (None, None) => Ok(()),
        }
    }

    /// Moves everything away from `host`, the most demanding workloads first.
    pub fn evacuate(&mut self, host: &str, reason: MoveReason) -> (Vec<Move>, Vec<Stuck>) {
        let mut guests: Vec<Guest> = self.guests_on(host).cloned().collect();
        guests.sort_by_key(|guest| {
            let rank = (guest.running, guest.priority, guest.memory_mib);
            (std::cmp::Reverse(rank), guest.vmid)
        });
        let (mut moves, mut stuck) = (Vec::new(), Vec::new());
        for guest in guests {
            match self.best_host(&guest, &BTreeSet::new()) {
                Ok(to) => moves.push(self.move_to(&guest, to, reason)),
                Err(reason) => stuck.push(Stuck {
                    vmid: guest.vmid,
                    reason,
                }),
            }
        }
        (moves, stuck)
    }

    fn free_guests(&self) -> Vec<Guest> {
        let mut guests: Vec<Guest> = self
            .guests
            .values()
            .filter(|guest| {
                let host = self.hosts.get(&guest.host);
                guest.running
                    && guest.moves_live
                    && !guest.pinned
                    && guest.stuck.is_none()
                    && host.is_some_and(|host| host.available)
            })
            .cloned()
            .collect();
        guests.sort_by_key(|guest| (guest.priority, guest.vmid));
        guests
    }

    fn repair_rules(&mut self, moves: &mut Vec<Move>) {
        for guest in self.free_guests() {
            if moves.len() >= MAX_MOVES {
                return;
            }
            let broken = self.broken_rules(guest.vmid, &guest.host);
            if broken == 0 {
                continue;
            }
            if let Ok(to) = self.best_host(&guest, &BTreeSet::new())
                && self.broken_rules(guest.vmid, &to) < broken
            {
                moves.push(self.move_to(&guest, to, MoveReason::Rule));
            }
        }
    }

    /// Highest and lowest load of the hosts that take workloads.
    fn spread(&self) -> f64 {
        let hosts = self.hosts.values().filter(|host| host.available);
        let loads: Vec<f64> = hosts.map(|host| self.load(&host.name).pressure()).collect();
        let highest = loads.iter().copied().fold(0.0, f64::max);
        let lowest = loads.iter().copied().fold(f64::INFINITY, f64::min);
        if loads.len() < 2 {
            0.0
        } else {
            highest - lowest
        }
    }

    /// Moves that repair broken rules and even out the load, at most a few at a time.
    pub fn balance(&mut self, settings: &DrsSettings) -> Vec<Move> {
        let mut moves = Vec::new();
        self.repair_rules(&mut moves);
        while moves.len() < MAX_MOVES && self.spread() > settings.tolerance() {
            let before = self.spread();
            let moved: BTreeSet<u32> = moves.iter().map(|done| done.vmid).collect();
            let mut best: Option<(f64, Guest, String)> = None;
            for guest in self.free_guests() {
                if moved.contains(&guest.vmid) {
                    continue;
                }
                for host in self.hosts.values() {
                    if !host.available
                        || host.name == guest.host
                        || self.obstacle(&guest, host).is_some()
                        || self.broken_rules(guest.vmid, &host.name)
                            > self.broken_rules(guest.vmid, &guest.host)
                    {
                        continue;
                    }
                    let mut trial = self.clone();
                    trial.apply(guest.vmid, &host.name);
                    let after = trial.spread();
                    if best.as_ref().is_none_or(|(least, _, _)| after < *least) {
                        best = Some((after, guest.clone(), host.name.clone()));
                    }
                }
            }
            // Moving costs something, so it has to be worth it.
            let Some((_, guest, to)) = best.filter(|(after, _, _)| before - after > 0.05) else {
                break;
            };
            moves.push(self.move_to(&guest, to, MoveReason::Balance));
        }
        moves
    }

    /// Finds a host that can be emptied and switched off, with the moves for that. The others must
    /// be able to cope, even if one more of them fails.
    pub fn host_to_switch_off(
        &self,
        settings: &DrsSettings,
        can_be_switched_off: impl Fn(&str) -> bool,
    ) -> Option<(String, Vec<Move>)> {
        let available: Vec<&Host> = self.hosts.values().filter(|host| host.available).collect();
        if available.len() <= usize::from(settings.min_hosts) {
            return None;
        }
        let mut candidates: Vec<&Host> = available
            .into_iter()
            .filter(|host| can_be_switched_off(&host.name))
            .collect();
        candidates.sort_by(|a, b| {
            let load = |host: &Host| self.load(&host.name).pressure();
            load(a).total_cmp(&load(b))
        });
        candidates.into_iter().find_map(|host| {
            // Pinned and stopped workloads stay where they are, so their host does, too.
            let mut guests = self.guests_on(&host.name);
            if guests.any(|guest| guest.pinned || (guest.running && !guest.moves_live)) {
                return None;
            }
            let mut trial = self.clone();
            let (moves, stuck) = trial.evacuate(&host.name, MoveReason::SaveEnergy);
            trial.hosts.remove(&host.name);
            let is_broken = |step: &Move| trial.broken_rules(step.vmid, &step.to) > 0;
            if !stuck.is_empty() || moves.iter().any(is_broken) || trial.is_tight(SAVING_LIMIT) {
                return None;
            }
            Some((host.name.clone(), moves))
        })
    }

    /// Whether another host should be switched on.
    pub fn needs_more_hosts(&self, settings: &DrsSettings) -> bool {
        let available = self.hosts.values().filter(|host| host.available).count();
        available < usize::from(settings.min_hosts) || self.is_tight(WAKE_LIMIT)
    }

    /// Whether the load would exceed `limit` on average without the largest host.
    fn is_tight(&self, limit: f64) -> bool {
        let hosts: Vec<&Host> = self.hosts.values().filter(|host| host.available).collect();
        let largest = hosts.iter().map(|host| Self::usable_memory(host)).max();
        let largest_cpus = hosts.iter().map(|host| host.cpus).max();
        let memory: u64 = hosts.iter().map(|host| Self::usable_memory(host)).sum();
        let cpus: u32 = hosts.iter().map(|host| u32::from(host.cpus)).sum();
        let memory = memory.saturating_sub(largest.unwrap_or(0)) as f64;
        let cpus = f64::from(cpus.saturating_sub(u32::from(largest_cpus.unwrap_or(0))));
        let promised: u64 = hosts
            .iter()
            .map(|host| self.promised_memory(&host.name))
            .sum();
        let used: f64 = hosts
            .iter()
            .map(|host| self.load(&host.name).cpu * f64::from(host.cpus))
            .sum();
        promised as f64 > memory * limit || used > cpus * limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(name: &str) -> Host {
        Host {
            name: name.to_owned(),
            cpus: 8,
            memory_mib: 16_384,
            cpu_pct: 0.0,
            available: true,
            runs_vms: true,
            runs_containers: true,
            cpu_signature: "a".to_owned(),
            pools: vec![HostPool {
                name: "local".to_owned(),
                available_bytes: 100 << 30,
                shared: false,
            }],
        }
    }

    fn guest(vmid: u32, host: &str, memory_mib: u64) -> Guest {
        Guest {
            id: Uuid::from_u128(u128::from(vmid)),
            vmid,
            kind: WorkloadKind::KvmVm,
            host: host.to_owned(),
            running: true,
            vcpus: 2,
            memory_mib,
            cpu_pct: 20.0,
            pools: [("local".to_owned(), 10 << 30)].into(),
            needs_same_cpu: true,
            stuck: None,
            moves_live: true,
            pinned: false,
            priority: Priority::Normal,
        }
    }

    fn rule(kind: RuleKind, vmids: &[u32]) -> PlacementRule {
        PlacementRule {
            id: Uuid::nil(),
            name: "rule".to_owned(),
            kind,
            vmids: vmids.iter().copied().collect(),
        }
    }

    fn targets(moves: &[Move]) -> Vec<(u32, &str)> {
        moves.iter().map(|m| (m.vmid, m.to.as_str())).collect()
    }

    #[test]
    fn hosts_are_emptied_onto_those_that_fit() {
        let mut other_cpu = host("c");
        other_cpu.cpu_signature = "b".to_owned();
        let mut down = host("d");
        down.available = false;
        let mut passthrough = guest(3, "a", 512);
        passthrough.stuck = Some("uses a device of its host".to_owned());
        let mut stopped = guest(4, "a", 64_000);
        stopped.running = false;
        stopped.pools = [("local".to_owned(), 200 << 30)].into();
        let guests = vec![
            guest(1, "a", 8192),
            guest(2, "a", 8192),
            passthrough,
            stopped,
        ];
        let mut placement =
            Placement::new(vec![host("a"), host("b"), other_cpu, down], guests, vec![]);
        let (moves, stuck) = placement.evacuate("a", MoveReason::Maintenance);
        // The second one does not fit next to the first, and `c` has a different CPU.
        assert_eq!(targets(&moves), [(1, "b")]);
        let vmids: Vec<u32> = stuck.iter().map(|stuck| stuck.vmid).collect();
        assert_eq!(vmids, [2, 3, 4]);
        assert!(stuck.iter().any(|s| s.reason.contains("enough memory")));
        assert!(stuck.iter().any(|s| s.reason.contains("different CPU")));
        assert!(stuck.iter().any(|s| s.reason.contains("enough storage")));
    }

    #[test]
    fn rules_decide_before_load() -> CoreResult<()> {
        let hosts = || vec![host("a"), host("b"), host("c")];
        let guests = || vec![guest(1, "a", 1024), guest(2, "b", 4096)];
        let newcomer = guest(3, "", 1024);
        let place = |rules| {
            let mut all = guests();
            all.push(newcomer.clone());
            Placement::new(hosts(), all, rules).place(&newcomer)
        };
        assert_eq!(place(vec![])?, "c");
        assert_eq!(place(vec![rule(RuleKind::Together, &[2, 3])])?, "b");
        assert_eq!(place(vec![rule(RuleKind::Apart, &[1, 3])])?, "c");

        let rules = vec![rule(RuleKind::Apart, &[1, 2])];
        let placement = Placement::new(hosts(), guests(), rules);
        assert!(placement.check(1, "b", false).is_err());
        assert!(placement.check(1, "c", false).is_ok());
        assert!(placement.check(1, "a", false).is_err());
        assert!(placement.check(1, "x", false).is_err());
        Ok(())
    }

    #[test]
    fn load_is_evened_out_and_then_left_alone() {
        let guests = (1..=6).map(|vmid| guest(vmid, "a", 2048)).collect();
        let mut placement = Placement::new(vec![host("a"), host("b"), host("c")], guests, vec![]);
        let settings = DrsSettings::default();
        let moves = placement.balance(&settings);
        assert_eq!(moves.len(), 4);
        for name in ["a", "b", "c"] {
            assert_eq!(placement.guests_on(name).count(), 2, "{name}");
        }
        assert!(placement.balance(&settings).is_empty());
    }

    #[test]
    fn broken_rules_are_repaired_without_swinging_back() {
        let guests = vec![
            guest(1, "a", 1024),
            guest(2, "a", 1024),
            guest(3, "b", 1024),
        ];
        let rules = vec![rule(RuleKind::Apart, &[1, 2])];
        let mut placement = Placement::new(vec![host("a"), host("b")], guests, rules);
        let moves = placement.balance(&DrsSettings::default());
        assert_eq!(moves.len(), 1);
        assert!(moves.iter().all(|m| m.reason == MoveReason::Rule));
        assert!(placement.balance(&DrsSettings::default()).is_empty());

        let mut pinned = guest(1, "a", 8000);
        pinned.pinned = true;
        let mut placement = Placement::new(vec![host("a"), host("b")], vec![pinned], vec![]);
        assert!(placement.balance(&DrsSettings::default()).is_empty());
    }

    #[test]
    fn energy_is_saved_only_with_enough_reserve() {
        let settings = DrsSettings {
            min_hosts: 2,
            ..DrsSettings::default()
        };
        let hosts = || vec![host("a"), host("b"), host("c"), host("d")];
        let placement = Placement::new(hosts(), vec![guest(1, "c", 1024)], vec![]);
        let found = placement.host_to_switch_off(&settings, |name| name != "a");
        assert_eq!(found, Some(("b".to_owned(), Vec::new())));
        let only_c = placement.host_to_switch_off(&settings, |name| name == "c");
        assert_eq!(
            only_c.map(|(host, moves)| (host, moves.len())),
            Some(("c".to_owned(), 1))
        );
        assert!(!placement.needs_more_hosts(&settings));

        let busy: Vec<Guest> = (1..=4)
            .zip(["a", "b", "c", "d"])
            .map(|(vmid, host)| guest(vmid, host, 9000))
            .collect();
        let placement = Placement::new(hosts(), busy.clone(), vec![]);
        assert_eq!(placement.host_to_switch_off(&settings, |_| true), None);
        let two = vec![host("a"), host("b")];
        let placement = Placement::new(two, busy, vec![]);
        assert!(placement.needs_more_hosts(&settings));
    }
}
