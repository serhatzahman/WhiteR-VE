//! Several hosts with simulated hypervisors in one process, which talk to each other for real.

use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::{Method, StatusCode};
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;
use whiter_api::{AppState, Pace, build_router, seed_default_state};
use whiter_audit::RedbAuditSink;
use whiter_cluster::{Cluster, ClusterConfig, Identity, JoinToken, LeaseConfig, join};
use whiter_core::{
    CoreResult, History, HistoryPoint, HypervisorBackend, LocalHostOsAdapter, NoticeFeed,
    NoticeKind, RedbStateStore, SelfFencing, StubHypervisorBackend, UnavailableBackend,
    VaultArgon2Params, VaultCipher, Workload, WorkloadStatus,
};
use whiter_host::SimulatedHost;

use crate::support::{
    ADMIN, ADMIN_PASSWORD, TestError, TestResult, json_obj, login_token, run_async, send_json,
    test_config, text, vm_spec,
};

const SHARED_POOL: &str = "shared";
/// A host of this name runs nothing and only counts for the majority.
const WITNESS: &str = "witness";

struct TestHost {
    name: String,
    state: AppState,
    router: Router,
    stub: Arc<StubHypervisorBackend>,
    machine: Arc<SimulatedHost>,
    duties: JoinHandle<()>,
    fencing: JoinHandle<()>,
    _dir: TempDir,
}

fn new_store() -> CoreResult<Arc<RedbStateStore>> {
    let params = VaultArgon2Params::fast_for_tests();
    let vault = VaultCipher::with_params("the-same-passphrase-everywhere", params)?;
    Ok(Arc::new(RedbStateStore::in_memory(vault)?))
}

impl TestHost {
    async fn start(
        name: &str,
        token: Option<&JoinToken>,
        self_fencing: SelfFencing,
        require_jit: bool,
    ) -> Result<Self, TestError> {
        let dir = TempDir::new()?;
        let store = new_store()?;
        let bind = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?;
        let config = test_config(require_jit);
        let host_os = Arc::new(LocalHostOsAdapter::default());
        let identity = match token {
            Some(token) => join(dir.path(), &store, name, &bind.to_string(), token).await?,
            None => {
                seed_default_state(store.as_ref(), host_os.as_ref(), Some(&ADMIN))?;
                let secret = config.jwt_secret.clone();
                Identity::create(dir.path(), &store, name, &bind.to_string(), secret)?
            }
        };
        let cluster = Cluster::start(identity, Arc::clone(&store), &cluster_config(bind))?;
        cluster.catch_up(Duration::from_secs(20)).await?;
        let stub = Arc::new(StubHypervisorBackend::with_shared_pool(SHARED_POOL));
        let machine = Arc::new(SimulatedHost::default());
        let hypervisor: Arc<dyn HypervisorBackend> = match name {
            WITNESS => Arc::new(UnavailableBackend::witness()),
            _ => Arc::clone(&stub) as _,
        };
        let mut state = AppState::new(
            &config,
            store,
            Arc::new(RedbAuditSink::in_memory()?),
            hypervisor,
            host_os,
        )?;
        state.witness = name == WITNESS;
        state.node = name.to_owned();
        state.host = Some(Arc::clone(&machine) as _);
        state.cluster = Some(Arc::new(cluster));
        state.history = Some(Arc::new(History::in_memory()?));
        let router = build_router(state.clone());
        if let Some(cluster) = &state.cluster {
            cluster.serve_requests(router.clone());
        }
        let duties = tokio::spawn(run_duties(state.clone(), self_fencing));
        let fencing = tokio::spawn(run_fencing(state.clone()));
        Ok(Self {
            name: name.to_owned(),
            state,
            router,
            stub,
            machine,
            duties,
            fencing,
            _dir: dir,
        })
    }

    /// Like a power failure.
    fn switch_off(&self) {
        self.duties.abort();
        self.fencing.abort();
        self.lose_contact();
    }

    /// The host goes on, but alone.
    fn lose_contact(&self) {
        if let Some(cluster) = &self.state.cluster {
            cluster.shut_down();
        }
    }

    fn workload(&self, vmid: u32) -> Result<Workload, TestError> {
        let workload = self.state.store.get_workload(vmid)?;
        Ok(workload.ok_or("workload is missing")?)
    }

    fn runs(&self, vmid: u32) -> bool {
        let state = self.stub.recorded_state(vmid);
        state.is_ok_and(|state| state == Some(WorkloadStatus::Running))
    }

    fn knows(&self, vmid: u32) -> bool {
        let state = self.stub.recorded_state(vmid);
        state.is_ok_and(|state| state.is_some())
    }
}

impl Drop for TestHost {
    fn drop(&mut self) {
        self.switch_off();
    }
}

fn cluster_config(bind: SocketAddr) -> ClusterConfig {
    ClusterConfig {
        bind,
        lease: LeaseConfig {
            duration: Duration::from_secs(2),
            grace: Duration::from_secs(1),
        },
    }
}

async fn run_duties(state: AppState, self_fencing: SelfFencing) {
    let pools = state.hypervisor.storage_pools().await;
    let (_sender, pools) = watch::channel(pools.unwrap_or_default());
    let pace = Pace {
        heartbeat: Duration::from_millis(300),
        decisions: Duration::from_millis(300),
        housekeeping: Duration::from_millis(700),
    };
    let refresh = async {
        loop {
            tokio::time::sleep(Duration::from_millis(300)).await;
            // Fails while the host has no contact.
            let _ = state.refresh_workloads().await;
        }
    };
    tokio::select! {
        () = state.do_duties(pools, self_fencing, pace) => {}
        () = refresh => {}
    }
}

async fn run_fencing(state: AppState) {
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = state.fence().await;
    }
}

struct TestCluster {
    hosts: Vec<TestHost>,
    admin: String,
}

impl TestCluster {
    async fn start(self_fencing: SelfFencing) -> Result<Self, TestError> {
        Self::with_options(self_fencing, false).await
    }

    async fn with_options(self_fencing: SelfFencing, jit: bool) -> Result<Self, TestError> {
        Self::of(["beta", "gamma"], self_fencing, jit).await
    }

    /// A cluster of `alpha` and two more hosts.
    async fn of(
        others: [&str; 2],
        self_fencing: SelfFencing,
        jit: bool,
    ) -> Result<Self, TestError> {
        let first = TestHost::start("alpha", None, self_fencing, jit).await?;
        let mut hosts = vec![first];
        for name in others {
            let cluster = hosts.first().and_then(|host| host.state.cluster.clone());
            let token = cluster.ok_or("no cluster")?.invite()?;
            hosts.push(TestHost::start(name, Some(&token), self_fencing, jit).await?);
        }
        let router = hosts.first().map(|host| host.router.clone());
        let admin = login_token(&router.ok_or("no host")?, "admin", ADMIN_PASSWORD).await?;
        let cluster = Self { hosts, admin };
        eventually("three hosts that take part", || {
            cluster.hosts.iter().all(|host| {
                let nodes = host.state.cluster.as_ref().map(|cluster| cluster.nodes());
                nodes.is_some_and(|nodes| {
                    let ready = |node: &&whiter_core::NodeView| {
                        node.voter && node.online && node.status.is_some()
                    };
                    nodes.iter().filter(ready).count() == 3
                })
            })
        })
        .await?;
        Ok(cluster)
    }

    fn host(&self, name: &str) -> Result<&TestHost, TestError> {
        let mut hosts = self.hosts.iter();
        Ok(hosts
            .find(|host| host.name == name)
            .ok_or("there is no such host")?)
    }

    /// Any host but the named ones.
    fn other_than(&self, names: &[&str]) -> Result<&TestHost, TestError> {
        let mut hosts = self.hosts.iter();
        Ok(hosts
            .find(|host| !names.contains(&host.name.as_str()))
            .ok_or("there is no other host")?)
    }

    fn leader(&self) -> Result<&TestHost, TestError> {
        let mut hosts = self.hosts.iter();
        let leads = |host: &&TestHost| {
            let cluster = host.state.cluster.as_ref();
            cluster.is_some_and(|cluster| cluster.is_leader())
        };
        Ok(hosts.find(leads).ok_or("there is no leader")?)
    }

    /// Asks a host as the administrator.
    async fn ask(
        &self,
        host: &str,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), TestError> {
        send_json(
            &self.host(host)?.router,
            method,
            uri,
            Some(&self.admin),
            body,
        )
        .await
    }

    async fn expect(
        &self,
        host: &str,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> Result<Value, TestError> {
        let (status, answer) = self.ask(host, method, uri, body).await?;
        assert!(status.is_success(), "{uri}: {status} {answer}");
        Ok(answer)
    }

    /// Creates a VM with a disk on a host through another one, and starts it.
    async fn add_vm(&self, through: &str, on: &str, vmid: u32, pool: &str) -> TestResult {
        let mut spec = vm_spec(vmid, "prod-core", &format!("vm-{vmid}"));
        let disk = json_obj([
            ("type", Value::from("disk")),
            ("pool", Value::from(pool)),
            ("size_gib", Value::from(4)),
        ]);
        let vm = json_obj([
            ("cpu", Value::from("portable")),
            ("devices", Value::from(vec![disk])),
        ]);
        if let Value::Object(fields) = &mut spec {
            fields.insert("node".to_owned(), Value::from(on));
            fields.insert("vm".to_owned(), vm);
        }
        self.expect(through, Method::POST, "/api/v1/workloads", Some(spec))
            .await?;
        let start = format!("/api/v1/workloads/{vmid}/start");
        self.expect(through, Method::POST, &start, None).await?;
        assert!(self.host(on)?.runs(vmid));
        Ok(())
    }

    async fn protect(&self, vmid: u32) -> Result<Value, TestError> {
        let policy = json_obj([("high_availability", Value::from(true))]);
        let uri = format!("/api/v1/workloads/{vmid}/policy");
        self.expect("alpha", Method::PUT, &uri, Some(policy)).await
    }

    async fn finish_task(&self, host: &str, task: &Value) -> Result<Value, TestError> {
        let uri = format!("/api/v1/tasks/{}", text(task, "id"));
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let task = self.expect(host, Method::GET, &uri, None).await?;
            if text(&task, "state") != "running" {
                return Ok(task);
            }
            if Instant::now() > deadline {
                return Err(format!("the task never ended: {task}").into());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn migrate(&self, through: &str, vmid: u32, to: &str) -> Result<Value, TestError> {
        let uri = format!("/api/v1/workloads/{vmid}/migrate");
        let body = json_obj([("to", Value::from(to))]);
        let task = self.expect(through, Method::POST, &uri, Some(body)).await?;
        self.finish_task(through, &task).await
    }
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(25);
    while !check() {
        if Instant::now() > deadline {
            return Err(format!("{what}: did not happen").into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

#[test]
fn any_host_answers_for_all() -> TestResult {
    run_async(async {
        let cluster = TestCluster::start(SelfFencing::Daemon).await?;
        cluster.add_vm("alpha", "beta", 200, "local").await?;
        assert!(!cluster.host("alpha")?.knows(200));
        // Reads are answered everywhere, and changes by the host that has the workload.
        eventually("the news about the VM", || {
            let hosts = &mut cluster.hosts.iter();
            hosts.all(|host| {
                host.workload(200)
                    .is_ok_and(|vm| vm.status == WorkloadStatus::Running)
            })
        })
        .await?;
        let stop = "/api/v1/workloads/200/stop";
        cluster.expect("gamma", Method::POST, stop, None).await?;
        assert!(!cluster.host("beta")?.runs(200));
        // A client can also choose the host.
        for name in ["alpha", "beta", "gamma"] {
            let uri = format!("/api/v1/host/health?node={name}");
            let health = cluster.expect("alpha", Method::GET, &uri, None).await?;
            assert_eq!(text(&health, "node"), name);
        }
        let (status, _) = cluster
            .ask("alpha", Method::GET, "/api/v1/host/health?node=delta", None)
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // Each host knows what the VM did while it was there.
        let vm = cluster.host("beta")?.workload(200)?.id.to_string();
        let now = u64::try_from(chrono::Utc::now().timestamp())?;
        for (name, ago) in [("alpha", 1200), ("beta", 600)] {
            let history = &cluster.host(name)?.state.history;
            let history = history.as_ref().ok_or("no history")?;
            for (at, load) in [(now - ago, 40.0), (now - 60, 0.0)] {
                history.note(&vm, &HistoryPoint::new(at, load, 64, None, None));
            }
            history.save()?;
        }
        for name in ["alpha", "beta", "gamma"] {
            let uri = "/api/v1/workloads/200/history?range=hour";
            let view = cluster.expect(name, Method::GET, uri, None).await?;
            let points = view.get("points").and_then(Value::as_array);
            let loads = points.into_iter().flatten();
            let loads = loads.filter(|point| point.get("cpu_pct") == Some(&Value::from(40.0)));
            assert_eq!(loads.count(), 2, "{name}: {view}");
        }
        // Hosts that are asked by strangers do not ask others.
        let router = &cluster.host("alpha")?.router;
        let uri = "/api/v1/host/health?node=beta";
        let (status, _) = send_json(router, Method::GET, uri, None, None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Nor can clients use what is only for hosts.
        for uri in ["/internal/v1/migrations", "/internal/v1/power-off"] {
            let (status, _) = cluster
                .ask("alpha", Method::POST, uri, Some(json_obj([])))
                .await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        }
        // Whoever answers, there is one overview.
        for name in ["alpha", "beta", "gamma"] {
            let view = cluster
                .expect(name, Method::GET, "/api/v1/cluster", None)
                .await?;
            assert_eq!(text(&view, "leader"), cluster.leader()?.name);
            assert_eq!(view.get("voters"), Some(&Value::from(3)));
            assert_eq!(view.get("tolerated_failures"), Some(&Value::from(1)));
            let nodes = view.get("nodes").and_then(Value::as_array);
            assert_eq!(nodes.map(Vec::len), Some(3));
        }
        // Without a wish, the cluster finds a host.
        let spec = vm_spec(201, "prod-core", "anywhere");
        cluster
            .expect("alpha", Method::POST, "/api/v1/workloads", Some(spec))
            .await?;
        let at = cluster.hosts.iter().filter(|host| host.knows(201)).count();
        assert_eq!(at, 1);
        Ok(())
    })
}

#[test]
fn workloads_move_without_losing_anything() -> TestResult {
    run_async(async {
        let cluster = TestCluster::start(SelfFencing::Daemon).await?;
        cluster.add_vm("alpha", "alpha", 200, "local").await?;
        let memory = cluster.host("alpha")?.stub.memory(200)?;
        for (to, through) in [("beta", "gamma"), ("gamma", "beta"), ("alpha", "alpha")] {
            let task = cluster.migrate(through, 200, to).await?;
            assert_eq!(text(&task, "state"), "completed", "{task}");
            let host = cluster.host(to)?;
            assert!(host.runs(200), "it goes on");
            assert_eq!(host.stub.memory(200)?, memory, "with all it knew");
            let running = cluster.hosts.iter().filter(|host| host.knows(200)).count();
            assert_eq!(running, 1, "only on one host");
            let workload = host.workload(200)?;
            assert_eq!(workload.node, to);
            assert!(workload.migration.is_none());
            assert_eq!(workload.status, WorkloadStatus::Running);
        }
        let uri = "/api/v1/workloads/200/migrate";
        let body = |to: &str| Some(json_obj([("to", Value::from(to))]));
        let (status, answer) = cluster
            .ask("beta", Method::POST, uri, body("alpha"))
            .await?;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "it is there already: {answer}"
        );
        let (status, _) = cluster
            .ask("beta", Method::POST, uri, body("delta"))
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Its snapshots would stay behind.
        let snapshots = "/api/v1/workloads/200/snapshots";
        let first = json_obj([("name", Value::from("first"))]);
        let (status, answer) = cluster
            .ask("beta", Method::POST, snapshots, Some(first))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
        let (status, answer) = cluster.ask("beta", Method::POST, uri, body("beta")).await?;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(answer.to_string().contains("snapshots"), "{answer}");
        let first = format!("{snapshots}/first");
        let (status, _) = cluster.ask("beta", Method::DELETE, &first, None).await?;
        assert_eq!(status, StatusCode::OK);
        let task = cluster.migrate("beta", 200, "beta").await?;
        assert_eq!(text(&task, "state"), "completed", "{task}");
        Ok(())
    })
}

#[test]
fn important_workloads_survive_their_host() -> TestResult {
    run_async(async {
        let cluster = TestCluster::start(SelfFencing::Watchdog).await?;
        let failing = cluster.other_than(&["alpha"])?.name.clone();
        cluster.add_vm("alpha", &failing, 200, SHARED_POOL).await?;
        cluster.add_vm("alpha", &failing, 201, "local").await?;
        cluster.add_vm("alpha", &failing, 202, SHARED_POOL).await?;
        let policy = cluster.protect(200).await?;
        let warnings = |policy: &Value| policy.get("warnings").and_then(Value::as_array).cloned();
        assert_eq!(warnings(&policy), Some(Vec::new()));
        let policy = cluster.protect(201).await?;
        assert_eq!(warnings(&policy).map(|list| list.len()), Some(1));
        let id = cluster.host(&failing)?.workload(200)?.id;

        cluster.host(&failing)?.switch_off();
        let survivors: Vec<&TestHost> = cluster
            .hosts
            .iter()
            .filter(|host| host.name != failing)
            .collect();
        eventually("the restart elsewhere", || {
            survivors.iter().any(|host| host.runs(200))
        })
        .await?;
        let workload = survivors.first().ok_or("no host is left")?.workload(200)?;
        assert_eq!(workload.id, id);
        assert_ne!(workload.node, failing);
        // Its disk is gone with its host, and nobody asked for the other one to be restarted.
        assert!(!survivors.iter().any(|host| host.knows(201)));
        assert!(!survivors.iter().any(|host| host.knows(202)));
        let asked = &survivors.first().ok_or("no host is left")?.name;
        let view = cluster
            .expect(asked, Method::GET, "/api/v1/cluster", None)
            .await?;
        let problems = view.get("problems").map(Value::to_string);
        let problems = problems.unwrap_or_default();
        assert!(problems.contains("201"), "{problems}");
        assert!(!problems.contains("200"), "{problems}");
        Ok(())
    })
}

#[test]
fn a_witness_lets_two_hosts_lose_one_of_them() -> TestResult {
    run_async(async {
        let cluster = TestCluster::of(["beta", WITNESS], SelfFencing::Watchdog, false).await?;
        let view = cluster
            .expect("alpha", Method::GET, "/api/v1/cluster", None)
            .await?;
        let nodes = view.get("nodes").and_then(Value::as_array);
        let witnesses = nodes
            .into_iter()
            .flatten()
            .filter(|node| node.get("witness").and_then(Value::as_bool) == Some(true));
        let witnesses: Vec<String> = witnesses.map(|node| text(node, "name")).collect();
        assert_eq!(witnesses, [WITNESS], "{view}");

        // Nothing is put on it, by a person or by the cluster.
        let mut spec = vm_spec(300, "prod-core", "vm-300");
        if let Value::Object(fields) = &mut spec {
            fields.insert("node".to_owned(), Value::from(WITNESS));
        }
        let (status, body) = cluster
            .ask("alpha", Method::POST, "/api/v1/workloads", Some(spec))
            .await?;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
        assert!(text(&body, "error").contains("witness"), "{body}");
        assert!(
            cluster
                .host("alpha")?
                .state
                .store
                .get_workload(300)?
                .is_none()
        );
        cluster.add_vm("alpha", "beta", 200, SHARED_POOL).await?;
        let (status, body) = cluster
            .ask(
                "alpha",
                Method::POST,
                "/api/v1/workloads/200/migrate",
                Some(json_obj([("to", Value::from(WITNESS))])),
            )
            .await?;
        assert!(!status.is_success(), "{status}: {body}");
        // A host that is emptied has one place to send its workloads to.
        let emptied = "/api/v1/cluster/nodes/beta/maintenance";
        let enable = |enabled: bool| Some(json_obj([("enabled", Value::from(enabled))]));
        cluster
            .expect("alpha", Method::PUT, emptied, enable(true))
            .await?;
        let alpha = cluster.host("alpha")?;
        let beta = cluster.host("beta")?;
        eventually("the move to the other host", || alpha.runs(200)).await?;
        cluster
            .expect("alpha", Method::PUT, emptied, enable(false))
            .await?;
        eventually("the return", || beta.runs(200)).await?;

        // Two of three hosts are the majority, so the one that is left restarts what matters.
        cluster.protect(200).await?;
        beta.switch_off();
        eventually("the restart on the host that is left", || alpha.runs(200)).await?;
        assert_eq!(alpha.workload(200)?.node, "alpha");
        assert!(!cluster.host(WITNESS)?.knows(200));
        Ok(())
    })
}

#[test]
fn a_host_without_contact_stops_its_important_workloads() -> TestResult {
    run_async(async {
        let cluster = TestCluster::start(SelfFencing::Watchdog).await?;
        cluster.add_vm("alpha", "beta", 200, SHARED_POOL).await?;
        cluster.add_vm("alpha", "beta", 201, SHARED_POOL).await?;
        cluster.protect(200).await?;
        let lonely = cluster.host("beta")?;
        // The policy has to arrive first.
        eventually("a guarded host", || {
            let state = lonely.state.clone();
            futures_ready(state.needs_guarding())
        })
        .await?;
        lonely.lose_contact();
        let mut stopped = None;
        eventually("the end on the old host", || {
            // Never on two hosts at once.
            let running = cluster.hosts.iter().filter(|host| host.runs(200)).count();
            assert!(running <= 1);
            if running == 0 {
                stopped.get_or_insert(Instant::now());
            }
            !lonely.runs(200)
        })
        .await?;
        eventually("the restart elsewhere", || {
            let running = cluster.hosts.iter().filter(|host| host.runs(200)).count();
            assert!(running <= 1);
            running == 1
        })
        .await?;
        assert!(!lonely.runs(200));
        assert!(lonely.runs(201), "all others can stay");
        assert!(stopped.is_some());
        let start = "/api/v1/workloads/200/start";
        let (status, _) = cluster.ask("beta", Method::POST, start, None).await?;
        assert!(
            !status.is_success(),
            "nothing starts on a host that is alone"
        );
        Ok(())
    })
}

/// For futures that never wait, because everything is simulated.
fn futures_ready(future: impl Future<Output = CoreResult<bool>>) -> bool {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    matches!(
        future.as_mut().poll(&mut context),
        std::task::Poll::Ready(Ok(true))
    )
}

#[test]
fn someone_has_to_confirm_a_failure_that_nothing_else_proves() -> TestResult {
    run_async(async {
        let cluster = TestCluster::with_options(SelfFencing::Daemon, true).await?;
        cluster.add_vm("alpha", "gamma", 200, SHARED_POOL).await?;
        let policy = cluster.protect(200).await?;
        let policy = policy.to_string();
        assert!(policy.contains("confirm"), "{policy}");
        let confirm = "/api/v1/cluster/nodes/gamma/confirm-down";
        let request = json_obj([
            ("project_id", Value::from("*")),
            ("action", Value::from("node.confirm_down")),
            ("target", Value::from("node:gamma")),
        ]);
        let ticket = cluster
            .expect("alpha", Method::POST, "/api/v1/jit/requests", Some(request))
            .await?;
        let (status, _) = cluster.ask("alpha", Method::POST, confirm, None).await?;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);

        cluster.host("gamma")?.switch_off();
        let store = &cluster.host("alpha")?.state.store;
        let router = &cluster.host("alpha")?.router;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            // There may be no leader for a moment.
            let view = send_json(
                router,
                Method::GET,
                "/api/v1/cluster",
                Some(&cluster.admin),
                None,
            );
            let (_, view) = view.await?;
            let problems = view.get("problems").map(Value::to_string);
            if problems.is_some_and(|problems| problems.contains("confirm")) {
                break;
            }
            assert!(Instant::now() < deadline, "{view}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!cluster.host("alpha")?.runs(200) && !cluster.host("beta")?.runs(200));
        // People are told, whichever host they are connected to.
        eventually("the notices", || {
            ["alpha", "beta"].into_iter().all(|host| {
                let feed = cluster
                    .host(host)
                    .map(|host| NoticeFeed::load(&*host.state.store));
                let Ok(Ok(feed)) = feed else { return false };
                let has = |known: fn(&NoticeKind) -> bool| {
                    feed.notices
                        .iter()
                        .filter(|notice| known(&notice.what))
                        .count()
                        == 1
                };
                has(|what| matches!(what, NoticeKind::HostLost { node } if node == "gamma"))
                    && has(|what| matches!(what, NoticeKind::Attention { .. }))
            })
        })
        .await?;

        // Another administrator has to approve it.
        let id: Uuid = text(&ticket, "id").parse()?;
        store.transition_jit_approval(
            id,
            whiter_core::JitApprovalStatus::Pending,
            whiter_core::JitApprovalStatus::Approved,
            "someone-else",
            false,
            &chrono::Utc::now().to_rfc3339(),
        )?;
        let confirm = format!("{confirm}?jit_approval_id={id}");
        cluster
            .expect("alpha", Method::POST, &confirm, None)
            .await?;
        eventually("the restart elsewhere", || {
            cluster.host("alpha").is_ok_and(|host| host.runs(200))
                || cluster.host("beta").is_ok_and(|host| host.runs(200))
        })
        .await?;
        Ok(())
    })
}

#[test]
fn maintenance_empties_a_host_and_fills_it_again() -> TestResult {
    run_async(async {
        let cluster = TestCluster::start(SelfFencing::Daemon).await?;
        cluster.add_vm("alpha", "beta", 200, "local").await?;
        cluster.add_vm("alpha", "beta", 201, SHARED_POOL).await?;
        let spec = |vmid| {
            let mut spec = vm_spec(vmid, "prod-core", "off");
            if let Value::Object(fields) = &mut spec {
                fields.insert("node".to_owned(), Value::from("beta"));
            }
            Some(spec)
        };
        // One that does not run can stay.
        cluster
            .expect("alpha", Method::POST, "/api/v1/workloads", spec(202))
            .await?;
        let memory = cluster.host("beta")?.stub.memory(200)?;
        let uri = "/api/v1/cluster/nodes/beta/maintenance";
        let enable = |enabled: bool| Some(json_obj([("enabled", Value::from(enabled))]));
        cluster
            .expect("gamma", Method::PUT, uri, enable(true))
            .await?;
        let beta = cluster.host("beta")?;
        eventually("an empty host", || !beta.knows(200) && !beta.knows(201)).await?;
        assert!(beta.knows(202));
        let nodes = cluster
            .expect("alpha", Method::GET, "/api/v1/nodes", None)
            .await?;
        let is_beta = |node: &&Value| text(node, "name") == "beta";
        let mut listed = nodes.as_array().into_iter().flatten();
        let node = listed.find(is_beta).ok_or("beta is missing")?;
        assert_eq!(node.get("maintenance_mode"), Some(&Value::from(true)));
        // Nothing new goes there.
        let uri_vm = "/api/v1/workloads/200/migrate";
        let to_beta = Some(json_obj([("to", Value::from("beta"))]));
        let (status, _) = cluster.ask("alpha", Method::POST, uri_vm, to_beta).await?;
        assert_eq!(status, StatusCode::CONFLICT);

        cluster
            .expect("alpha", Method::PUT, uri, enable(false))
            .await?;
        eventually("the return of all workloads", || {
            beta.runs(200) && beta.runs(201)
        })
        .await?;
        assert_eq!(beta.stub.memory(200)?, memory);
        Ok(())
    })
}

#[test]
fn hosts_are_emptied_before_they_are_switched_off_and_woken_again() -> TestResult {
    run_async(async {
        let cluster = TestCluster::start(SelfFencing::Daemon).await?;
        // The leader stays the same, so that the test knows where to look.
        let target = cluster.other_than(&[&cluster.leader()?.name])?;
        let name = target.name.as_str();
        cluster.add_vm("alpha", name, 200, "local").await?;
        let settings = json_obj([(
            "wake_on_lan",
            json_obj([("mac", Value::from("52:54:00:12:34:56"))]),
        )]);
        let node = format!("/api/v1/cluster/nodes/{name}");
        cluster
            .expect(
                "alpha",
                Method::PUT,
                &format!("{node}/settings"),
                Some(settings),
            )
            .await?;
        let power = format!("{node}/power");
        let action = |action: &str| Some(json_obj([("action", Value::from(action))]));
        cluster
            .expect("alpha", Method::POST, &power, action("off"))
            .await?;
        let mut asked = Vec::new();
        eventually("the end of the host", || {
            asked.extend(target.machine.take_actions());
            asked.iter().any(|action| action == "shut_down")
        })
        .await?;
        assert!(!target.knows(200), "it was emptied first");
        target.switch_off();
        // Two votes are left, and both are there.
        let leader = cluster.leader()?;
        cluster
            .expect(&leader.name, Method::POST, "/api/v1/workloads", {
                Some(vm_spec(201, "prod-core", "still-works"))
            })
            .await?;
        assert!(!target.knows(201));
        let offline = || {
            let nodes = leader.state.cluster.as_ref().map(|cluster| cluster.nodes());
            let nodes = nodes.unwrap_or_default();
            nodes.iter().any(|node| node.name == name && !node.online)
        };
        eventually("the absence of the host", offline).await?;
        let settings = cluster
            .expect(&leader.name, Method::POST, &power, action("on"))
            .await?;
        assert!(settings.pointer("/standby/waking_since").is_some());
        let asked = leader.machine.take_actions();
        assert_eq!(asked, ["wake 52:54:00:12:34:56"]);
        Ok(())
    })
}

#[test]
fn the_cluster_evens_out_the_load_and_follows_rules() -> TestResult {
    run_async(async {
        let cluster = TestCluster::start(SelfFencing::Daemon).await?;
        for vmid in 200..203 {
            cluster.add_vm("alpha", "alpha", vmid, SHARED_POOL).await?;
        }
        let rule = json_obj([
            ("name", Value::from("Replicas")),
            ("kind", Value::from("apart")),
            ("vmids", Value::from(vec![200, 201, 202])),
        ]);
        cluster
            .expect("beta", Method::POST, "/api/v1/cluster/rules", Some(rule))
            .await?;
        let uri = "/api/v1/cluster/drs/recommendations";
        let moves = cluster.expect("gamma", Method::GET, uri, None).await?;
        assert_eq!(moves.as_array().map(Vec::len), Some(2), "{moves}");
        // Nothing moves without being asked in this mode.
        assert_eq!(
            cluster.host("alpha")?.stub.list_running().await?,
            [200, 201, 202]
        );
        let drs = json_obj([("mode", Value::from("automatic"))]);
        cluster
            .expect("beta", Method::PUT, "/api/v1/cluster/drs", Some(drs))
            .await?;
        // The next time is a minute away.
        cluster
            .expect("beta", Method::POST, "/api/v1/cluster/drs/apply", None)
            .await?;
        eventually("one workload on each host", || {
            let counts = cluster.hosts.iter().map(|host| {
                let running = (200..203).filter(|vmid| host.runs(*vmid));
                running.count()
            });
            counts.eq([1, 1, 1])
        })
        .await?;
        Ok(())
    })
}

#[test]
fn removed_hosts_leave_nothing_behind() -> TestResult {
    run_async(async {
        let cluster = TestCluster::start(SelfFencing::Daemon).await?;
        let gone = cluster.other_than(&[&cluster.leader()?.name])?;
        let name = gone.name.as_str();
        cluster.add_vm("alpha", name, 200, "local").await?;
        let asked = cluster.leader()?.name.clone();
        let uri = format!("/api/v1/cluster/nodes/{name}");
        let (status, _) = cluster.ask(&asked, Method::DELETE, &uri, None).await?;
        assert_eq!(status, StatusCode::CONFLICT, "it has a workload");
        let forget = format!("{uri}?forget_workloads=true");
        let (status, _) = cluster.ask(&asked, Method::DELETE, &forget, None).await?;
        assert_eq!(status, StatusCode::CONFLICT, "it is still there");
        gone.switch_off();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (status, answer) = cluster.ask(&asked, Method::DELETE, &forget, None).await?;
            if status.is_success() {
                break;
            }
            assert!(Instant::now() < deadline, "{answer}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let store = &cluster.host(&asked)?.state.store;
        assert!(store.get_workload(200)?.is_none());
        assert_eq!(store.list_nodes()?.len(), 2);
        Ok(())
    })
}

#[test]
fn hosts_share_their_data_only_with_the_same_passphrase() -> TestResult {
    run_async(async {
        let first = TestHost::start("alpha", None, SelfFencing::Daemon, false).await?;
        let cluster = first.state.cluster.clone().ok_or("no cluster")?;
        let token = cluster.invite()?;
        let params = VaultArgon2Params::fast_for_tests();
        let other =
            RedbStateStore::in_memory(VaultCipher::with_params("another-one-here", params)?)?;
        let dir = TempDir::new()?;
        let joined = join(dir.path(), &other, "beta", "127.0.0.1:1", &token).await;
        assert!(joined.is_err());
        assert!(Identity::load(Path::new(dir.path()))?.is_none());
        Ok(())
    })
}
