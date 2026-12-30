//! KVM / QEMU hypervisor backend.
//!
//! External programs are only started with explicit argument arrays, never through a shell. The
//! modules that merely build input for QEMU and the guest are portable, so they are tested on
//! every platform; everything that touches the host is Linux-only.

#![forbid(unsafe_code)]

pub mod command;
pub mod cpu;
pub mod iso;
pub mod provision;
pub mod qmp;

#[cfg(target_os = "linux")]
mod agent;
#[cfg(target_os = "linux")]
mod backend;
#[cfg(target_os = "linux")]
pub mod pci;

#[cfg(target_os = "linux")]
pub use backend::{KvmBackend, KvmConfig};
