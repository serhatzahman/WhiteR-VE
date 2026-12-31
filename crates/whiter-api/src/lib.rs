//! Axum REST/WebSocket API router for `whiterd` with Argon2id/JWT auth, RBAC,
//! project quotas, encrypted Secrets Vault, Alert Rules, Ed25519 Audit Log, and Prometheus `/metrics`.

#![forbid(unsafe_code)]

mod app_updates;
mod audit;
pub mod auth;
mod backup;
pub mod cluster;
mod computers;
mod copies;
pub mod directory;
mod disaster;
mod duties;
pub mod error;
mod handlers;
mod mail;
mod metrics;
mod migration;
mod network;
mod notices;
mod orchestrator;
mod passkeys;
mod replication;
pub mod request;
mod rolling;
mod runtime;
mod sso;
mod syslog;
mod tasks;
pub mod telemetry;
mod terminal;
mod tokens;
pub mod update;
mod ups;
mod web;
pub mod webhook;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{delete, get, post, put};
use chrono::Utc;
use tokio::sync::broadcast;
use tracing::{error, warn};
use uuid::Uuid;
use whiter_audit::{AuditSink, RedbAuditSink};
use whiter_backup::{CHUNK_BYTES, HostConfig, PointStore};
use whiter_cluster::Cluster;
use whiter_core::{
    CoreResult, History, HostOsAdapter, HypervisorBackend, LocalHostOsAdapter, MemorySpec,
    MemoryUnit, NetworkBackend, ProjectQuota, RedbStateStore, StateStore, StubHypervisorBackend,
    UserAccount, UserRole, VaultArgon2Params, VaultCipher, Workload, WorkloadChange, WorkloadKind,
    WorkloadStatus, hash_password_argon2id,
};
use whiter_host::HostControl;
use whiter_migrate::{Catalog, Library};
pub use whiter_oci::apps::AppCatalog;
use whiter_proxy::Proxy;
use zeroize::Zeroizing;

use crate::auth::JwtConfig;
use crate::backup::{config as host_config, place, plans, points, protection, recovery};
pub use crate::duties::Pace;
use crate::error::ApiError;
use crate::handlers::{
    accounts, apps, automation, checkup, cluster as cluster_handlers, containers, disks, guest,
    hardware, history, host, imports, jit, library, netstore, network as network_handlers, proxy,
    resources, shares, snapshots, support, sysupdate, tasks as task_handlers, templates, trash,
    uplink, workloads,
};
use crate::metrics::prometheus_metrics;
pub use crate::network::Flow;
pub use crate::request::RequestMeta;
use crate::runtime::RuntimeState;
use crate::telemetry::{TelemetryEvent, create_ws_ticket, ws_telemetry};
use crate::terminal::{create_display_ticket, create_terminal_ticket, ws_display, ws_terminal};
use crate::update::Updates;
use crate::webhook::{WebhookDispatcher, WebhookTarget};

pub(crate) const ACTION_LOGIN: &str = "auth.login";

const MIN_METRICS_TOKEN_BYTES: usize = 16;

/// Configuration required to assemble `AppState`.
#[derive(Clone)]
pub struct ApiConfig {
    pub cluster_name: String,
    /// At least [`auth::MIN_JWT_SECRET_BYTES`] bytes.
    pub jwt_secret: Zeroizing<String>,
    pub jwt_issuer: String,
    pub jwt_ttl_secs: u64,
    /// Requires an approved JIT ticket for `delete`, every `stop`, `isolate`, and terminals.
    pub require_jit_for_destructive: bool,
    /// Lets administrators approve their own JIT tickets, audited as `jit.breakglass_approve`.
    pub allow_self_approve_breakglass: bool,
    /// Static token accepted on `/metrics` in addition to administrator JWTs.
    pub metrics_bearer_token: Option<Zeroizing<String>>,
    pub webhook_targets: Vec<WebhookTarget>,
}

/// Collects the settings of this host.
pub type ConfigSource = dyn Fn() -> CoreResult<HostConfig> + Send + Sync;

/// Shared application state injected into every Axum route handler.
#[derive(Clone)]
pub struct AppState {
    pub cluster_name: String,
    pub store: Arc<dyn StateStore>,
    pub audit: Arc<dyn AuditSink>,
    pub hypervisor: Arc<dyn HypervisorBackend>,
    pub host_os: Arc<dyn HostOsAdapter>,
    pub jwt: Arc<JwtConfig>,
    pub telemetry_tx: broadcast::Sender<TelemetryEvent>,
    pub require_jit_for_destructive: bool,
    pub allow_self_approve_breakglass: bool,
    pub webhooks: Arc<WebhookDispatcher>,
    /// Set after [`AppState::new`]. Without it the endpoints for files and imports are disabled.
    pub library: Option<Arc<Library>>,
    /// Set after [`AppState::new`], like `library`.
    pub catalog: Option<Arc<Catalog>>,
    /// Set after [`AppState::new`], like `library`.
    pub apps: Option<Arc<AppCatalog>>,
    /// Set after [`AppState::new`], like `library`.
    pub network: Option<Arc<dyn NetworkBackend>>,
    /// Set after [`AppState::new`], like `library`.
    pub proxy: Option<Arc<Proxy>>,
    /// Set after [`AppState::new`], like `library`.
    pub host: Option<Arc<dyn HostControl>>,
    /// Set after [`AppState::new`] on hosts that keep copies of other sites.
    pub replicas: Option<Arc<PointStore>>,
    /// Set after [`AppState::new`] on hosts that can run VMs from backups. Holds sockets, so its
    /// path has to be short.
    pub recovery_dir: Option<PathBuf>,
    /// Set after [`AppState::new`], like `library`. Blocks.
    pub config_source: Option<Arc<ConfigSource>>,
    /// Set after [`AppState::new`], like `library`.
    pub history: Option<Arc<History>>,
    /// Set after [`AppState::new`] on hosts that look for new versions.
    pub updates: Option<Arc<Updates>>,
    /// Set after [`AppState::new`] on hosts that have the web interface: what they were started
    /// with.
    pub web_access: Option<whiter_core::WebAccess>,
    /// Set after [`AppState::new`]: bridges of this host that somebody has set up without
    /// WhiteR VE and that workloads may be connected to, such as the one from the installer.
    pub bridges: Vec<String>,
    /// Set after [`AppState::new`] on hosts that can turn disks into storage pools: the file
    /// that the pools are added to, one `name=location` per line.
    pub added_pools: Option<std::path::PathBuf>,
    /// Set after [`AppState::new`] on a host that runs nothing and only counts for the majority
    /// of its cluster.
    pub witness: bool,
    /// Set after [`AppState::new`] on hosts that keep backups of the computers of people: where
    /// they go unless the settings name another directory.
    pub computer_dir: Option<PathBuf>,
    /// Set after [`AppState::new`] by tests. Without it, the directory is asked over LDAP.
    pub directory: Option<Arc<dyn directory::Directory>>,
    /// Name of this host in the shared state.
    pub node: String,
    /// Set after [`AppState::new`] on members of a cluster, together with `node`.
    pub cluster: Option<Arc<Cluster>>,
    metrics_bearer_token: Option<Zeroizing<String>>,
    runtime: Arc<RuntimeState>,
}

impl AppState {
    /// Builds an `AppState` wired to caller-provided store, audit sink, hypervisor, and OS adapter.
    pub fn new(
        config: &ApiConfig,
        store: Arc<dyn StateStore>,
        audit: Arc<dyn AuditSink>,
        hypervisor: Arc<dyn HypervisorBackend>,
        host_os: Arc<dyn HostOsAdapter>,
    ) -> Result<Self, ApiError> {
        let jwt = Arc::new(JwtConfig::new(
            &config.jwt_secret,
            config.jwt_issuer.clone(),
            config.jwt_ttl_secs,
        )?);
        if config
            .metrics_bearer_token
            .as_ref()
            .is_some_and(|token| token.len() < MIN_METRICS_TOKEN_BYTES)
        {
            return Err(ApiError::BadRequest(format!(
                "metrics bearer token must be at least {MIN_METRICS_TOKEN_BYTES} bytes"
            )));
        }
        let webhooks = Arc::new(WebhookDispatcher::new(config.webhook_targets.clone())?);
        let (telemetry_tx, _) = broadcast::channel(256);
        // The host may have been renamed since its workloads were created.
        let stored = store.list_nodes()?.into_iter().next();
        let node = match stored {
            Some(node) => node.name,
            None => host_os.hostname()?,
        };
        Ok(Self {
            cluster_name: config.cluster_name.clone(),
            store,
            audit,
            hypervisor,
            host_os,
            jwt,
            telemetry_tx,
            require_jit_for_destructive: config.require_jit_for_destructive,
            allow_self_approve_breakglass: config.allow_self_approve_breakglass,
            webhooks,
            library: None,
            catalog: None,
            apps: None,
            network: None,
            proxy: None,
            host: None,
            replicas: None,
            recovery_dir: None,
            config_source: None,
            history: None,
            updates: None,
            web_access: None,
            bridges: Vec::new(),
            added_pools: None,
            witness: false,
            directory: None,
            computer_dir: None,
            node,
            cluster: None,
            metrics_bearer_token: config.metrics_bearer_token.clone(),
            runtime: Arc::new(RuntimeState::new()?),
        })
    }

    /// Bootstraps an ephemeral in-memory `AppState` suitable for tests and dry runs.
    pub fn bootstrap_in_memory(
        config: &ApiConfig,
        admin: &BootstrapAdmin<'_>,
    ) -> Result<Self, ApiError> {
        let vault = VaultCipher::with_params(
            "in-memory-dev-vault-passphrase",
            VaultArgon2Params::fast_for_tests(),
        )?;
        let store: Arc<dyn StateStore> = Arc::new(RedbStateStore::in_memory(vault)?);
        let audit: Arc<dyn AuditSink> = Arc::new(RedbAuditSink::in_memory()?);
        let hypervisor: Arc<dyn HypervisorBackend> = Arc::new(StubHypervisorBackend::new());
        let host_os: Arc<dyn HostOsAdapter> = Arc::new(LocalHostOsAdapter::default());
        seed_default_state(store.as_ref(), host_os.as_ref(), Some(admin))?;
        Self::new(config, store, audit, hypervisor, host_os)
    }

    /// Defines every stored workload on the hypervisor and adopts the state it reports.
    ///
    /// Call this once at startup, before serving requests. A workload the hypervisor rejects is
    /// logged and skipped so it cannot keep the others from being managed.
    pub async fn reconcile_workloads(&self) -> CoreResult<()> {
        let traces = self.known_here().await?;
        for workload in self.local_workloads()? {
            if let Err(err) = self.reconcile_workload(&workload, traces.as_ref()).await {
                error!(vmid = workload.vmid, id = %workload.id, error = %err, "failed to reconcile workload");
            }
        }
        Ok(())
    }

    /// Picks up what happened without the API, such as guests that shut themselves down. Skips
    /// workloads that are being operated on. Call this regularly.
    pub async fn refresh_workloads(&self) -> CoreResult<()> {
        let traces = self.known_here().await?;
        for listed in self.local_workloads()? {
            let Some(_guard) = self.runtime.try_lock_workload(listed.vmid) else {
                continue;
            };
            // It may have changed or disappeared before the lock was taken.
            let current = self.store.get_workload(listed.vmid)?;
            let Some(workload) = current.filter(|workload| self.is_local(workload)) else {
                continue;
            };
            if let Err(err) = self.reconcile_workload(&workload, traces.as_ref()).await {
                warn!(vmid = workload.vmid, id = %workload.id, error = %err, "failed to refresh workload");
            }
        }
        Ok(())
    }

    /// Workloads this host has something of. Only matters in a cluster, where workloads of other
    /// hosts can become its own.
    async fn known_here(&self) -> CoreResult<Option<Vec<(u32, Uuid)>>> {
        match &self.cluster {
            Some(_) => self.hypervisor.traces().await.map(Some),
            None => Ok(None),
        }
    }

    async fn reconcile_workload(
        &self,
        workload: &Workload,
        known_here: Option<&Vec<(u32, Uuid)>>,
    ) -> CoreResult<()> {
        let vmid = workload.vmid;
        if workload.migration.is_some() {
            return self.settle_migration(workload).await;
        }
        if known_here.is_some_and(|known| !known.contains(&(vmid, workload.id))) {
            // Its host has failed.
            warn!(vmid, "taking over a workload of another host");
            let files = self.saved_host_state(workload.id)?;
            self.hypervisor.adopt_workload(workload, &files).await?;
            self.refresh_firewall_or_log().await;
        }
        let received = self.receive(workload).await;
        let Some(observed) = self.hypervisor.runtime_state(vmid).await? else {
            return self.nothing_known(workload, received);
        };
        received?;
        if observed == workload.status {
            return self.adopt_tailscale_name(workload).await;
        }
        if workload.status == WorkloadStatus::Isolated {
            // Quarantine is a security decision, so the stored state wins over the observed one.
            warn!(
                vmid,
                ?observed,
                "re-applying isolation lost by the hypervisor"
            );
            return self.hypervisor.isolate_workload(vmid, workload.id).await;
        }
        warn!(vmid, stored = ?workload.status, ?observed, "adopting observed workload state");
        workloads::adopt_status(self, workload, observed)
    }

    /// Settles a workload that the hypervisor knows nothing of. A host that cannot run its kind at
    /// all, for example because hardware virtualization was switched off after the workload was
    /// made, has none of them running. Saying "running" there sends its owner looking in the wrong
    /// place, and a notice already says what the host lacks, so this is not repeated every time.
    fn nothing_known(&self, workload: &Workload, received: CoreResult<()>) -> CoreResult<()> {
        use WorkloadStatus::{Paused, Running, Starting, Stopping};
        let Err(whiter_core::CoreError::Unsupported(reason)) = received else {
            return received;
        };
        if !matches!(workload.status, Running | Paused | Starting | Stopping) {
            return Ok(());
        }
        let vmid = workload.vmid;
        warn!(vmid, stored = ?workload.status, %reason, "a workload cannot run on this host");
        workloads::adopt_status(self, workload, WorkloadStatus::Stopped)
    }

    /// Stores the name a container got when it joined a tailnet.
    async fn adopt_tailscale_name(&self, workload: &Workload) -> CoreResult<()> {
        let name = self.hypervisor.tailscale_name(workload.vmid).await?;
        let Some(name) = name.filter(|name| workload.tailscale_dns.as_ref() != Some(name)) else {
            return Ok(());
        };
        let (vmid, id, revision) = (workload.vmid, workload.id, workload.revision);
        let change = WorkloadChange::TailscaleDns(name);
        self.store.update_workload(vmid, id, revision, change)?;
        Ok(())
    }
}

/// First administrator account, created only if no account with that name exists yet.
pub struct BootstrapAdmin<'a> {
    pub username: &'a str,
    pub password: &'a str,
    /// Limits the account to changing its password until it has done so.
    pub must_change_password: bool,
}

/// Idempotently seeds the bootstrap administrator, default project quota, and local node.
pub fn seed_default_state(
    store: &dyn StateStore,
    host_os: &dyn HostOsAdapter,
    admin: Option<&BootstrapAdmin<'_>>,
) -> Result<(), ApiError> {
    if let Some(admin) = admin
        && store.get_user(admin.username)?.is_none()
    {
        store.create_user_checked(&UserAccount {
            id: Uuid::new_v4(),
            username: admin.username.to_owned(),
            password_hash: hash_password_argon2id(admin.password)?,
            role: UserRole::Admin,
            allowed_projects: vec!["*".to_owned()],
            totp_secret_encrypted: None,
            created_utc: Utc::now().to_rfc3339(),
            disabled: false,
            must_change_password: admin.must_change_password,
            token_version: 0,
            last_totp_counter: None,
        })?;
    }

    if store.list_project_quotas()?.is_empty() {
        store.put_project_quota(&ProjectQuota {
            project_id: "prod-core".to_owned(),
            display_name: "Production Core".to_owned(),
            max_vcpus: 64,
            max_memory_mib: 131_072,
            max_storage_gib: 2048,
            allowed_vlans: vec![1, 10, 20],
        })?;
    }

    if store.list_nodes()?.is_empty() {
        store.put_node(&host_os.sample_local_node()?)?;
    }
    Ok(())
}

/// Gives a host that is set up for real one project with room for everything, instead of the
/// example of [`seed_default_state`]. Call it first.
pub fn seed_first_project(store: &dyn StateStore) -> Result<(), ApiError> {
    if store.list_project_quotas()?.is_empty() {
        store.put_project_quota(&ProjectQuota {
            project_id: "default".to_owned(),
            display_name: "Default".to_owned(),
            max_vcpus: 256,
            max_memory_mib: 1_048_576,
            max_storage_gib: 65_536,
            // The network that the host itself is in counts as VLAN 1, and a project that may
            // not use it cannot give a network card to anything.
            allowed_vlans: vec![1],
        })?;
    }
    Ok(())
}

/// Adds a made-up running VM (vmid 100) to an empty store, for tests and `whiterd --dev` only.
/// Run [`AppState::reconcile_workloads`] afterwards to define it on the hypervisor.
pub fn seed_dev_sample_workload(store: &dyn StateStore) -> Result<(), ApiError> {
    if !store.list_workloads()?.is_empty() {
        return Ok(());
    }
    store.create_workload_checked(&Workload {
        id: Uuid::new_v4(),
        vmid: 100,
        project_id: "prod-core".to_owned(),
        name: "debian-13-core".to_owned(),
        kind: WorkloadKind::KvmVm,
        status: WorkloadStatus::Running,
        node: default_node_name(store)?,
        vcpus: 4,
        memory: MemorySpec::new(4, MemoryUnit::Gb)?,
        ip_address: Some("10.10.0.100".to_owned()),
        tailscale_dns: Some("debian-13-core.tailnet.ts.net".to_owned()),
        shielded_vtpm: true,
        vm: None,
        container: None,
        stack: None,
        network_policy: Default::default(),
        cpu_control: Default::default(),
        migration: None,
        labels: Default::default(),
        revision: 0,
    })?;
    Ok(())
}

pub(crate) fn default_node_name(store: &dyn StateStore) -> CoreResult<String> {
    Ok(store
        .list_nodes()?
        .into_iter()
        .next()
        .map_or_else(|| "whiter-node-01".to_owned(), |node| node.name))
}

/// Builds the complete Axum router (Axum 0.8 `{param}` path syntax).
///
/// Serve it with `into_make_service_with_connect_info::<SocketAddr>()`: login throttling and the
/// audit log need the client address.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/api/v1/health", get(resources::health))
        .route("/api/v1/auth/login", post(accounts::login))
        .route("/api/v1/auth/password", post(accounts::change_password))
        .route("/api/v1/auth/totp/enroll", post(accounts::enroll_totp))
        .route("/api/v1/auth/totp/confirm", post(accounts::confirm_totp))
        .route(
            "/api/v1/auth/users",
            get(accounts::list_users).post(accounts::create_user),
        )
        .route("/api/v1/auth/users/{username}", put(accounts::put_user))
        .route(
            "/api/v1/auth/users/{username}/reset",
            post(accounts::reset_user),
        )
        .route(
            "/api/v1/auth/tokens",
            get(tokens::list).post(tokens::create),
        )
        .route("/api/v1/auth/tokens/{id}", delete(tokens::delete))
        .route(
            "/api/v1/auth/passkey/options",
            post(passkeys::login_options),
        )
        .route("/api/v1/auth/passkey", post(passkeys::login))
        .route(
            "/api/v1/auth/passkeys",
            get(passkeys::list).post(passkeys::create),
        )
        .route("/api/v1/auth/passkeys/options", post(passkeys::new_options))
        .route("/api/v1/auth/passkeys/{id}", delete(passkeys::delete))
        .route("/api/v1/auth/sso", get(sso::offer))
        .route("/api/v1/auth/sso/start", post(sso::start))
        .route(
            "/api/v1/auth/sso/callback",
            get(sso::callback).post(sso::confirm),
        )
        .route("/api/v1/auth/sso/finish", post(sso::finish))
        .route(
            "/api/v1/auth/sso/settings",
            get(sso::get_settings)
                .put(sso::put_settings)
                .delete(sso::delete_settings),
        )
        .route(
            "/api/v1/auth/sso/links",
            get(sso::list_links).post(sso::start_link),
        )
        .route("/api/v1/auth/sso/links/{id}", delete(sso::delete_link))
        .route(
            "/api/v1/auth/users/{username}/disable",
            post(accounts::disable_user),
        )
        .route(
            "/api/v1/workloads",
            get(workloads::list).post(workloads::create),
        )
        .route(
            "/api/v1/workloads/addresses",
            get(guest::observed_addresses),
        )
        .route(
            "/api/v1/workloads/{vmid}",
            get(workloads::get).delete(workloads::delete),
        )
        .route("/api/v1/workloads/deleted", get(trash::list))
        .route(
            "/api/v1/workloads/{vmid}/restore-deleted",
            post(trash::restore),
        )
        .route("/api/v1/workloads/{vmid}/start", post(workloads::start))
        .route("/api/v1/workloads/{vmid}/stop", post(workloads::stop))
        .route("/api/v1/workloads/{vmid}/isolate", post(workloads::isolate))
        .route(
            "/api/v1/workloads/{vmid}/unisolate",
            post(workloads::unisolate),
        )
        .route(
            "/api/v1/workloads/{vmid}/devices",
            post(hardware::attach_device),
        )
        .route(
            "/api/v1/workloads/{vmid}/devices/{device_id}",
            delete(hardware::detach_device).patch(hardware::update_device),
        )
        .route(
            "/api/v1/workloads/{vmid}/memory",
            put(hardware::resize_memory),
        )
        .route(
            "/api/v1/workloads/{vmid}/disks/{disk_id}/size",
            put(hardware::grow_disk),
        )
        .route(
            "/api/v1/workloads/{vmid}/disks/{disk_id}/move",
            get(hardware::disk_move)
                .post(hardware::begin_disk_move)
                .delete(hardware::cancel_disk_move),
        )
        .route(
            "/api/v1/workloads/{vmid}/template",
            post(templates::convert),
        )
        .route(
            "/api/v1/workloads/{vmid}/snapshots",
            get(snapshots::list).post(snapshots::take),
        )
        .route(
            "/api/v1/workloads/{vmid}/snapshots/{name}",
            delete(snapshots::delete),
        )
        .route(
            "/api/v1/workloads/{vmid}/snapshots/{name}/restore",
            post(snapshots::restore),
        )
        .route("/api/v1/workloads/{vmid}/clone", post(templates::clone))
        .route("/api/v1/workloads/{vmid}/rescue", post(guest::start_rescue))
        .route(
            "/api/v1/workloads/{vmid}/provisioning",
            delete(guest::discard_provisioning),
        )
        .route("/api/v1/workloads/{vmid}/guest/freeze", post(guest::freeze))
        .route("/api/v1/workloads/{vmid}/guest/thaw", post(guest::thaw))
        .route(
            "/api/v1/workloads/{vmid}/guest/interfaces",
            get(guest::interfaces),
        )
        .route(
            "/api/v1/workloads/{vmid}/labels",
            put(workloads::put_labels),
        )
        .route("/api/v1/workloads/{vmid}/stack", put(containers::deploy))
        .route("/api/v1/workloads/{vmid}/update", post(containers::update))
        .route(
            "/api/v1/workloads/{vmid}/update/check",
            post(app_updates::check),
        )
        .route(
            "/api/v1/workloads/{vmid}/limits",
            put(containers::set_limits),
        )
        .route(
            "/api/v1/workloads/{vmid}/cpu",
            put(containers::set_cpu_control),
        )
        .route(
            "/api/v1/workloads/{vmid}/usb-devices",
            put(containers::set_usb_devices),
        )
        .route(
            "/api/v1/workloads/{vmid}/services",
            get(containers::services),
        )
        .route(
            "/api/v1/workloads/{vmid}/firewall",
            put(network_handlers::put_firewall).delete(network_handlers::delete_firewall),
        )
        .route(
            "/api/v1/workloads/{vmid}/traffic",
            put(network_handlers::put_traffic),
        )
        .route("/api/v1/workloads/{vmid}/logs", get(containers::logs))
        .route("/api/v1/workloads/{vmid}/usage", get(containers::usage))
        .route(
            "/api/v1/workloads/{vmid}/terminal",
            post(create_terminal_ticket),
        )
        .route(
            "/api/v1/workloads/{vmid}/display",
            post(create_display_ticket),
        )
        .route(
            "/api/v1/workloads/{vmid}/migrate",
            post(migration::migrate).delete(migration::cancel),
        )
        .route(
            "/api/v1/workloads/{vmid}/replication",
            get(replication::get_job)
                .put(replication::put_job)
                .delete(replication::delete_job)
                .post(replication::run_job),
        )
        .route(
            "/api/v1/workloads/{vmid}/policy",
            get(automation::get_policy).put(automation::put_policy),
        )
        .route(
            "/api/v1/workloads/{vmid}/history",
            get(history::of_workload),
        )
        .route("/api/v1/terminal", get(ws_terminal))
        .route("/api/v1/display", get(ws_display))
        .route("/api/v1/tasks", get(task_handlers::list))
        .route("/api/v1/tasks/{id}", get(task_handlers::get))
        .route("/api/v1/storage/pools", get(library::storage_pools))
        .route(
            "/api/v1/storage/pools/{name}/history",
            get(history::of_pool),
        )
        .route("/api/v1/library", get(library::list))
        .route(
            "/api/v1/library/{kind}/{*name}",
            put(library::upload).delete(library::delete),
        )
        .route("/api/v1/apps", get(apps::list))
        .route("/api/v1/apps/installed", get(apps::list_installed))
        .route("/api/v1/apps/updates", get(app_updates::list))
        .route("/api/v1/apps/{id}/install", post(apps::install))
        .route("/api/v1/catalog", get(library::list_catalog))
        .route("/api/v1/catalog/{id}/download", post(library::download))
        .route("/api/v1/imports", post(imports::import))
        .route("/api/v1/imports/inspect", post(imports::inspect_source))
        .route("/api/v1/imports/esxi", post(imports::copy_from_esxi))
        .route("/api/v1/networks", get(network_handlers::list))
        .route(
            "/api/v1/networks/{name}",
            put(network_handlers::put).delete(network_handlers::delete),
        )
        .route("/api/v1/network/flows", get(network_handlers::flows))
        .route("/api/v1/wireguard", get(network_handlers::list_tunnels))
        .route(
            "/api/v1/wireguard/{name}",
            put(network_handlers::put_tunnel).delete(network_handlers::delete_tunnel),
        )
        .route(
            "/api/v1/tailscale",
            get(network_handlers::tailnet_status)
                .put(network_handlers::join_tailnet)
                .delete(network_handlers::leave_tailnet),
        )
        .route("/api/v1/proxy/routes", get(proxy::list).post(proxy::create))
        .route("/api/v1/proxy/routes/{id}", delete(proxy::delete))
        .route("/api/v1/nodes", get(cluster_handlers::list_nodes))
        .route(
            "/api/v1/quotas",
            get(resources::list_quotas).post(resources::upsert_quota),
        )
        .route(
            "/api/v1/vault",
            get(resources::list_vault_secrets).post(resources::put_vault_secret),
        )
        .route("/api/v1/vault/{id}", delete(resources::delete_vault_secret))
        .route(
            "/api/v1/alerts",
            get(resources::list_alerts).post(resources::create_alert_rule),
        )
        .route("/api/v1/alerts/evaluate", post(resources::evaluate_alerts))
        .route("/api/v1/alerts/{id}", delete(resources::delete_alert_rule))
        .route("/api/v1/notices", get(notices::list))
        .route(
            "/api/v1/notices/mail",
            get(mail::get).put(mail::put).delete(mail::delete),
        )
        .route("/api/v1/notices/mail/test", post(mail::test))
        .route(
            "/api/v1/cluster/update",
            get(rolling::get).post(rolling::start).delete(rolling::stop),
        )
        .route(
            "/api/v1/auth/directory",
            get(directory::get)
                .put(directory::put)
                .delete(directory::delete),
        )
        .route("/api/v1/auth/directory/test", post(directory::test))
        .route(
            "/api/v1/syslog",
            get(syslog::get).put(syslog::put).delete(syslog::delete),
        )
        .route("/api/v1/syslog/test", post(syslog::test))
        .route("/api/v1/web/access", get(web::get).put(web::put))
        .route("/api/v1/jit/requests", get(jit::list).post(jit::create))
        .route("/api/v1/jit/requests/{id}/approve", post(jit::approve))
        .route("/api/v1/jit/requests/{id}/deny", post(jit::deny))
        .route("/api/v1/audit", get(resources::get_audit_log))
        .route("/api/v1/audit/tool-calls", post(tokens::note_tool_call))
        .route("/api/v1/ws", get(ws_telemetry))
        .route("/api/v1/ws/ticket", post(create_ws_ticket))
        .route("/metrics", get(prometheus_metrics))
        .merge(replication_routes())
        .merge(computer_routes())
        .merge(backup_routes())
        .merge(cluster_routes())
        .merge(host_routes())
        .merge(internal_routes())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            cluster::route_to_host,
        ))
        .with_state(state)
        .layer(middleware::from_fn(request::track_request))
}

/// What concerns all hosts. The leader answers it, because it decides.
fn cluster_routes() -> Router<AppState> {
    let node = "/api/v1/cluster/nodes/{name}";
    Router::new()
        .route("/api/v1/cluster", get(cluster_handlers::overview))
        .route(
            "/api/v1/cluster/invitations",
            post(cluster_handlers::invite),
        )
        .route(node, delete(cluster_handlers::remove_node))
        .route(
            &format!("{node}/settings"),
            get(cluster_handlers::get_settings).put(cluster_handlers::put_settings),
        )
        .route(
            &format!("{node}/maintenance"),
            put(cluster_handlers::set_maintenance),
        )
        .route(
            &format!("{node}/power"),
            get(cluster_handlers::get_power).post(cluster_handlers::set_power),
        )
        .route(
            &format!("{node}/confirm-down"),
            post(cluster_handlers::confirm_down),
        )
        .route(
            "/api/v1/cluster/drs",
            get(cluster_handlers::get_drs).put(cluster_handlers::put_drs),
        )
        .route(
            "/api/v1/cluster/drs/recommendations",
            get(cluster_handlers::recommendations),
        )
        .route(
            "/api/v1/cluster/drs/apply",
            post(cluster_handlers::apply_recommendations),
        )
        .route(
            "/api/v1/cluster/rules",
            get(cluster_handlers::list_rules).post(cluster_handlers::create_rule),
        )
        .route(
            "/api/v1/cluster/rules/{id}",
            delete(cluster_handlers::delete_rule),
        )
        .route("/api/v1/cluster/energy", get(cluster_handlers::energy))
        .route(
            "/api/v1/cluster/energy/price",
            put(cluster_handlers::put_energy_price),
        )
        .route(
            "/api/v1/cluster/vapps",
            get(automation::list_vapps).post(automation::create_vapp),
        )
        .route(
            "/api/v1/cluster/vapps/{id}",
            put(automation::put_vapp).delete(automation::delete_vapp),
        )
        .route(
            "/api/v1/cluster/vapps/{id}/start",
            post(automation::start_vapp),
        )
        .route(
            "/api/v1/cluster/vapps/{id}/stop",
            post(automation::stop_vapp),
        )
        .route(
            "/api/v1/cluster/schedules",
            get(automation::list_schedules).post(automation::create_schedule),
        )
        .route(
            "/api/v1/cluster/schedules/{id}",
            put(automation::set_schedule_enabled).delete(automation::delete_schedule),
        )
        .route("/api/v1/cluster/host-profiles", get(host::list_profiles))
        .route(
            "/api/v1/cluster/host-profiles/{name}",
            put(host::put_profile).delete(host::delete_profile),
        )
}

/// Copies at other sites. Every host answers for the copies it keeps itself.
/// Backups of the computers of people.
fn computer_routes() -> Router<AppState> {
    let chunk = "/api/v1/computers/{name}/chunks/{digest}";
    let snapshots = "/api/v1/computers/{name}/snapshots";
    Router::new()
        .route("/api/v1/computers", get(computers::list))
        .route(
            "/api/v1/computers/settings",
            get(computers::get_settings).put(computers::put_settings),
        )
        .route("/api/v1/computers/{name}", delete(computers::delete))
        .route("/api/v1/computers/{name}/missing", post(computers::missing))
        .route(
            chunk,
            get(computers::chunk)
                .put(computers::put_chunk)
                .layer(DefaultBodyLimit::max(CHUNK_BYTES)),
        )
        .route(
            snapshots,
            post(computers::add_snapshot).layer(DefaultBodyLimit::max(computers::MAX_LIST_BODY)),
        )
        .route(
            "/api/v1/computers/{name}/snapshots/{id}",
            get(computers::snapshot).delete(computers::delete_snapshot),
        )
}

fn replication_routes() -> Router<AppState> {
    /// Enough to list the chunks of 12 TiB.
    const MAX_POINT_BYTES: usize = 256 * 1024 * 1024;
    let inbound = "/api/v1/replication/inbound/{workload}";
    let replica = "/api/v1/replication/replicas/{source}/{workload}";
    Router::new()
        .route(
            "/api/v1/replication/sources",
            get(replication::list_sources).post(replication::create_source),
        )
        .route(
            "/api/v1/replication/sources/{name}",
            delete(replication::delete_source),
        )
        .route(
            "/api/v1/replication/plans",
            get(disaster::list).post(disaster::create),
        )
        .route(
            "/api/v1/replication/plans/{id}",
            put(disaster::put).delete(disaster::delete),
        )
        .route("/api/v1/replication/plans/{id}/run", post(disaster::run))
        .route(
            "/api/v1/replication/plans/{id}/clean-up",
            post(disaster::clean_up),
        )
        .route("/api/v1/replication/sites", get(replication::list_sites))
        .route(
            "/api/v1/replication/sites/{name}",
            put(replication::put_site).delete(replication::delete_site),
        )
        .route(
            "/api/v1/replication/replicas",
            get(replication::list_replicas),
        )
        .route(replica, delete(replication::delete_replica))
        .route(
            &format!("{replica}/promote"),
            post(replication::promote_replica),
        )
        .route(
            &format!("{inbound}/missing"),
            post(replication::missing_chunks),
        )
        .route(
            &format!("{inbound}/chunks/{{digest}}"),
            put(replication::put_chunk).layer(DefaultBodyLimit::max(CHUNK_BYTES)),
        )
        .route(
            &format!("{inbound}/points"),
            post(replication::add_point).layer(DefaultBodyLimit::max(MAX_POINT_BYTES)),
        )
}

/// Backups. A repository that is a directory of one host is served by that host.
fn backup_routes() -> Router<AppState> {
    let repository = "/api/v1/backup/repositories/{name}";
    let point = format!("{repository}/backups/{{workload}}/{{point}}");
    let plan = "/api/v1/backup/plans/{name}";
    Router::new()
        .route(
            "/api/v1/backup/repositories",
            get(backup::list_repositories),
        )
        .route(
            repository,
            put(backup::put_repository).delete(backup::forget_repository),
        )
        .route(
            &format!("{repository}/connect"),
            post(backup::connect_repository),
        )
        .route(
            &format!("{repository}/eject"),
            post(backup::eject_repository),
        )
        .route(&format!("{repository}/copy"), post(backup::copy_repository))
        .route(&format!("{repository}/backups"), get(points::list))
        .route(&point, delete(points::delete))
        .route(&format!("{point}/check"), post(points::check))
        .route(&format!("{point}/restore"), post(points::restore))
        .route(&format!("{point}/test"), post(points::test))
        .route(&format!("{point}/files"), get(points::list_files))
        .route(&format!("{point}/file"), get(points::read_file))
        .route(
            &format!("{repository}/configs"),
            get(host_config::list).post(host_config::store),
        )
        .route(
            &format!("{repository}/configs/{{node}}/{{taken}}"),
            get(host_config::read),
        )
        .route("/api/v1/backup/host-key", post(place::host_key))
        .route("/api/v1/backup/plans", get(plans::list_plans))
        .route(plan, put(plans::put_plan).delete(plans::delete_plan))
        .route(&format!("{plan}/run"), post(plans::run_plan))
        .route(&format!("{plan}/status"), get(plans::plan_status))
        .route("/api/v1/backup/recoveries", get(recovery::list))
        .route("/api/v1/backup/protection", get(protection::get))
        .route("/api/v1/workloads/{vmid}/backup", post(plans::back_up))
        .route("/api/v1/workloads/{vmid}/settle", post(recovery::settle))
        .route("/api/v1/host/config-backup", post(host_config::export))
}

/// What concerns one physical host.
fn host_routes() -> Router<AppState> {
    let environment = "/api/v1/host/boot-environments/{name}";
    Router::new()
        .route("/api/v1/host/health", get(host::health))
        .route("/api/v1/host/checkup", get(checkup::get))
        .route("/api/v1/host/support-bundle", post(support::create))
        .route("/api/v1/host/uplink", get(uplink::get).put(uplink::put))
        .route("/api/v1/host/history", get(history::of_host))
        .route("/api/v1/host/folders", get(shares::folders))
        .route(
            "/api/v1/host/update",
            get(update::get).post(update::install),
        )
        .route(
            "/api/v1/host/ups",
            get(ups::get).put(ups::put).delete(ups::delete),
        )
        .route("/api/v1/shares", get(shares::list))
        .route(
            "/api/v1/shares/{name}",
            put(shares::put).delete(shares::delete),
        )
        .route("/api/v1/share-accounts", get(shares::list_accounts))
        .route(
            "/api/v1/share-accounts/{name}",
            put(shares::put_account).delete(shares::delete_account),
        )
        .route("/api/v1/host/system-updates", get(sysupdate::get))
        .route("/api/v1/host/power", post(host::power))
        .route("/api/v1/host/pci-devices", get(host::list_pci_devices))
        .route("/api/v1/host/benchmarks/disk", post(host::measure_disk))
        .route("/api/v1/host/bridges", get(host::bridges))
        .route("/api/v1/host/disks", get(host::spare_disks))
        .route(
            "/api/v1/host/pools",
            get(disks::list).post(host::create_pool),
        )
        .route(
            "/api/v1/host/pools/{name}/disks",
            post(disks::attach).delete(disks::detach),
        )
        .route("/api/v1/host/pools/{name}/replace", post(disks::replace))
        .route("/api/v1/host/pools/{name}/scrub", post(disks::scrub))
        .route("/api/v1/host/pools/{name}/check", put(disks::set_check))
        .route(
            "/api/v1/host/network-folders",
            get(netstore::list).post(netstore::create),
        )
        .route(
            "/api/v1/host/network-folders/{name}",
            delete(netstore::delete),
        )
        .route("/api/v1/host/iscsi", get(netstore::iscsi))
        .route("/api/v1/host/iscsi/discover", post(netstore::discover))
        .route(
            "/api/v1/host/iscsi/sessions",
            post(netstore::log_in).delete(netstore::log_out),
        )
        .route(
            "/api/v1/host/benchmarks/network",
            post(host::measure_network),
        )
        .route(
            "/api/v1/host/pci-devices/{address}/sriov",
            post(host::set_sriov),
        )
        .route(
            "/api/v1/host/boot-environments",
            get(host::boot_environments).post(host::create_boot_environment),
        )
        .route(environment, delete(host::delete_boot_environment))
        .route(
            &format!("{environment}/try"),
            post(host::try_boot_environment),
        )
        .route(
            "/api/v1/host/keep-boot-environment",
            post(host::keep_boot_environment),
        )
        .route(
            "/api/v1/host/profiles/{name}",
            get(host::check_profile).post(host::apply_profile),
        )
}

/// What the hosts of a cluster ask each other.
fn internal_routes() -> Router<AppState> {
    /// Includes small files such as the variables of the firmware.
    const MAX_OFFER_BYTES: usize = 64 * 1024 * 1024;
    let migration = "/internal/v1/migrations/{vmid}/{migration}";
    Router::new()
        .route("/internal/v1/migrations", post(migration::accept))
        .layer(DefaultBodyLimit::max(MAX_OFFER_BYTES))
        .route(
            "/internal/v1/power-off",
            post(cluster_handlers::power_off_now),
        )
        .route("/internal/v1/network-test", post(host::await_network_test))
        .route(migration, delete(migration::abandon))
        .route(&format!("{migration}/finish"), post(migration::finish))
        .route(
            &format!("{migration}/channels/{{channel}}"),
            get(migration::open_channel),
        )
}
