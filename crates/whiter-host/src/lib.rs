//! What `whiterd` does with physical hosts: their power, sensors, disks, boot environments, and
//! settings.
//!
//! Everything goes through [`HostControl`], so that the rest of the system does not depend on the
//! tools of one operating system.

mod benchmark;
mod boot;
mod care;
mod command;
mod control;
mod media;
mod netstore;
mod pools;
mod power;
mod profile;
mod sensors;
#[cfg(unix)]
mod shares;
mod simulated;
mod support;
mod systemdisk;
mod sysupdate;
mod update;
mod uplink;
mod ups;
#[cfg(target_os = "linux")]
mod watchdog;

pub use benchmark::NetworkBenchmark;
pub use boot::{BootEnvironment, install_kernel, validate_boot_environment_name};
pub use care::{DiskPool, PoolDisk, PoolGroup, PoolScan, ScanKind};
pub use control::{
    HostControl, HostHealth, LinuxHost, LinuxHostConfig, PowerAction, PowerState, ShareConfig,
};
pub use media::validate_disk_id;
#[cfg(unix)]
pub use netstore::system::connect_folder_of;
pub use netstore::{
    FolderKind, FolderSource, Iscsi, IscsiSession, IscsiTarget, MOUNT_ROOT, NetworkFolder,
    NewFolder, folder_of, portal_with_port, validate_chap, validate_portal, validate_target,
};
pub use pools::{SpareDisk, import_pool};
pub use profile::{Deviation, HostProfile};
pub use sensors::{DiskHealth, Temperature};
pub use simulated::SimulatedHost;
pub use support::{SupportFile, pack as pack_support, without_secrets};
pub use sysupdate::{PendingPackage, SystemUpdates};
pub use update::Installation;
pub use uplink::{BondMode, NetworkCard, Uplink};
pub use ups::{LocalUps, ask_server};
#[cfg(target_os = "linux")]
pub use watchdog::Watchdog;
