//! Stacks of application containers, described by Compose files and run by Podman.

#![forbid(unsafe_code)]

pub mod apps;
pub mod compose;
pub mod image;
mod interpolate;
pub mod registry;

#[cfg(target_os = "linux")]
mod backend;
#[cfg(target_os = "linux")]
mod firewall;
#[cfg(target_os = "linux")]
mod podman;
#[cfg(any(target_os = "linux", test))]
mod podman_args;
#[cfg(target_os = "linux")]
mod supervisor;

#[cfg(target_os = "linux")]
pub use backend::{OciBackend, OciConfig};
