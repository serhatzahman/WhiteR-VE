//! Destructive operations, which another person has to approve first.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;
use uuid::Uuid;
use whiter_core::Workload;

use crate::{ApiRequest, ClientError, JitApproval, JitApprovalStatus, Method, WhiteRClient};

const POLL: Duration = Duration::from_secs(2);
const PRECONDITION_REQUIRED: u16 = 428;
/// Why something was not carried out although an approval was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NoApproval {
    #[error("it was denied")]
    Denied,
    /// Two waited for the same approval, and the other one was faster.
    #[error("the approval was already used for the same request")]
    Used,
    #[error("the request has expired")]
    Expired,
    #[error("nobody has answered in time")]
    Unanswered,
}

/// Project of what concerns the whole cluster.
const WHOLE_CLUSTER: &str = "*";

/// A request together with what an approval for it has to be about.
#[derive(Debug, Clone)]
pub struct Guarded {
    pub request: ApiRequest,
    pub project_id: String,
    pub action: String,
    pub target: String,
}

impl Guarded {
    pub(crate) fn on_workload(workload: &Workload, action: &str, request: ApiRequest) -> Self {
        Self {
            request,
            project_id: workload.project_id.clone(),
            action: format!("workload.{action}"),
            target: format!("workload:{}", workload.id),
        }
    }

    fn on_cluster(action: &str, target: String, request: ApiRequest) -> Self {
        Self {
            request,
            project_id: WHOLE_CLUSTER.to_owned(),
            action: action.to_owned(),
            target,
        }
    }

    /// `force` cuts the power instead of asking the guest to shut down.
    pub fn stop(workload: &Workload, force: bool) -> Self {
        let path = ["workloads", &workload.vmid.to_string(), "stop"];
        let body = Value::from_iter([("force", force)]);
        let request = ApiRequest::new(Method::POST, &path).body(body);
        Self::on_workload(workload, "stop", request)
    }

    /// Together with all its disks.
    pub fn delete(workload: &Workload) -> Self {
        let path = ["workloads", &workload.vmid.to_string()];
        let request = ApiRequest::new(Method::DELETE, &path);
        Self::on_workload(workload, "delete", request)
    }

    pub fn isolate(workload: &Workload) -> Self {
        let path = ["workloads", &workload.vmid.to_string(), "isolate"];
        let request = ApiRequest::new(Method::POST, &path);
        Self::on_workload(workload, "isolate", request)
    }

    /// Destroys the content of a disk.
    pub fn detach_disk(workload: &Workload, disk: &str) -> Self {
        let path = ["workloads", &workload.vmid.to_string(), "devices", disk];
        let request = ApiRequest::new(Method::DELETE, &path);
        let mut guarded = Self::on_workload(workload, "detach", request);
        guarded.target = format!("workload:{}/{disk}", workload.id);
        guarded
    }

    fn on_snapshot(workload: &Workload, action: &str, name: &str, request: ApiRequest) -> Self {
        let mut guarded = Self::on_workload(workload, action, request);
        guarded.target = format!("workload:{}/{name}", workload.id);
        guarded
    }

    /// Loses everything that was written since then.
    pub fn restore_snapshot(workload: &Workload, name: &str) -> Self {
        let vmid = workload.vmid.to_string();
        let path = ["workloads", &vmid, "snapshots", name, "restore"];
        let request = ApiRequest::new(Method::POST, &path);
        Self::on_snapshot(workload, "restore_snapshot", name, request)
    }

    pub fn delete_snapshot(workload: &Workload, name: &str) -> Self {
        let path = ["workloads", &workload.vmid.to_string(), "snapshots", name];
        let request = ApiRequest::new(Method::DELETE, &path);
        Self::on_snapshot(workload, "delete_snapshot", name, request)
    }

    pub fn delete_backup(repository: &str, workload: Uuid, point: Uuid) -> Self {
        let ids = [workload, point].map(|id| id.to_string());
        let path = ["backup", "repositories", repository, "backups"];
        let path = path.into_iter().chain(ids.iter().map(String::as_str));
        let request = ApiRequest::new(Method::DELETE, &path.collect::<Vec<_>>());
        let target = format!("backup:{repository}/{workload}/{point}");
        Self::on_cluster("backup.delete", target, request)
    }

    /// Nobody can read the backups in it any more without the recovery key.
    pub fn forget_repository(name: &str) -> Self {
        let request = ApiRequest::new(Method::DELETE, &["backup", "repositories", name]);
        let target = format!("repository:{name}");
        Self::on_cluster("backup.forget_repository", target, request)
    }

    /// An entry of the calendar. Only those that stop something need an approval. Without a
    /// project it concerns the hosts.
    pub fn create_schedule(name: &str, project: Option<&str>, request: ApiRequest) -> Self {
        let mut guarded = Self::on_cluster("schedule.create", format!("schedule:{name}"), request);
        if let Some(project) = project {
            project.clone_into(&mut guarded.project_id);
        }
        guarded
    }
}

/// How to get an approval.
#[derive(Debug, Clone, Copy)]
pub struct Consent {
    /// How long to wait for it. Does not ask at all if it is zero.
    pub wait: Duration,
    /// Asks for it even if the server would not.
    pub always: bool,
}

/// Requests for an approval that nobody has used yet. Whoever asks again for the same gets the
/// answer to the first request, so that a person does not have to approve it twice.
#[derive(Debug, Clone, Default)]
pub struct OpenRequests(Arc<Mutex<HashMap<[String; 3], Uuid>>>);

impl OpenRequests {
    fn key(guarded: &Guarded) -> [String; 3] {
        [&guarded.project_id, &guarded.action, &guarded.target].map(Clone::clone)
    }

    fn change<T>(&self, change: impl FnOnce(&mut HashMap<[String; 3], Uuid>) -> T) -> T {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl WhiteRClient {
    /// Shares the open requests with other connections to the same cluster.
    #[must_use]
    pub fn with_open_requests(mut self, requests: OpenRequests) -> Self {
        self.open_requests = requests;
        self
    }

    /// Approves what it has asked for itself, where the cluster lets an administrator do that.
    /// Elsewhere it waits for another person as always.
    #[must_use]
    pub fn approving_own(mut self, approves_own: bool) -> Self {
        self.approves_own = approves_own;
        self
    }

    /// Sends a request that may need an approval. `notify` is told what someone has to approve.
    pub async fn call_guarded(
        &self,
        guarded: &Guarded,
        consent: Consent,
        notify: impl FnOnce(&JitApproval),
    ) -> Result<Value, ClientError> {
        if !consent.always {
            match self.call(&guarded.request).await {
                Err(ClientError::Rejected {
                    status: PRECONDITION_REQUIRED,
                    ..
                }) if !consent.wait.is_zero() => {}
                other => return other,
            }
        }
        let key = OpenRequests::key(guarded);
        let ticket = match self.open_request(&key).await? {
            Some(ticket) => ticket,
            None => self.request_approval(guarded, consent.wait).await?,
        };
        self.open_requests
            .change(|open| open.insert(key.clone(), ticket.id));
        if self.approves_own && ticket.self_approval && ticket.status == JitApprovalStatus::Pending
        {
            let id = ticket.id.to_string();
            let approve = ApiRequest::new(Method::POST, &["jit", "requests", &id, "approve"]);
            self.call(&approve).await?;
        } else {
            notify(&ticket);
        }
        self.await_approval(&ticket, consent.wait).await?;
        self.open_requests.change(|open| open.remove(&key));
        let approved = ApiRequest {
            approval: Some(ticket.id),
            ..guarded.request.clone()
        };
        self.call(&approved).await
    }

    async fn open_request(&self, key: &[String; 3]) -> Result<Option<JitApproval>, ClientError> {
        let Some(id) = self.open_requests.change(|open| open.get(key).copied()) else {
            return Ok(None);
        };
        let tickets: Vec<JitApproval> = self.get(&["jit", "requests"]).await?;
        let is_open = |ticket: &JitApproval| {
            ticket.id == id
                && matches!(
                    ticket.status,
                    JitApprovalStatus::Pending | JitApprovalStatus::Approved
                )
        };
        Ok(tickets.into_iter().find(is_open))
    }

    async fn request_approval(
        &self,
        guarded: &Guarded,
        wait: Duration,
    ) -> Result<JitApproval, ClientError> {
        // Some more time, so that an approval in the last moment can still be used.
        let ttl_secs = wait.as_secs().saturating_add(60).min(3600);
        let body = Value::from_iter([
            ("project_id", Value::from(guarded.project_id.as_str())),
            ("action", Value::from(guarded.action.as_str())),
            ("target", Value::from(guarded.target.as_str())),
            ("ttl_secs", Value::from(ttl_secs)),
        ]);
        let request = ApiRequest::new(Method::POST, &["jit", "requests"]).body(body);
        let answer = self.call(&request).await?;
        serde_json::from_value(answer).map_err(|err| ClientError::UnexpectedAnswer(err.to_string()))
    }

    async fn await_approval(
        &self,
        ticket: &JitApproval,
        wait: Duration,
    ) -> Result<(), ClientError> {
        let refused = |reason| ClientError::NotApproved {
            what: format!("{} on {}", ticket.action, ticket.target),
            ticket: ticket.id,
            reason,
        };
        let begun = Instant::now();
        loop {
            let tickets: Vec<JitApproval> = self.get(&["jit", "requests"]).await?;
            let current = tickets.into_iter().find(|known| known.id == ticket.id);
            match current.map(|known| known.status) {
                Some(JitApprovalStatus::Approved) => return Ok(()),
                Some(JitApprovalStatus::Pending) => {}
                Some(JitApprovalStatus::Denied) => return Err(refused(NoApproval::Denied)),
                Some(JitApprovalStatus::Consumed) => return Err(refused(NoApproval::Used)),
                Some(JitApprovalStatus::Expired) | None => {
                    return Err(refused(NoApproval::Expired));
                }
            }
            if begun.elapsed() >= wait {
                return Err(refused(NoApproval::Unanswered));
            }
            tokio::time::sleep(POLL.min(wait)).await;
        }
    }
}
