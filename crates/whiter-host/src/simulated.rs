//! A host that only pretends, for `whiterd --dev` and tests.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use whiter_core::{CoreError, CoreResult};
use whiter_ha::{Bmc, WakeOnLan};

use crate::benchmark::NetworkBenchmark;
use crate::boot::{BootEnvironment, validate_boot_environment_name};
use crate::control::{HostControl, HostHealth, PowerAction, PowerState};
use crate::media::validate_disk_id;
use crate::profile::{Deviation, HostProfile};

struct Inner {
    environments: Vec<BootEnvironment>,
    /// What was asked of this host, in order.
    actions: Vec<String>,
    controller_power: PowerState,
    plugged_in: HashSet<String>,
    connected: HashMap<PathBuf, String>,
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
