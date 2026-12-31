//! What the hosts of a cluster tell each other about themselves.

use serde::{Deserialize, Serialize};

use crate::{ClusterNode, StoragePoolStatus, Traffic};

/// How a host makes sure that its workloads are not running once the others give up on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelfFencing {
    /// The daemon stops the workloads. Useless if the daemon or the whole host hangs.
    #[default]
    Daemon,
    /// A watchdog also resets the host if the daemon stops working.
    Watchdog,
}

/// Load that one workload causes on its host.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WorkloadUsage {
    pub vmid: u32,
    /// In percent of one CPU, so it can exceed 100.
    pub cpu_pct: f32,
    pub memory_mib: u64,
    /// Per second.
    #[serde(default)]
    pub traffic: Traffic,
}

/// Regular report of a host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeStatus {
    pub node: ClusterNode,
    pub cpus: u16,
    /// Identifies the CPU model and its features. Guests that use the CPU of the host directly
    /// only move between hosts with the same one.
    pub cpu_signature: String,
    pub self_fencing: SelfFencing,
    /// The host can run virtual machines, or containers.
    pub runs_vms: bool,
    pub runs_containers: bool,
    /// The host runs nothing on purpose. It only counts for the majority of the cluster, so
    /// that two other hosts can lose one of them.
    #[serde(default)]
    pub witness: bool,
    pub pools: Vec<StoragePoolStatus>,
    pub usage: Vec<WorkloadUsage>,
    /// Current power draw, if the host can measure it.
    #[serde(default)]
    pub watts: Option<f32>,
}

/// A host as the leader of the cluster sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeView {
    pub id: u64,
    pub name: String,
    /// `host:port` that the other hosts connect to.
    pub address: String,
    /// Whether the host counts for the majority. New ones do so as soon as they are up to date.
    pub voter: bool,
    pub online: bool,
    /// Silent for so long that it must have stopped its workloads itself.
    pub lease_expired: bool,
    pub status: Option<NodeStatus>,
}
