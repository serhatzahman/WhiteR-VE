//! Moves workloads to other hosts.
//!
//! The host that has the workload is in charge. It records the migration in the shared state,
//! sends everything to the other host, and then gives the workload away with a single change of
//! the shared state. Until that change nothing is lost if either host fails, and after it the
//! other host has everything it needs.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Notify;
use tracing::{debug, info, warn};
use uuid::Uuid;
use whiter_cluster::{Cluster, TUNNEL_PROTOCOL};
use whiter_core::{
    BoxedStream, CoreError, CoreResult, Migration, MigrationLink, MigrationOffer, Progress,
    Records, StopMode, Workload, WorkloadChange, WorkloadKind, WorkloadStatus,
    validate_migration_name,
};
use whiter_ha::Maintenance;

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::cluster::{FromPeer, done};
use crate::error::ApiError;
use crate::handlers::workloads::{audit_target, load_operable, store_status};
use crate::tasks::Task;

pub(crate) const ACTION_MIGRATE: &str = "workload.migrate";
const REASON: &str = "migration";
/// Containers and guests with a special CPU get this long to shut down before they move.
const STOP_TIMEOUT_SECS: u64 = 120;
const CATCH_UP_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_INTERVAL: Duration = Duration::from_secs(1);

fn migration_path(vmid: u32, id: Uuid) -> String {
    format!("/internal/v1/migrations/{vmid}/{id}")
}

/// Opens the connections of a migration to the host it goes to.
struct PeerLink {
    cluster: Arc<Cluster>,
    node: String,
    path: String,
}

#[async_trait]
impl MigrationLink for PeerLink {
    async fn connect(&self, channel: &str) -> CoreResult<BoxedStream> {
        validate_migration_name(channel)?;
        let path = format!("{}/channels/{channel}", self.path);
        let tunnel = self.cluster.open_tunnel(&self.node, &path).await?;
        Ok(Box::pin(tunnel))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MigrateRequest {
    pub(crate) to: String,
    /// Shut the workload down and start it on the other host if it cannot move while it runs.
    #[serde(default)]
    pub(crate) allow_restart: bool,
}

pub(crate) async fn migrate(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(req): Json<MigrateRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    state.require_cluster()?;
    let workload = load_operable(&state, &auth, vmid, ACTION_MIGRATE)?;
    let target = audit_target(&workload);
    // Where things run concerns everyone who uses the cluster.
    state.audit_denial(
        &auth,
        &workload.project_id,
        ACTION_MIGRATE,
        &target,
        auth.require_admin(),
    )?;
    let restarts = needs_restart(&state, &workload, &req.to)?;
    if restarts && !req.allow_restart {
        return Err(ApiError::Conflict(format!(
            "workload {vmid} cannot move to node '{}' while it runs, set 'allow_restart' or stop \
             it first",
            req.to
        )));
    }
    state.placement()?.check(vmid, &req.to, restarts)?;
    let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION_MIGRATE, &target)?;
    let tasks = state.runtime.tasks.clone();
    let id = workload.id;
    Ok(tasks.spawn(scope, |progress| async move {
        let _guard = state.runtime.lock_workload(vmid).await;
        state.migrate_locked(vmid, id, &req, progress).await
    }))
}

/// Whether a running workload has to be shut down for the move.
fn needs_restart(state: &AppState, workload: &Workload, to: &str) -> CoreResult<bool> {
    if workload.status != WorkloadStatus::Running {
        return Ok(false);
    }
    if workload.kind != WorkloadKind::KvmVm {
        return Ok(true);
    }
    Ok(!state.placement()?.has_right_cpu(workload.vmid, to))
}

/// Stops a migration that is under way. The workload stays where it is.
pub(crate) async fn cancel(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    const ACTION: &str = "workload.cancel_migration";
    let workload = load_operable(&state, &auth, vmid, ACTION)?;
    let scope = AuditScope::begin(
        &state,
        &auth,
        &workload.project_id,
        ACTION,
        &audit_target(&workload),
    )?;
    let is_running = state.runtime.migrations.cancel(vmid);
    scope.finish(if is_running {
        Ok(done())
    } else {
        Err(ApiError::Conflict(format!(
            "workload {vmid} is not being moved"
        )))
    })
}

impl AppState {
    async fn migrate_locked(
        &self,
        vmid: u32,
        id: Uuid,
        req: &MigrateRequest,
        progress: Arc<Progress>,
    ) -> Result<Workload, ApiError> {
        // Much can have happened while waiting for the lock.
        let current = self.store.get_workload(vmid)?;
        let mut workload = current
            .filter(|workload| workload.id == id && self.is_local(workload))
            .ok_or_else(|| ApiError::Conflict("the workload has gone in the meantime".into()))?;
        let to = &req.to;
        let restarts = needs_restart(self, &workload, to)?;
        self.placement()?.check(vmid, to, restarts)?;
        let mut disks = workload.vm.iter().flat_map(|vm| &vm.disks);
        if disks.any(|disk| self.runtime.disk_moves.is_active(id, &disk.id)) {
            return Err(ApiError::Conflict(
                "a disk of the workload is being moved to another pool".to_owned(),
            ));
        }
        if !restarts {
            return self.hand_over(workload, to, progress).await;
        }
        if !req.allow_restart {
            return Err(ApiError::Conflict(
                "the workload has been started in the meantime".to_owned(),
            ));
        }
        self.hypervisor
            .stop_workload(vmid, id, StopMode::Graceful, STOP_TIMEOUT_SECS)
            .await?;
        workload = store_status(self, workload, WorkloadStatus::Stopped)?;
        let path = format!("/api/v1/workloads/{vmid}/start");
        match self.hand_over(workload, to, progress).await {
            Ok(_) => self.call(to, Method::POST, &path, None, REASON).await,
            Err(err) => {
                // This lock is still held, so the usual way would wait forever.
                let state = self.clone();
                tokio::spawn(async move {
                    let node = state.node.clone();
                    let started = state.call::<Value>(&node, Method::POST, &path, None, REASON);
                    if let Err(err) = started.await {
                        warn!(vmid, error = %err, "failed to start a workload that could not move");
                    }
                });
                Err(err)
            }
        }
    }

    /// Moves a workload as it is, running or not.
    async fn hand_over(
        &self,
        workload: Workload,
        to: &str,
        progress: Arc<Progress>,
    ) -> Result<Workload, ApiError> {
        let cluster = Arc::clone(self.require_cluster()?);
        let (vmid, id) = (workload.vmid, workload.id);
        let mut offer = self.hypervisor.offer_migration(vmid, id).await?;
        let migration = Migration {
            id: Uuid::new_v4(),
            to: to.to_owned(),
            was: workload.status,
        };
        let path = migration_path(vmid, migration.id);
        let begun = self
            .commit(&workload, &WorkloadChange::MigrationBegun(migration))
            .await?;
        offer.workload = begun.clone();
        info!(vmid, to, live = offer.is_live(), "moving a workload");

        let cancelled = self.runtime.migrations.begin(vmid);
        let link = Arc::new(PeerLink {
            cluster,
            node: to.to_owned(),
            path: path.clone(),
        });
        let transfer = async {
            let body =
                serde_json::to_value(&offer).map_err(|err| ApiError::Internal(err.to_string()))?;
            let _: Value = self
                .call(
                    to,
                    Method::POST,
                    "/internal/v1/migrations",
                    Some(body),
                    REASON,
                )
                .await?;
            Ok::<_, ApiError>(
                self.hypervisor
                    .send_migration(&offer, link, progress)
                    .await?,
            )
        };
        let sent = tokio::select! {
            sent = transfer => sent,
            () = cancelled.notified() => {
                Err(ApiError::Conflict("the migration was cancelled".to_owned()))
            }
        };
        self.runtime.migrations.end(vmid);
        let copied = offer.disks.iter().filter(|disk| !disk.shared);
        let moved = WorkloadChange::Moved {
            copied_disks: copied.map(|disk| disk.id.clone()).collect(),
        };
        let moved = match sent {
            Ok(()) => self.commit(&begun, &moved).await.map_err(ApiError::from),
            Err(err) => Err(err),
        };
        match moved {
            Ok(moved) => {
                self.leave(&moved, &path).await;
                Ok(moved)
            }
            Err(err) => {
                self.call_off(&begun).await?;
                Err(err)
            }
        }
    }

    /// Makes a change for which it must be known whether it has happened. While the majority of
    /// the hosts cannot be reached, nobody can know, so this waits.
    async fn commit(&self, workload: &Workload, change: &WorkloadChange) -> CoreResult<Workload> {
        let (vmid, id, revision) = (workload.vmid, workload.id, workload.revision);
        loop {
            let changed = self
                .store
                .update_workload(vmid, id, revision, change.clone());
            let Err(CoreError::Unavailable(reason)) = changed else {
                return changed;
            };
            debug!(vmid, reason, "waiting for the cluster");
            while !self.catch_up().await {
                tokio::time::sleep(RETRY_INTERVAL).await;
            }
            let current = self.store.get_workload(vmid)?;
            let current = current.filter(|current| current.id == id);
            match current {
                Some(current) if current.revision == revision => {}
                // Nobody else changes a workload that is moving, except by taking it over.
                Some(current) if is_done(&current, workload, change) => return Ok(current),
                _ => {
                    return Err(CoreError::Conflict(format!(
                        "workload {vmid} has been changed by someone else"
                    )));
                }
            }
        }
    }

    /// Whether this host knows everything that has been agreed on so far.
    async fn catch_up(&self) -> bool {
        match &self.cluster {
            Some(cluster) => cluster.catch_up(CATCH_UP_TIMEOUT).await.is_ok(),
            None => true,
        }
    }

    /// The workload belongs to the other host now. Everything here can be repeated later by
    /// [`AppState::tidy_up`].
    async fn leave(&self, moved: &Workload, path: &str) {
        let vmid = moved.vmid;
        let path = format!("{path}/finish");
        let finished = self.call::<Value>(&moved.node, Method::POST, &path, None, REASON);
        if let Err(err) = finished.await {
            warn!(vmid, error = %err, "the other host will notice the workload by itself");
        }
        self.release(moved).await;
    }

    async fn release(&self, workload: &Workload) {
        let vmid = workload.vmid;
        if let Err(err) = self.hypervisor.release_workload(workload).await {
            warn!(vmid, error = %err, "failed to clean up after a workload that has moved");
        }
        self.runtime.network.routes_changed.notify_one();
        self.refresh_firewall_or_log().await;
    }

    /// Lets a workload go on here. `begun` is the workload with the unfinished migration.
    async fn call_off(&self, begun: &Workload) -> Result<(), ApiError> {
        let called_off = self.commit(begun, &WorkloadChange::MigrationCalledOff);
        let workload = match called_off.await {
            Ok(workload) => workload,
            Err(CoreError::Conflict(reason)) => {
                // Another host has taken it over, so it must not go on here.
                warn!(
                    vmid = begun.vmid,
                    reason, "an unfinished migration is obsolete"
                );
                return Ok(());
            }
            Err(err) => return Err(err.into()),
        };
        self.hypervisor
            .resume_workload(workload.vmid, workload.id)
            .await?;
        if let Some(migration) = &begun.migration {
            let state = self.clone();
            let (node, path) = (
                migration.to.clone(),
                migration_path(begun.vmid, migration.id),
            );
            // The other host may be the reason, so nobody waits for it.
            tokio::spawn(async move {
                let removed = state.call::<Value>(&node, Method::DELETE, &path, None, REASON);
                if let Err(err) = removed.await {
                    debug!(node, error = %err, "the other host will clean up by itself");
                }
            });
        }
        Ok(())
    }

    /// Ends a migration nobody is working on any more, because the daemon was restarted. The lock
    /// of the workload has to be held.
    pub(crate) async fn settle_migration(&self, workload: &Workload) -> CoreResult<()> {
        warn!(vmid = workload.vmid, "calling an interrupted migration off");
        // A restarted hypervisor does not know it yet.
        self.hypervisor.define_workload(workload).await?;
        self.call_off(workload)
            .await
            .map_err(|err| CoreError::Hypervisor(err.to_string()))
    }

    /// Takes over a workload that has arrived. Does nothing if that has already happened.
    pub(crate) async fn receive(&self, workload: &Workload) -> CoreResult<()> {
        self.hypervisor.finish_migration(workload).await?;
        self.hypervisor.define_workload(workload).await
    }

    /// Removes what is left here of workloads that belong to other hosts. Call this regularly.
    pub async fn tidy_up(&self) -> CoreResult<()> {
        if self.cluster.is_none() {
            return Ok(());
        }
        let is_foreign = |id: Uuid| -> CoreResult<Option<Workload>> {
            let mut workloads = self.store.list_workloads()?.into_iter();
            let found = workloads.find(|workload| workload.id == id);
            // Nothing is known about workloads that are not stored at all, so they are kept.
            Ok(found.filter(|workload| !self.is_local(workload) && !self.is_arriving(workload)))
        };
        for (vmid, id) in self.hypervisor.traces().await? {
            if is_foreign(id)?.is_none() {
                continue;
            }
            let Some(_guard) = self.runtime.try_lock_workload(vmid) else {
                continue;
            };
            // This host may just not have heard yet that the workload has come back.
            if self.catch_up().await
                && let Some(workload) = is_foreign(id)?
            {
                info!(
                    vmid,
                    node = workload.node,
                    "removing what another host has now"
                );
                self.release(&workload).await;
            }
        }
        Ok(())
    }

    /// The workload of a migration that comes to this host.
    fn arriving(&self, vmid: u32, migration: Uuid) -> Result<Workload, ApiError> {
        let workload = self.store.get_workload(vmid)?;
        workload
            .filter(|workload| {
                let current = workload.migration.as_ref();
                self.is_arriving(workload) && current.is_some_and(|known| known.id == migration)
            })
            .ok_or_else(|| ApiError::Conflict("this migration was called off".to_owned()))
    }

    /// Remembers which workloads a host had when it was emptied, so that they can come back.
    pub(crate) fn note_evacuated(&self, node: &str, workload: Uuid) -> CoreResult<()> {
        self.store
            .change_record::<whiter_ha::NodeSettings>(node, |settings| {
                match &mut settings.maintenance {
                    Some(Maintenance { evacuated, .. }) => evacuated.insert(workload),
                    // It has ended in the meantime.
                    None => settings.returning.insert(workload),
                };
                Ok(())
            })
            .map(|_| ())
    }
}

fn is_done(current: &Workload, before: &Workload, change: &WorkloadChange) -> bool {
    match change {
        WorkloadChange::MigrationBegun(migration) => {
            current.migration.as_ref() == Some(migration) && current.node == before.node
        }
        WorkloadChange::MigrationCalledOff => {
            current.migration.is_none() && current.node == before.node
        }
        WorkloadChange::Moved { .. } => {
            let to = before.migration.as_ref().map(|migration| &migration.to);
            current.migration.is_none() && Some(&current.node) == to
        }
        _ => false,
    }
}

/// Prepares this host for a workload of another one.
pub(crate) async fn accept(
    State(state): State<AppState>,
    FromPeer(peer): FromPeer,
    Json(mut offer): Json<MigrationOffer>,
) -> Result<Json<Value>, ApiError> {
    if !state.catch_up().await {
        return Err(ApiError::Unavailable(
            "this host does not know the current state".to_owned(),
        ));
    }
    let (vmid, id) = (offer.workload.vmid, offer.workload.id);
    let migration = offer.workload.migration.as_ref().map(|known| known.id);
    let workload = state.arriving(vmid, migration.unwrap_or_default())?;
    if workload.id != id || workload.node != peer.name {
        return Err(ApiError::Conflict(
            "only the host that has a workload can give it away".to_owned(),
        ));
    }
    // What the cluster has agreed on counts, not what the other host says.
    offer.workload = workload;
    let _guard = state.runtime.try_lock_workload(vmid).ok_or_else(|| {
        ApiError::Conflict("this host is still busy with the workload".to_owned())
    })?;
    state.guard_workload(&offer.workload).await?;
    if state.hypervisor.traces().await?.contains(&(vmid, id)) {
        // Left behind by an earlier attempt or stay.
        state.hypervisor.release_workload(&offer.workload).await?;
    }
    if let Err(err) = state.hypervisor.accept_migration(&offer).await {
        if let Err(err) = state.hypervisor.release_workload(&offer.workload).await {
            warn!(vmid, error = %err, "failed to clean up after a refused workload");
        }
        return Err(err.into());
    }
    Ok(done())
}

pub(crate) async fn open_channel(
    State(state): State<AppState>,
    _peer: FromPeer,
    Path((vmid, migration, channel)): Path<(u32, Uuid, String)>,
    mut request: Request,
) -> Result<Response, ApiError> {
    validate_migration_name(&channel)?;
    let workload = state.arriving(vmid, migration)?;
    let upgrade = hyper::upgrade::on(&mut request);
    let mut stream = state
        .hypervisor
        .open_migration_channel(vmid, workload.id, &channel)
        .await?;
    tokio::spawn(async move {
        let relayed = async {
            let mut tunnel = TokioIo::new(upgrade.await.map_err(std::io::Error::other)?);
            tokio::io::copy_bidirectional(&mut tunnel, &mut stream).await
        };
        if let Err(err) = relayed.await {
            debug!(vmid, channel, error = %err, "a connection of a migration broke off");
        }
    });
    Ok((
        StatusCode::SWITCHING_PROTOCOLS,
        [
            (header::CONNECTION, "upgrade"),
            (header::UPGRADE, TUNNEL_PROTOCOL),
        ],
    )
        .into_response())
}

/// Told by the other host that the workload belongs to this one now.
pub(crate) async fn finish(
    State(state): State<AppState>,
    _peer: FromPeer,
    Path((vmid, _migration)): Path<(u32, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    if !state.catch_up().await {
        return Err(ApiError::Unavailable(
            "this host does not know the current state".to_owned(),
        ));
    }
    let _guard = state.runtime.lock_workload(vmid).await;
    let workload = state.store.get_workload(vmid)?;
    let workload = workload
        .filter(|workload| state.is_local(workload) && workload.migration.is_none())
        .ok_or_else(|| ApiError::Conflict("the workload belongs to another host".to_owned()))?;
    state.receive(&workload).await?;
    state.runtime.network.routes_changed.notify_one();
    state.refresh_firewall_or_log().await;
    state.refresh_traffic_or_log(&workload).await;
    Ok(done())
}

/// Told by the other host that the workload does not come after all.
pub(crate) async fn abandon(
    State(state): State<AppState>,
    _peer: FromPeer,
    Path(_migration): Path<(u32, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    state.tidy_up().await?;
    Ok(done())
}

/// Migrations this host is sending at the moment.
#[derive(Default)]
pub(crate) struct Migrations(std::sync::Mutex<std::collections::HashMap<u32, Arc<Notify>>>);

impl Migrations {
    pub(crate) fn begin(&self, vmid: u32) -> Arc<Notify> {
        let cancelled = Arc::new(Notify::new());
        self.entries().insert(vmid, Arc::clone(&cancelled));
        cancelled
    }

    pub(crate) fn end(&self, vmid: u32) {
        self.entries().remove(&vmid);
    }

    /// Returns whether there was one.
    pub(crate) fn cancel(&self, vmid: u32) -> bool {
        let entry = self.entries().get(&vmid).cloned();
        if let Some(cancelled) = &entry {
            cancelled.notify_one();
        }
        entry.is_some()
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<u32, Arc<Notify>>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
