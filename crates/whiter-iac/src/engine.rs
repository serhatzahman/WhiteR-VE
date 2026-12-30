//! Finds out what a description changes, and does it.

use std::time::Duration;

use serde_json::Value;
use whiter_client::{ApiRequest, ClientError, Consent, Guarded, Method, WhiteRClient};
use whiter_core::Workload;

use crate::document::{Document, WorkloadEntry};
use crate::settings::{Deletion, SettingKind, SettingRef, is_met, is_settled};
use crate::workload::{Change, WorkloadSpec, is_running};
use crate::{DeviceSpec, IacError};

const POLL: Duration = Duration::from_secs(1);

/// What everything that changes a cluster needs.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub client: &'a WhiteRClient,
    pub consent: Consent,
    /// Told about progress and about approvals that are needed.
    pub notify: &'a (dyn Fn(&str) + Send + Sync),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepAction {
    Create,
    Update,
    Replace,
    Delete,
}

impl StepAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "change",
            Self::Replace => "replace",
            Self::Delete => "delete",
        }
    }
}

/// What has to happen to one thing.
#[derive(Debug)]
pub struct Step {
    pub action: StepAction,
    /// Such as `workload 120 (shop)`.
    pub what: String,
    pub details: Vec<String>,
    work: Work,
}

#[derive(Debug)]
enum Work {
    CreateWorkload(Box<WorkloadSpec>),
    ChangeWorkload {
        spec: Box<WorkloadSpec>,
        current: Box<Workload>,
        changes: Vec<Change>,
    },
    DeleteWorkload(Box<Workload>),
    PutSetting(SettingRef, Value),
    DeleteSetting(SettingRef),
}

/// Everything that has to happen, in this order.
#[derive(Debug, Default)]
pub struct Plan {
    pub steps: Vec<Step>,
    /// How many of the things described are already as they should be.
    pub unchanged: usize,
}

impl Step {
    fn workload(action: StepAction, vmid: u32, name: &str, work: Work) -> Self {
        Self {
            action,
            what: format!("workload {vmid} ({name})"),
            details: Vec::new(),
            work,
        }
    }

    /// Whether it destroys data that the description still wants. Things that it wants to be
    /// absent do not count.
    pub fn loses_data(&self) -> bool {
        matches!(&self.work, Work::ChangeWorkload { changes, .. }
            if changes.iter().any(Change::is_destructive))
    }

    /// Whether the answer contains a recovery key, which only a person should see.
    pub fn reveals_key(&self) -> bool {
        self.action == StepAction::Create
            && matches!(&self.work, Work::PutSetting(setting, _)
                if setting.kind == SettingKind::BackupRepository)
    }
}

impl Plan {
    /// For programs.
    pub fn summary(&self) -> Value {
        let steps = self.steps.iter().map(|step| {
            Value::from_iter([
                ("action", Value::from(step.action.as_str())),
                ("what", Value::from(step.what.as_str())),
                ("details", Value::from(step.details.clone())),
                ("loses_data", Value::from(step.loses_data())),
            ])
        });
        Value::from_iter([
            ("steps", steps.collect()),
            ("unchanged", Value::from(self.unchanged)),
        ])
    }

    /// Compares a description with the cluster. Changes nothing.
    pub async fn new(client: &WhiteRClient, document: &Document) -> Result<Self, IacError> {
        let mut plan = Self::default();
        let workloads = match document.workloads.is_empty() {
            true => Vec::new(),
            false => client.list_workloads().await?,
        };
        let (mut deleted, mut changed) = (Vec::new(), Vec::new());
        for entry in &document.workloads {
            let vmid = entry.vmid();
            let current = workloads.iter().find(|workload| workload.vmid == vmid);
            match workload_step(entry, current)? {
                Some(step) if step.action == StepAction::Delete => deleted.push(step),
                Some(step) => changed.push(step),
                None => plan.unchanged += 1,
            }
        }

        let (mut settled, mut forgotten) = (Vec::new(), Vec::new());
        for kind in SettingKind::ALL {
            let mut wanted = document.settings.iter();
            if !wanted.any(|(setting, _)| setting.kind == kind) {
                continue;
            }
            let entries = kind.read_all(client).await?;
            let wanted = document.settings.iter();
            for (setting, value) in wanted.filter(|(setting, _)| setting.kind == kind) {
                let current = kind.find(&setting.name, &entries);
                match setting_step(setting, value.as_ref(), current.as_ref())? {
                    Some(step) if step.action == StepAction::Delete => forgotten.push(step),
                    Some(step) => settled.push(step),
                    None => plan.unchanged += 1,
                }
            }
        }
        // Workloads need networks, and numbers and names of others may be used again.
        forgotten.reverse();
        plan.steps.extend(deleted);
        plan.steps.extend(settled);
        plan.steps.extend(changed);
        plan.steps.extend(forgotten);
        Ok(plan)
    }
}

fn workload_step(
    entry: &WorkloadEntry,
    current: Option<&Workload>,
) -> Result<Option<Step>, IacError> {
    let (spec, current) = match (entry, current) {
        (WorkloadEntry::Absent { .. }, None) => return Ok(None),
        (WorkloadEntry::Absent { vmid, name }, Some(current)) => {
            if name.as_ref().is_some_and(|name| *name != current.name) {
                return Err(IacError::Description(format!(
                    "workload {vmid} should be absent, but now it is another one with the name \
                     '{}'",
                    current.name
                )));
            }
            let work = Work::DeleteWorkload(Box::new(current.clone()));
            let mut step = Step::workload(StepAction::Delete, *vmid, &current.name, work);
            step.details = vec!["delete it with all its data".to_owned()];
            return Ok(Some(step));
        }
        (WorkloadEntry::Present(spec), None) => {
            let work = Work::CreateWorkload(spec.clone());
            let mut step = Step::workload(StepAction::Create, spec.vmid, &spec.name, work);
            let mut details = format!("{} vCPUs, {} MiB of memory", spec.vcpus, spec.memory_mib);
            if let Some(node) = &spec.node {
                details += &format!(", on the host {node}");
            }
            step.details = vec![details];
            return Ok(Some(step));
        }
        (WorkloadEntry::Present(spec), Some(current)) => (spec, current),
    };
    let changes = spec.changes(current);
    let action = match changes.as_slice() {
        [] => return Ok(None),
        [Change::Replace(_), ..] => StepAction::Replace,
        _ => StepAction::Update,
    };
    let details = changes.iter().map(Change::describe).collect();
    let work = Work::ChangeWorkload {
        spec: spec.clone(),
        current: Box::new(current.clone()),
        changes,
    };
    let mut step = Step::workload(action, spec.vmid, &current.name, work);
    step.details = details;
    Ok(Some(step))
}

fn setting_step(
    setting: &SettingRef,
    wanted: Option<&Value>,
    current: Option<&Value>,
) -> Result<Option<Step>, IacError> {
    let (action, work) = match (wanted, current) {
        (None, None) => return Ok(None),
        (None, Some(_)) if setting.deletion().is_none() => {
            return Err(IacError::Description(format!(
                "{setting} cannot be deleted"
            )));
        }
        (None, Some(_)) => (StepAction::Delete, Work::DeleteSetting(setting.clone())),
        (Some(wanted), Some(current)) if is_settled(wanted, current) => return Ok(None),
        (Some(wanted), current) => {
            let action = match current {
                Some(_) => StepAction::Update,
                None => StepAction::Create,
            };
            (action, Work::PutSetting(setting.clone(), wanted.clone()))
        }
    };
    let details = match (wanted, current) {
        (Some(Value::Object(wanted)), Some(current)) => {
            let current = |name| current.get(name).unwrap_or(&Value::Null);
            let changed = wanted.iter().filter(|(name, v)| !is_met(v, current(*name)));
            changed.map(|(name, _)| format!("change {name}")).collect()
        }
        _ => Vec::new(),
    };
    Ok(Some(Step {
        action,
        what: setting.to_string(),
        details,
        work,
    }))
}

/// Does what was planned and stops at the first failure. Data that the description still wants is
/// only destroyed if `allow_data_loss` is set. `keep_key` gets the recovery key of every new
/// repository right away, because nobody can ask for it later.
pub async fn apply(
    context: Context<'_>,
    plan: &Plan,
    allow_data_loss: bool,
    mut keep_key: impl FnMut(&str, &str),
) -> Result<(), IacError> {
    // Before anything has changed.
    if !allow_data_loss && let Some(step) = plan.steps.iter().find(|step| step.loses_data()) {
        return Err(IacError::NotAllowed(format!(
            "{}: this would {}",
            step.what,
            step.details.join(", and ")
        )));
    }
    for step in &plan.steps {
        (context.notify)(&format!("{}: {}", step.what, verb(step.action)));
        let failed = |source| IacError::Step {
            what: step.what.clone(),
            source,
        };
        if let Some(key) = work_on(context, &step.work).await.map_err(failed)? {
            keep_key(&step.what, &key);
        }
    }
    Ok(())
}

fn verb(action: StepAction) -> &'static str {
    match action {
        StepAction::Create => "creating",
        StepAction::Update => "changing",
        StepAction::Replace => "replacing",
        StepAction::Delete => "deleting",
    }
}

async fn work_on(context: Context<'_>, work: &Work) -> Result<Option<String>, ClientError> {
    match work {
        Work::CreateWorkload(spec) => {
            context.create_workload(spec).await?;
        }
        Work::ChangeWorkload {
            spec,
            current,
            changes,
        } => {
            context.change_workload(spec, current, changes).await?;
        }
        Work::DeleteWorkload(workload) => context.delete_workload(workload).await?,
        Work::DeleteSetting(setting) => context.delete_setting(setting).await?,
        Work::PutSetting(setting, value) => {
            let answer = setting.put(context.client, value).await?;
            return Ok(recovery_key(&answer));
        }
    }
    Ok(None)
}

pub(crate) fn recovery_key(answer: &Value) -> Option<String> {
    let key = answer.get("recovery_key")?.as_str()?;
    Some(key.to_owned())
}

fn on(vmid: u32, method: Method, rest: &[&str]) -> ApiRequest {
    let vmid = vmid.to_string();
    let path: Vec<&str> = ["workloads", &vmid]
        .into_iter()
        .chain(rest.iter().copied())
        .collect();
    ApiRequest::new(method, &path)
}

impl Context<'_> {
    /// Sends a request and waits until everything it began is done.
    pub async fn run(&self, request: &ApiRequest) -> Result<Value, ClientError> {
        let answer = self.client.call(request).await?;
        let mut last = u64::MAX;
        let report = |task: &whiter_client::Task| {
            let tenth = (task.done_bytes * 10).checked_div(task.total_bytes);
            if let Some(tenth) = tenth.filter(|tenth| *tenth != last) {
                last = tenth;
                (self.notify)(&format!("{}: {}%", task.action, tenth.min(10) * 10));
            }
        };
        self.client.finish(answer, report).await
    }

    pub async fn run_guarded(&self, guarded: &Guarded) -> Result<Value, ClientError> {
        let notify = |ticket: &whiter_client::JitApproval| {
            let who = if ticket.self_approval {
                "you or another administrator approve"
            } else {
                "somebody else approves"
            };
            (self.notify)(&format!(
                "waiting until {who} {} on {} (request {})",
                ticket.action, ticket.target, ticket.id
            ));
            if ticket.self_approval {
                (self.notify)(
                    "this cluster lets administrators approve their own requests: answer it in \
                     an app or with 'whiterctl approvals approve', or run whiterctl with \
                     --approve-own",
                );
            }
        };
        self.client
            .call_guarded(guarded, self.consent, notify)
            .await
    }

    /// Creates a workload and returns it.
    pub async fn create_workload(&self, spec: &WorkloadSpec) -> Result<Workload, ClientError> {
        let body = spec
            .creation()
            .map_err(|err| ClientError::Profile(err.to_string()))?;
        self.run(&ApiRequest::new(Method::POST, &["workloads"]).body(body))
            .await?;
        self.client.workload(spec.vmid).await
    }

    pub async fn delete_workload(&self, workload: &Workload) -> Result<(), ClientError> {
        self.run_guarded(&Guarded::delete(workload)).await?;
        Ok(())
    }

    pub async fn delete_setting(&self, setting: &SettingRef) -> Result<(), ClientError> {
        match setting.deletion() {
            Some(Deletion::Plain(request)) => self.client.call(&request).await?,
            Some(Deletion::Guarded(guarded)) => self.run_guarded(&guarded).await?,
            None => {
                return Err(ClientError::Profile(format!("{setting} cannot be deleted")));
            }
        };
        Ok(())
    }

    /// Makes the changes that [`WorkloadSpec::changes`] found and returns the workload as it is
    /// then.
    pub async fn change_workload(
        &self,
        spec: &WorkloadSpec,
        current: &Workload,
        changes: &[Change],
    ) -> Result<Workload, ClientError> {
        let vmid = current.vmid;
        for change in changes {
            (self.notify)(&format!("workload {vmid}: {}", change.describe()));
            self.change(spec, current, change).await?;
        }
        self.client.workload(vmid).await
    }

    async fn change(
        &self,
        spec: &WorkloadSpec,
        current: &Workload,
        change: &Change,
    ) -> Result<(), ClientError> {
        let vmid = current.vmid;
        let invalid = |err: serde_json::Error| ClientError::Profile(err.to_string());
        let request = match change {
            Change::Replace(_) => {
                self.delete_workload(current).await?;
                self.create_workload(spec).await?;
                return Ok(());
            }
            Change::Stop => {
                self.run_guarded(&Guarded::stop(current, false)).await?;
                return Ok(());
            }
            Change::DetachDisk(disk) => {
                self.run_guarded(&Guarded::detach_disk(current, disk))
                    .await?;
                return Ok(());
            }
            Change::GrowDisk { disk, size_gib } => {
                let body = Value::from_iter([("size_gib", *size_gib)]);
                on(vmid, Method::PUT, &["disks", disk, "size"]).body(body)
            }
            Change::MoveDisk { disk, pool } => return self.move_disk(vmid, disk, pool).await,
            Change::Limits { vcpus, memory_mib } => {
                let memory = [
                    ("value", Value::from(*memory_mib)),
                    ("unit", Value::from("MB")),
                ];
                on(vmid, Method::PUT, &["limits"]).body(Value::from_iter([
                    ("vcpus", Value::from(*vcpus)),
                    ("memory", Value::from_iter(memory)),
                ]))
            }
            Change::Memory { target_mib } => {
                let body = Value::from_iter([("target_mib", *target_mib)]);
                on(vmid, Method::PUT, &["memory"]).body(body)
            }
            Change::Firewall(firewall) => {
                let body = serde_json::to_value(firewall).map_err(invalid)?;
                on(vmid, Method::PUT, &["firewall"]).body(body)
            }
            Change::Labels(labels) => {
                let body = serde_json::to_value(labels).map_err(invalid)?;
                on(vmid, Method::PUT, &["labels"]).body(body)
            }
            Change::Stack(stack) => {
                let mut body = serde_json::to_value(stack).map_err(invalid)?;
                if let Value::Object(fields) = &mut body {
                    // It cannot change any more.
                    fields.remove("disk");
                }
                on(vmid, Method::PUT, &["stack"]).body(body)
            }
            Change::DetachDevice(device) => on(vmid, Method::DELETE, &["devices", device]),
            Change::UpdateDevice { device, settings } => {
                on(vmid, Method::PATCH, &["devices", device]).body(settings.clone())
            }
            Change::Attach(device) => {
                let body = serde_json::to_value::<&DeviceSpec>(device).map_err(invalid)?;
                on(vmid, Method::POST, &["devices"]).body(body)
            }
            Change::Migrate { to } => {
                // Being offline for a moment is worse than having to say so.
                let allow_restart = !is_running(current.status);
                on(vmid, Method::POST, &["migrate"]).body(Value::from_iter([
                    ("to", Value::from(to.as_str())),
                    ("allow_restart", Value::from(allow_restart)),
                ]))
            }
            Change::Start => on(vmid, Method::POST, &["start"]),
        };
        self.run(&request).await?;
        Ok(())
    }

    /// Moves have a progress of their own instead of a task.
    async fn move_disk(&self, vmid: u32, disk: &str, pool: &str) -> Result<(), ClientError> {
        let path = ["disks", disk, "move"];
        let body = Value::from_iter([("target_pool", pool)]);
        let mut progress = self
            .client
            .call(&on(vmid, Method::POST, &path).body(body))
            .await?;
        loop {
            match progress.get("state").and_then(Value::as_str) {
                Some("completed") => return Ok(()),
                Some("starting" | "mirroring") => {}
                state => {
                    let state = state.unwrap_or("lost");
                    let message = format!("the move of {disk} to {pool} has {state}");
                    return Err(ClientError::TaskFailed(message));
                }
            }
            tokio::time::sleep(POLL).await;
            progress = self.client.call(&on(vmid, Method::GET, &path)).await?;
        }
    }
}
