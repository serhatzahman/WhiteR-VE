//! Host side of containers, shared by `whiter-lxc` and `whiter-oci`.
//!
//! Every container or stack has one disk from a storage pool, one range of host user ids that
//! nobody else uses, and one cgroup that limits everything it runs.

#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
pub mod cgroup;
#[cfg(target_os = "linux")]
pub mod disk;
#[cfg(target_os = "linux")]
pub mod terminal;
#[cfg(target_os = "linux")]
pub mod user_ids;

#[cfg(target_os = "linux")]
pub use log::log_tail;
#[cfg(target_os = "linux")]
mod log;
