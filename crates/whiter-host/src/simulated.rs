//! A host that only pretends, for `whiterd --dev` and tests.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use whiter_core::{CoreError, CoreResult, Share, UpsSource, UpsStatus, validate_folder};
use whiter_ha::{Bmc, WakeOnLan};

use crate::benchmark::NetworkBenchmark;
use crate::boot::{BootEnvironment, validate_boot_environment_name};
use crate::care::{DiskPool, PoolDisk, PoolGroup, PoolScan, ScanKind};
use crate::control::{HostControl, HostHealth, PowerAction, PowerState};
use crate::media::validate_disk_id;
use crate::netstore::{
    Iscsi, IscsiSession, IscsiTarget, NetworkFolder, NewFolder, validate_chap, validate_portal,
    validate_target,
};
use crate::pools::SpareDisk;
use crate::profile::{Deviation, HostProfile};
use crate::support::SupportFile;
use crate::sysupdate::{PendingPackage, SystemUpdates};
use crate::update::Installation;
use crate::uplink::{BondMode, NetworkCard, Uplink, choose as choose_cards};

struct Inner {
    environments: Vec<BootEnvironment>,
    /// What was asked of this host, in order.
    actions: Vec<String>,
    controller_power: PowerState,
    plugged_in: HashSet<String>,
    connected: HashMap<PathBuf, String>,
    ups: Option<UpsStatus>,
    /// Disks that have become storage pools.
    pooled: HashSet<String>,
    pools: Vec<DiskPool>,
    uplink: Uplink,
    folders: Vec<NetworkFolder>,
    sessions: Vec<IscsiSession>,
}

pub struct SimulatedHost(Mutex<Inner>);

impl Default for SimulatedHost {
    fn default() -> Self {
        let first = BootEnvironment {
            name: "initial".to_owned(),
            created: 0,
            used_bytes: 0,
            running: true,
            default: true,
            next: false,
        };
        Self(Mutex::new(Inner {
            environments: vec![first],
            actions: Vec::new(),
            controller_power: PowerState::On,
            plugged_in: HashSet::new(),
            connected: HashMap::new(),
            ups: None,
            pooled: HashSet::new(),
            pools: vec![system_pool()],
            uplink: two_cards(),
            folders: Vec::new(),
            sessions: Vec::new(),
        }))
    }
}

/// A host with two network cards, of which the first connects the bridge.
fn two_cards() -> Uplink {
    let card = |number: u8| NetworkCard {
        name: format!("enp{number}s0"),
        mac: format!("52:54:00:00:00:0{number}"),
        speed_mbps: Some(1000),
        connected: true,
        uplink: number == 1,
    };
    Uplink {
        cards: vec![card(1), card(2)],
        mode: None,
    }
}

impl SimulatedHost {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn note(&self, action: String) {
        self.inner().actions.push(action);
    }

    /// Connects a battery, or changes how it is.
    pub fn set_ups(&self, status: UpsStatus) {
        self.inner().ups = Some(status);
    }

    /// Plugs in a disk with a file system that has the given id.
    pub fn plug_in(&self, id: &str) {
        self.inner().plugged_in.insert(id.to_owned());
    }

    /// What was asked of this host since the last call.
    pub fn take_actions(&self) -> Vec<String> {
        std::mem::take(&mut self.inner().actions)
    }
}

fn pool_disk(device: &str, model: &str, gib: u64) -> PoolDisk {
    PoolDisk {
        device: device.to_owned(),
        state: "ONLINE".to_owned(),
        read_errors: 0,
        write_errors: 0,
        checksum_errors: 0,
        note: String::new(),
        model: model.to_owned(),
        size_bytes: gib << 30,
    }
}

fn single_pool(name: &str, disk: PoolDisk, system: bool) -> DiskPool {
    DiskPool {
        name: name.to_owned(),
        state: "ONLINE".to_owned(),
        problem: String::new(),
        size_bytes: disk.size_bytes,
        used_bytes: disk.size_bytes / 8,
        groups: vec![PoolGroup {
            name: disk.device.clone(),
            layout: "disk".to_owned(),
            role: "data".to_owned(),
            state: "ONLINE".to_owned(),
            disks: vec![disk],
        }],
        scan: Some(PoolScan {
            kind: ScanKind::Scrub,
            running: false,
            percent: None,
            errors: Some(0),
            finished: Some(1_798_000_000),
        }),
        data_errors: false,
        system,
        monthly_check: true,
    }
}

/// The pool that a simulated host starts from: one disk, as after an installation on one.
fn system_pool() -> DiskPool {
    let disk = pool_disk(
        "/dev/disk/by-id/simulated-sda-part2",
        "Simulated NVMe",
        1000,
    );
    single_pool("rpool", disk, true)
}

fn no_pool(name: &str) -> CoreError {
    CoreError::NotFound(format!("this host has no ZFS pool called '{name}'"))
}

fn missing(name: &str) -> CoreError {
    CoreError::NotFound(format!("there is no boot environment '{name}'"))
}

#[async_trait]
impl HostControl for SimulatedHost {
    async fn health(&self) -> CoreResult<HostHealth> {
        Ok(HostHealth::default())
    }

    async fn shut_down(&self) -> CoreResult<()> {
        self.note("shut_down".to_owned());
        Ok(())
    }

    async fn reboot(&self) -> CoreResult<()> {
        self.note("reboot".to_owned());
        Ok(())
    }

    async fn wake(&self, target: &WakeOnLan) -> CoreResult<()> {
        target.mac_bytes()?;
        self.note(format!("wake {}", target.mac));
        Ok(())
    }

    async fn controller_state(&self, _bmc: &Bmc, _password: &str) -> CoreResult<PowerState> {
        Ok(self.inner().controller_power)
    }

    async fn control_power(
        &self,
        bmc: &Bmc,
        _password: &str,
        action: PowerAction,
    ) -> CoreResult<()> {
        let mut inner = self.inner();
        inner.actions.push(format!("{action:?} {}", bmc.address));
        inner.controller_power = match action {
            PowerAction::On => PowerState::On,
            PowerAction::Off | PowerAction::ForceOff => PowerState::Off,
        };
        Ok(())
    }

    async fn boot_environments(&self) -> CoreResult<Vec<BootEnvironment>> {
        Ok(self.inner().environments.clone())
    }

    async fn create_boot_environment(&self, name: &str, _update: bool) -> CoreResult<()> {
        validate_boot_environment_name(name)?;
        let mut inner = self.inner();
        if inner.environments.iter().any(|known| known.name == name) {
            return Err(CoreError::Conflict(format!("'{name}' already exists")));
        }
        inner.environments.push(BootEnvironment {
            name: name.to_owned(),
            created: 0,
            used_bytes: 0,
            running: false,
            default: false,
            next: false,
        });
        Ok(())
    }

    async fn try_boot_environment(&self, name: &str) -> CoreResult<()> {
        let mut inner = self.inner();
        if !inner.environments.iter().any(|known| known.name == name) {
            return Err(missing(name));
        }
        for known in &mut inner.environments {
            known.next = known.name == name;
        }
        Ok(())
    }

    async fn keep_boot_environment(&self) -> CoreResult<()> {
        for known in &mut self.inner().environments {
            known.default = known.running;
        }
        Ok(())
    }

    async fn delete_boot_environment(&self, name: &str) -> CoreResult<()> {
        let mut inner = self.inner();
        let position = inner
            .environments
            .iter()
            .position(|known| known.name == name)
            .ok_or_else(|| missing(name))?;
        let is_needed = inner
            .environments
            .get(position)
            .is_some_and(|known| known.running || known.default);
        if is_needed {
            return Err(CoreError::Conflict(format!("'{name}' is in use")));
        }
        inner.environments.remove(position);
        Ok(())
    }

    async fn refresh_boot_environment(&self) -> CoreResult<()> {
        self.note("refresh_boot_environment".to_owned());
        Ok(())
    }

    async fn check_profile(&self, profile: &HostProfile) -> CoreResult<Vec<Deviation>> {
        profile.validate()?;
        Ok(Vec::new())
    }

    async fn apply_profile(&self, profile: &HostProfile) -> CoreResult<Vec<Deviation>> {
        self.note(format!("apply {}", profile.name));
        self.check_profile(profile).await
    }

    async fn is_disk_connected(&self, path: &Path) -> CoreResult<bool> {
        Ok(self.inner().connected.contains_key(path))
    }

    async fn connect_disk(&self, id: &str, path: &Path) -> CoreResult<()> {
        validate_disk_id(id)?;
        let mut inner = self.inner();
        if !inner.plugged_in.contains(id) {
            return Err(CoreError::Unavailable("the disk is not there".to_owned()));
        }
        inner.connected.insert(path.to_owned(), id.to_owned());
        Ok(())
    }

    async fn eject_disk(&self, path: &Path) -> CoreResult<()> {
        self.inner().connected.remove(path);
        Ok(())
    }

    async fn spare_disks(&self) -> CoreResult<Vec<SpareDisk>> {
        let disk = |id: &str, model: &str, gib: u64, rotational, content: &str| SpareDisk {
            id: format!("/dev/disk/by-id/{id}"),
            name: id.rsplit('-').next().unwrap_or(id).to_owned(),
            model: model.to_owned(),
            size_bytes: gib << 30,
            rotational,
            content: content.to_owned(),
        };
        let used = self.inner().pooled.clone();
        let has_session = !self.inner().sessions.is_empty();
        let mut spare = vec![
            disk("simulated-sdb", "Simulated SSD", 500, false, ""),
            disk(
                "simulated-sdc",
                "Simulated HDD",
                2000,
                true,
                "2 partitions (ntfs, vfat)",
            ),
        ];
        if has_session {
            // What a server offers over iSCSI looks like a disk of the host.
            spare.push(disk(
                "simulated-sdd",
                "Simulated iSCSI disk",
                1000,
                false,
                "",
            ));
        }
        spare.retain(|disk| !used.contains(&disk.id));
        Ok(spare)
    }

    async fn create_disk_pool(&self, name: &str, disk: &str, erase: bool) -> CoreResult<String> {
        let spare = self.spare_disks().await?;
        let found = spare.into_iter().find(|spare| spare.id == disk);
        let found = found.ok_or_else(|| {
            CoreError::Validation(format!("{disk} is not a disk that is free on this host"))
        })?;
        if !found.content.is_empty() && !erase {
            return Err(CoreError::Conflict(format!(
                "the disk is not empty ({}), and making a pool erases it",
                found.content
            )));
        }
        let member = pool_disk(&found.id, &found.model, found.size_bytes >> 30);
        let mut inner = self.inner();
        inner.pooled.insert(found.id);
        inner.pools.push(single_pool(name, member, false));
        drop(inner);
        self.note(format!("create_disk_pool {name} {disk}"));
        Ok(format!("zfs:{name}/disks"))
    }

    async fn disk_pools(&self) -> CoreResult<Vec<DiskPool>> {
        Ok(self.inner().pools.clone())
    }

    async fn support_files(&self) -> CoreResult<Vec<SupportFile>> {
        Ok(vec![SupportFile {
            name: "logs/whiterd.txt".to_owned(),
            text: "a simulated host has no logs\n".to_owned(),
        }])
    }

    async fn uplink(&self) -> CoreResult<Uplink> {
        Ok(self.inner().uplink.clone())
    }

    async fn set_uplink(&self, cards: &[String], mode: BondMode) -> CoreResult<()> {
        let mut inner = self.inner();
        let macs = choose_cards(&inner.uplink.cards, cards)?;
        for card in &mut inner.uplink.cards {
            card.uplink = macs.contains(&card.mac);
        }
        inner.uplink.mode = (macs.len() > 1).then_some(mode);
        inner
            .actions
            .push(format!("set_uplink {}", cards.join(" ")));
        Ok(())
    }

    async fn attach_pool_disk(
        &self,
        pool: &str,
        beside: Option<&str>,
        disk: &str,
        erase: bool,
    ) -> CoreResult<()> {
        let spare = self.spare_disks().await?;
        let found = spare.into_iter().find(|spare| spare.id == disk);
        let found = found.ok_or_else(|| {
            CoreError::Validation(format!("{disk} is not a disk that is free on this host"))
        })?;
        if !found.content.is_empty() && !erase {
            return Err(CoreError::Conflict(format!(
                "the disk is not empty ({}), and using it erases it",
                found.content
            )));
        }
        let mut inner = self.inner();
        let known = inner.pools.iter_mut().find(|known| known.name == pool);
        let known = known.ok_or_else(|| no_pool(pool))?;
        let group = match beside {
            Some(device) => known
                .groups
                .iter_mut()
                .find(|group| group.disks.iter().any(|disk| disk.device == device)),
            None => known.groups.first_mut(),
        };
        let group = group.ok_or_else(|| no_pool(pool))?;
        group
            .disks
            .push(pool_disk(&found.id, &found.model, found.size_bytes >> 30));
        if group.layout == "disk" {
            group.layout = "mirror".to_owned();
            group.name = "mirror-0".to_owned();
        }
        inner.pooled.insert(found.id);
        drop(inner);
        self.note(format!("attach_pool_disk {pool} {disk}"));
        Ok(())
    }

    async fn detach_pool_disk(&self, pool: &str, device: &str) -> CoreResult<()> {
        let mut inner = self.inner();
        let known = inner.pools.iter_mut().find(|known| known.name == pool);
        let known = known.ok_or_else(|| no_pool(pool))?;
        let group = known
            .groups
            .iter_mut()
            .find(|group| group.disks.iter().any(|disk| disk.device == device));
        let group = group.filter(|group| group.disks.len() > 1).ok_or_else(|| {
            CoreError::Conflict(format!(
                "{device} cannot be taken out: only a mirror can lose a disk"
            ))
        })?;
        group.disks.retain(|disk| disk.device != device);
        if let [only] = group.disks.as_slice() {
            group.layout = "disk".to_owned();
            group.name = only.device.clone();
        }
        inner.pooled.remove(device);
        drop(inner);
        self.note(format!("detach_pool_disk {pool} {device}"));
        Ok(())
    }

    async fn replace_pool_disk(
        &self,
        pool: &str,
        device: &str,
        disk: &str,
        erase: bool,
    ) -> CoreResult<()> {
        self.attach_pool_disk(pool, Some(device), disk, erase)
            .await?;
        self.detach_pool_disk(pool, device).await?;
        self.note(format!("replace_pool_disk {pool} {device} {disk}"));
        Ok(())
    }

    async fn scrub_pool(&self, pool: &str, stop: bool) -> CoreResult<()> {
        let mut inner = self.inner();
        let known = inner.pools.iter_mut().find(|known| known.name == pool);
        let known = known.ok_or_else(|| no_pool(pool))?;
        known.scan = Some(PoolScan {
            kind: ScanKind::Scrub,
            running: !stop,
            percent: (!stop).then_some(12.5),
            errors: None,
            finished: None,
        });
        drop(inner);
        self.note(format!(
            "scrub_pool {pool} {}",
            if stop { "stop" } else { "start" }
        ));
        Ok(())
    }

    async fn check_pool_monthly(&self, pool: &str, on: bool) -> CoreResult<()> {
        let mut inner = self.inner();
        let known = inner.pools.iter_mut().find(|known| known.name == pool);
        known.ok_or_else(|| no_pool(pool))?.monthly_check = on;
        drop(inner);
        self.note(format!("check_pool_monthly {pool} {on}"));
        Ok(())
    }

    async fn restart_service(&self) -> CoreResult<()> {
        self.note("restart_service".to_owned());
        Ok(())
    }

    async fn network_folders(&self) -> CoreResult<Vec<NetworkFolder>> {
        Ok(self.inner().folders.clone())
    }

    async fn add_network_folder(&self, folder: NewFolder) -> CoreResult<NetworkFolder> {
        folder.validate()?;
        let source = folder.source;
        let mut inner = self.inner();
        if inner
            .folders
            .iter()
            .any(|one| one.source.name == source.name)
        {
            return Err(CoreError::Conflict(format!(
                "there is a folder called '{}' already",
                source.name
            )));
        }
        // A server with this name is away.
        if source.server == "gone.example" {
            return Err(CoreError::Unavailable(format!(
                "{} could not be mounted: the server does not answer",
                source.server
            )));
        }
        let folder = NetworkFolder {
            directory: source.directory(),
            source,
            connected: true,
            total_bytes: 4000 << 30,
            free_bytes: 2500 << 30,
        };
        inner.folders.push(folder.clone());
        drop(inner);
        self.note(format!("add_network_folder {}", folder.source.name));
        Ok(folder)
    }

    async fn remove_network_folder(&self, name: &str) -> CoreResult<()> {
        let mut inner = self.inner();
        let before = inner.folders.len();
        inner.folders.retain(|one| one.source.name != name);
        if inner.folders.len() == before {
            return Err(CoreError::NotFound(format!(
                "there is no folder called '{name}'"
            )));
        }
        drop(inner);
        self.note(format!("remove_network_folder {name}"));
        Ok(())
    }

    async fn iscsi(&self) -> CoreResult<Iscsi> {
        Ok(Iscsi {
            initiator: "iqn.1993-08.org.debian:01:simulated".to_owned(),
            sessions: self.inner().sessions.clone(),
        })
    }

    async fn discover_iscsi(&self, portal: &str) -> CoreResult<Vec<IscsiTarget>> {
        validate_portal(portal)?;
        let target = |name: &str| IscsiTarget {
            target: format!("iqn.2004-04.com.example:{name}"),
            portal: portal.to_owned(),
        };
        Ok(vec![target("disks"), target("archive")])
    }

    async fn log_in_iscsi(
        &self,
        target: &IscsiTarget,
        account: Option<(&str, &str)>,
    ) -> CoreResult<IscsiSession> {
        validate_portal(&target.portal)?;
        validate_target(&target.target)?;
        if let Some((username, password)) = account {
            validate_chap(username, password)?;
        }
        // The second target asks for an account.
        if target.target.ends_with(":archive") && account.is_none() {
            return Err(CoreError::Unavailable(
                "the server did not let this host in: it asks for an account".to_owned(),
            ));
        }
        let mut inner = self.inner();
        if inner.sessions.iter().any(|one| one.target == *target) {
            return Err(CoreError::Conflict(
                "this host is logged in to that target already".to_owned(),
            ));
        }
        let disk = format!(
            "/dev/disk/by-path/ip-{}-iscsi-{}-lun-0",
            target.portal, target.target
        );
        let session = IscsiSession {
            target: target.clone(),
            disks: vec![disk],
        };
        inner.sessions.push(session.clone());
        drop(inner);
        self.note(format!("log_in_iscsi {}", target.target));
        Ok(session)
    }

    async fn log_out_iscsi(&self, target: &IscsiTarget) -> CoreResult<()> {
        let mut inner = self.inner();
        let before = inner.sessions.len();
        inner.sessions.retain(|one| one.target != *target);
        if inner.sessions.len() == before {
            return Err(CoreError::NotFound(
                "this host is not logged in to that target".to_owned(),
            ));
        }
        drop(inner);
        self.note(format!("log_out_iscsi {}", target.target));
        Ok(())
    }

    async fn folders(&self, path: Option<&Path>) -> CoreResult<Vec<PathBuf>> {
        let names: &[&str] = match path.map(Path::to_str) {
            None => &["/mnt", "/srv"],
            Some(Some("/mnt")) => &["/mnt/films", "/mnt/music"],
            Some(_) => &[],
        };
        Ok(names.iter().map(PathBuf::from).collect())
    }

    async fn shared_folder(
        &self,
        share: &str,
        path: Option<&Path>,
        open: bool,
    ) -> CoreResult<PathBuf> {
        let Some(path) = path else {
            return Ok(PathBuf::from(format!("/srv/whiter/{share}")));
        };
        validate_folder(path)?;
        if !path.starts_with("/mnt") {
            return Err(CoreError::Validation(
                "folders have to be below /mnt".to_owned(),
            ));
        }
        if open {
            self.note(format!("open {}", path.display()));
        }
        Ok(path.to_owned())
    }

    async fn serve_shares(&self, shares: &[Share]) -> CoreResult<()> {
        let shares = shares.iter().filter(|share| !share.accounts.is_empty());
        let names: Vec<String> = shares
            .map(|share| format!("{} to {}", share.name, share.accounts.join(" ")))
            .collect();
        self.note(format!("serve {}", names.join(", ")));
        Ok(())
    }

    async fn set_share_account(
        &self,
        name: &str,
        _password: &str,
        all: &[String],
    ) -> CoreResult<()> {
        self.note(format!("account {name} of {}", all.join(" ")));
        Ok(())
    }

    async fn delete_share_account(&self, name: &str, _left: &[String]) -> CoreResult<()> {
        self.note(format!("delete account {name}"));
        Ok(())
    }

    async fn is_packaged(&self) -> bool {
        true
    }

    async fn install_package(&self, package: &Path) -> CoreResult<()> {
        let content = std::fs::read_to_string(package);
        let content = content.map_err(|err| CoreError::Storage(err.to_string()))?;
        self.note(format!("install {content}"));
        Ok(())
    }

    async fn installation(&self) -> CoreResult<Installation> {
        Ok(Installation::Idle)
    }

    async fn system_updates(&self) -> CoreResult<SystemUpdates> {
        let package = |name: &str, security| PendingPackage {
            name: name.to_owned(),
            version: "3.5.4-1~deb13u1".to_owned(),
            security,
        };
        Ok(SystemUpdates {
            pending: 3,
            security: 1,
            packages: vec![
                package("openssl", true),
                package("base-files", false),
                package("tzdata", false),
            ],
            lists_from: Some(1_798_700_000),
        })
    }

    async fn refresh_system_updates(&self) -> CoreResult<()> {
        self.note("refresh_system_updates".to_owned());
        Ok(())
    }

    async fn ups_status(&self, _source: &UpsSource) -> CoreResult<UpsStatus> {
        let missing = || CoreError::Unavailable("the UPS does not answer".to_owned());
        self.inner().ups.clone().ok_or_else(missing)
    }

    async fn cut_ups_outlets(&self, _source: &UpsSource) -> CoreResult<()> {
        self.note("cut outlets".to_owned());
        Ok(())
    }

    async fn forget_ups(&self) -> CoreResult<()> {
        self.note("forget the UPS".to_owned());
        Ok(())
    }

    async fn await_network_test(&self, _address: IpAddr) -> CoreResult<u16> {
        Ok(5201)
    }

    async fn measure_network(&self, target: SocketAddr) -> CoreResult<NetworkBenchmark> {
        self.note(format!("measure {target}"));
        Ok(NetworkBenchmark {
            sent_mbit_per_sec: 9400.0,
            received_mbit_per_sec: 9300.0,
            retransmissions: 0,
            round_trip_ms: 0.1,
        })
    }
}
