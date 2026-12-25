//! Keeps the state of all hosts of a cluster the same.
//!
//! Every host has a complete copy of the state and answers reads from it. Changes are agreed on
//! with Raft, so they need the majority of the hosts. The hosts talk to each other through one
//! port with mutually authenticated TLS: gRPC for the agreement, HTTP for forwarded API requests,
//! and raw tunnels for the data of moving workloads.

#![forbid(unsafe_code)]

mod identity;
mod log;
mod membership;
mod peer;
mod raft;
mod rpc;
mod server;
mod state;
#[cfg(test)]
mod tests;

pub use identity::{Identity, JoinToken};
pub use membership::{join, recover};
pub use peer::{PeerBody, TUNNEL_PROTOCOL, Tunnel};
pub use raft::{Cluster, ClusterConfig, LeaseConfig};
pub use server::Peer;
