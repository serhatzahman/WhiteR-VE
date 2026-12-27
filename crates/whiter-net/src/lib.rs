//! Host networks with their addresses and names, the firewall with its flow inspector, speed
//! limits and mirroring, WireGuard tunnels, and the tailnet of the host.

#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
mod addresses;
mod allowed;
#[cfg(target_os = "linux")]
mod backend;
#[cfg(target_os = "linux")]
pub mod bridge;
#[cfg(any(target_os = "linux", test))]
mod dhcp;
#[cfg(any(target_os = "linux", test))]
mod dns;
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
#[cfg(target_os = "linux")]
pub use bridge::traffic_of;
