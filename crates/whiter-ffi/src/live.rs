//! What happens while someone is looking.

use std::sync::Arc;

use tokio::sync::Mutex;
use whiter_client::{LiveEvent, LiveEvents};

use crate::models::{Host, Status, Usage};
use crate::{BridgeError, Cluster};

/// Something that is different now.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum Change {
    /// Arrives every few seconds.
    Load {
        hosts: Vec<Host>,
        usage: Vec<Usage>,
    },
    /// Workloads were added or removed.
    Workloads,
    Status {
        vmid: u32,
        status: Status,
    },
    Approvals,
    Alert {
        host: String,
        message: String,
    },
    /// Something was written to the audit log.
    Audit,
}

fn change(event: LiveEvent) -> Option<Change> {
    Some(match event {
        LiveEvent::ClusterSnapshot { nodes, usage, .. } => {
            let usage = usage.into_iter().map(|usage| Usage {
                vmid: usage.vmid,
                cpu_pct: usage.cpu_pct,
                memory: usage.memory_mib * 1024 * 1024,
            });
            Change::Load {
                hosts: nodes.into_iter().map(Into::into).collect(),
                usage: usage.collect(),
            }
        }
        LiveEvent::WorkloadCreated { .. } | LiveEvent::WorkloadDeleted { .. } => Change::Workloads,
        LiveEvent::WorkloadStateChanged { vmid, status } => Change::Status {
            vmid,
            status: status.into(),
        },
        LiveEvent::AlertTriggered { event } => Change::Alert {
            host: event.node_name,
            message: event.message,
        },
        LiveEvent::AuditAppended { action, .. } if action.starts_with("jit.") => Change::Approvals,
        LiveEvent::AuditAppended { .. } => Change::Audit,
        // These are for the notifications of the phone.
        LiveEvent::NoticeAdded { .. } | LiveEvent::FlowObserved { .. } | LiveEvent::Unknown => {
            return None;
        }
    })
}

#[derive(uniffi::Object)]
pub struct LiveFeed(Mutex<LiveEvents>);

#[uniffi::export(async_runtime = "tokio")]
impl LiveFeed {
    /// `None` once the server has closed the connection.
    pub async fn next(&self) -> Result<Option<Change>, BridgeError> {
        let mut events = self.0.lock().await;
        while let Some(event) = events.next().await? {
            if let Some(change) = change(event) {
                return Ok(Some(change));
            }
        }
        Ok(None)
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Cluster {
    pub async fn watch(&self) -> Result<Arc<LiveFeed>, BridgeError> {
        let events = self.client().watch(false).await?;
        Ok(Arc::new(LiveFeed(Mutex::new(events))))
    }
}
