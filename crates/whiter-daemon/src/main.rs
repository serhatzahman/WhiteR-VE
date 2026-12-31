//! `whiterd` — WhiteR VE Linux hypervisor core daemon.

#![forbid(unsafe_code)]

mod config;
mod connection;
mod fencing;
#[cfg(target_os = "linux")]
mod hypervisor;
mod membership;
mod settings;
mod tls;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use axum::Router;
use axum::extract::connect_info::Connected;
use axum::middleware;
use axum::serve::{IncomingStream, Listener};
use clap::Parser;
use rand::RngCore;
use rand::rngs::OsRng;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::{error, info, warn};
use whiter_api::telemetry::build_cluster_snapshot;
use whiter_api::{
    ApiConfig, AppState, BootstrapAdmin, Pace, build_router, seed_default_state,
    seed_dev_sample_workload, seed_first_project,
};
use whiter_audit::{AuditSink, RedbAuditSink};
use whiter_backup::PointStore;
use whiter_cluster::{Cluster, ClusterConfig, Identity, LeaseConfig};
use whiter_core::{
    CoreError, CoreResult, History, HostOsAdapter, HypervisorBackend, LocalHostOsAdapter,
    NetworkBackend, NodeMetricsSample, RedbStateStore, SelfFencing, StateStore, StoragePoolStatus,
    StubHypervisorBackend, StubNetworkBackend,
};
use whiter_host::{HostControl, SimulatedHost};
use whiter_proxy::Proxy;
use whiter_web::{Gate, WebAccess};
use zeroize::Zeroizing;

use crate::config::{DaemonArgs, HypervisorKind};
use crate::connection::Ends;
use crate::tls::TlsListener;

/// How long open requests may take to finish after a shutdown signal.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(20);
const REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const STORAGE_INTERVAL: Duration = Duration::from_secs(60);
const NETWORK_INTERVAL: Duration = Duration::from_secs(60);
const ROUTES_INTERVAL: Duration = Duration::from_secs(10);
const ADDRESSES_INTERVAL: Duration = Duration::from_secs(10);
const OBSERVE_INTERVAL: Duration = Duration::from_secs(20);
const HEALTH_INTERVAL: Duration = Duration::from_secs(60);
/// A cluster without a majority cannot tell this host what has changed.
const CATCH_UP_TIMEOUT: Duration = Duration::from_secs(45);
/// How long everything has to work before a new boot environment is kept.
const TRIAL_TIME: Duration = Duration::from_secs(120);

fn main() -> anyhow::Result<()> {
    // Fails only if a provider is already installed, which is just as good.
    let _ = tls::crypto_provider().install_default();
    let args = DaemonArgs::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to initialize Tokio runtime")?;
    runtime.block_on(async_main(args))
}

async fn async_main(mut args: DaemonArgs) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            "whiterd=info,whiter_api=info,whiter_audit=info,whiter_kvm=info,whiter_storage=info,\
             whiter_migrate=info,whiter_container=info,whiter_lxc=info,whiter_oci=info,\
             whiter_net=info,whiter_proxy=info,whiter_cluster=info,whiter_host=info,\
             whiter_backup=info",
        )
        .init();
    if let Some(command) = &args.command {
        return membership::run(&args, command).await;
    }
    args.unusable_pools = unusable_pools(&args).await;

    let tls_acceptor = args
        .check_exposure()?
        .map(|paths| tls::load_acceptor(&paths))
        .transpose()?;
    if args.dev {
        warn!("development mode: do not use this instance in production");
    }
    if !args.jit_required() {
        warn!("JIT approval for destructive operations is disabled");
    }

    let self_fencing = match &args.watchdog {
        Some(device) => {
            fencing::check_watchdog(device)?;
            SelfFencing::Watchdog
        }
        None => SelfFencing::Daemon,
    };
    let state = open_state(&args).await?;
    note_host_problems(&state, &args);
    // Workloads that are still running need their networks, and those that start their rules.
    state
        .apply_networks(false)
        .await
        .context("failed to read the stored networks")?;
    if let Err(err) = state.refresh_firewall().await {
        error!(error = %err, "failed to set up the firewall, workloads that have one cannot start");
    }
    if let Err(err) = state.serve_shares().await {
        error!(error = %err, "the network drives are not available");
    }
    state
        .resume_recoveries()
        .await
        .context("failed to read what runs from backups")?;
    state
        .reconcile_workloads()
        .await
        .context("failed to reconcile stored workloads with the hypervisor")?;

    let app = build_router(state.clone());
    if let Some(cluster) = &state.cluster {
        cluster.serve_requests(app.clone());
    }
    let gate = Gate::new(args.web_access, state.store.clone(), state.network.clone());
    if gate.access() == WebAccess::Lan {
        warn!("the web interface can be opened without a VPN");
    }
    let app = app.merge(whiter_web::router(gate));

    let listener = TcpListener::bind(args.bind)
        .await
        .with_context(|| format!("failed to bind whiterd listener on {}", args.bind))?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        wait_for_signal().await;
        info!("shutdown signal received");
        let _ = shutdown_tx.send(true);
    });
    let (pools_tx, pools_rx) = watch::channel(state.hypervisor.storage_pools().await?);
    let (health_tx, health_rx) = watch::channel(None);
    let (guard_end_tx, guard_end_rx) = watch::channel(false);
    let guard = fencing::start(state.clone(), args.watchdog.clone(), guard_end_rx)?;
    let storage_task = tokio::spawn(run_storage_loop(
        state.clone(),
        pools_tx,
        shutdown_rx.clone(),
    ));
    let telemetry_task = tokio::spawn(run_telemetry_loop(
        state.clone(),
        pools_rx.clone(),
        health_rx,
        args.telemetry_interval_secs.max(1),
        shutdown_rx.clone(),
    ));
    let refresh_task = tokio::spawn(run_refresh_loop(state.clone(), shutdown_rx.clone()));
    let network_task = tokio::spawn(run_network_loops(state.clone(), shutdown_rx.clone()));
    let duties_task = tokio::spawn({
        let (state, pools, shutdown) = (state.clone(), pools_rx.clone(), shutdown_rx.clone());
        async move {
            tokio::select! {
                () = shutdown_requested(shutdown) => {}
                () = state.do_duties(pools, self_fencing, Pace::default()) => {}
            }
        }
    });
    let host_task = tokio::spawn({
        let (state, data_dir, shutdown) =
            (state.clone(), args.data_dir.clone(), shutdown_rx.clone());
        async move {
            tokio::select! {
                () = shutdown_requested(shutdown) => {}
                () = run_health_loop(&state, health_tx) => {}
                () = async {
                    after_boot(&state, &data_dir).await;
                    keep_working_environment(&state, pools_rx).await;
                    std::future::pending::<()>().await;
                } => {}
            }
        }
    });

    info!(
        bind_addr = %args.bind,
        tls = tls_acceptor.is_some(),
        cluster = %args.cluster_name,
        node = %state.node,
        clustered = state.cluster.is_some(),
        web_access = args.web_access.name(),
        data_dir = %args.data_dir.display(),
        "whiterd started"
    );
    match tls_acceptor {
        Some(acceptor) => {
            let listener =
                TlsListener::new(listener, acceptor).context("failed to start the TLS listener")?;
            serve(listener, app, shutdown_rx).await?;
        }
        None => serve(listener, app, shutdown_rx).await?,
    }

    let _ = telemetry_task.await;
    let _ = refresh_task.await;
    let _ = network_task.await;
    let _ = storage_task.await;
    let _ = duties_task.await;
    let _ = host_task.await;
    // Until then the important workloads are guarded.
    let host_ends = host_ends().await;
    if let Err(err) = state.leave_guard(host_ends).await {
        error!(error = %err, "important workloads of this host could not be stopped");
    }
    if host_ends {
        stop_before_power_off(&state, &args.data_dir).await;
    }
    let _ = guard_end_tx.send(true);
    let _ = tokio::task::spawn_blocking(move || guard.join()).await;
    if let Some(cluster) = &state.cluster {
        cluster.shut_down();
    }
    info!("whiterd stopped cleanly");
    Ok(())
}

/// Opens the stores in the data directory and assembles the API state.
async fn open_state(args: &DaemonArgs) -> anyhow::Result<AppState> {
    let audit_path = args.data_dir.join("audit.redb");
    let audit_key_path = args.data_dir.join("audit-ed25519.key");

    let store = membership::open_store(args)?;
    let audit: Arc<dyn AuditSink> = Arc::new(
        RedbAuditSink::open_with_pinned_pubkey(
            &audit_path,
            &audit_key_path,
            args.pinned_audit_pubkey.as_deref(),
        )
        .with_context(|| format!("failed to open audit log at {}", audit_path.display()))?,
    );
    verify_audit_chain(audit.as_ref())?;

    let (host_os, host) = open_host(args);
    let identity = Identity::load(&membership::cluster_dir(args))
        .context("failed to read the membership in a cluster")?;
    // Members of a cluster share its key, so that each of them accepts all sessions.
    let jwt_secret = match &identity {
        Some(identity) => identity.jwt_secret().clone(),
        None => {
            seed(args, store.as_ref(), host_os.as_ref())?;
            args.load_jwt_secret()?
        }
    };
    let node = identity.as_ref().map(|known| known.node_name().to_owned());
    let cluster = match identity {
        Some(identity) => Some(Arc::new(start_cluster(args, identity, &store).await?)),
        None => None,
    };
    let state_store = Arc::clone(&store);
    let store: Arc<dyn StateStore> = store;
    // The sample workload does not really exist, so only a simulation can run it.
    if args.dev && args.hypervisor_kind() == HypervisorKind::Stub && cluster.is_none() {
        seed_dev_sample_workload(store.as_ref())
            .map_err(|err| anyhow!("failed to seed sample workload: {err}"))?;
    }

    let config = ApiConfig {
        cluster_name: args.cluster_name.clone(),
        jwt_secret,
        jwt_issuer: "whiterd".to_owned(),
        jwt_ttl_secs: 3600,
        require_jit_for_destructive: args.jit_required(),
        allow_self_approve_breakglass: args.allow_self_approve_breakglass,
        metrics_bearer_token: args.metrics_token.clone().map(Into::into),
        webhook_targets: args.read_webhooks()?,
    };
    let library = args.open_library()?;
    let catalog = args.open_catalog()?;
    let apps = args.open_apps()?;
    let (hypervisor, network) = open_backends(args, &store).await?;
    let proxy = Proxy::start(args.proxy_config()?, Arc::clone(&store))
        .await
        .context("failed to start the reverse proxy")?;
    let mut state = AppState::new(&config, store, audit, hypervisor, host_os)
        .map_err(|err| anyhow!("failed to build API state: {err}"))?;
    state.library = Some(Arc::new(library));
    state.catalog = Some(Arc::new(catalog));
    state.apps = Some(Arc::new(apps));
    state.network = network;
    state.proxy = Some(Arc::new(proxy));
    state.host = Some(host);
    state.updates = args.updates()?.map(Arc::new);
    state.web_access = Some(args.web_access);
    state.added_pools = Some(args.added_pools_file());
    state.witness = args.hypervisor_kind() == HypervisorKind::Witness;
    let computers = args.computer_dir.clone();
    state.computer_dir = Some(computers.unwrap_or_else(|| args.data_dir.join("computers")));
    state.bridges = args.bridges.clone();
    if let Some(node) = node {
        state.node = node;
    }
    state.cluster = cluster;
    state.config_source = Some(settings::source(
        state.node.clone(),
        state.cluster_name.clone(),
        state_store,
    ));
    if cfg!(unix) && args.hypervisor_kind() != HypervisorKind::Stub {
        let dir = std::path::absolute(args.data_dir.join("recovery"))?;
        state.recovery_dir = Some(dir);
    }
    state.history = Some(Arc::new(open_history(&args.data_dir.join("history.redb"))?));
    if let Some(dir) = &args.replica_dir {
        let replicas = open_replicas(&state, dir).context("failed to open the replica store")?;
        state.replicas = Some(Arc::new(replicas));
    }
    Ok(state)
}

/// Starts a new history if the file is damaged, because nothing else depends on it.
fn open_history(path: &Path) -> CoreResult<History> {
    History::open(path).or_else(|err| {
        warn!(error = %err, "starting a new history");
        std::fs::rename(path, path.with_extension("damaged")).map_err(|err| {
            CoreError::Storage(format!("failed to set the old history aside: {err}"))
        })?;
        History::open(path)
    })
}

/// The copies are encrypted with a key that only this host uses.
fn open_replicas(state: &AppState, dir: &Path) -> CoreResult<PointStore> {
    let name = format!("replicas/{}", state.node);
    let mut key = Zeroizing::new([0u8; 32]);
    match state.store.host_secret(&name)? {
        Some(stored) if stored.len() == key.len() => key.copy_from_slice(&stored),
        Some(_) => return Err(CoreError::Crypto("the stored key is not valid".to_owned())),
        None => {
            OsRng.fill_bytes(key.as_mut());
            state.store.put_host_secret(&name, key.as_ref())?;
        }
    }
    PointStore::open(dir.to_owned(), &key)
}

/// What this host is, and what it can do with itself. A simulation leaves the real one alone.
fn open_host(args: &DaemonArgs) -> (Arc<dyn HostOsAdapter>, Arc<dyn HostControl>) {
    #[cfg(target_os = "linux")]
    if args.hypervisor_kind() != HypervisorKind::Stub {
        let host = Arc::new(whiter_host::LinuxHost::new(whiter_host::LinuxHostConfig {
            data_dir: args.data_dir.clone(),
            fallback_name: "whiter-node-01".to_owned(),
            shares: args.share_config(),
            ups_dir: args.runtime_dir.join("ups"),
        }));
        return (Arc::clone(&host) as _, host);
    }
    let _ = args;
    (
        Arc::new(LocalHostOsAdapter::default()),
        Arc::new(SimulatedHost::default()),
    )
}

/// Prepares the state of a host that starts for the first time.
fn seed(
    args: &DaemonArgs,
    store: &RedbStateStore,
    host_os: &dyn HostOsAdapter,
) -> anyhow::Result<()> {
    let admin_exists = store
        .get_user(&args.admin_user)
        .context("failed to look up the administrator account")?
        .is_some();
    let admin_password = if admin_exists {
        None
    } else {
        Some(args.load_admin_password()?)
    };
    let admin = admin_password.as_ref().map(|password| BootstrapAdmin {
        username: &args.admin_user,
        password,
        must_change_password: !args.dev,
    });
    if !args.dev {
        seed_first_project(store)
            .map_err(|err| anyhow!("failed to create the first project: {err}"))?;
    }
    seed_default_state(store, host_os, admin.as_ref())
        .map_err(|err| anyhow!("failed to seed default state: {err}"))
}

async fn start_cluster(
    args: &DaemonArgs,
    identity: Identity,
    store: &Arc<RedbStateStore>,
) -> anyhow::Result<Cluster> {
    let port = identity.address().rsplit_once(':');
    let port = port.and_then(|(_, port)| port.parse().ok());
    let bind = match (args.cluster_bind, port) {
        (Some(bind), _) => bind,
        (None, Some(port)) => SocketAddr::from((std::net::Ipv4Addr::UNSPECIFIED, port)),
        (None, None) => bail!("the address of this host is damaged, set --cluster-bind"),
    };
    let config = ClusterConfig {
        bind,
        lease: LeaseConfig {
            duration: Duration::from_secs(args.lease_secs),
            grace: Duration::from_secs(args.grace_secs),
        },
    };
    let cluster = Cluster::start(identity, Arc::clone(store), &config)
        .context("failed to take part in the cluster")?;
    if let Err(err) = cluster.catch_up(CATCH_UP_TIMEOUT).await {
        // What runs can go on, and nothing is started before there is contact.
        warn!(error = %err, "the cluster cannot be reached, going on with what this host knows");
    }
    Ok(cluster)
}

/// Tells people what keeps this host from doing its work, for as long as it is like that.
fn note_host_problems(state: &AppState, args: &DaemonArgs) {
    if let Err(err) = state.note_host_problems(&host_problems(args)) {
        warn!(error = %err, "the problems of this host could not be told to people");
    }
}

/// Storage pools that were added later and are missing now.
async fn unusable_pools(args: &DaemonArgs) -> std::collections::BTreeMap<String, String> {
    #[cfg(target_os = "linux")]
    if args.hypervisor_kind() != HypervisorKind::Stub {
        return hypervisor::unusable_added_pools(args).await;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = args;
    std::collections::BTreeMap::new()
}

fn host_problems(args: &DaemonArgs) -> std::collections::BTreeMap<String, String> {
    let mut problems = std::collections::BTreeMap::new();
    for (pool, reason) in &args.unusable_pools {
        let problem = format!(
            "storage pool '{pool}' is not available, so workloads with disks in it cannot be \
             used. Connect its disk again, or switch on the computer that holds it, and \
             restart the host. ({reason})"
        );
        problems.insert(format!("pool-{pool}"), problem);
    }
    #[cfg(target_os = "linux")]
    if args.hypervisor_kind() == HypervisorKind::Kvm
        && let Some(reason) = hypervisor::missing_kvm()
    {
        problems.insert("virtualization".to_owned(), reason);
    }
    problems
}

type Backends = (Arc<dyn HypervisorBackend>, Option<Arc<dyn NetworkBackend>>);

async fn open_backends(args: &DaemonArgs, store: &Arc<dyn StateStore>) -> anyhow::Result<Backends> {
    match args.hypervisor_kind() {
        HypervisorKind::Stub => {
            warn!("simulated hypervisor: workloads are not really run");
            Ok((
                Arc::new(StubHypervisorBackend::new()),
                Some(Arc::new(StubNetworkBackend::default())),
            ))
        }
        HypervisorKind::Witness => {
            info!("witness: this host runs nothing, and only counts for the majority");
            Ok((Arc::new(whiter_core::UnavailableBackend::witness()), None))
        }
        #[cfg(target_os = "linux")]
        HypervisorKind::Kvm | HypervisorKind::Containers => {
            let bridges = Arc::new(whiter_net::AllowedBridges::new(args.bridges.clone()));
            let network = hypervisor::open_network(args, &bridges).await;
            let hypervisor = hypervisor::open(args, store.clone(), &bridges).await?;
            Ok((hypervisor, network))
        }
        #[cfg(not(target_os = "linux"))]
        HypervisorKind::Kvm | HypervisorKind::Containers => {
            let _ = store;
            bail!("only --hypervisor stub is available on this system")
        }
    }
}

fn verify_audit_chain(audit: &dyn AuditSink) -> anyhow::Result<()> {
    let report = audit
        .verify_chain()
        .context("failed to verify Ed25519 audit chain on startup")?;
    if !report.valid {
        bail!(
            "audit log integrity verification failed on startup: {}",
            report
                .failure_reason
                .unwrap_or_else(|| "unknown integrity failure".to_owned())
        );
    }
    info!(
        records = report.total_records,
        pubkey = %audit.verifying_key_hex(),
        "audit chain verified"
    );
    Ok(())
}

/// Serves until shutdown, then gives open requests [`SHUTDOWN_GRACE`] to finish.
async fn serve<L>(listener: L, app: Router, shutdown: watch::Receiver<bool>) -> anyhow::Result<()>
where
    L: Listener<Addr = SocketAddr>,
    Ends: for<'a> Connected<IncomingStream<'a, L>>,
{
    let app = app.layer(middleware::from_fn(connection::describe));
    let service = app.into_make_service_with_connect_info::<Ends>();
    let server =
        axum::serve(listener, service).with_graceful_shutdown(shutdown_requested(shutdown.clone()));
    tokio::select! {
        result = server => result.context("whiterd server terminated with error"),
        () = async {
            shutdown_requested(shutdown).await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => {
            warn!("closing connections that did not finish in time");
            Ok(())
        }
    }
}

async fn shutdown_requested(mut shutdown: watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|requested| *requested).await;
}

/// Notices guests that ended or changed on their own. Separate from telemetry, because a hanging
/// QEMU process can delay it.
async fn run_refresh_loop(state: AppState, shutdown_rx: watch::Receiver<bool>) {
    let shutdown = shutdown_requested(shutdown_rx);
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            () = tokio::time::sleep(REFRESH_INTERVAL) => {}
        }
        if let Err(err) = state.refresh_workloads().await {
            warn!(error = %err, "failed to refresh workloads");
        }
        // Network cards appear with every start.
        if let Err(err) = state.refresh_traffic().await {
            warn!(error = %err, "failed to refresh speed limits and mirroring");
        }
    }
}

/// Follows what happens to the network of the host and its workloads.
async fn run_network_loops(state: AppState, shutdown_rx: watch::Receiver<bool>) {
    let repair = async {
        loop {
            tokio::time::sleep(NETWORK_INTERVAL).await;
            // Something else may have replaced the rules, or an interface may only exist now.
            if let Err(err) = state.apply_networks(true).await {
                warn!(error = %err, "failed to read the stored networks");
            }
            if let Err(err) = state.refresh_firewall().await {
                error!(error = %err, "failed to renew the firewall");
            }
        }
    };
    let addresses = async {
        loop {
            // Workloads of other hosts have names here, too.
            if let Err(err) = state.refresh_addresses().await {
                warn!(error = %err, "failed to give addresses to workloads");
            }
            tokio::time::sleep(ADDRESSES_INTERVAL).await;
        }
    };
    let observed = async {
        loop {
            if let Err(err) = state.observe_addresses().await {
                warn!(error = %err, "failed to look up the addresses of workloads");
            }
            tokio::time::sleep(OBSERVE_INTERVAL).await;
        }
    };
    let routes = async {
        loop {
            if let Err(err) = state.refresh_routes().await {
                warn!(error = %err, "failed to update the routes of the proxy");
            }
            let _ = tokio::time::timeout(ROUTES_INTERVAL, state.routes_changed()).await;
        }
    };
    tokio::select! {
        () = shutdown_requested(shutdown_rx) => {}
        () = repair => {}
        () = addresses => {}
        () = observed => {}
        () = routes => {}
        () = state.collect_flows() => {}
    }
}

/// Publishes the state of the storage pools. Asking a pool can take long.
async fn run_storage_loop(
    state: AppState,
    published: watch::Sender<Vec<StoragePoolStatus>>,
    shutdown_rx: watch::Receiver<bool>,
) {
    let shutdown = shutdown_requested(shutdown_rx);
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            () = tokio::time::sleep(STORAGE_INTERVAL) => {}
        }
        tokio::select! {
            () = &mut shutdown => break,
            pools = state.hypervisor.storage_pools() => match pools {
                Ok(pools) => {
                    let _ = published.send(pools);
                }
                Err(err) => warn!(error = %err, "failed to inspect storage pools"),
            },
        }
    }
}

/// Reads all sensors. Disks can take long to answer.
async fn run_health_loop(state: &AppState, hottest_disk: watch::Sender<Option<i32>>) {
    let Some(host) = &state.host else {
        return std::future::pending().await;
    };
    loop {
        match host.health().await {
            Ok(health) => {
                if let Err(err) = state.check_disks(&health) {
                    warn!(error = %err, "nobody was told about the disks of this host");
                }
                let _ = hottest_disk.send(health.hottest_disk());
            }
            Err(err) => warn!(error = %err, "failed to read the sensors of this host"),
        }
        match host.disk_pools().await {
            Ok(pools) => {
                if let Err(err) = state.check_disk_pools(&pools) {
                    warn!(error = %err, "nobody was told about the pools of this host");
                }
            }
            Err(err) => warn!(error = %err, "failed to ask how the pools of this host are"),
        }
        tokio::time::sleep(HEALTH_INTERVAL).await;
    }
}

/// Names what a shutdown of the host has stopped, so that it runs again afterwards.
const STOPPED_AT_SHUTDOWN: &str = "stopped-at-shutdown";

/// Shuts the guests down before the operating system ends their processes, which would be like
/// pulling their plugs.
async fn stop_before_power_off(state: &AppState, data_dir: &Path) {
    info!("the host is shutting down, stopping its workloads first");
    let stopped = match state.stop_for_shutdown().await {
        Ok(stopped) => stopped,
        Err(err) => {
            error!(error = %err, "the workloads of this host could not be stopped");
            return;
        }
    };
    let noted = tokio::fs::write(data_dir.join(STOPPED_AT_SHUTDOWN), stopped);
    if let Err(err) = noted.await {
        warn!(error = %err, "these workloads stay stopped after the next start of the host");
    }
}

/// Starts again what [`stop_before_power_off`] has stopped.
async fn start_again(state: &AppState, data_dir: &Path) {
    let path = data_dir.join(STOPPED_AT_SHUTDOWN);
    let Ok(text) = tokio::fs::read_to_string(&path).await else {
        return;
    };
    if let Err(err) = state.start_again(&text).await {
        error!(error = %err, "failed to start what ran before the host was shut down");
    }
    if let Err(err) = tokio::fs::remove_file(&path).await {
        warn!(error = %err, "failed to forget what a shutdown has stopped");
    }
}

/// Starts what shall always run, once after every start of the host.
async fn after_boot(state: &AppState, data_dir: &std::path::Path) {
    let boot = tokio::fs::read_to_string("/proc/sys/kernel/random/boot_id").await;
    // Other systems have no such id, and no real workloads either.
    let Ok(boot) = boot else { return };
    let marker = data_dir.join("last-boot");
    if tokio::fs::read_to_string(&marker).await.ok().as_ref() == Some(&boot) {
        return;
    }
    if let Err(err) = state.start_after_boot().await {
        error!(error = %err, "failed to start the workloads that shall always run");
    }
    start_again(state, data_dir).await;
    if let Err(err) = tokio::fs::write(&marker, &boot).await {
        warn!(error = %err, "workloads may be started again when the daemon restarts");
    }
}

/// Keeps a new boot environment after everything has worked for a while. Otherwise
/// `whiterd boot-check` restarts the host, which then uses the old one again.
async fn keep_working_environment(
    state: &AppState,
    pools: watch::Receiver<Vec<StoragePoolStatus>>,
) {
    let Some(host) = &state.host else { return };
    loop {
        tokio::time::sleep(TRIAL_TIME).await;
        // Fails on hosts without such environments.
        let Ok(environments) = host.boot_environments().await else {
            return;
        };
        let is_trial = |known: &&whiter_host::BootEnvironment| known.running && !known.default;
        let Some(trial) = environments.iter().find(is_trial) else {
            return;
        };
        let offline = pools.borrow().iter().any(|pool| !pool.online);
        if offline || !state.has_contact() {
            warn!(
                name = trial.name,
                "the new boot environment does not work properly yet"
            );
            continue;
        }
        match host.keep_boot_environment().await {
            Ok(()) => info!(
                name = trial.name,
                "the new boot environment works and is kept"
            ),
            Err(err) => error!(error = %err, "failed to keep the new boot environment"),
        }
        return;
    }
}

/// Whether the operating system is shutting down, and not only the daemon.
async fn host_ends() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    let answer = tokio::process::Command::new("systemctl")
        .arg("is-system-running")
        .output()
        .await;
    answer.is_ok_and(|answer| answer.stdout.trim_ascii() == b"stopping")
}

fn fullest_pct(pools: &[StoragePoolStatus]) -> f32 {
    let online = pools
        .iter()
        .filter(|pool| pool.online && pool.total_bytes > 0);
    online
        .map(|pool| (pool.used_bytes() as f64 / pool.total_bytes as f64 * 100.0) as f32)
        .fold(0.0, f32::max)
}

async fn run_telemetry_loop(
    state: AppState,
    pools: watch::Receiver<Vec<StoragePoolStatus>>,
    hottest_disk: watch::Receiver<Option<i32>>,
    interval_secs: u64,
    shutdown_rx: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
    let shutdown = shutdown_requested(shutdown_rx);
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            _ = ticker.tick() => {
                let (storage_pct, disk) = (fullest_pct(&pools.borrow()), *hottest_disk.borrow());
                let checked = check_alerts(&state, storage_pct, disk, Instant::now());
                let offline = pools.borrow().clone();
                if let Err(err) = checked.and_then(|()| state.check_pools(&offline)) {
                    warn!(error = %err, "failed to record node telemetry");
                }
                match build_cluster_snapshot(&state) {
                    Ok(snapshot) => {
                        let _ = state.telemetry_tx.send(snapshot);
                    }
                    Err(err) => warn!(error = %err, "failed to build cluster snapshot"),
                }
            }
        }
    }
}

/// Compares the current state of this host with the alert rules.
fn check_alerts(
    state: &AppState,
    storage_pct: f32,
    hottest_disk: Option<i32>,
    now: Instant,
) -> CoreResult<()> {
    let node = state.host_os.sample_local_node()?;
    let sample = NodeMetricsSample {
        node_name: state.node.clone(),
        cpu_pct: node.cpu_usage_pct,
        zfs_capacity_pct: storage_pct,
        // Without a sensor nothing is too hot.
        nvme_temp_c: hottest_disk.map_or(0.0, |celsius| celsius as f32),
    };
    state.check_alerts(&sample, now)
}

/// Completes on Ctrl-C and, on Unix, on SIGTERM as sent by systemd.
async fn wait_for_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            error!(error = %err, "failed to listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                error!(error = %err, "failed to listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use whiter_api::telemetry::TelemetryEvent;
    use whiter_core::{AlertMetric, AlertRule, NoticeKind, StorageKind};

    use super::*;

    #[test]
    fn the_fullest_online_pool_counts() {
        let pool = |online, total_bytes, available_bytes| StoragePoolStatus {
            name: "p".to_owned(),
            kind: StorageKind::Directory,
            shared: false,
            online,
            total_bytes,
            available_bytes,
            forecast: None,
        };
        let pools = [
            pool(true, 100, 60),
            pool(true, 200, 20),
            pool(false, 100, 0),
        ];
        assert!((fullest_pct(&pools) - 90.0).abs() < 0.01);
        assert!(fullest_pct(&[pool(true, 0, 0)]) < 0.01);
    }

    #[test]
    fn hot_disks_raise_alerts() -> anyhow::Result<()> {
        let config = ApiConfig {
            cluster_name: "test".to_owned(),
            jwt_secret: "0123456789abcdef0123456789abcdef".to_owned().into(),
            jwt_issuer: "test".to_owned(),
            jwt_ttl_secs: 60,
            require_jit_for_destructive: true,
            allow_self_approve_breakglass: false,
            metrics_bearer_token: None,
            webhook_targets: Vec::new(),
        };
        let admin = BootstrapAdmin {
            username: "admin",
            password: "admin-secret-password",
            must_change_password: false,
        };
        let state = AppState::bootstrap_in_memory(&config, &admin)?;
        state.store.put_alert_rule(&AlertRule {
            id: uuid::Uuid::new_v4(),
            project_id: "*".to_owned(),
            metric: AlertMetric::NvmeTempC,
            threshold: 70.0,
            duration_secs: 60,
            enabled: true,
        })?;
        let mut events = state.telemetry_tx.subscribe();
        let begin = Instant::now();
        let mut check = |second: u64, disk| -> anyhow::Result<Vec<&'static str>> {
            let now = begin + Duration::from_secs(second);
            check_alerts(&state, 10.0, disk, now)?;
            let mut told = Vec::new();
            while let Ok(event) = events.try_recv() {
                told.push(match event {
                    TelemetryEvent::AlertTriggered { .. } => "alert",
                    TelemetryEvent::NoticeAdded { notice } => match notice.what {
                        NoticeKind::Alert { .. } => "notice",
                        NoticeKind::AlertOver { .. } => "over",
                        _ => "something else",
                    },
                    _ => "something else",
                });
            }
            Ok(told)
        };
        let nothing: Vec<&str> = Vec::new();
        assert_eq!(check(0, None)?, nothing);
        assert_eq!(check(90, Some(60))?, nothing);
        // Only after a minute, and only once.
        assert_eq!(check(100, Some(80))?, nothing);
        assert_eq!(check(130, Some(60))?, nothing);
        assert_eq!(check(140, Some(80))?, nothing);
        assert_eq!(check(199, Some(80))?, nothing);
        assert_eq!(check(200, Some(80))?, ["notice", "alert"]);
        assert_eq!(check(260, Some(85))?, nothing);
        assert_eq!(check(270, Some(50))?, nothing);
        assert_eq!(check(330, Some(50))?, ["over"]);
        assert_eq!(check(400, Some(50))?, nothing);
        Ok(())
    }
}
