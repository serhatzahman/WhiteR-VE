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
    BootEnvironment, Deviation, HostHealth, HostProfile, validate_boot_environment_name,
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
use crate::tasks::Task;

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
