//! What a host does all the time besides answering requests.

use std::time::{Duration, Instant};

use tokio::sync::watch;
use tracing::{error, info, warn};
use whiter_core::{CoreResult, NodeStatus, SelfFencing, StoragePoolStatus};

use crate::AppState;

/// How often a host does its duties.
#[derive(Debug, Clone, Copy)]
pub struct Pace {
    /// Has to be much shorter than the lease of the cluster.
    pub heartbeat: Duration,
    /// For the decisions of the leader, and for restarting workloads.
    pub decisions: Duration,
    /// For everything that is not urgent.
    pub housekeeping: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            heartbeat: Duration::from_secs(5),
            decisions: Duration::from_secs(10),
            housekeeping: Duration::from_secs(60),
        }
    }
}

fn log(what: &str, result: CoreResult<()>) {
    if let Err(err) = result {
        warn!(what, error = %err, "a host could not do its duty");
    }
}

impl AppState {
    /// Takes part in the cluster, and restarts workloads that have to run. Never ends.
    ///
    /// [`AppState::fence`] is not part of this. It must not wait for anything else.
    pub async fn do_duties(
        &self,
        pools: watch::Receiver<Vec<StoragePoolStatus>>,
        self_fencing: SelfFencing,
        pace: Pace,
    ) {
        tokio::select! {
            () = self.report(pools, self_fencing, pace.heartbeat) => {}
            () = self.follow_cluster() => {}
            () = async {
                loop {
                    log("power", self.watch_power(Instant::now()).await);
                    tokio::time::sleep(pace.heartbeat).await;
                }
            } => {}
            () = async {
                loop {
                    tokio::time::sleep(pace.decisions).await;
                    self.lead().await;
                }
            } => {}
            () = async {
                loop {
                    tokio::time::sleep(pace.decisions).await;
                    log("restarts", self.keep_running().await);
                }
            } => {}
            () = async {
                loop {
                    log("energy", self.note_power());
                    log("updates", self.look_for_updates().await);
                    let fetch = crate::handlers::sysupdate::Fetch::WhenDue;
                    log("system updates", self.look_for_system_updates(fetch).await);
                    if self.has_contact() {
                        log("files", self.save_host_state().await);
                        log("app updates", self.look_for_app_updates().await);
                        log("leftovers", self.tidy_up().await);
                        log("recycle bin", self.empty_bin().await);
                        log("copies", self.replicate_due().await);
                        log("recoveries", self.care_for_recoveries().await);
                        log("backups", self.back_up_due().await);
                    }
                    tokio::time::sleep(pace.housekeeping).await;
                }
            } => {}
        }
    }

    /// Tells the leader again and again how this host is doing, which also renews its lease.
    async fn report(
        &self,
        pools: watch::Receiver<Vec<StoragePoolStatus>>,
        self_fencing: SelfFencing,
        interval: Duration,
    ) {
        let mut is_announced = false;
        let mut was_reached = true;
        loop {
            let known_pools = pools.borrow().clone();
            let status = self.sample_status(known_pools, self_fencing).await;
            let result = async {
                let status = status?;
                if !is_announced {
                    // Before the first lease, because the others rely on it from then on.
                    self.announce(&status)?;
                    is_announced = true;
                }
                match &self.cluster {
                    Some(cluster) => cluster.heartbeat(status).await,
                    None => Ok(()),
                }
            };
            match result.await {
                Ok(()) => {
                    if !was_reached {
                        info!("this host is in contact with the cluster again");
                    }
                    was_reached = true;
                }
                Err(err) => {
                    if was_reached {
                        warn!(error = %err, "this host cannot report to the cluster");
                    }
                    was_reached = false;
                }
            }
            tokio::time::sleep(interval).await;
        }
    }

    fn announce(&self, status: &NodeStatus) -> CoreResult<()> {
        let self_fencing = status.self_fencing;
        self.store.put_node(&status.node)?;
        let settings = self.node_settings(&self.node)?;
        if settings.self_fencing != self_fencing || settings.unguarded || settings.left {
            self.change_node(&self.node, |settings| {
                settings.self_fencing = self_fencing;
                settings.unguarded = false;
                settings.left = false;
            })?;
        }
        Ok(())
    }

    /// Prepares the end of the daemon. The important workloads go on, and the cluster knows that
    /// nobody watches over them. If the host itself is about to end, they are stopped and the
    /// others can start them at once.
    pub async fn leave_guard(&self, host_ends: bool) -> CoreResult<()> {
        if self.cluster.is_none() {
            return Ok(());
        }
        if host_ends {
            self.stop_guarded().await?;
            self.change_node(&self.node, |settings| settings.left = true)?;
            return Ok(());
        }
        if !self.needs_guarding().await? {
            return Ok(());
        }
        let noted = self.change_node(&self.node, |settings| settings.unguarded = true);
        if let Err(err) = noted {
            error!(error = %err, "the cluster does not know that this host ends, stopping its important workloads");
            self.stop_guarded().await?;
        }
        Ok(())
    }
}
