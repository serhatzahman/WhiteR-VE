//! What `whiterd` does with physical hosts: their power, sensors, disks, boot environments, and
//! settings.
//!
//! Everything goes through [`HostControl`], so that the rest of the system does not depend on the
//! tools of one operating system.

mod benchmark;
mod boot;
mod command;
mod control;
mod media;
mod pools;
mod power;
mod profile;
mod sensors;
#[cfg(unix)]
mod shares;
mod simulated;
mod update;
mod ups;
#[cfg(target_os = "linux")]
mod watchdog;

pub use benchmark::NetworkBenchmark;
pub use boot::{BootEnvironment, install_kernel, validate_boot_environment_name};
pub use control::{
    HostControl, HostHealth, LinuxHost, LinuxHostConfig, PowerAction, PowerState, ShareConfig,
};
pub use media::validate_disk_id;
pub use pools::{SpareDisk, import_pool};
pub use profile::{Deviation, HostProfile};
pub use sensors::{DiskHealth, Temperature};
pub use simulated::SimulatedHost;
pub use update::Installation;
pub use ups::{LocalUps, ask_server};
#[cfg(target_os = "linux")]
pub use watchdog::Watchdog;
