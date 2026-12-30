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
use crate::control::{HostControl, HostHealth, PowerAction, PowerState};
use crate::media::validate_disk_id;
use crate::pools::SpareDisk;
use crate::profile::{Deviation, HostProfile};
use crate::update::Installation;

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
        }))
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
        self.inner().pooled.insert(found.id);
        self.note(format!("create_disk_pool {name} {disk}"));
        Ok(format!("zfs:{name}/disks"))
    }

    async fn restart_service(&self) -> CoreResult<()> {
        self.note("restart_service".to_owned());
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
