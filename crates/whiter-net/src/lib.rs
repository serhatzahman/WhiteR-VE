//! Host networks, the firewall with its flow inspector, speed limits and mirroring, WireGuard
//! tunnels, and the tailnet of the host.

#![forbid(unsafe_code)]

mod allowed;
#[cfg(target_os = "linux")]
mod backend;
#[cfg(target_os = "linux")]
pub mod bridge;
pub mod firewall;
#[cfg(target_os = "linux")]
mod flows;
#[cfg(target_os = "linux")]
mod link;
#[cfg(target_os = "linux")]
mod networks;
#[cfg(any(target_os = "linux", test))]
mod packet;
#[cfg(target_os = "linux")]
mod tailnet;
#[cfg(target_os = "linux")]
mod traffic;
#[cfg(target_os = "linux")]
mod tunnel;

pub use allowed::AllowedBridges;
#[cfg(target_os = "linux")]
pub use backend::LinuxNetworkBackend;
