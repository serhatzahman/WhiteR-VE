//! Newer images for the services of stacks: finds them, tells people about them, and installs
//! them in a way that can go wrong without harm.
//!
//! Before an update, the disk of the stack is kept in a snapshot. It contains the volumes, the
//! images, and how the services were deployed. If the services do not run afterwards, the stack
//! goes back to it by itself.

use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tracing::{info, warn};
use uuid::Uuid;
use whiter_core::{
    CoreError, CoreResult, ImageUpdate, NoticeKind, Record, Records, ServiceStatus, Snapshot,
    SnapshotContent, SnapshotState, StackConfig, StopMode, Workload, WorkloadKind, WorkloadStatus,
};

use crate::AppState;
use crate::auth::AuthContext;
use crate::copies::now_text;
use crate::error::ApiError;
use crate::handlers::containers::read_stack_secrets;
use crate::handlers::snapshots::{disks_of, drop_locked, restore_locked, take_locked};
use crate::handlers::workloads::{load_operable, start_defined, store_status};

const INTERVAL: TimeDelta = TimeDelta::hours(24);
const RETRY: TimeDelta = TimeDelta::hours(6);
/// Only one update of a stack goes on at a time, so its snapshot always has the same name.
const SNAPSHOT: &str = "before-update";
const STOP_TIMEOUT_SECS: u64 = 30;
const POLL: Duration = Duration::from_secs(1);
/// Services have to run for this long to count as working.
const SETTLING: Duration = Duration::from_secs(10);
/// And they must do so within this time.
const PATIENCE: Duration = Duration::from_secs(180);
const MAX_RESTARTS: u32 = 3;

/// What is known about newer images of a stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AppUpdates {
    workload: Uuid,
    checked_utc: String,
    /// Services with a newer image.
    #[serde(default)]
    images: Vec<ImageUpdate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

impl Record for AppUpdates {
    const KIND: &'static str = "app_updates";

    fn key(&self) -> String {
        self.workload.to_string()
    }
}

impl AppUpdates {
    fn is_due(&self, now: DateTime<Utc>) -> bool {
        let interval = match self.problem {
            Some(_) => RETRY,
            None => INTERVAL,
        };
        let checked = DateTime::parse_from_rfc3339(&self.checked_utc);
        checked.map_or(true, |checked| {
            now.signed_duration_since(checked).abs() >= interval
        })
    }
}

fn condition(workload: Uuid) -> String {
    format!("app_update/{workload}")
}

/// How the services are doing compared with before.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Working,
    /// It may still become better.
    Unsure(String),
    Broken(String),
}

fn is_working(service: &ServiceStatus) -> bool {
    let is_done = service.state == "exited" && service.exit_code == Some(0);
    let is_healthy = matches!(service.health.as_deref(), None | Some("healthy"));
    is_done || (service.state == "running" && is_healthy)
}

/// Services that did not work before the update cannot be used to judge it.
fn judge(before: &[ServiceStatus], now: &[ServiceStatus]) -> Verdict {
    let mut unsure = None;
    for service in now {
        let earlier = before.iter().find(|earlier| earlier.name == service.name);
        if is_working(service) || earlier.is_some_and(|earlier| !is_working(earlier)) {
            continue;
        }
        let name = &service.name;
        let restarts = earlier.map_or(0, |earlier| earlier.restarts);
        let has_ended = service.state == "exited";
        if has_ended || service.restarts.saturating_sub(restarts) >= MAX_RESTARTS {
            let code = service.exit_code.unwrap_or(-1);
            return Verdict::Broken(format!("service {name} has ended with code {code}"));
        }
        if service.health.as_deref() == Some("unhealthy") {
            return Verdict::Broken(format!("service {name} reports that it does not work"));
        }
        let state = service.error.as_ref().unwrap_or(&service.state);
        unsure.get_or_insert_with(|| format!("service {name} is not ready: {state}"));
    }
    unsure.map_or(Verdict::Working, Verdict::Unsure)
}

/// What an update has done.
#[derive(Debug, Serialize)]
pub(crate) struct Updated {
    #[serde(flatten)]
    workload: Workload,
    /// There because the storage could not delete it while the stack runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    kept_snapshot: Option<&'static str>,
}

impl From<Workload> for Updated {
    fn from(workload: Workload) -> Self {
        Self {
            workload,
            kept_snapshot: None,
        }
    }
}

impl AppState {
    async fn find_newer_images(
        &self,
        workload: &Workload,
        stack: &StackConfig,
    ) -> Result<Vec<ImageUpdate>, ApiError> {
        let secrets = read_stack_secrets(self, &workload.project_id, stack).await?;
        let (vmid, id) = (workload.vmid, workload.id);
        Ok(self
            .hypervisor
            .newer_images(vmid, id, stack, &secrets)
            .await?)
    }

    /// Asks the registries now, and remembers the answer.
    async fn check_app(&self, workload: &Workload) -> Result<AppUpdates, ApiError> {
        let Some(stack) = &workload.stack else {
            return Err(ApiError::Conflict(format!(
                "workload {} is not a stack of services",
                workload.vmid
            )));
        };
        let key = workload.id.to_string();
        let known: Option<AppUpdates> = self.store.record(&key)?;
        let (images, problem) = match self.find_newer_images(workload, stack).await {
            Ok(images) => (images, None),
            // What was there before is still there.
            Err(err) => (
                known.map(|known| known.images).unwrap_or_default(),
                Some(err.public_message().to_owned()),
            ),
        };
        let updates = AppUpdates {
            workload: workload.id,
            checked_utc: now_text(),
            images,
            problem,
        };
        self.store.put_record(&updates)?;
        let (condition, project) = (condition(workload.id), &workload.project_id);
        if updates.images.is_empty() {
            self.end_condition(&condition, project, None)?;
        } else {
            let what = NoticeKind::AppUpdate {
                vmid: workload.vmid,
                name: workload.name.clone(),
            };
            self.begin_condition(&condition, project, &what)?;
        }
        Ok(updates)
    }

    /// Looks for newer images once a day, for one stack at a time. Call this regularly.
    pub(crate) async fn look_for_app_updates(&self) -> CoreResult<()> {
        // Those who do not want to be told about new versions of the server mean this as well.
        if self.updates.is_none() {
            return Ok(());
        }
        let known: Vec<AppUpdates> = self.store.records()?;
        let now = Utc::now();
        let is_due = |workload: &Workload| {
            let mut known = known.iter();
            let known = known.find(|known| known.workload == workload.id);
            workload.kind == WorkloadKind::OciCompose
                && workload.status == WorkloadStatus::Running
                && known.is_none_or(|known| known.is_due(now))
                && !self.runtime.is_busy(workload.vmid)
        };
        let workloads = self.local_workloads()?;
        let Some(workload) = workloads.into_iter().find(is_due) else {
            return Ok(());
        };
        match self.check_app(&workload).await {
            Ok(_) => Ok(()),
            Err(err) => Err(CoreError::Unavailable(err.public_message().to_owned())),
        }
    }

    pub(crate) fn forget_app_updates(&self, workload: &Workload) -> CoreResult<()> {
        let key = workload.id.to_string();
        self.store.delete_record::<AppUpdates>(&key)?;
        self.end_condition(&condition(workload.id), &workload.project_id, None)
    }

    async fn stop_for_update(&self, workload: Workload) -> Result<Workload, ApiError> {
        let (vmid, id) = (workload.vmid, workload.id);
        let hypervisor = &self.hypervisor;
        hypervisor
            .stop_workload(vmid, id, StopMode::Graceful, STOP_TIMEOUT_SECS)
            .await?;
        store_status(self, workload, WorkloadStatus::Stopped)
    }

    async fn keep_before_update(
        &self,
        workload: &Workload,
        username: &str,
    ) -> Result<Snapshot, ApiError> {
        let known = self.snapshots_of(workload.id)?;
        known.ensure_not_restoring()?;
        if known.find(SNAPSHOT).is_ok() {
            drop_locked(self, workload, SNAPSHOT).await?;
        }
        let snapshot = Snapshot {
            name: SNAPSHOT.to_owned(),
            description: String::new(),
            created_at: Utc::now(),
            created_by: username.to_owned(),
            state: SnapshotState::Incomplete,
            content: SnapshotContent::PowerLoss,
            disks: disks_of(workload),
            stack: workload.stack.clone(),
        };
        take_locked(self, workload, snapshot).await
    }

    /// Waits until it is clear whether the services work.
    async fn watch_update(
        &self,
        workload: &Workload,
        before: &[ServiceStatus],
    ) -> Result<(), String> {
        let begun = Instant::now();
        let mut working_since = None;
        loop {
            let (vmid, id) = (workload.vmid, workload.id);
            let services = self.hypervisor.service_status(vmid, id).await;
            let services = services.map_err(|err| err.to_string())?;
            let reason = match judge(before, &services) {
                Verdict::Working => {
                    let since = *working_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= SETTLING {
                        return Ok(());
                    }
                    None
                }
                Verdict::Unsure(reason) => {
                    working_since = None;
                    Some(reason)
                }
                Verdict::Broken(reason) => return Err(reason),
            };
            if let Some(reason) = reason.filter(|_| begun.elapsed() >= PATIENCE) {
                return Err(reason);
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Gives a stack back what it had before its update.
    async fn undo_update(
        &self,
        workload: &Workload,
        snapshot: &Snapshot,
    ) -> Result<Workload, ApiError> {
        let vmid = workload.vmid;
        let current = self.store.get_workload(vmid)?;
        let current = current
            .filter(|current| current.id == workload.id)
            .ok_or_else(|| ApiError::NotFound(format!("workload {vmid} not found")))?;
        let stopped = match current.status {
            WorkloadStatus::Stopped => current,
            _ => self.stop_for_update(current).await?,
        };
        let restored = restore_locked(self, stopped, snapshot).await?;
        let started = start_defined(self, restored).await?;
        if let Err(err) = drop_locked(self, &started, SNAPSHOT).await {
            info!(vmid, error = %err, "the snapshot of an update stays for now");
        }
        Ok(started)
    }

    /// Replaces the images of a stack that the caller has locked. If it runs, it does so
    /// afterwards as well, with the new images or with those it had.
    pub(crate) async fn update_safely(
        &self,
        workload: Workload,
        stack: StackConfig,
        username: &str,
    ) -> Result<Updated, ApiError> {
        let (vmid, id) = (workload.vmid, workload.id);
        let mut secrets = read_stack_secrets(self, &workload.project_id, &stack).await?;
        secrets.refresh_images = true;
        let deploy = || self.hypervisor.deploy_stack(vmid, id, &stack, &secrets);
        if workload.status != WorkloadStatus::Running {
            // Nobody could tell whether it works.
            deploy().await?;
            self.forget_app_updates(&workload)?;
            return Ok(workload.into());
        }
        let before = self.hypervisor.service_status(vmid, id).await?;
        let (workload, snapshot) = match self.keep_before_update(&workload, username).await {
            // Some storage can only do this while nothing uses the disk.
            Err(ApiError::Conflict(_)) => {
                let stopped = self.stop_for_update(workload).await?;
                let kept = self.keep_before_update(&stopped, username).await;
                let started = start_defined(self, stopped).await?;
                (started, kept?)
            }
            kept => (workload, kept?),
        };
        let result = match deploy().await {
            Ok(()) => self.watch_update(&workload, &before).await,
            Err(err) => {
                // Usually an image could not be downloaded, and nothing has changed yet.
                let services = self.hypervisor.service_status(vmid, id).await;
                let is_unchanged =
                    services.is_ok_and(|services| judge(&before, &services) == Verdict::Working);
                if is_unchanged {
                    let _ = drop_locked(self, &workload, SNAPSHOT).await;
                    return Err(err.into());
                }
                Err(err.to_string())
            }
        };
        if let Err(reason) = result {
            warn!(vmid, reason, "a stack does not work after its update");
            let undone = self.undo_update(&workload, &snapshot).await;
            if let Err(err) = undone {
                let problem = err.public_message();
                return Err(ApiError::Conflict(format!(
                    "the update has failed ({reason}), and going back to the snapshot \
                     '{SNAPSHOT}' as well: {problem}"
                )));
            }
            let what = NoticeKind::UpdateUndone {
                vmid,
                name: workload.name.clone(),
                reason: reason.clone(),
            };
            self.note(&workload.project_id, &what);
            return Err(ApiError::Conflict(format!(
                "the update was taken back: {reason}"
            )));
        }
        self.forget_app_updates(&workload)?;
        let kept_snapshot = match drop_locked(self, &workload, SNAPSHOT).await {
            Ok(()) => None,
            Err(err) => {
                info!(vmid, error = %err, "the snapshot of an update stays for now");
                Some(SNAPSHOT)
            }
        };
        Ok(Updated {
            workload,
            kept_snapshot,
        })
    }
}

#[derive(Serialize)]
pub(crate) struct AppUpdatesView {
    vmid: u32,
    name: String,
    #[serde(flatten)]
    updates: AppUpdates,
}

/// Everything that is known about the stacks the caller may see.
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<AppUpdatesView>>, ApiError> {
    let known: Vec<AppUpdates> = state.store.records()?;
    let workloads = state.store.list_workloads()?;
    let visible = workloads
        .iter()
        .filter(|workload| auth.can_access_project(&workload.project_id));
    let views = visible.filter_map(|workload| {
        let updates = known.iter().find(|known| known.workload == workload.id)?;
        Some(AppUpdatesView {
            vmid: workload.vmid,
            name: workload.name.clone(),
            updates: updates.clone(),
        })
    });
    Ok(Json(views.collect()))
}

/// Asks the registries about one stack without waiting for the next day.
pub(crate) async fn check(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<AppUpdates>, ApiError> {
    let workload = load_operable(&state, &auth, vmid, "workload.check_updates")?;
    if workload.status != WorkloadStatus::Running {
        return Err(ApiError::Conflict(format!(
            "workload {vmid} has to run, because its images are on its disk"
        )));
    }
    state.check_app(&workload).await.map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(name: &str, state: &str, health: Option<&str>) -> ServiceStatus {
        ServiceStatus {
            name: name.to_owned(),
            image: "i".to_owned(),
            state: state.to_owned(),
            health: health.map(str::to_owned),
            exit_code: None,
            restarts: 0,
            error: None,
            ports: Vec::new(),
        }
    }

    #[test]
    fn only_what_worked_before_counts() {
        let running = service("web", "running", None);
        let ended = ServiceStatus {
            exit_code: Some(1),
            ..service("web", "exited", None)
        };
        let done = ServiceStatus {
            exit_code: Some(0),
            ..service("setup", "exited", None)
        };
        let before = [running.clone(), done.clone()];
        let after = |now: ServiceStatus| judge(&before, &[now, done.clone()]);
        assert_eq!(after(running.clone()), Verdict::Working);
        assert_eq!(
            after(service("web", "running", Some("healthy"))),
            Verdict::Working
        );
        for state in [
            service("web", "running", Some("starting")),
            service("web", "waiting", None),
            service("web", "restarting", None),
        ] {
            assert!(matches!(after(state), Verdict::Unsure(_)));
        }
        let restarted = ServiceStatus {
            restarts: 3,
            ..service("web", "restarting", None)
        };
        let unhealthy = service("web", "running", Some("unhealthy"));
        let ended = [ended];
        assert_eq!(judge(&ended, &ended), Verdict::Working);
        for state in ended.into_iter().chain([restarted, unhealthy]) {
            assert!(matches!(after(state), Verdict::Broken(_)));
        }
        let new = service("new", "waiting", None);
        assert!(matches!(judge(&before, &[new]), Verdict::Unsure(_)));
    }

    #[test]
    fn failed_checks_are_repeated_sooner() -> Result<(), chrono::ParseError> {
        let now = DateTime::parse_from_rfc3339("2027-01-02T00:00:00Z")?.to_utc();
        let checked = |hours: i64, problem: Option<&str>| {
            let updates = AppUpdates {
                workload: Uuid::nil(),
                checked_utc: (now - TimeDelta::hours(hours)).to_rfc3339(),
                images: Vec::new(),
                problem: problem.map(str::to_owned),
            };
            updates.is_due(now)
        };
        assert!(!checked(23, None));
        assert!(checked(24, None));
        assert!(!checked(5, Some("x")));
        assert!(checked(6, Some("x")));
        Ok(())
    }
}
