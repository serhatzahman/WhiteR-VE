//! One file with everything a person needs who helps with a problem of this host: its logs, the
//! state of its disks and its network, and what the checkup has found. It holds no passwords and
//! no keys, but it does hold addresses and the names of disks and hosts. Administrators only.

use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use whiter_host::{SupportFile, pack_support, without_secrets};

use crate::AppState;
use crate::auth::AuthContext;
use crate::copies::blocking;
use crate::error::ApiError;
use crate::handlers::cluster::administer;

const ACTION: &str = "host.support_bundle";

impl AppState {
    /// What WhiteR VE itself knows. Workloads appear by number, without their names.
    async fn own_support_files(&self) -> Result<Vec<SupportFile>, ApiError> {
        let capabilities = self.hypervisor.capabilities();
        let mut about = format!(
            "version: {}\nnode: {}\ncluster: {}\nruns VMs: {}\nruns containers: {}\n",
            env!("CARGO_PKG_VERSION"),
            self.node,
            self.cluster.is_some(),
            capabilities.runs_vms,
            capabilities.runs_containers,
        );
        if let Some(access) = self.web_access {
            about += &["web interface: ", access.name(), "\n"].concat();
        }
        let lines = self.store.list_workloads()?.into_iter().map(|workload| {
            format!(
                "{} {:?} {:?} {} {}\n",
                workload.vmid, workload.kind, workload.status, workload.node, workload.vcpus
            )
        });
        let workloads: String = std::iter::once("vmid kind status node vcpus\n".to_owned())
            .chain(lines)
            .collect();
        let checkup = self.checkup().await?;
        let checkup = serde_json::to_string_pretty(&checkup)
            .map_err(|err| ApiError::Internal(format!("failed to write the checkup: {err}")))?;
        let file = |name: &str, text: String| SupportFile {
            name: name.to_owned(),
            text: without_secrets(&text),
        };
        Ok(vec![
            file("whiter/about.txt", about),
            file("whiter/workloads.txt", workloads),
            file("whiter/checkup.json", checkup),
        ])
    }
}

/// Sends the file.
pub(crate) async fn create(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Response, ApiError> {
    let target = format!("node/{}", state.node);
    let change = |state: AppState| async move {
        let mut files = state.own_support_files().await?;
        files.extend(state.require_host()?.support_files().await?);
        let now = Utc::now();
        let top = format!(
            "whiter-support-{}-{}",
            state.node,
            now.format("%Y%m%d-%H%M")
        );
        let made = u64::try_from(now.timestamp()).unwrap_or(0);
        let name = format!("{top}.tar.gz");
        let packed = blocking(move || pack_support(&top, &files, made)).await?;
        Ok((name, packed))
    };
    let (name, archive) = administer(state, auth, ACTION, target, change).await?;
    let headers = [
        (header::CONTENT_TYPE, "application/gzip".to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        ),
    ];
    Ok((headers, archive).into_response())
}
