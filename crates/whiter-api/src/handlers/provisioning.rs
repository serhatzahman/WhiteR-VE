//! First-boot configuration of a guest. Requests name vault entries instead of containing secrets.

use serde::Deserialize;
use uuid::Uuid;
use whiter_core::{
    GuestProvisioning, SecretKind, StaticNetwork, TailscaleJoin, WindowsSetup, Workload,
    WorkloadKind,
};
use zeroize::Zeroizing;

use crate::AppState;
use crate::error::ApiError;
use crate::runtime::run_blocking;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProvisioningRequest {
    /// Containers are always set up for `root`, everything else needs a name.
    #[serde(default)]
    admin_user: Option<String>,
    /// Vault entry of kind `guest_password`.
    #[serde(default)]
    password_secret_id: Option<Uuid>,
    #[serde(default)]
    ssh_authorized_keys: Vec<String>,
    /// Vault entries of kind `ssh_key`, which contain more public keys, one per line.
    #[serde(default)]
    ssh_key_secret_ids: Vec<Uuid>,
    #[serde(default)]
    network: Option<StaticNetwork>,
    #[serde(default)]
    tailscale: Option<TailscaleRequest>,
    #[serde(default)]
    windows: WindowsSetup,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TailscaleRequest {
    /// Vault entry of kind `tailscale_auth_key`.
    auth_key_secret_id: Uuid,
    #[serde(default)]
    login_server: Option<String>,
}

impl ProvisioningRequest {
    pub(super) fn joins_tailnet(&self) -> bool {
        self.tailscale.is_some()
    }

    /// Reads the secrets, which must belong to the project of `workload`.
    pub(crate) async fn resolve(
        self,
        state: &AppState,
        workload: &Workload,
    ) -> Result<GuestProvisioning, ApiError> {
        let admin_user = match (workload.kind, self.admin_user) {
            (WorkloadKind::OciCompose, _) => {
                return Err(ApiError::BadRequest(
                    "stacks are described completely by their Compose file".to_owned(),
                ));
            }
            (_, Some(name)) => name,
            (WorkloadKind::LxcCt, None) => "root".to_owned(),
            (WorkloadKind::KvmVm, None) => {
                return Err(ApiError::BadRequest("admin_user is missing".to_owned()));
            }
        };
        let project = &workload.project_id;
        let admin_password = match self.password_secret_id {
            Some(id) => Some(read_secret(state, project, id, SecretKind::GuestPassword).await?),
            None => None,
        };
        let tailscale = match self.tailscale {
            Some(join) => Some(TailscaleJoin {
                auth_key: read_secret(
                    state,
                    project,
                    join.auth_key_secret_id,
                    SecretKind::TailscaleAuthKey,
                )
                .await?,
                login_server: join.login_server,
            }),
            None => None,
        };
        let mut ssh_authorized_keys = self.ssh_authorized_keys;
        for id in self.ssh_key_secret_ids {
            let keys = read_secret(state, project, id, SecretKind::SshKey).await?;
            if keys.contains("PRIVATE KEY") {
                return Err(ApiError::BadRequest(format!(
                    "vault secret {id} is a private key, a guest needs the public one"
                )));
            }
            let lines = keys.lines().map(str::trim).filter(|line| !line.is_empty());
            ssh_authorized_keys.extend(lines.map(str::to_owned));
        }
        let provisioning = GuestProvisioning {
            admin_user,
            admin_password,
            ssh_authorized_keys,
            network: self.network,
            tailscale,
            windows: self.windows,
        };
        match workload.kind {
            WorkloadKind::KvmVm => provisioning.validate(workload.vm_config().guest_os)?,
            WorkloadKind::LxcCt | WorkloadKind::OciCompose => provisioning.validate_values()?,
        }
        Ok(provisioning)
    }
}

pub(super) async fn read_secret(
    state: &AppState,
    project_id: &str,
    id: Uuid,
    kind: SecretKind,
) -> Result<Zeroizing<String>, ApiError> {
    // The same answer for missing and foreign entries, so that ids cannot be probed.
    let missing = || {
        ApiError::BadRequest(format!(
            "vault secret {id} of kind {} not found in project {project_id}",
            kind.as_str()
        ))
    };
    let known = state
        .store
        .list_secrets(Some(project_id))?
        .iter()
        .any(|entry| entry.id == id && entry.kind == kind);
    if !known {
        return Err(missing());
    }
    let store = state.store.clone();
    let secret = run_blocking(&state.runtime.crypto_permits, move || {
        Ok(store.get_secret_plaintext(id)?)
    })
    .await?;
    let (_, plaintext) = secret.ok_or_else(missing)?;
    std::str::from_utf8(&plaintext)
        .map(|text| Zeroizing::new(text.to_owned()))
        .map_err(|_| ApiError::BadRequest(format!("vault secret {id} is not valid UTF-8")))
}
