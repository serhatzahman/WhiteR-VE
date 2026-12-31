//! Folders of a host that stacks use and that people open as network drives. In a cluster the
//! query parameter `node` chooses the host.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use whiter_core::{
    CoreError, CoreResult, Records, Share, ShareAccount, StackConfig, VmDevice, Workload,
    share_key, validate_share_name, validate_share_password,
};
use whiter_oci::apps::AppSettingKind;
use whiter_oci::compose::Stack;
use zeroize::Zeroizing;

use crate::AppState;
use crate::auth::AuthContext;
use crate::cluster::done;
use crate::error::ApiError;
use crate::handlers::cluster::administer;

/// Names of the shared folders a stack uses.
fn folders_in(config: &StackConfig) -> BTreeSet<String> {
    // Stacks of an older version may not be understood any more.
    Stack::parse(&config.compose, &config.variables)
        .map(|stack| stack.folders)
        .unwrap_or_default()
}

/// Names of the shared folders a stack or a virtual machine uses.
pub(crate) fn folders_of(workload: &Workload) -> Vec<String> {
    let mut folders = workload.stack.as_ref().map(folders_in).unwrap_or_default();
    let given = workload.vm.iter().flat_map(|vm| &vm.folders);
    folders.extend(given.map(|folder| folder.share.clone()));
    folders.into_iter().collect()
}

impl AppState {
    fn local_shares(&self) -> CoreResult<Vec<Share>> {
        let mut shares: Vec<Share> = self.store.records()?;
        shares.retain(|share| share.node == self.node);
        Ok(shares)
    }

    fn local_share_accounts(&self) -> CoreResult<Vec<String>> {
        let mut accounts: Vec<ShareAccount> = self.store.records()?;
        accounts.retain(|account| account.node == self.node);
        Ok(accounts.into_iter().map(|account| account.name).collect())
    }

    /// Offers the shares of this host as network drives, if there are any.
    pub async fn serve_shares(&self) -> Result<(), ApiError> {
        let shares = self.local_shares()?;
        if shares.is_empty() && self.host.is_none() {
            return Ok(());
        }
        Ok(self.require_host()?.serve_shares(&shares).await?)
    }

    /// Finds the folders a stack of the project uses on this host.
    pub(crate) fn stack_folders(
        &self,
        project_id: &str,
        config: &StackConfig,
    ) -> CoreResult<BTreeMap<String, PathBuf>> {
        let wanted = folders_in(config);
        if wanted.is_empty() {
            return Ok(BTreeMap::new());
        }
        let shares = self.local_shares()?;
        let find = |name: String| {
            let mut shares = shares.iter();
            let share = shares.find(|share| share.name == name && share.project_id == project_id);
            let missing = || {
                CoreError::Validation(format!(
                    "the project has no shared folder '{name}' on this host"
                ))
            };
            let path = share.ok_or_else(missing)?.path.clone();
            Ok((name, path))
        };
        wanted.into_iter().map(find).collect()
    }

    /// Fills in where the share of a folder for a virtual machine is on this host. Whatever
    /// place the device names is replaced, so that nobody can reach other folders of the host.
    pub(crate) fn placed_device(
        &self,
        project_id: &str,
        device: VmDevice,
    ) -> Result<VmDevice, ApiError> {
        let VmDevice::Folder(mut folder) = device else {
            return Ok(device);
        };
        validate_share_name(&folder.share)?;
        let mut shares = self.local_shares()?.into_iter();
        let share =
            shares.find(|share| share.name == folder.share && share.project_id == project_id);
        let Some(share) = share else {
            return Err(ApiError::BadRequest(format!(
                "the project has no shared folder '{}' on this host",
                folder.share
            )));
        };
        folder.path = share.path;
        Ok(VmDevice::Folder(folder))
    }

    /// The same for all folders of a new virtual machine.
    pub(crate) fn place_folders(&self, workload: &mut Workload) -> Result<(), ApiError> {
        let project_id = workload.project_id.clone();
        for folder in workload.vm.iter_mut().flat_map(|vm| &mut vm.folders) {
            let placed = self.placed_device(&project_id, VmDevice::Folder(folder.clone()))?;
            if let VmDevice::Folder(placed) = placed {
                *folder = placed;
            }
        }
        Ok(())
    }

    /// The host with all folders that a request for a new stack or the application `app` needs.
    pub(crate) fn host_of_folders(&self, app: Option<&str>, body: &Value) -> Option<String> {
        let project = body.get("project_id")?.as_str()?;
        let wanted: BTreeSet<String> = match app {
            Some(id) => {
                let settings = &self.apps.as_ref()?.app(id)?.settings;
                let values = body.get("values")?;
                settings
                    .iter()
                    .filter(|setting| setting.kind == AppSettingKind::Share)
                    .filter_map(|setting| values.get(&setting.name)?.as_str())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect()
            }
            None => {
                #[derive(Deserialize)]
                struct Described {
                    compose: String,
                    #[serde(default)]
                    variables: BTreeMap<String, String>,
                }
                match body.get("stack") {
                    Some(stack) => {
                        let stack = Described::deserialize(stack).ok()?;
                        Stack::parse(&stack.compose, &stack.variables).ok()?.folders
                    }
                    // Folders that a new virtual machine gets.
                    None => {
                        let devices = body.get("vm")?.get("devices")?.as_array()?;
                        let shares = devices.iter().filter_map(|device| device.get("share"));
                        shares
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    }
                }
            }
        };
        let shares: Vec<Share> = self.store.records().ok()?;
        let has = |node: &str, name: &String| {
            shares.iter().any(|share| {
                share.node == node && share.project_id == project && share.name == *name
            })
        };
        let first = wanted.first()?;
        let mut hosts = shares.iter().filter(|share| share.name == *first);
        let host = hosts.find(|share| wanted.iter().all(|name| has(&share.node, name)))?;
        Some(host.node.clone())
    }

    /// Workloads of this host that use the share.
    fn users_of(&self, share: &Share) -> CoreResult<Vec<u32>> {
        let workloads = self.store.list_workloads()?;
        let users = workloads.iter().filter(|workload| {
            workload.node == share.node
                && workload.project_id == share.project_id
                && folders_of(workload).contains(&share.name)
        });
        Ok(users.map(|workload| workload.vmid).collect())
    }

    fn ensure_unused(&self, share: &Share) -> Result<(), ApiError> {
        let users = self.users_of(share)?;
        if users.is_empty() {
            return Ok(());
        }
        let users: Vec<String> = users.iter().map(u32::to_string).collect();
        Err(ApiError::Conflict(format!(
            "workload {} uses the shared folder '{}'",
            users.join(", "),
            share.name
        )))
    }
}

#[derive(Serialize)]
pub(crate) struct ShareView {
    #[serde(flatten)]
    share: Share,
    /// Workloads that use it.
    used_by: Vec<u32>,
}

/// Shares of all hosts, as far as the user can see their projects.
pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<ShareView>>, ApiError> {
    let mut shares: Vec<Share> = state.store.records()?;
    shares.retain(|share| auth.can_access_project(&share.project_id));
    let views = shares.into_iter().map(|share| {
        let used_by = state.users_of(&share)?;
        Ok(ShareView { share, used_by })
    });
    Ok(Json(views.collect::<CoreResult<_>>()?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShareRequest {
    project_id: String,
    /// An existing folder. Without one, a new share gets a folder of its own.
    #[serde(default)]
    path: Option<PathBuf>,
    /// Lets everybody with access to the share change what will be in an existing folder.
    #[serde(default)]
    open: bool,
    #[serde(default)]
    accounts: Vec<String>,
    #[serde(default)]
    read_only: bool,
}

/// Creates a share of this host or changes it.
pub(crate) async fn put(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(req): Json<ShareRequest>,
) -> Result<(StatusCode, Json<Share>), ApiError> {
    validate_share_name(&name)?;
    let target = format!("share/{}/{name}", state.node);
    administer(state, auth, "share.put", target, move |state| async move {
        let _turn = state.runtime.shares.lock().await;
        let host = state.require_host()?;
        let previous: Option<Share> = state.store.record(&share_key(&state.node, &name))?;
        let known = state.local_share_accounts()?;
        if let Some(account) = req.accounts.iter().find(|name| !known.contains(name)) {
            return Err(ApiError::BadRequest(format!(
                "there is no account '{account}' for network drives"
            )));
        }
        let path = match (&req.path, &previous) {
            (None, Some(previous)) => previous.path.clone(),
            (path, _) => host.shared_folder(&name, path.as_deref(), req.open).await?,
        };
        let mut accounts = req.accounts;
        accounts.sort();
        accounts.dedup();
        let share = Share {
            node: state.node.clone(),
            name,
            project_id: req.project_id,
            path,
            accounts,
            read_only: req.read_only,
        };
        share.validate()?;
        if let Some(previous) = &previous
            && (previous.path != share.path || previous.project_id != share.project_id)
        {
            state.ensure_unused(previous)?;
        }
        let mut shares = state.local_shares()?;
        shares.retain(|other| other.name != share.name);
        shares.push(share.clone());
        // What the file server refuses must not stay.
        host.serve_shares(&shares).await?;
        state.store.put_record(&share)?;
        let status = match previous {
            Some(_) => StatusCode::OK,
            None => StatusCode::CREATED,
        };
        Ok((status, Json(share)))
    })
    .await
}

/// Ends a share. The folder stays with everything in it.
pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    validate_share_name(&name)?;
    let target = format!("share/{}/{name}", state.node);
    administer(
        state,
        auth,
        "share.delete",
        target,
        move |state| async move {
            let _turn = state.runtime.shares.lock().await;
            let key = share_key(&state.node, &name);
            let missing = || ApiError::NotFound("there is no such share".to_owned());
            let share: Share = state.store.record(&key)?.ok_or_else(missing)?;
            state.ensure_unused(&share)?;
            let mut shares = state.local_shares()?;
            shares.retain(|other| other.name != share.name);
            state.require_host()?.serve_shares(&shares).await?;
            state.store.delete_record::<Share>(&key)?;
            Ok(done())
        },
    )
    .await
}

/// Accounts for the network drives of all hosts.
pub(crate) async fn list_accounts(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<ShareAccount>>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.store.records()?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountRequest {
    password: Zeroizing<String>,
}

/// Creates an account for the network drives of this host or changes its password.
pub(crate) async fn put_account(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(req): Json<AccountRequest>,
) -> Result<Json<ShareAccount>, ApiError> {
    validate_share_name(&name)?;
    validate_share_password(&req.password)?;
    let target = format!("share-account/{}/{name}", state.node);
    administer(
        state,
        auth,
        "share.account.put",
        target,
        |state| async move {
            let _turn = state.runtime.shares.lock().await;
            let mut all = state.local_share_accounts()?;
            if !all.contains(&name) {
                all.push(name.clone());
            }
            let host = state.require_host()?;
            host.set_share_account(&name, &req.password, &all).await?;
            let node = state.node.clone();
            let account = ShareAccount { node, name };
            state.store.put_record(&account)?;
            Ok(Json(account))
        },
    )
    .await
}

/// Deletes an account, which also takes it out of all shares.
pub(crate) async fn delete_account(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    validate_share_name(&name)?;
    let target = format!("share-account/{}/{name}", state.node);
    administer(
        state,
        auth,
        "share.account.delete",
        target,
        |state| async move {
            let _turn = state.runtime.shares.lock().await;
            let mut all = state.local_share_accounts()?;
            if !all.contains(&name) {
                return Err(ApiError::NotFound("there is no such account".to_owned()));
            }
            all.retain(|other| *other != name);
            let mut shares = state.local_shares()?;
            for share in &mut shares {
                if share.accounts.contains(&name) {
                    share.accounts.retain(|other| *other != name);
                    state.store.put_record(share)?;
                }
            }
            let host = state.require_host()?;
            host.serve_shares(&shares).await?;
            host.delete_share_account(&name, &all).await?;
            let key = share_key(&state.node, &name);
            state.store.delete_record::<ShareAccount>(&key)?;
            Ok(done())
        },
    )
    .await
}

#[derive(Deserialize)]
pub(crate) struct FolderQuery {
    path: Option<PathBuf>,
}

/// Folders of this host that can be shared: those in `path`, or where a choice can begin.
pub(crate) async fn folders(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<FolderQuery>,
) -> Result<Json<Vec<PathBuf>>, ApiError> {
    auth.require_admin()?;
    let host = state.require_host()?;
    Ok(Json(host.folders(query.path.as_deref()).await?))
}
