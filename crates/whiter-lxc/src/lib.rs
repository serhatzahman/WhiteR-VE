//! LXC hypervisor backend for unprivileged system containers.
//!
//! The LXC tools are only started with explicit argument arrays, never through a shell. What
//! merely builds configuration is portable, so it is tested on every platform.

#![forbid(unsafe_code)]

pub mod config;
pub mod guest;
pub mod usb;

#[cfg(target_os = "linux")]
mod backend;
#[cfg(target_os = "linux")]
mod tailscale;

#[cfg(target_os = "linux")]
pub use backend::{LxcBackend, LxcConfig};
