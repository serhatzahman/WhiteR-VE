//! Applications that are installed with a few answers. They become ordinary stacks.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::Utc;
use rand::Rng;
use rand::distributions::Alphanumeric;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::OwnedMutexGuard;
use tracing::warn;
use uuid::Uuid;
use whiter_core::{
    CoreError, CoreResult, MemorySpec, MemoryUnit, NetworkPolicy, Records, RootDisk, SecretEntry,
    SecretKind, StackConfig, StackSecrets, Workload, WorkloadKind, WorkloadStatus,
    validate_workload,
};
use whiter_oci::apps::{App, AppCatalog, AppSettingKind, Words, origin};
use whiter_oci::compose::Stack;
use zeroize::Zeroizing;

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::workloads::{
    ACTION_CREATE, Setup, announce_created, audit_target, create_and_define,
};
use crate::runtime::run_blocking;
use crate::tasks::Task;

const GENERATED_LENGTH: usize = 32;
/// The ones below belong to well-known services.
const FIRST_PORT: u16 = 1024;
const DEFAULT_TIMEZONE: &str = "Etc/UTC";

/// The time zone of this host.
fn local_timezone() -> Option<String> {
    let target = std::fs::read_link("/etc/localtime").ok()?;
    let (_, zone) = target.to_str()?.split_once("zoneinfo/")?;
    Some(zone.to_owned())
}

/// The address with which this host reaches others.
fn host_address() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // Only chooses a way there. Nothing is sent, and nobody has this address.
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(address) => Some(address),
        IpAddr::V6(_) => None,
    }
}

fn ports_of(workload: &Workload) -> Vec<u16> {
    let Some(config) = &workload.stack else {
        return Vec::new();
    };
    // Stacks of an older version may not be understood any more.
    let stack = Stack::parse(&config.compose, &config.variables);
    stack.map_or_else(
        |_| Vec::new(),
        |stack| stack.ports().map(|port| port.host).collect(),
    )
}

impl AppState {
    /// The next free number. It stays locked, so two installations at once do not get the same one.
    fn reserve_vmid(&self) -> Result<(u32, OwnedMutexGuard<()>), ApiError> {
        let workloads = self.store.list_workloads()?;
        let used: BTreeSet<u32> = workloads.iter().map(|workload| workload.vmid).collect();
        for vmid in whiter_core::validate::VMID_RANGE.filter(|vmid| !used.contains(vmid)) {
            let Some(guard) = self.runtime.try_lock_workload(vmid) else {
                continue;
            };
            // An installation that ended since the list was read has freed the lock again.
            if self.store.get_workload(vmid)?.is_none() {
                return Ok((vmid, guard));
            }
        }
        Err(ApiError::Conflict("there is no free number".to_owned()))
    }

    /// People expect an application to come back after a power failure, unlike an arbitrary VM.
    fn keep_after_restart(&self, workload: &Workload) -> Result<(), ApiError> {
        let initial = self.policy_or_default(workload)?;
        self.store.upsert_record(initial, |policy| {
            policy.autostart = true;
            Ok(())
        })?;
        Ok(())
    }

    pub(crate) fn app_catalog(&self) -> Result<Arc<AppCatalog>, ApiError> {
        self.apps
            .clone()
            .ok_or_else(|| ApiError::Unsupported("this server has no applications".to_owned()))
    }

    /// Fills in what this cluster already knows, so that accepting everything works.
    fn suggest(&self, app: &App, used: &mut BTreeSet<u16>) -> App {
        let mut app = app.clone();
        for setting in &mut app.settings {
            match setting.kind {
                AppSettingKind::Timezone => {
                    let zone = local_timezone();
                    setting.default = Some(zone.unwrap_or_else(|| DEFAULT_TIMEZONE.to_owned()));
                }
                AppSettingKind::HostAddress => {
                    setting.default = host_address().map(|address| address.to_string());
                }
                AppSettingKind::Port => {
                    let wanted = setting
                        .default
                        .as_deref()
                        .and_then(|port| port.parse().ok());
                    let free = wanted.and_then(|first: u16| {
                        (first..=u16::MAX).find(|port| !used.contains(port))
                    });
                    // Two settings of the same application must not get the same one.
                    used.extend(free);
                    setting.default = free.map(|port| port.to_string());
                }
                _ => {}
            }
        }
        app
    }

    /// Gives the copy of an application ports that nothing uses yet. Those of other stacks are
    /// part of their Compose file, which only people can change.
    pub(crate) fn choose_ports(&self, config: &mut StackConfig) -> CoreResult<()> {
        let app = origin(&config.compose).and_then(|id| self.apps.as_ref()?.app(id));
        let Some(app) = app else {
            return Ok(());
        };
        let workloads = self.store.list_workloads()?;
        let mut used: BTreeSet<u16> = workloads.iter().flat_map(ports_of).collect();
        let ports = app.settings.iter();
        for setting in ports.filter(|setting| setting.kind == AppSettingKind::Port) {
            let Some(value) = config.variables.get_mut(&setting.name) else {
                continue;
            };
            let first = value.parse().unwrap_or(FIRST_PORT).max(FIRST_PORT);
            if let Some(free) = (first..=u16::MAX).find(|port| !used.contains(port)) {
                used.insert(free);
                *value = free.to_string();
            }
        }
        Ok(())
    }

    fn suggested(&self, app: &App) -> CoreResult<App> {
        let workloads = self.store.list_workloads()?;
        let mut used = workloads.iter().flat_map(ports_of).collect();
        Ok(self.suggest(app, &mut used))
    }

    /// Completes a request for an application to what matters for choosing a host.
    pub(crate) fn describe_app(&self, id: &str, request: &mut Value) {
        let app = self.apps.as_ref().and_then(|catalog| catalog.app(id));
        let (Some(app), Some(fields)) = (app, request.as_object_mut()) else {
            return;
        };
        let memory = match fields.get("memory_mib") {
            Some(Value::Null) | None => app.memory_mib.into(),
            Some(given) => given.clone(),
        };
        let memory = Value::from_iter([("value", memory), ("unit", "MB".into())]);
        fields.insert("memory".to_owned(), memory);
        fields.insert("kind".to_owned(), "oci_compose".into());
        for (name, usual) in [("vcpus", app.vcpus.into()), ("vmid", 0.into())] {
            if fields.get(name).is_none_or(Value::is_null) {
                fields.insert(name.to_owned(), usual);
            }
        }
    }

    /// The host part of the address of another host.
    fn address_of(&self, node: &str) -> Option<String> {
        let views = self.node_views();
        let view = views.iter().find(|view| view.name == node)?;
        let (host, _) = view.address.rsplit_once(':')?;
        (!host.is_empty()).then(|| host.to_owned())
    }
}

pub(crate) async fn list(
    State(state): State<AppState>,
    _auth: AuthContext,
) -> Result<Json<Vec<App>>, ApiError> {
    let catalog = state.app_catalog()?;
    let workloads = state.store.list_workloads()?;
    let used: BTreeSet<u16> = workloads.iter().flat_map(ports_of).collect();
    let apps = catalog.apps().iter();
    let offers = apps.map(|app| state.suggest(app, &mut used.clone()));
    Ok(Json(offers.collect()))
}

#[derive(Serialize)]
struct InstalledLink {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Words>,
    scheme: String,
    port: u16,
    path: String,
}

#[derive(Serialize)]
pub(crate) struct InstalledApp {
    vmid: u32,
    project_id: String,
    /// Id in the catalog, which may not know it any more.
    app: String,
    /// Address of the host in the cluster. A host of its own is where the client is connected.
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    links: Vec<InstalledLink>,
}

pub(crate) async fn list_installed(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<InstalledApp>>, ApiError> {
    let catalog = state.app_catalog()?;
    let mut workloads = state.store.list_workloads()?;
    workloads.retain(|workload| auth.can_access_project(&workload.project_id));
    let installed = workloads.iter().filter_map(|workload| {
        let config = workload.stack.as_ref()?;
        let id = origin(&config.compose)?;
        let links = catalog.app(id).map_or(&[][..], |app| &app.links);
        let links = links.iter().filter_map(|link| {
            Some(InstalledLink {
                name: link.name.clone(),
                scheme: link.scheme.clone(),
                port: config.variables.get(&link.port)?.parse().ok()?,
                path: link.path.clone(),
            })
        });
        Some(InstalledApp {
            vmid: workload.vmid,
            project_id: workload.project_id.clone(),
            app: id.to_owned(),
            host: state.address_of(&workload.node),
            links: links.collect(),
        })
    });
    Ok(Json(installed.collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InstallRequest {
    project_id: String,
    pool: String,
    /// The next free number if it is left out.
    #[serde(default)]
    vmid: Option<u32>,
    /// The name of the application if it is left out.
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    node: Option<String>,
    #[serde(default)]
    vcpus: Option<u16>,
    #[serde(default)]
    memory_mib: Option<u64>,
    #[serde(default)]
    disk_gib: Option<u32>,
    #[serde(default)]
    encrypted: bool,
    /// Settings of the application by name. The defaults apply to all others.
    #[serde(default)]
    values: BTreeMap<String, Zeroizing<String>>,
}

/// Letters and digits only, because some applications put them into addresses.
fn generate() -> Zeroizing<String> {
    let letters = OsRng.sample_iter(Alphanumeric);
    Zeroizing::new(letters.take(GENERATED_LENGTH).map(char::from).collect())
}

/// Installs an application in the background, because its images have to be downloaded first.
pub(crate) async fn install(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<String>,
    Json(req): Json<InstallRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    let catalog = state.app_catalog()?;
    let app = catalog
        .app(&id)
        .ok_or_else(|| ApiError::NotFound("there is no such application".to_owned()))?;
    let app = state.suggested(app)?;
    let (vmid, reserved) = match req.vmid {
        Some(vmid) => (vmid, None),
        None => {
            let (vmid, guard) = state.reserve_vmid()?;
            (vmid, Some(guard))
        }
    };
    let prepared = app.prepare(req.values, generate)?;
    let entries: BTreeMap<String, SecretEntry> = prepared
        .secrets
        .keys()
        .map(|secret| {
            let entry = SecretEntry {
                id: Uuid::new_v4(),
                project_id: req.project_id.clone(),
                name: format!("{vmid} {} {secret}", app.id),
                kind: SecretKind::StackSecret,
                created_utc: Utc::now().to_rfc3339(),
            };
            (secret.clone(), entry)
        })
        .collect();
    let workload = Workload {
        id: Uuid::new_v4(),
        vmid,
        project_id: req.project_id,
        name: req.name.unwrap_or_else(|| app.id.clone()),
        kind: WorkloadKind::OciCompose,
        status: WorkloadStatus::Stopped,
        node: req.node.unwrap_or_else(|| state.node.clone()),
        vcpus: req.vcpus.unwrap_or(app.vcpus),
        memory: MemorySpec {
            value: req.memory_mib.unwrap_or(app.memory_mib),
            unit: MemoryUnit::Mb,
        },
        ip_address: None,
        tailscale_dns: None,
        shielded_vtpm: false,
        vm: None,
        container: None,
        stack: Some(StackConfig {
            compose: prepared.compose,
            variables: prepared.variables,
            secrets: entries
                .iter()
                .map(|(name, entry)| (name.clone(), entry.id))
                .collect(),
            registry_logins: Vec::new(),
            image_archives: Vec::new(),
            disk: RootDisk {
                size_gib: req.disk_gib.unwrap_or(app.disk_gib),
                pool: req.pool,
                encrypted: req.encrypted,
            },
        }),
        network_policy: NetworkPolicy::default(),
        cpu_control: Default::default(),
        migration: None,
        labels: Default::default(),
        revision: 0,
    };
    // Validate first so that no unchecked input reaches the audit log.
    validate_workload(&workload)?;
    let target = audit_target(&workload);
    let permission = auth.require_operator_for_project(&workload.project_id);
    state.audit_denial(
        &auth,
        &workload.project_id,
        ACTION_CREATE,
        &target,
        permission,
    )?;
    let folders = match &workload.stack {
        Some(config) => state.stack_folders(&workload.project_id, config)?,
        None => BTreeMap::new(),
    };
    let scope = AuditScope::begin(&state, &auth, &workload.project_id, ACTION_CREATE, &target)?;
    let tasks = Arc::clone(&state.runtime.tasks);
    let secrets = prepared.secrets;
    Ok(tasks.spawn(scope, |_| async move {
        let _guard = match reserved {
            Some(guard) => guard,
            None => state.runtime.lock_workload(vmid).await,
        };
        let ids: Vec<Uuid> = entries.values().map(|entry| entry.id).collect();
        let result = async {
            let store = state.store.clone();
            let contents = secrets.clone();
            run_blocking(&state.runtime.crypto_permits, move || {
                for (name, entry) in &entries {
                    let content = contents.get(name).ok_or_else(|| {
                        CoreError::Validation(format!("the secret {name} has no value"))
                    })?;
                    store.put_secret(entry, content.as_bytes())?;
                }
                Ok(())
            })
            .await?;
            let setup = Setup {
                stack_secrets: StackSecrets {
                    folders,
                    secrets,
                    ..StackSecrets::default()
                },
                ..Setup::default()
            };
            create_and_define(&state, &workload, &setup, true).await
        };
        match result.await {
            Ok(created) => {
                if let Err(err) = state.keep_after_restart(&created) {
                    warn!(vmid, error = %err, "an application will not start together with the host");
                }
                announce_created(&state, &created);
                Ok(created)
            }
            Err(err) => {
                for id in ids {
                    if let Err(err) = state.store.delete_secret(id) {
                        warn!(%id, error = %err, "a secret of a failed installation is left over");
                    }
                }
                Err(err)
            }
        }
    }))
}
