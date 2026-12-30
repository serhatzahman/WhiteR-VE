//! Ends everything in time when the power fails.
//!
//! Stopping workloads this way does not count as a wish of people, so they start again together
//! with the host.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{error, info, warn};
use uuid::Uuid;
use whiter_core::{
    CoreError, CoreResult, NoticeKind, Records, StopMode, UpsSettings, UpsSource, UpsStatus,
    Workload,
};
use whiter_ha::{Priority, WorkloadPolicy};

use crate::AppState;
use crate::auth::AuthContext;
use crate::cluster::done;
use crate::error::ApiError;
use crate::handlers::cluster::administer;

/// How long a workload may take to end.
const STOP_TIMEOUT_SECS: u64 = 90;
const FORCE_TIMEOUT_SECS: u64 = 10;
/// The way to the device can fail together with the power.
const SILENCE: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Watched {
    last: Option<Result<UpsStatus, String>>,
    /// Since when the host has lived on the battery.
    since: Option<Instant>,
    /// Since when the device has not answered.
    silent: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Nothing,
    PowerLost,
    PowerBack,
    ShutDown,
}

impl Watched {
    fn next(
        &mut self,
        settings: &UpsSettings,
        reading: Result<UpsStatus, String>,
        now: Instant,
    ) -> Step {
        let was_on_battery = self.since.is_some();
        let step = match &reading {
            Ok(status) => {
                self.silent = None;
                if !status.on_battery {
                    self.since = None;
                    // The battery may still be low for a while after the power is back.
                    if status.asks_to_end {
                        Step::ShutDown
                    } else if was_on_battery {
                        Step::PowerBack
                    } else {
                        Step::Nothing
                    }
                } else {
                    let since = *self.since.get_or_insert(now);
                    let waited = now.duration_since(since).as_secs();
                    let charge = status.charge_pct;
                    let is_over = settings
                        .after_secs
                        .is_some_and(|max| waited >= u64::from(max))
                        || charge.is_some_and(|charge| charge <= settings.min_charge_pct)
                        || status.is_low
                        || status.asks_to_end;
                    match (is_over, was_on_battery) {
                        (true, _) => Step::ShutDown,
                        (false, false) => Step::PowerLost,
                        (false, true) => Step::Nothing,
                    }
                }
            }
            Err(_) => {
                let silent = *self.silent.get_or_insert(now);
                if was_on_battery && now.duration_since(silent) >= SILENCE {
                    Step::ShutDown
                } else {
                    Step::Nothing
                }
            }
        };
        self.last = Some(reading);
        step
    }
}

#[derive(Default)]
pub(crate) struct UpsRuntime {
    watched: Mutex<Watched>,
    /// Nothing starts any more.
    closing: AtomicBool,
}

impl UpsRuntime {
    fn watched(&self) -> std::sync::MutexGuard<'_, Watched> {
        // No critical section leaves the data half-updated, so poisoning carries no meaning.
        self.watched.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }
}

impl AppState {
    fn ups_settings(&self) -> CoreResult<Option<UpsSettings>> {
        self.store.record(&self.node)
    }

    /// Whether this host watches a battery.
    pub(crate) fn has_ups(&self) -> CoreResult<bool> {
        Ok(self.ups_settings()?.is_some())
    }

    /// Looks at the battery of this host, and ends everything if it does not last much longer.
    /// Call this regularly.
    pub async fn watch_power(&self, now: Instant) -> CoreResult<()> {
        let runtime = &self.runtime.ups;
        let (Some(settings), Some(host)) = (self.ups_settings()?, &self.host) else {
            return Ok(());
        };
        if runtime.is_closing() {
            return Ok(());
        }
        let reading = host.ups_status(&settings.source).await;
        let reading = reading.map_err(|err| err.to_string());
        let charge_pct = reading.as_ref().ok().and_then(|status| status.charge_pct);
        let step = runtime.watched().next(&settings, reading, now);
        let node = self.node.clone();
        match step {
            Step::Nothing => {}
            Step::PowerLost => {
                warn!("this host lives on its battery");
                self.note("*", &NoticeKind::PowerLost { node, charge_pct });
            }
            Step::PowerBack => {
                info!("the power is back");
                self.note("*", &NoticeKind::PowerBack { node });
            }
            Step::ShutDown => {
                error!("the battery does not last much longer, so this host ends");
                self.note("*", &NoticeKind::PoweringOff { node, charge_pct });
                runtime.closing.store(true, Ordering::SeqCst);
                let result = self.close_down(&settings).await;
                if result.is_err() {
                    // Another try is better than none.
                    runtime.closing.store(false, Ordering::SeqCst);
                }
                return result;
            }
        }
        Ok(())
    }

    /// Stops all workloads of this host, the least important ones first, each one properly if it
    /// lets itself. Returns those that ran. For the time before the host itself ends.
    async fn stop_before_power_off(&self) -> CoreResult<Vec<(u32, Uuid)>> {
        let running = self.hypervisor.list_running().await?;
        let policies: Vec<WorkloadPolicy> = self.store.records()?;
        let mut groups: BTreeMap<Priority, Vec<Workload>> = BTreeMap::new();
        for workload in self.store.list_workloads()? {
            if workload.node != self.node || !running.contains(&workload.vmid) {
                continue;
            }
            let policy = policies.iter().find(|p| p.workload == workload.id);
            let priority = policy.map(|policy| policy.priority).unwrap_or_default();
            groups.entry(priority).or_default().push(workload);
        }
        for workloads in groups.values() {
            let stops = workloads.iter().map(|workload| self.end(workload));
            futures_util::future::join_all(stops).await;
        }
        let stopped = groups.values().flatten();
        Ok(stopped
            .map(|workload| (workload.vmid, workload.id))
            .collect())
    }

    /// Like [`Self::stop_before_power_off`], for a host that is shut down by its operating system.
    /// Returns what [`Self::start_again`] needs after the next start.
    pub async fn stop_for_shutdown(&self) -> CoreResult<String> {
        let stopped = self.stop_before_power_off().await?;
        let lines = stopped.iter().map(|(vmid, id)| format!("{vmid} {id}\n"));
        Ok(lines.collect())
    }

    /// Stops all workloads, the least important ones first, and then the host.
    async fn close_down(&self, settings: &UpsSettings) -> CoreResult<()> {
        self.stop_before_power_off().await?;
        let host = self.host.as_ref();
        let host = host.ok_or_else(|| CoreError::Unsupported("there is no host".to_owned()))?;
        if settings.cut_outlets
            && let Err(err) = host.cut_ups_outlets(&settings.source).await
        {
            warn!(error = %err, "the UPS keeps its outlets on");
        }
        host.shut_down().await
    }

    async fn end(&self, workload: &Workload) {
        let (vmid, id) = (workload.vmid, workload.id);
        let hypervisor = &self.hypervisor;
        for (mode, timeout) in [
            (StopMode::Graceful, STOP_TIMEOUT_SECS),
            (StopMode::Force, FORCE_TIMEOUT_SECS),
        ] {
            match hypervisor.stop_workload(vmid, id, mode, timeout).await {
                Ok(()) => return,
                Err(err) => warn!(vmid, error = %err, "a workload does not end"),
            }
        }
    }
}

#[derive(Serialize)]
pub(crate) struct UpsView {
    settings: Option<UpsSettings>,
    status: Option<UpsStatus>,
    /// Why nothing is known about the device.
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
    /// For how long the host has lived on the battery.
    #[serde(skip_serializing_if = "Option::is_none")]
    on_battery_secs: Option<u64>,
}

pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<UpsView>, ApiError> {
    auth.require_admin()?;
    let settings = state.ups_settings()?;
    let watched = state.runtime.ups.watched();
    let last = watched.last.clone().filter(|_| settings.is_some());
    let (status, problem) = match last {
        Some(Ok(status)) => (Some(status), None),
        Some(Err(problem)) => (None, Some(problem)),
        None => (None, None),
    };
    Ok(Json(UpsView {
        settings,
        status,
        problem,
        on_battery_secs: watched.since.map(|since| since.elapsed().as_secs()),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpsRequest {
    source: UpsSource,
    #[serde(default)]
    after_secs: Option<u32>,
    min_charge_pct: u8,
    #[serde(default)]
    cut_outlets: bool,
}

/// Watches a device from now on. It has to answer first.
pub(crate) async fn put(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<UpsRequest>,
) -> Result<Json<UpsView>, ApiError> {
    let settings = UpsSettings {
        node: state.node.clone(),
        source: req.source,
        after_secs: req.after_secs,
        min_charge_pct: req.min_charge_pct,
        cut_outlets: req.cut_outlets,
    };
    settings.validate()?;
    let target = format!("node/{}", state.node);
    administer(state, auth, "host.ups.put", target, |state| async move {
        let host = state.require_host()?;
        let status = host.ups_status(&settings.source).await?;
        state.store.put_record(&settings)?;
        *state.runtime.ups.watched() = Watched {
            last: Some(Ok(status.clone())),
            ..Watched::default()
        };
        Ok(Json(UpsView {
            settings: Some(settings),
            status: Some(status),
            problem: None,
            on_battery_secs: None,
        }))
    })
    .await
}

pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Value>, ApiError> {
    let target = format!("node/{}", state.node);
    administer(state, auth, "host.ups.delete", target, |state| async move {
        let node = state.node.clone();
        state.store.delete_record::<UpsSettings>(&node)?;
        *state.runtime.ups.watched() = Watched::default();
        state.require_host()?.forget_ups().await?;
        Ok(done())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(after_secs: Option<u32>) -> UpsSettings {
        UpsSettings {
            node: "a".to_owned(),
            source: UpsSource::Server {
                address: "nas".to_owned(),
                name: "ups".to_owned(),
            },
            after_secs,
            min_charge_pct: 30,
            cut_outlets: false,
        }
    }

    fn reading(on_battery: bool, charge: u8) -> Result<UpsStatus, String> {
        Ok(UpsStatus {
            on_battery,
            charge_pct: Some(charge),
            ..UpsStatus::default()
        })
    }

    #[test]
    fn the_host_ends_when_time_or_charge_run_out() {
        let start = Instant::now();
        let after = |secs| start + Duration::from_secs(secs);
        let timed = settings(Some(300));
        let mut watched = Watched::default();
        let mut next = |reading, secs| watched.next(&timed, reading, after(secs));
        assert_eq!(next(reading(false, 100), 0), Step::Nothing);
        assert_eq!(next(reading(true, 100), 10), Step::PowerLost);
        assert_eq!(next(reading(true, 90), 300), Step::Nothing);
        // A short return of the power starts the clock again.
        assert_eq!(next(reading(false, 90), 305), Step::PowerBack);
        assert_eq!(next(reading(true, 90), 310), Step::PowerLost);
        assert_eq!(next(reading(true, 80), 609), Step::Nothing);
        assert_eq!(next(reading(true, 80), 610), Step::ShutDown);

        let patient = settings(None);
        let mut watched = Watched::default();
        let mut next = |reading, secs| watched.next(&patient, reading, after(secs));
        assert_eq!(next(reading(true, 31), 0), Step::PowerLost);
        assert_eq!(next(reading(true, 31), 90_000), Step::Nothing);
        assert_eq!(next(reading(true, 30), 90_001), Step::ShutDown);
    }

    #[test]
    fn a_silent_device_counts_only_without_power() {
        let start = Instant::now();
        let after = |secs| start + Duration::from_secs(secs);
        let settings = settings(None);
        let silent = || Err("no answer".to_owned());
        let mut watched = Watched::default();
        let mut next = |reading, secs| watched.next(&settings, reading, after(secs));
        assert_eq!(next(silent(), 0), Step::Nothing);
        assert_eq!(next(silent(), 900), Step::Nothing);
        assert_eq!(next(reading(true, 90), 901), Step::PowerLost);
        assert_eq!(next(silent(), 910), Step::Nothing);
        assert_eq!(next(silent(), 969), Step::Nothing);
        assert_eq!(next(silent(), 970), Step::ShutDown);
    }

    #[test]
    fn low_batteries_and_requests_of_others_count_at_once() {
        let settings = settings(Some(3600));
        let low = |on_battery, asks_to_end| {
            Ok(UpsStatus {
                on_battery,
                is_low: true,
                asks_to_end,
                ..UpsStatus::default()
            })
        };
        for (reading, expected) in [
            (low(true, false), Step::ShutDown),
            (low(false, true), Step::ShutDown),
            // The power is back, and the battery charges.
            (low(false, false), Step::Nothing),
        ] {
            let step = Watched::default().next(&settings, reading, Instant::now());
            assert_eq!(step, expected);
        }
    }
}
