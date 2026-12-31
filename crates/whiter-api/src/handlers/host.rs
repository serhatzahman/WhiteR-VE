//! The host itself: devices for passthrough, sensors, boot environments, power, and settings.
//! Administrators only, because it affects every project. In a cluster the query parameter `node`
//! chooses the host.

use std::net::SocketAddr;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use whiter_core::vm::{validate_pci_address, validate_pool_name};
use whiter_core::{HostPciDevice, Records};
use whiter_host::{
    BootEnvironment, Deviation, HostHealth, HostProfile, SpareDisk, validate_boot_environment_name,
};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::cluster::done;
use crate::error::ApiError;
use crate::handlers::cluster::{administer, administer_approved};
use crate::handlers::jit::{ACTION_POWER_OFF, node_target};
use crate::handlers::workloads::JitQuery;
use crate::runtime::detached;
use crate::tasks::{Task, TaskState};

pub(crate) async fn list_pci_devices(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<HostPciDevice>>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.hypervisor.host_pci_devices().await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SriovRequest {
    virtual_functions: u16,
}

/// Sets the number of virtual functions of a device and returns its new state.
pub(crate) async fn set_sriov(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(address): Path<String>,
    Json(req): Json<SriovRequest>,
) -> Result<Json<HostPciDevice>, ApiError> {
    const ACTION: &str = "host.sriov";
    validate_pci_address(&address)?;
    let target = format!("pci/{address}");
    state.audit_denial(&auth, "*", ACTION, &target, auth.require_admin())?;
    detached(async move {
        let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
        let result = async {
            let hypervisor = &state.hypervisor;
            hypervisor
                .set_sriov_vfs(&address, req.virtual_functions)
                .await?;
            let devices = hypervisor.host_pci_devices().await?;
            devices
                .into_iter()
                .find(|device| device.address == address)
                .map(Json)
                .ok_or_else(|| ApiError::NotFound(format!("PCI device {address} not found")))
        }
        .await;
        scope.finish(result)
    })
    .await
}

/// Sensors and disks of this host.
pub(crate) async fn health(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<HealthView>, ApiError> {
    auth.require_admin()?;
    let health = state.require_host()?.health().await?;
    Ok(Json(HealthView {
        node: state.node.clone(),
        score: health.score(),
        health,
    }))
}

#[derive(Serialize)]
pub(crate) struct HealthView {
    node: String,
    /// From 0 to 100, that of the worst disk.
    score: u8,
    #[serde(flatten)]
    health: HostHealth,
}

pub(crate) async fn boot_environments(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<BootEnvironment>>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.require_host()?.boot_environments().await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BootEnvironmentRequest {
    name: String,
    /// Installs all updates in the copy. The running system stays as it is.
    #[serde(default)]
    update: bool,
}

/// Copies the running system.
pub(crate) async fn create_boot_environment(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<BootEnvironmentRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "host.create_boot_environment";
    validate_boot_environment_name(&req.name)?;
    let target = format!("node/{}/boot-environment/{}", state.node, req.name);
    state.audit_denial(&auth, "*", ACTION, &target, auth.require_admin())?;
    let host = std::sync::Arc::clone(state.require_host()?);
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    Ok(state.runtime.tasks.spawn(scope, |_| async move {
        Ok(host.create_boot_environment(&req.name, req.update).await?)
    }))
}

/// Uses it for the next start of the host only, until it is kept.
pub(crate) async fn try_boot_environment(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Vec<BootEnvironment>>, ApiError> {
    validate_boot_environment_name(&name)?;
    let target = format!("node/{}/boot-environment/{name}", state.node);
    let change = move |state: AppState| async move {
        let host = state.require_host()?;
        host.try_boot_environment(&name).await?;
        Ok(Json(host.boot_environments().await?))
    };
    administer(state, auth, "host.try_boot_environment", target, change).await
}

/// Makes the running system the one that always starts.
pub(crate) async fn keep_boot_environment(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<BootEnvironment>>, ApiError> {
    let target = format!("node/{}", state.node);
    let change = |state: AppState| async move {
        let host = state.require_host()?;
        host.keep_boot_environment().await?;
        Ok(Json(host.boot_environments().await?))
    };
    administer(state, auth, "host.keep_boot_environment", target, change).await
}

pub(crate) async fn delete_boot_environment(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Vec<BootEnvironment>>, ApiError> {
    validate_boot_environment_name(&name)?;
    let target = format!("node/{}/boot-environment/{name}", state.node);
    let change = move |state: AppState| async move {
        let host = state.require_host()?;
        host.delete_boot_environment(&name).await?;
        Ok(Json(host.boot_environments().await?))
    };
    administer(state, auth, "host.delete_boot_environment", target, change).await
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum HostPower {
    Reboot,
    ShutDown,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostPowerRequest {
    action: HostPower,
}

/// Restarts this host or switches it off, unless workloads still run on it.
pub(crate) async fn power(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Json(req): Json<HostPowerRequest>,
) -> Result<Json<Value>, ApiError> {
    let node = state.node.clone();
    let change = move |state: AppState| async move {
        let host = state.require_host()?;
        let running = state.hypervisor.list_running().await?;
        if !running.is_empty() {
            return Err(ApiError::Conflict(format!(
                "{} workloads still run on this host: stop them, or use the maintenance mode",
                running.len()
            )));
        }
        match req.action {
            HostPower::Reboot => host.reboot().await?,
            HostPower::ShutDown => host.shut_down().await?,
        }
        Ok(done())
    };
    let ticket = (&headers, &query, node_target(&node));
    administer_approved(
        state,
        auth,
        ACTION_POWER_OFF,
        format!("node/{node}"),
        ticket,
        change,
    )
    .await
}

pub(crate) async fn list_profiles(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<HostProfile>>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.store.records()?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProfileRequest {
    toml: String,
}

/// Stores a profile for the whole cluster. Nothing is changed on any host by that.
pub(crate) async fn put_profile(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(req): Json<ProfileRequest>,
) -> Result<Json<HostProfile>, ApiError> {
    let profile = HostProfile {
        name,
        toml: req.toml,
    };
    profile.validate()?;
    let target = format!("host-profile/{}", profile.name);
    let change = |state: AppState| async move {
        state.store.put_record(&profile)?;
        Ok(Json(profile))
    };
    administer(state, auth, "host_profile.put", target, change).await
}

impl AppState {
    fn profile(&self, name: &str) -> Result<HostProfile, ApiError> {
        let profile = self.store.record::<HostProfile>(name)?;
        profile.ok_or_else(|| ApiError::NotFound("there is no such host profile".to_owned()))
    }
}

pub(crate) async fn delete_profile(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<HostProfile>, ApiError> {
    auth.require_admin()?;
    let profile = state.profile(&name)?;
    let target = format!("host-profile/{name}");
    let change = move |state: AppState| async move {
        state.store.delete_record::<HostProfile>(&name)?;
        Ok(Json(profile))
    };
    administer(state, auth, "host_profile.delete", target, change).await
}

/// How this host differs from a profile.
pub(crate) async fn check_profile(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Vec<Deviation>>, ApiError> {
    auth.require_admin()?;
    let profile = state.profile(&name)?;
    Ok(Json(state.require_host()?.check_profile(&profile).await?))
}

/// Makes this host as the profile wants it. The result of the task is what still differs.
pub(crate) async fn apply_profile(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "host.apply_profile";
    state.audit_denial(&auth, "*", ACTION, "host-profile", auth.require_admin())?;
    let profile = state.profile(&name)?;
    let target = format!("node/{}/host-profile/{name}", state.node);
    let host = std::sync::Arc::clone(state.require_host()?);
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    let tasks = state.runtime.tasks.clone();
    Ok(tasks.spawn(
        scope,
        |_| async move { Ok(host.apply_profile(&profile).await?) },
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DiskBenchmarkRequest {
    pool: String,
}

/// Measures a storage pool with `fio`. Everything else in it is slower meanwhile.
pub(crate) async fn measure_disk(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<DiskBenchmarkRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "host.measure_disk";
    validate_pool_name(&req.pool)?;
    let target = format!("node/{}/pool/{}", state.node, req.pool);
    state.audit_denial(&auth, "*", ACTION, &target, auth.require_admin())?;
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    let hypervisor = state.hypervisor.clone();
    Ok(state.runtime.tasks.spawn(scope, |_| async move {
        Ok(hypervisor.measure_pool(&req.pool).await?)
    }))
}

/// Bridges of this host that workloads can be connected to besides the networks of the cluster,
/// so that programs can offer them instead of asking for a name.
pub(crate) async fn bridges(
    State(state): State<AppState>,
    _auth: AuthContext,
) -> Json<Vec<String>> {
    Json(state.bridges.clone())
}

/// Disks of this host that nothing uses, which could become storage pools.
pub(crate) async fn spare_disks(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<SpareDisk>>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.require_host()?.spare_disks().await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewPoolRequest {
    name: String,
    /// The `id` of one of the spare disks.
    disk: String,
    /// The disk is not empty, and what is on it may be lost.
    #[serde(default)]
    erase: bool,
}

#[derive(Serialize)]
pub(crate) struct NewPool {
    name: String,
    /// Where it is, as the option `--storage-pool` of the host takes it.
    location: String,
    /// The service starts again to use it, which takes a few seconds. Guests keep running.
    restarts: bool,
}

/// Makes a storage pool out of a whole disk of this host. The service starts again afterwards,
/// because it opens its pools once.
pub(crate) async fn create_pool(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<NewPoolRequest>,
) -> Result<(StatusCode, Json<NewPool>), ApiError> {
    // Erasing a disk is for people who can read what is on it.
    auth.require_person()?;
    validate_pool_name(&req.name)?;
    let target = format!("node/{}/pool/{}", state.node, req.name);
    let change = move |state: AppState| async move {
        check_new_pool(&state, &req.name).await?;
        let host = state.require_host()?.clone();
        let location = host
            .create_disk_pool(&req.name, &req.disk, req.erase)
            .await?;
        let pool = remember_pool(&state, req.name, location).await?;
        Ok((StatusCode::CREATED, Json(pool)))
    };
    administer(state, auth, "host.create_pool", target, change).await
}

/// Says whether this host can get a storage pool of that name now. Asked before anything is
/// changed, because the service has to start again for a new pool.
pub(crate) async fn check_new_pool(state: &AppState, name: &str) -> Result<(), ApiError> {
    if state.added_pools.is_none() {
        return Err(ApiError::Unsupported(
            "this host cannot make new storage pools".to_owned(),
        ));
    }
    state.require_host()?;
    let pools = state.hypervisor.storage_pools().await?;
    if pools.iter().any(|pool| pool.name == name) {
        return Err(ApiError::Conflict(format!(
            "there is a storage pool called '{name}' already"
        )));
    }
    let is_busy = |task: &Task| task.state == TaskState::Running;
    if state.runtime.tasks.list().iter().any(is_busy) {
        return Err(ApiError::Conflict(
            "something is still being worked on, and the service has to start again for a \
             new storage pool. Try again when it is done"
                .to_owned(),
        ));
    }
    Ok(())
}

/// Writes a new storage pool down for the next start of the service, and starts the service
/// again so that it opens the pool.
pub(crate) async fn remember_pool(
    state: &AppState,
    name: String,
    location: String,
) -> Result<NewPool, ApiError> {
    let remembered = state.added_pools.clone().ok_or_else(|| {
        ApiError::Unsupported("this host cannot make new storage pools".to_owned())
    })?;
    let line = format!("{name}={location}\n");
    let written = tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&remembered)?;
        file.write_all(line.as_bytes())?;
        file.sync_all()
    });
    let written = written
        .await
        .map_err(|err| ApiError::Internal(format!("blocking task failed: {err}")))?;
    written.map_err(|err| {
        ApiError::Internal(format!(
            "the pool exists, but could not be remembered: {err}"
        ))
    })?;
    state.require_host()?.restart_service().await?;
    Ok(NewPool {
        name,
        location,
        restarts: true,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NetworkBenchmarkRequest {
    /// The other host.
    to: String,
}

/// Measures the network to another host of the cluster with `iperf3`.
pub(crate) async fn measure_network(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<NetworkBenchmarkRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "host.measure_network";
    whiter_core::validate_node_name(&req.to)?;
    let target = format!("node/{} -> node/{}", state.node, req.to);
    state.audit_denial(&auth, "*", ACTION, &target, auth.require_admin())?;
    let is_member = state
        .cluster
        .as_ref()
        .is_some_and(|cluster| cluster.member_names().contains(&req.to));
    if !is_member || req.to == state.node {
        return Err(ApiError::BadRequest(
            "the network is measured to another host of the cluster".to_owned(),
        ));
    }
    let host = state.require_host()?.clone();
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    let tasks = state.runtime.tasks.clone();
    Ok(tasks.spawn(scope, |_| async move {
        let path = "/internal/v1/network-test";
        let waiting: SocketAddr = state
            .call(&req.to, Method::POST, path, None, "benchmark")
            .await?;
        Ok(host.measure_network(waiting).await?)
    }))
}

/// Gets ready for a measurement by another host, and tells it where to connect.
pub(crate) async fn await_network_test(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<SocketAddr>, ApiError> {
    if !auth.is_system {
        return Err(ApiError::NotFound("not found".to_owned()));
    }
    let own = state.require_cluster()?.address().to_owned();
    let unknown = || ApiError::Internal(format!("the address {own} of this host is unknown"));
    let mut addresses = tokio::net::lookup_host(&own).await.map_err(|_| unknown())?;
    let ip = addresses.next().ok_or_else(unknown)?.ip();
    let port = state.require_host()?.await_network_test(ip).await?;
    Ok(Json(SocketAddr::new(ip, port)))
}
