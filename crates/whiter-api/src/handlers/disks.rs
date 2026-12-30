//! The disks that the ZFS pools of a host are made of: how they are doing, and adding, replacing
//! and removing them. Administrators only. In a cluster the query parameter `node` chooses the
//! host.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use serde::Deserialize;
use whiter_core::CoreResult;
use whiter_core::vm::validate_pool_name;
use whiter_host::DiskPool;

use crate::AppState;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::cluster::administer;

const MAX_DEVICE_CHARS: usize = 300;

/// Devices are named by the pool, and go to its tools as one argument.
fn validate_device(device: &str) -> Result<(), ApiError> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "/-_.:+".contains(c);
    if device.is_empty()
        || device.len() > MAX_DEVICE_CHARS
        || device.starts_with('-')
        || !device.chars().all(is_plain)
    {
        return Err(ApiError::BadRequest(
            "that is not the name of a disk".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<DiskPool>>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.require_host()?.disk_pools().await?))
}

fn target(state: &AppState, pool: &str) -> Result<String, ApiError> {
    validate_pool_name(pool)?;
    Ok(format!("node/{}/pool/{pool}", state.node))
}

async fn pools_now(state: &AppState) -> Result<Json<Vec<DiskPool>>, ApiError> {
    let pools = state.require_host()?.disk_pools().await?;
    // People hear at once what a change has done to a pool.
    if let Err(err) = state.check_disk_pools(&pools) {
        tracing::warn!(error = %err, "nobody was told about the pools of this host");
    }
    Ok(Json(pools))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AttachRequest {
    /// The `id` of one of the spare disks.
    disk: String,
    /// The disk of the pool that the new one holds the same data as. Not needed for a pool that
    /// is one disk or one mirror.
    #[serde(default)]
    beside: Option<String>,
    /// The new disk is not empty, and what is on it may be lost.
    #[serde(default)]
    erase: bool,
}

/// Makes a mirror out of a single disk, or adds a disk to a mirror. The copying goes on after
/// the answer.
pub(crate) async fn attach(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(pool): Path<String>,
    Json(req): Json<AttachRequest>,
) -> Result<Json<Vec<DiskPool>>, ApiError> {
    // Erasing a disk is for people who can read what is on it.
    auth.require_person()?;
    let target = target(&state, &pool)?;
    validate_device(&req.disk)?;
    if let Some(beside) = &req.beside {
        validate_device(beside)?;
    }
    let change = move |state: AppState| async move {
        let host = state.require_host()?;
        host.attach_pool_disk(&pool, req.beside.as_deref(), &req.disk, req.erase)
            .await?;
        pools_now(&state).await
    };
    administer(state, auth, "host.attach_pool_disk", target, change).await
}

#[derive(Deserialize)]
pub(crate) struct DetachQuery {
    /// The disk as the pool names it.
    device: String,
}

/// Takes a disk out of a mirror. What is left is less safe.
pub(crate) async fn detach(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(pool): Path<String>,
    Query(query): Query<DetachQuery>,
) -> Result<Json<Vec<DiskPool>>, ApiError> {
    auth.require_person()?;
    let target = target(&state, &pool)?;
    validate_device(&query.device)?;
    let change = move |state: AppState| async move {
        let host = state.require_host()?;
        host.detach_pool_disk(&pool, &query.device).await?;
        pools_now(&state).await
    };
    administer(state, auth, "host.detach_pool_disk", target, change).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReplaceRequest {
    /// The disk of the pool that goes, as the pool names it. It may have failed or be missing.
    device: String,
    /// The `id` of one of the spare disks.
    disk: String,
    #[serde(default)]
    erase: bool,
}

/// Puts a spare disk in the place of one of a pool. The copying goes on after the answer.
pub(crate) async fn replace(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(pool): Path<String>,
    Json(req): Json<ReplaceRequest>,
) -> Result<Json<Vec<DiskPool>>, ApiError> {
    auth.require_person()?;
    let target = target(&state, &pool)?;
    validate_device(&req.device)?;
    validate_device(&req.disk)?;
    let change = move |state: AppState| async move {
        let host = state.require_host()?;
        host.replace_pool_disk(&pool, &req.device, &req.disk, req.erase)
            .await?;
        pools_now(&state).await
    };
    administer(state, auth, "host.replace_pool_disk", target, change).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScrubRequest {
    /// Ends the reading that is under way instead of starting one.
    #[serde(default)]
    stop: bool,
}

/// Reads a whole pool to find what a disk has changed on its own, and repairs it from the other
/// disks. Everything in the pool is slower meanwhile.
pub(crate) async fn scrub(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(pool): Path<String>,
    Json(req): Json<ScrubRequest>,
) -> Result<Json<Vec<DiskPool>>, ApiError> {
    let target = target(&state, &pool)?;
    let change = move |state: AppState| async move {
        state.require_host()?.scrub_pool(&pool, req.stop).await?;
        pools_now(&state).await
    };
    administer(state, auth, "host.scrub_pool", target, change).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckRequest {
    monthly: bool,
}

/// Whether a pool is read through every month by itself.
pub(crate) async fn set_check(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(pool): Path<String>,
    Json(req): Json<CheckRequest>,
) -> Result<Json<Vec<DiskPool>>, ApiError> {
    let target = target(&state, &pool)?;
    let change = move |state: AppState| async move {
        let host = state.require_host()?;
        host.check_pool_monthly(&pool, req.monthly).await?;
        pools_now(&state).await
    };
    administer(state, auth, "host.check_pool_monthly", target, change).await
}

/// What is wrong with a pool, in words for people. Nothing for one that is well.
fn problem_of(node: &str, pool: &DiskPool) -> Option<String> {
    if pool.is_well() {
        return None;
    }
    let failed: Vec<&str> = pool
        .groups
        .iter()
        .flat_map(|group| &group.disks)
        .filter(|disk| !matches!(disk.state.as_str(), "ONLINE" | "AVAIL" | "INUSE"))
        .map(|disk| disk.device.rsplit('/').next().unwrap_or(&disk.device))
        .collect();
    let name = &pool.name;
    let text = match (pool.data_errors, failed.is_empty()) {
        (true, _) => format!(
            "{node}: the storage pool {name} has lost data. Restore what is damaged from a backup"
        ),
        (false, false) => format!(
            "{node}: the storage pool {name} is {} because of the disk {}. Replace it before \
             another one fails",
            pool.state.to_lowercase(),
            failed.join(", ")
        ),
        (false, true) => format!(
            "{node}: disks of the storage pool {name} report errors. Have it checked, and \
             replace the disk if they come back"
        ),
    };
    Some(text)
}

impl AppState {
    /// Tells people about pools that have lost a disk or data, until they are well again. Call
    /// this regularly with the pools of this host.
    pub fn check_disk_pools(&self, pools: &[DiskPool]) -> CoreResult<()> {
        let problems: BTreeMap<String, String> = pools
            .iter()
            .filter_map(|pool| Some((pool.name.clone(), problem_of(&self.node, pool)?)))
            .collect();
        self.note_pool_problems(&problems)
    }
}

#[cfg(test)]
mod tests {
    use whiter_host::{PoolDisk, PoolGroup};

    use super::*;

    fn disk(device: &str, state: &str, errors: u64) -> PoolDisk {
        PoolDisk {
            device: device.to_owned(),
            state: state.to_owned(),
            read_errors: errors,
            write_errors: 0,
            checksum_errors: 0,
            note: String::new(),
            model: String::new(),
            size_bytes: 0,
        }
    }

    fn mirror(state: &str, disks: Vec<PoolDisk>) -> DiskPool {
        DiskPool {
            name: "tank".to_owned(),
            state: state.to_owned(),
            problem: String::new(),
            size_bytes: 0,
            used_bytes: 0,
            groups: vec![PoolGroup {
                name: "mirror-0".to_owned(),
                layout: "mirror".to_owned(),
                role: "data".to_owned(),
                state: state.to_owned(),
                disks,
            }],
            scan: None,
            data_errors: false,
            system: false,
            monthly_check: true,
        }
    }

    #[test]
    fn people_hear_what_to_do_about_a_pool() {
        let well = mirror(
            "ONLINE",
            vec![
                disk("/dev/sda1", "ONLINE", 0),
                disk("/dev/sdb1", "ONLINE", 0),
            ],
        );
        assert_eq!(problem_of("host-1", &well), None);

        let degraded = mirror(
            "DEGRADED",
            vec![
                disk("/dev/disk/by-id/ata-A-part1", "FAULTED", 4),
                disk("/dev/sdb1", "ONLINE", 0),
            ],
        );
        let said = problem_of("host-1", &degraded).unwrap_or_default();
        assert_eq!(
            said,
            "host-1: the storage pool tank is degraded because of the disk ata-A-part1. Replace \
             it before another one fails"
        );

        let noisy = mirror(
            "ONLINE",
            vec![
                disk("/dev/sda1", "ONLINE", 2),
                disk("/dev/sdb1", "ONLINE", 0),
            ],
        );
        let said = problem_of("host-1", &noisy).unwrap_or_default();
        assert!(said.contains("report errors"), "{said}");

        let mut lost = degraded;
        lost.data_errors = true;
        let said = problem_of("host-1", &lost).unwrap_or_default();
        assert!(said.contains("has lost data"), "{said}");
    }

    #[test]
    fn names_of_disks_cannot_be_options() {
        for device in [
            "/dev/sdb1",
            "/dev/disk/by-id/ata-ST2000DM008-2FR102_ZFL00000-part2",
        ] {
            assert!(validate_device(device).is_ok(), "{device}");
        }
        for device in ["", "-f", "/dev/sdb1 /dev/sdc1", "a;b", "$(x)"] {
            assert!(validate_device(device).is_err(), "{device}");
        }
    }
}
