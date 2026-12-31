//! Everything the daemon asks of physical hosts.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use whiter_core::{
    ClusterNode, CoreError, CoreResult, HostOsAdapter, Share, Traffic, UpsSource, UpsStatus,
};
use whiter_ha::{Bmc, WakeOnLan};

use crate::benchmark::{self, NetworkBenchmark};
use crate::boot::{BootEnvironment, BootEnvironments};
use crate::care::{self, DiskPool};
use crate::command::run;
use crate::media;
#[cfg(unix)]
use crate::netstore;
use crate::netstore::{Iscsi, IscsiSession, IscsiTarget, NetworkFolder, NewFolder};
use crate::pools::{self, SpareDisk};
use crate::power;
use crate::profile::{self, Deviation, HostProfile};
use crate::sensors::{self, DiskHealth, PowerMeter, Temperature};
use crate::support::{self, SupportFile};
use crate::sysupdate::{self, SystemUpdates};
use crate::update::{self, Installation};
use crate::uplink::{self, BondMode, Uplink};
use crate::ups;

const QUICK: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerState {
    On,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerAction {
    On,
    /// Asks the operating system to shut down.
    Off,
    /// Cuts the power.
    ForceOff,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HostHealth {
    pub disks: Vec<DiskHealth>,
    pub temperatures: Vec<Temperature>,
    /// Current power draw.
    pub watts: Option<f32>,
}

impl HostHealth {
    /// That of the worst disk.
    pub fn score(&self) -> u8 {
        let scores = self.disks.iter().map(DiskHealth::score);
        scores.min().unwrap_or(100)
    }

    pub fn hottest_disk(&self) -> Option<i32> {
        self.disks
            .iter()
            .filter_map(|disk| disk.temperature_c)
            .max()
    }
}

fn no_pools() -> CoreError {
    CoreError::Unsupported("this host cannot make storage pools out of disks".to_owned())
}

fn no_system_updates() -> CoreError {
    CoreError::Unsupported("this host cannot count the updates of its operating system".to_owned())
}

fn no_network_storage() -> CoreError {
    CoreError::Unsupported("this host cannot use the storage of other computers".to_owned())
}

fn no_uplink() -> CoreError {
    CoreError::Unsupported("this host cannot change its network cards".to_owned())
}

fn no_shares() -> CoreError {
    CoreError::Unsupported("this host cannot share folders".to_owned())
}

#[async_trait]
pub trait HostControl: Send + Sync {
    async fn health(&self) -> CoreResult<HostHealth>;
    async fn shut_down(&self) -> CoreResult<()>;
    async fn reboot(&self) -> CoreResult<()>;

    // Other hosts.

    async fn wake(&self, target: &WakeOnLan) -> CoreResult<()>;
    async fn controller_state(&self, bmc: &Bmc, password: &str) -> CoreResult<PowerState>;
    async fn control_power(&self, bmc: &Bmc, password: &str, action: PowerAction)
    -> CoreResult<()>;

    // Boot environments.

    async fn boot_environments(&self) -> CoreResult<Vec<BootEnvironment>>;
    /// Copies the running system, and installs all updates in the copy if `update` is set.
    async fn create_boot_environment(&self, name: &str, update: bool) -> CoreResult<()>;
    /// Starts it next time. The time after that the host goes back, unless
    /// [`HostControl::keep_boot_environment`] is called.
    async fn try_boot_environment(&self, name: &str) -> CoreResult<()>;
    /// Stays with the running system.
    async fn keep_boot_environment(&self) -> CoreResult<()>;
    async fn delete_boot_environment(&self, name: &str) -> CoreResult<()>;
    /// Gives the boot loader the newest kernel of the running system.
    async fn refresh_boot_environment(&self) -> CoreResult<()>;

    // Settings.

    async fn check_profile(&self, profile: &HostProfile) -> CoreResult<Vec<Deviation>>;
    /// Returns what still differs afterwards.
    async fn apply_profile(&self, profile: &HostProfile) -> CoreResult<Vec<Deviation>>;

    /// Whether a disk is mounted at `path`.
    async fn is_disk_connected(&self, path: &Path) -> CoreResult<bool>;
    /// Mounts the file system with the given id, for example of a disk that was just plugged in.
    /// Nothing on it can be executed.
    async fn connect_disk(&self, id: &str, path: &Path) -> CoreResult<()>;
    /// Makes sure that everything is written, after which the disk can be taken away.
    async fn eject_disk(&self, path: &Path) -> CoreResult<()>;

    /// Folders below `path`, or those where a choice can begin.
    async fn folders(&self, _path: Option<&Path>) -> CoreResult<Vec<PathBuf>> {
        Err(no_shares())
    }
    /// Finds the folder for a share, or creates one of its own without a path. `open` lets
    /// everybody with access to the share change what will be in it.
    async fn shared_folder(
        &self,
        _share: &str,
        _path: Option<&Path>,
        _open: bool,
    ) -> CoreResult<PathBuf> {
        Err(no_shares())
    }
    /// Offers exactly these shares as network drives.
    async fn serve_shares(&self, _shares: &[Share]) -> CoreResult<()> {
        Err(no_shares())
    }
    /// Creates an account for network drives or changes its password. `all` includes it.
    async fn set_share_account(
        &self,
        _name: &str,
        _password: &str,
        _all: &[String],
    ) -> CoreResult<()> {
        Err(no_shares())
    }
    async fn delete_share_account(&self, _name: &str, _left: &[String]) -> CoreResult<()> {
        Err(no_shares())
    }

    /// The ZFS pools of this host and the disks they are made of.
    async fn disk_pools(&self) -> CoreResult<Vec<DiskPool>> {
        Ok(Vec::new())
    }

    /// Logs and the state of the system, for a person who helps with a problem. No secrets.
    async fn support_files(&self) -> CoreResult<Vec<SupportFile>> {
        Ok(Vec::new())
    }

    /// The network cards of the host, and which of them connect the bridge of the workloads.
    async fn uplink(&self) -> CoreResult<Uplink> {
        Err(no_uplink())
    }

    /// Connects the bridge through these cards, by name. More than one become a bond. If the
    /// host has no connection afterwards, it goes back to what it had.
    async fn set_uplink(&self, _cards: &[String], _mode: BondMode) -> CoreResult<()> {
        Err(no_uplink())
    }

    /// Makes a mirror out of a single disk of a pool, or adds a disk to a mirror. Without
    /// `beside` the pool has to consist of one of them.
    async fn attach_pool_disk(
        &self,
        _pool: &str,
        _beside: Option<&str>,
        _disk: &str,
        _erase: bool,
    ) -> CoreResult<()> {
        Err(no_pools())
    }

    /// Takes a disk out of a mirror.
    async fn detach_pool_disk(&self, _pool: &str, _device: &str) -> CoreResult<()> {
        Err(no_pools())
    }

    /// Puts a spare disk in the place of one of a pool.
    async fn replace_pool_disk(
        &self,
        _pool: &str,
        _device: &str,
        _disk: &str,
        _erase: bool,
    ) -> CoreResult<()> {
        Err(no_pools())
    }

    /// Starts reading a whole pool to find damage, or stops that.
    async fn scrub_pool(&self, _pool: &str, _stop: bool) -> CoreResult<()> {
        Err(no_pools())
    }

    /// Whether a pool is read through every month.
    async fn check_pool_monthly(&self, _pool: &str, _on: bool) -> CoreResult<()> {
        Err(no_pools())
    }

    /// Disks that nothing uses, which could become storage pools.
    async fn spare_disks(&self) -> CoreResult<Vec<SpareDisk>> {
        Err(no_pools())
    }
    /// Makes a storage pool out of a whole disk, which is erased if `erase` allows that, and
    /// returns where the pool is in the way `--storage-pool` takes it.
    async fn create_disk_pool(&self, _name: &str, _disk: &str, _erase: bool) -> CoreResult<String> {
        Err(no_pools())
    }
    /// Starts this program again in a moment, when the answer is out. Guests keep running.
    async fn restart_service(&self) -> CoreResult<()> {
        Err(no_pools())
    }

    /// Folders of other computers that this host has mounted over NFS or SMB.
    async fn network_folders(&self) -> CoreResult<Vec<NetworkFolder>> {
        Err(no_network_storage())
    }
    /// Mounts a folder of another computer, now and after every restart.
    async fn add_network_folder(&self, _folder: NewFolder) -> CoreResult<NetworkFolder> {
        Err(no_network_storage())
    }
    /// Takes a folder away again. Fails while something uses it.
    async fn remove_network_folder(&self, _name: &str) -> CoreResult<()> {
        Err(no_network_storage())
    }
    /// The name of this host for iSCSI, and the targets it is logged in to.
    async fn iscsi(&self) -> CoreResult<Iscsi> {
        Err(no_network_storage())
    }
    /// Asks a server which disks it offers over iSCSI.
    async fn discover_iscsi(&self, _portal: &str) -> CoreResult<Vec<IscsiTarget>> {
        Err(no_network_storage())
    }
    /// Logs in to a target, with an account if the server asks for one. Its disks become spare
    /// disks of the host.
    async fn log_in_iscsi(
        &self,
        _target: &IscsiTarget,
        _account: Option<(&str, &str)>,
    ) -> CoreResult<IscsiSession> {
        Err(no_network_storage())
    }
    /// Logs out of a target and forgets it. Fails while a pool is on its disks.
    async fn log_out_iscsi(&self, _target: &IscsiTarget) -> CoreResult<()> {
        Err(no_network_storage())
    }

    /// Whether this program belongs to a package that the host can replace.
    async fn is_packaged(&self) -> bool;
    /// Installs a package. That goes on if this program ends meanwhile.
    async fn install_package(&self, package: &Path) -> CoreResult<()>;
    /// What became of the last installation since the host has started.
    async fn installation(&self) -> CoreResult<Installation>;
    /// Updates of the operating system that wait to be installed. Nothing is changed.
    async fn system_updates(&self) -> CoreResult<SystemUpdates> {
        Err(no_system_updates())
    }
    /// Asks the archives of the operating system what there is, which needs the network.
    async fn refresh_system_updates(&self) -> CoreResult<()> {
        Err(no_system_updates())
    }

    /// How the battery of this host is.
    async fn ups_status(&self, source: &UpsSource) -> CoreResult<UpsStatus>;
    /// Lets the device switch its outlets off soon, and on again when the power is back.
    async fn cut_ups_outlets(&self, source: &UpsSource) -> CoreResult<()>;
    /// Ends what was started for a device at this host.
    async fn forget_ups(&self) -> CoreResult<()>;

    /// Gets ready for one measurement by another host, and returns the port for it.
    async fn await_network_test(&self, address: IpAddr) -> CoreResult<u16>;
    /// Measures the way to a host that is waiting for this.
    async fn measure_network(&self, target: SocketAddr) -> CoreResult<NetworkBenchmark>;
}

#[derive(Debug, Clone)]
pub struct ShareConfig {
    /// Where new folders are created. Everybody must be able to pass through its parents.
    pub dir: PathBuf,
    /// Folders below which people can choose existing ones.
    pub roots: Vec<PathBuf>,
    /// Keeps the passwords.
    pub state_dir: PathBuf,
    /// Has to be empty after a restart of the host.
    pub runtime_dir: PathBuf,
}

pub struct LinuxHostConfig {
    /// Must not be part of a boot environment.
    pub data_dir: PathBuf,
    /// Used if the operating system has no usable name.
    pub fallback_name: String,
    pub shares: ShareConfig,
    /// For the programs that watch a battery. Has to be empty after a restart of the host.
    pub ups_dir: PathBuf,
}

#[derive(Default)]
struct Measured {
    watts: Option<f32>,
    disk_score: Option<u8>,
    boot_environment: Option<String>,
    /// Busy and total time of all processors at the last sample.
    cpu_times: Option<(u64, u64)>,
    cpu_pct: f32,
    /// When all disks together had completed so many reads and writes.
    disk_requests: Option<(Instant, u64)>,
    disk_iops: f32,
}

/// A real host with the usual tools of a Debian-based system.
pub struct LinuxHost {
    config: LinuxHostConfig,
    cpu_signature: String,
    meter: tokio::sync::Mutex<PowerMeter>,
    measured: Arc<Mutex<Measured>>,
    #[cfg(unix)]
    share_gate: tokio::sync::Mutex<()>,
    /// Held while the programs for the battery may start.
    ups_gate: tokio::sync::Mutex<()>,
}

impl LinuxHost {
    pub fn new(config: LinuxHostConfig) -> Self {
        let cpu = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        Self {
            config,
            cpu_signature: cpu_signature(&cpu),
            meter: tokio::sync::Mutex::default(),
            measured: Arc::default(),
            #[cfg(unix)]
            share_gate: tokio::sync::Mutex::default(),
            ups_gate: tokio::sync::Mutex::default(),
        }
    }

    fn measured(&self) -> std::sync::MutexGuard<'_, Measured> {
        self.measured.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl HostControl for LinuxHost {
    async fn health(&self) -> CoreResult<HostHealth> {
        let watts = self.meter.lock().await.watts().await;
        self.measured().watts = watts;
        let disks = sensors::disks().await;
        let health = HostHealth {
            // Temperatures and power are still worth something without them.
            disks: disks.unwrap_or_default(),
            temperatures: sensors::temperatures(Path::new("/sys/class/hwmon")),
            watts,
        };
        let running = match BootEnvironments::open().await {
            Ok(environments) => environments.list().await.ok(),
            Err(_) => None,
        };
        let running = running.and_then(|list| list.into_iter().find(|known| known.running));
        let mut measured = self.measured();
        measured.disk_score = Some(health.score());
        measured.boot_environment = running.map(|running| running.name);
        Ok(health)
    }

    async fn shut_down(&self) -> CoreResult<()> {
        run("systemctl", &["poweroff"], QUICK).await.map(|_| ())
    }

    async fn reboot(&self) -> CoreResult<()> {
        run("systemctl", &["reboot"], QUICK).await.map(|_| ())
    }

    async fn wake(&self, target: &WakeOnLan) -> CoreResult<()> {
        power::wake(target).await
    }

    async fn controller_state(&self, bmc: &Bmc, password: &str) -> CoreResult<PowerState> {
        power::state(bmc, password).await
    }

    async fn control_power(
        &self,
        bmc: &Bmc,
        password: &str,
        action: PowerAction,
    ) -> CoreResult<()> {
        power::control(bmc, password, action).await
    }

    async fn boot_environments(&self) -> CoreResult<Vec<BootEnvironment>> {
        BootEnvironments::open().await?.list().await
    }

    async fn create_boot_environment(&self, name: &str, update: bool) -> CoreResult<()> {
        let environments = BootEnvironments::open().await?;
        environments.ensure_separate(&self.config.data_dir).await?;
        environments.create(name, update).await
    }

    async fn try_boot_environment(&self, name: &str) -> CoreResult<()> {
        let environments = BootEnvironments::open().await?;
        environments.ensure_separate(&self.config.data_dir).await?;
        environments.try_next(name).await
    }

    async fn keep_boot_environment(&self) -> CoreResult<()> {
        BootEnvironments::open().await?.keep_running().await
    }

    async fn delete_boot_environment(&self, name: &str) -> CoreResult<()> {
        BootEnvironments::open().await?.delete(name).await
    }

    async fn refresh_boot_environment(&self) -> CoreResult<()> {
        BootEnvironments::open().await?.refresh_running().await
    }

    async fn check_profile(&self, profile: &HostProfile) -> CoreResult<Vec<Deviation>> {
        profile::check(profile).await
    }

    async fn apply_profile(&self, profile: &HostProfile) -> CoreResult<Vec<Deviation>> {
        profile::apply(profile).await
    }

    async fn is_disk_connected(&self, path: &Path) -> CoreResult<bool> {
        media::is_mounted(path)
    }

    async fn connect_disk(&self, id: &str, path: &Path) -> CoreResult<()> {
        media::connect(id, path).await
    }

    async fn eject_disk(&self, path: &Path) -> CoreResult<()> {
        media::eject(path).await
    }

    async fn spare_disks(&self) -> CoreResult<Vec<SpareDisk>> {
        pools::spare_disks().await
    }

    async fn create_disk_pool(&self, name: &str, disk: &str, erase: bool) -> CoreResult<String> {
        pools::create(name, disk, erase).await
    }

    async fn restart_service(&self) -> CoreResult<()> {
        pools::restart_service().await
    }

    #[cfg(unix)]
    async fn network_folders(&self) -> CoreResult<Vec<NetworkFolder>> {
        netstore::system::folders().await
    }

    #[cfg(unix)]
    async fn add_network_folder(&self, folder: NewFolder) -> CoreResult<NetworkFolder> {
        netstore::system::add(folder).await
    }

    #[cfg(unix)]
    async fn remove_network_folder(&self, name: &str) -> CoreResult<()> {
        netstore::system::remove(name).await
    }

    #[cfg(unix)]
    async fn iscsi(&self) -> CoreResult<Iscsi> {
        netstore::system::iscsi().await
    }

    #[cfg(unix)]
    async fn discover_iscsi(&self, portal: &str) -> CoreResult<Vec<IscsiTarget>> {
        netstore::system::discover(portal).await
    }

    #[cfg(unix)]
    async fn log_in_iscsi(
        &self,
        target: &IscsiTarget,
        account: Option<(&str, &str)>,
    ) -> CoreResult<IscsiSession> {
        netstore::system::log_in(target, account).await
    }

    #[cfg(unix)]
    async fn log_out_iscsi(&self, target: &IscsiTarget) -> CoreResult<()> {
        netstore::system::log_out(target).await
    }

    async fn disk_pools(&self) -> CoreResult<Vec<DiskPool>> {
        care::pools().await
    }

    async fn support_files(&self) -> CoreResult<Vec<SupportFile>> {
        support::collect().await
    }

    async fn uplink(&self) -> CoreResult<Uplink> {
        Ok(uplink::current())
    }

    async fn set_uplink(&self, cards: &[String], mode: BondMode) -> CoreResult<()> {
        uplink::change(cards, mode).await
    }

    async fn attach_pool_disk(
        &self,
        pool: &str,
        beside: Option<&str>,
        disk: &str,
        erase: bool,
    ) -> CoreResult<()> {
        care::attach(pool, beside, disk, erase).await
    }

    async fn detach_pool_disk(&self, pool: &str, device: &str) -> CoreResult<()> {
        care::detach(pool, device).await
    }

    async fn replace_pool_disk(
        &self,
        pool: &str,
        device: &str,
        disk: &str,
        erase: bool,
    ) -> CoreResult<()> {
        care::replace(pool, device, disk, erase).await
    }

    async fn scrub_pool(&self, pool: &str, stop: bool) -> CoreResult<()> {
        care::scrub(pool, stop).await
    }

    async fn check_pool_monthly(&self, pool: &str, on: bool) -> CoreResult<()> {
        care::set_monthly_check(pool, on).await
    }

    #[cfg(unix)]
    async fn folders(&self, path: Option<&Path>) -> CoreResult<Vec<PathBuf>> {
        self.config.shares.list(path)
    }

    #[cfg(unix)]
    async fn shared_folder(
        &self,
        share: &str,
        path: Option<&Path>,
        open: bool,
    ) -> CoreResult<PathBuf> {
        let shares = &self.config.shares;
        let Some(path) = path else {
            return shares.create(share).await;
        };
        if open {
            shares.open(path)?;
        }
        shares.find(path)
    }

    #[cfg(unix)]
    async fn serve_shares(&self, shares: &[Share]) -> CoreResult<()> {
        let _gate = self.share_gate.lock().await;
        self.config.shares.serve(shares).await
    }

    #[cfg(unix)]
    async fn set_share_account(
        &self,
        name: &str,
        password: &str,
        all: &[String],
    ) -> CoreResult<()> {
        let _gate = self.share_gate.lock().await;
        self.config.shares.set_account(name, password, all).await
    }

    #[cfg(unix)]
    async fn delete_share_account(&self, name: &str, left: &[String]) -> CoreResult<()> {
        let _gate = self.share_gate.lock().await;
        self.config.shares.delete_account(name, left).await
    }

    async fn is_packaged(&self) -> bool {
        update::is_packaged().await
    }

    async fn install_package(&self, package: &Path) -> CoreResult<()> {
        update::install(package).await
    }

    async fn installation(&self) -> CoreResult<Installation> {
        update::installation().await
    }

    async fn system_updates(&self) -> CoreResult<SystemUpdates> {
        sysupdate::look().await
    }

    async fn refresh_system_updates(&self) -> CoreResult<()> {
        sysupdate::refresh().await
    }

    async fn ups_status(&self, source: &UpsSource) -> CoreResult<UpsStatus> {
        let _gate = self.ups_gate.lock().await;
        ups::status(source, &self.config.ups_dir).await
    }

    async fn cut_ups_outlets(&self, source: &UpsSource) -> CoreResult<()> {
        ups::local(source, &self.config.ups_dir)?
            .cut_outlets()
            .await
    }

    async fn forget_ups(&self) -> CoreResult<()> {
        let _gate = self.ups_gate.lock().await;
        ups::stop_all(&self.config.ups_dir).await;
        Ok(())
    }

    async fn await_network_test(&self, address: IpAddr) -> CoreResult<u16> {
        benchmark::serve(address).await
    }

    async fn measure_network(&self, target: SocketAddr) -> CoreResult<NetworkBenchmark> {
        benchmark::measure(target).await
    }
}

impl HostOsAdapter for LinuxHost {
    fn adapter_name(&self) -> &'static str {
        "linux"
    }

    fn hostname(&self) -> CoreResult<String> {
        let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let name = name.trim();
        Ok(if whiter_core::validate_node_name(name).is_ok() {
            name.to_owned()
        } else {
            self.config.fallback_name.clone()
        })
    }

    fn sample_local_node(&self) -> CoreResult<ClusterNode> {
        let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
        let memory = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let (total, available) = parse_memory(&memory);
        let mut measured = self.measured();
        if let Some((busy, all)) = parse_cpu_times(&stat) {
            if let Some((last_busy, last_all)) = measured.cpu_times {
                let elapsed = all.saturating_sub(last_all);
                // Asking twice in a row must not produce extreme values.
                if elapsed >= 20 {
                    let used = busy.saturating_sub(last_busy);
                    measured.cpu_pct = (used as f64 / elapsed as f64 * 100.0) as f32;
                    measured.cpu_times = Some((busy, all));
                }
            } else {
                measured.cpu_times = Some((busy, all));
            }
        }
        let requests =
            count_disk_requests(&std::fs::read_to_string("/proc/diskstats").unwrap_or_default());
        match measured.disk_requests {
            Some((last, before)) if last.elapsed() >= Duration::from_millis(200) => {
                let new = requests.saturating_sub(before);
                measured.disk_iops = (new as f64 / last.elapsed().as_secs_f64()) as f32;
                measured.disk_requests = Some((Instant::now(), requests));
            }
            Some(_) => {}
            None => measured.disk_requests = Some((Instant::now(), requests)),
        }
        Ok(ClusterNode {
            name: self.hostname()?,
            cpu_usage_pct: measured.cpu_pct.clamp(0.0, 100.0),
            memory_used_mib: total.saturating_sub(available) / 1024,
            memory_total_mib: (total / 1024).max(1),
            maintenance_mode: false,
            active_zfs_boot_env: measured.boot_environment.clone().unwrap_or_default(),
            smart_health_pct: measured.disk_score.unwrap_or(100),
            disk_iops: measured.disk_iops,
        })
    }

    fn cpu_signature(&self) -> String {
        self.cpu_signature.clone()
    }

    fn watts(&self) -> Option<f32> {
        self.measured().watts
    }

    fn traffic(&self) -> Option<Traffic> {
        let stats = std::fs::read_to_string("/proc/diskstats").ok()?;
        let (disk_read, disk_written) = count_disk_bytes(&stats);
        let (net_received, net_sent) = count_network_bytes(Path::new("/sys/class/net"));
        Some(Traffic {
            disk_read,
            disk_written,
            net_received,
            net_sent,
        })
    }
}

/// Total and available memory in KiB.
fn parse_memory(text: &str) -> (u64, u64) {
    let value = |name: &str| {
        let mut lines = text.lines();
        let line = lines.find_map(|line| line.strip_prefix(name))?;
        line.split_ascii_whitespace().next()?.parse().ok()
    };
    (
        value("MemTotal:").unwrap_or(0),
        value("MemAvailable:").unwrap_or(0),
    )
}

/// Busy and total time in ticks.
fn parse_cpu_times(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().next()?.strip_prefix("cpu ")?;
    let times: Vec<u64> = line
        .split_ascii_whitespace()
        // The last two are already part of the first two.
        .take(8)
        .map_while(|time| time.parse().ok())
        .collect();
    let all: u64 = times.iter().sum();
    let idle: u64 = times.iter().skip(3).take(2).sum();
    Some((all.saturating_sub(idle), all))
}

/// Reads and writes since the start of the host. Partitions and devices on top of others, whose
/// requests reach a disk as well, do not count.
fn count_disk_requests(text: &str) -> u64 {
    let requests = text.lines().filter_map(|line| {
        let mut fields = line.split_ascii_whitespace().skip(2);
        let name = fields.next()?;
        if !is_whole_disk(name) {
            return None;
        }
        let reads: u64 = fields.next()?.parse().ok()?;
        let writes: u64 = fields.nth(3)?.parse().ok()?;
        Some(reads.saturating_add(writes))
    });
    requests.fold(0, u64::saturating_add)
}

/// Bytes read and written by the same disks.
fn count_disk_bytes(text: &str) -> (u64, u64) {
    // Whatever the disk uses itself.
    const SECTOR: u64 = 512;
    let disks = text.lines().filter_map(|line| {
        let fields: Vec<&str> = line.split_ascii_whitespace().collect();
        let sectors = |index: usize| fields.get(index)?.parse::<u64>().ok();
        if !is_whole_disk(fields.get(2)?) {
            return None;
        }
        Some((sectors(5)?, sectors(9)?))
    });
    let (read, written) = disks.fold((0u64, 0u64), |(read, written), disk| {
        (read.saturating_add(disk.0), written.saturating_add(disk.1))
    });
    (read.saturating_mul(SECTOR), written.saturating_mul(SECTOR))
}

/// Bytes received and sent by all network cards. Bridges, tunnels, and ports of workloads do not
/// count, because what leaves the host passes a card as well.
fn count_network_bytes(interfaces: &Path) -> (u64, u64) {
    let entries = std::fs::read_dir(interfaces)
        .into_iter()
        .flatten()
        .flatten();
    let cards = entries
        .map(|entry| entry.path())
        .filter(|path| path.join("device").exists());
    cards.fold((0u64, 0u64), |(received, sent), card| {
        let count = |file: &str| {
            let text = std::fs::read_to_string(card.join("statistics").join(file));
            text.ok()
                .and_then(|text| text.trim().parse::<u64>().ok())
                .unwrap_or(0)
        };
        (
            received.saturating_add(count("rx_bytes")),
            sent.saturating_add(count("tx_bytes")),
        )
    })
}

fn is_whole_disk(name: &str) -> bool {
    let has_number = |rest: &str| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    if let Some(rest) = name.strip_prefix("nvme") {
        // `nvme0n1`, but not `nvme0n1p1` or a path of a disk with several, `nvme0c0n1`.
        return rest
            .split_once('n')
            .is_some_and(|(controller, space)| has_number(controller) && has_number(space));
    }
    if let Some(rest) = name.strip_prefix("mmcblk") {
        return has_number(rest);
    }
    ["sd", "vd", "hd", "xvd"].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase()))
    })
}

/// Hosts with the same model and features have the same one.
fn cpu_signature(cpuinfo: &str) -> String {
    use sha2::{Digest, Sha256};

    let first = cpuinfo.split("\n\n").next().unwrap_or_default();
    let mut facts: Vec<String> = Vec::new();
    for line in first.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if matches!(name.trim(), "vendor_id" | "cpu family" | "model") {
            facts.push(value.trim().to_owned());
        } else if name.trim() == "flags" {
            let mut flags: Vec<&str> = value.split_ascii_whitespace().collect();
            flags.sort_unstable();
            facts.push(flags.join(" "));
        }
    }
    if facts.is_empty() {
        return String::new();
    }
    let digest = Sha256::digest(facts.join("\n").as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_and_memory_are_read() {
        let stat = "cpu  100 0 50 800 50 0 0 0 7 0\ncpu0 1 2 3 4\n";
        assert_eq!(parse_cpu_times(stat), Some((150, 1000)));
        assert_eq!(
            parse_memory("MemTotal:  2048 kB\nMemFree: 1 kB\nMemAvailable: 1024 kB\n"),
            (2048, 1024)
        );
        assert_eq!(parse_cpu_times("intr 5"), None);
    }

    #[test]
    fn requests_of_whole_disks_are_counted() {
        let stats = "   8  0 sda 100 0 0 0 20 0 0 0 0 0 0\n   8  1 sda1 90 0 0 0 20 0 0 0 0 0 0\n\
                     259 0 nvme0n1 5 0 0 0 6 0 0 0 0 0 0\n259 1 nvme0n1p1 5 0 0 0 6 0 0 0 0 0 0\n\
                     253 0 dm-0 7 0 0 0 7 0 0 0 0 0 0\n230 0 zd0 7 0 0 0 7 0 0 0 0 0 0\n";
        assert_eq!(count_disk_requests(stats), 131);
        assert_eq!(count_disk_requests("8 0 sda x"), 0);
    }

    #[test]
    fn bytes_of_disks_and_cards_are_counted() -> std::io::Result<()> {
        let stats = "8 0 sda 10 1 200 5 20 2 400 5 0 5 5\n\
                     8 1 sda1 10 1 200 5 20 2 400 5 0 5 5\n\
                     259 0 nvme0n1 1 0 2 0 1 0 4 0 0 0 0\n\
                     43 0 nbd0 9 9 9 9 9 9 9 9 9 9 9\n";
        assert_eq!(count_disk_bytes(stats), (202 * 512, 404 * 512));

        let dir = tempfile::tempdir()?;
        for (name, is_card) in [("enp1s0", true), ("enp2s0", true), ("vmbr0", false)] {
            let interface = dir.path().join(name);
            std::fs::create_dir_all(interface.join("statistics"))?;
            std::fs::write(interface.join("statistics/rx_bytes"), "100\n")?;
            std::fs::write(interface.join("statistics/tx_bytes"), "7\n")?;
            if is_card {
                std::fs::create_dir(interface.join("device"))?;
            }
        }
        assert_eq!(count_network_bytes(dir.path()), (200, 14));
        Ok(())
    }

    #[test]
    fn only_equal_processors_share_a_signature() {
        let cpu = |model: &str, flags: &str| {
            cpu_signature(&format!(
                "processor : 0\nvendor_id : GenuineIntel\nmodel\t\t: {model}\ncpu MHz : 1\n\
                 flags\t: {flags}\n\nprocessor : 1\n"
            ))
        };
        assert_eq!(cpu("85", "sse avx"), cpu("85", "avx sse"));
        assert_ne!(cpu("85", "sse avx"), cpu("85", "sse"));
        assert_ne!(cpu("85", "sse"), cpu("86", "sse"));
        assert_eq!(cpu_signature(""), "");
    }

    #[test]
    fn the_worst_disk_decides() {
        let disk = |remaining, temperature| DiskHealth {
            remaining_pct: Some(remaining),
            temperature_c: Some(temperature),
            ..DiskHealth::default()
        };
        let mut health = HostHealth::default();
        assert_eq!(health.score(), 100);
        health.disks = vec![disk(90, 60), disk(40, 30)];
        assert_eq!((health.score(), health.hottest_disk()), (40, Some(60)));
    }
}
