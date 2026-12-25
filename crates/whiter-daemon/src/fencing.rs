//! Makes sure that the important workloads of this host are gone before other hosts start them.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use tokio::sync::watch;
use tracing::error;
use whiter_api::AppState;

const INTERVAL: Duration = Duration::from_secs(1);
#[cfg(target_os = "linux")]
/// Together these have to be shorter than the time other hosts wait after the end of the lease.
const RESET_AFTER: Duration = Duration::from_secs(10);
#[cfg(target_os = "linux")]
const HEALTHY_FOR: Duration = Duration::from_secs(5);
/// The shortest grace period that leaves enough time for the watchdog.
pub const MIN_GRACE_SECS: u64 = 18;

/// Resets the host if it cannot be trusted any more. Only armed while there is something to guard.
struct Guard {
    device: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    armed: Option<whiter_host::Watchdog>,
}

impl Guard {
    fn new(device: Option<PathBuf>) -> Self {
        Self {
            device,
            #[cfg(target_os = "linux")]
            armed: None,
        }
    }

    #[cfg(target_os = "linux")]
    fn update(&mut self, is_needed: bool, is_healthy: bool) -> anyhow::Result<()> {
        let Some(device) = &self.device else {
            return Ok(());
        };
        if !is_needed {
            self.armed = None;
        } else if let Some(watchdog) = &self.armed {
            if is_healthy {
                watchdog.confirm(HEALTHY_FOR);
            }
        } else {
            let watchdog = whiter_host::Watchdog::arm(device, RESET_AFTER, HEALTHY_FOR)?;
            self.armed = Some(watchdog);
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    fn update(&mut self, _is_needed: bool, _is_healthy: bool) -> anyhow::Result<()> {
        match &self.device {
            Some(_) => anyhow::bail!("watchdogs are only supported on Linux"),
            None => Ok(()),
        }
    }
}

/// Fails if the watchdog cannot be used.
pub fn check_watchdog(device: &std::path::Path) -> anyhow::Result<()> {
    Guard::new(Some(device.to_owned())).update(true, true)
}

/// On a thread of its own, so that nothing the daemon waits for can delay it.
pub fn start(
    state: AppState,
    watchdog: Option<PathBuf>,
    end: watch::Receiver<bool>,
) -> anyhow::Result<std::thread::JoinHandle<()>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to prepare the fencing thread")?;
    std::thread::Builder::new()
        .name("whiter-fencing".to_owned())
        .spawn(move || runtime.block_on(guard(state, watchdog, end)))
        .context("failed to start the fencing thread")
}

async fn guard(state: AppState, watchdog: Option<PathBuf>, mut end: watch::Receiver<bool>) {
    let mut guard = Guard::new(watchdog);
    let mut has_failed = false;
    loop {
        let fenced = state.fence().await;
        if let Err(err) = &fenced {
            error!(error = %err, "important workloads of this host could not be stopped");
        }
        // Without an answer there may be something.
        let is_needed = state.needs_guarding().await.unwrap_or(true);
        if let Err(err) = guard.update(is_needed, fenced.is_ok())
            && !std::mem::replace(&mut has_failed, true)
        {
            error!(error = %err, "the watchdog has failed, so nobody watches over this host");
            if let Err(err) = state.leave_guard(false).await {
                error!(error = %err, "the cluster does not know that");
            }
        }
        tokio::select! {
            _ = end.wait_for(|end| *end) => break,
            () = tokio::time::sleep(INTERVAL) => {}
        }
    }
}
