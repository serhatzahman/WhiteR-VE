use std::error::Error;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Extension, Request};
use axum::response::Response;
use axum::routing::get;
use http_body_util::BodyExt;
use openraft::testing::{StoreBuilder, Suite};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use whiter_core::{
    ClusterNode, CoreError, CoreResult, NodeStatus, ProjectQuota, Record, Records, RedbStateStore,
    SelfFencing, StateStore, VaultArgon2Params, VaultCipher, Workload,
};

use crate::log::LogStore;
use crate::raft::{NodeId, TypeConfig};
use crate::state::StateMachine;
use crate::{Cluster, ClusterConfig, Identity, JoinToken, LeaseConfig, Peer, join, recover};

type TestResult = Result<(), Box<dyn Error>>;

fn store_with(passphrase: &str) -> CoreResult<Arc<RedbStateStore>> {
    let vault = VaultCipher::with_params(passphrase, VaultArgon2Params::fast_for_tests())?;
    Ok(Arc::new(RedbStateStore::in_memory(vault)?))
}

fn new_store() -> CoreResult<Arc<RedbStateStore>> {
    store_with("cluster-test-passphrase")
}

fn run(test: impl Future<Output = TestResult>) -> TestResult {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(6)
        .enable_all()
        .build()?;
    runtime.block_on(test)
}

struct Stores;

impl StoreBuilder<TypeConfig, LogStore, StateMachine> for Stores {
    async fn build(&self) -> Result<((), LogStore, StateMachine), openraft::StorageError<NodeId>> {
        let failed = |err: CoreError| {
            openraft::StorageIOError::new(
                openraft::ErrorSubject::Store,
                openraft::ErrorVerb::Write,
                openraft::AnyError::new(&err),
            )
        };
        let log = LogStore::in_memory().map_err(failed)?;
        Ok(((), log, StateMachine::new(new_store().map_err(failed)?)))
    }
}

#[test]
fn storage_meets_the_expectations_of_raft() -> TestResult {
    Suite::test_all(Stores)?;
    Ok(())
}

/// One host of a test cluster.
struct Host {
    dir: TempDir,
    store: Arc<RedbStateStore>,
    cluster: Option<Cluster>,
    address: SocketAddr,
}

fn lease() -> LeaseConfig {
    LeaseConfig {
        duration: Duration::from_secs(2),
        grace: Duration::from_secs(1),
    }
}

fn free_address() -> Result<SocketAddr, std::io::Error> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()
}

fn config(bind: SocketAddr) -> ClusterConfig {
    ClusterConfig {
        bind,
        lease: lease(),
    }
}

impl Host {
    fn first(name: &str) -> Result<Self, Box<dyn Error>> {
        let (dir, store, address) = (TempDir::new()?, new_store()?, free_address()?);
        store.put_project_quota(&quota("before"))?;
        let identity = Identity::create(
            dir.path(),
            &store,
            name,
            &address.to_string(),
            "the-shared-session-key".to_owned().into(),
        )?;
        let cluster = Cluster::start(identity, Arc::clone(&store), &config(address))?;
        Ok(Self {
            dir,
            store,
            cluster: Some(cluster),
            address,
        })
    }

    async fn joining(name: &str, token: &JoinToken) -> Result<Self, Box<dyn Error>> {
        let (dir, store, address) = (TempDir::new()?, new_store()?, free_address()?);
        let identity = join(dir.path(), &store, name, &address.to_string(), token).await?;
        assert_eq!(identity.jwt_secret().as_str(), "the-shared-session-key");
        let cluster = Cluster::start(identity, Arc::clone(&store), &config(address))?;
        cluster.catch_up(Duration::from_secs(20)).await?;
        Ok(Self {
            dir,
            store,
            cluster: Some(cluster),
            address,
        })
    }

    fn cluster(&self) -> Result<&Cluster, Box<dyn Error>> {
        self.cluster
            .as_ref()
            .ok_or_else(|| "the host is off".into())
    }

    /// Like a power failure: nothing is said to the others.
    fn switch_off(&mut self) {
        self.cluster = None;
    }

    /// Its threads take a moment to end.
    async fn wait_until_off(&self) -> TestResult {
        let log = self.dir.path().join("raft.redb");
        eventually("the end of the host", || LogStore::open(&log).is_ok()).await
    }

    /// Reads its state from the same place as before, but the database is in memory here.
    async fn switch_on(&mut self) -> TestResult {
        self.wait_until_off().await?;
        let identity = Identity::load(self.dir.path())?.ok_or("the identity is gone")?;
        let store = new_store()?;
        let (dump, marker) = self.store.dump()?;
        store.restore(&dump, marker.as_deref())?;
        self.store = Arc::clone(&store);
        self.cluster = Some(Cluster::start(identity, store, &config(self.address))?);
        Ok(())
    }
}

fn quota(project: &str) -> ProjectQuota {
    ProjectQuota {
        project_id: project.to_owned(),
        display_name: project.to_owned(),
        max_vcpus: 8,
        max_memory_mib: 1024,
        max_storage_gib: 10,
        allowed_vlans: Vec::new(),
    }
}

fn status(name: &str) -> NodeStatus {
    NodeStatus {
        node: ClusterNode {
            name: name.to_owned(),
            cpu_usage_pct: 1.0,
            memory_used_mib: 1,
            memory_total_mib: 2,
            maintenance_mode: false,
            active_zfs_boot_env: String::new(),
            smart_health_pct: 100,
            disk_iops: 0.0,
        },
        cpus: 4,
        cpu_signature: "test".to_owned(),
        self_fencing: SelfFencing::Daemon,
        runs_vms: true,
        runs_containers: true,
        witness: false,
        pools: Vec::new(),
        usage: Vec::new(),
        watts: None,
    }
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !check() {
        if Instant::now() > deadline {
            return Err(format!("{what} did not happen").into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

fn voters(host: &Host) -> usize {
    let nodes = host.cluster().map(Cluster::nodes).unwrap_or_default();
    nodes.iter().filter(|node| node.voter).count()
}

async fn three_hosts() -> Result<Vec<Host>, Box<dyn Error>> {
    let first = Host::first("alpha")?;
    let second = Host::joining("beta", &first.cluster()?.invite()?).await?;
    // Any member can invite others and let them in.
    let third = Host::joining("gamma", &second.cluster()?.invite()?).await?;
    eventually("three votes", || voters(&first) == 3).await?;
    Ok(vec![first, second, third])
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Count {
    value: u32,
}

impl Record for Count {
    const KIND: &'static str = "test_count";

    fn key(&self) -> String {
        "count".to_owned()
    }
}

async fn agreement() -> TestResult {
    let mut hosts = three_hosts().await?;

    // The state from before the cluster was created reached everyone, as did later changes.
    for host in &hosts {
        assert!(host.store.get_project_quota("before")?.is_some());
    }
    hosts[2].store.put_project_quota(&quota("from-gamma"))?;
    assert!(hosts[2].store.get_project_quota("from-gamma")?.is_some());
    for host in &hosts {
        host.cluster()?.catch_up(Duration::from_secs(5)).await?;
        assert!(host.store.get_project_quota("from-gamma")?.is_some());
    }

    // Changes that depend on what they read are never lost, whoever makes them.
    std::thread::scope(|scope| {
        let workers: Vec<_> = hosts
            .iter()
            .map(|host| {
                scope.spawn(|| -> CoreResult<()> {
                    for _ in 0..10 {
                        host.store.upsert_record(Count { value: 0 }, |count| {
                            count.value += 1;
                            Ok(())
                        })?;
                    }
                    Ok(())
                })
            })
            .collect();
        for worker in workers {
            worker.join().map_err(|_| "a worker panicked")??;
        }
        Ok::<_, Box<dyn Error>>(())
    })?;
    hosts[0].cluster()?.catch_up(Duration::from_secs(5)).await?;
    let count: Option<Count> = hosts[0].store.record("count")?;
    assert_eq!(count, Some(Count { value: 30 }));

    // Without one host the others go on, and it catches up when it returns.
    let leader = hosts[1].cluster()?.leader().ok_or("no leader")?;
    let lost = usize::from(leader == "beta") + 2 * usize::from(leader == "gamma");
    let (other, third) = ((lost + 1) % 3, (lost + 2) % 3);
    hosts[lost].switch_off();
    hosts[other].store.put_project_quota(&quota("without"))?;
    assert!(
        hosts[other]
            .cluster()?
            .leader()
            .is_some_and(|name| name != leader)
    );
    assert!(hosts[lost].store.get_project_quota("without")?.is_none());
    hosts[lost].switch_on().await?;
    hosts[lost]
        .cluster()?
        .catch_up(Duration::from_secs(20))
        .await?;
    assert!(hosts[lost].store.get_project_quota("without")?.is_some());

    // A single host changes nothing, but still answers.
    hosts[other].switch_off();
    hosts[third].switch_off();
    let refused = hosts[lost].store.put_project_quota(&quota("alone"));
    assert!(
        matches!(refused, Err(CoreError::Unavailable(_))),
        "{refused:?}"
    );
    assert!(hosts[lost].store.get_project_quota("without")?.is_some());
    assert!(hosts[lost].store.get_project_quota("alone")?.is_none());

    // Unless an operator decides that the others are gone for good.
    hosts[lost].switch_off();
    let host = &hosts[lost];
    host.wait_until_off().await?;
    let (dump, marker) = host.store.dump()?;
    let store = new_store()?;
    store.restore(&dump, marker.as_deref())?;
    recover(host.dir.path(), &store)?;
    let identity = Identity::load(host.dir.path())?.ok_or("the identity is gone")?;
    let recovered = Cluster::start(identity, Arc::clone(&store), &config(host.address))?;
    store.put_project_quota(&quota("alone"))?;
    assert_eq!(recovered.member_names().len(), 1);
    // The others belong to a different cluster now, even if they come back.
    hosts[other].switch_on().await?;
    hosts[third].switch_on().await?;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(hosts[other].store.get_project_quota("alone")?.is_none());
    assert_eq!(recovered.member_names().len(), 1);
    assert!(recovered.is_leader());
    Ok(())
}

#[test]
fn hosts_agree_and_survive_failures() -> TestResult {
    run(agreement())
}

async fn admission() -> TestResult {
    let hosts = three_hosts().await?;
    let first = hosts[0].cluster()?;

    let stranger = new_store()?;
    let dir = TempDir::new()?;
    let try_join = async |store: &RedbStateStore, name: &str, path: &Path, token: &JoinToken| {
        let address = free_address()?.to_string();
        let joined = join(path, store, name, &address, token).await;
        Ok::<_, Box<dyn Error>>(joined.map(|_| ()))
    };
    let used = first.invite()?;
    // Tokens survive being copied as text.
    let used: JoinToken = used.to_string().parse()?;
    let refused = try_join(&stranger, "beta", dir.path(), &used).await?;
    assert!(
        matches!(refused, Err(CoreError::Conflict(_))),
        "{refused:?}"
    );
    let differing = store_with("a different passphrase")?;
    let refused = try_join(&differing, "delta", dir.path(), &used);
    let refused = refused.await?;
    assert!(matches!(refused, Err(CoreError::Crypto(_))), "{refused:?}");
    try_join(&stranger, "delta", dir.path(), &used).await??;
    let other_dir = TempDir::new()?;
    let refused = try_join(&stranger, "epsilon", other_dir.path(), &used).await?;
    assert!(
        matches!(refused, Err(CoreError::Unauthorized(_))),
        "{refused:?}"
    );
    let mut forged = first.invite()?;
    forged.ca_pem = crate::identity::create_ca(uuid::Uuid::new_v4())?.0;
    let refused = try_join(&stranger, "epsilon", other_dir.path(), &forged).await?;
    assert!(
        matches!(refused, Err(CoreError::Unavailable(_))),
        "{refused:?}"
    );

    // A host that never came up can be removed again, and a removed one is shut out.
    first.remove_member("delta").await?;
    let leader = first.leader().ok_or("no leader")?;
    let removed = hosts
        .iter()
        .find(|host| {
            host.cluster()
                .is_ok_and(|cluster| cluster.node_name() != leader)
        })
        .ok_or("no follower")?;
    let name = removed.cluster()?.node_name().to_owned();
    let remaining = hosts
        .iter()
        .find(|host| {
            host.cluster()
                .is_ok_and(|cluster| cluster.node_name() != name)
        })
        .ok_or("no other host")?;
    let refused = remaining.cluster()?.remove_member(&leader).await;
    assert!(refused.is_err());
    remaining.cluster()?.remove_member(&name).await?;
    remaining.store.put_project_quota(&quota("later"))?;
    assert!(removed.store.put_project_quota(&quota("intruder")).is_err());
    assert!(removed.store.get_project_quota("later")?.is_none());
    assert!(remaining.store.get_project_quota("intruder")?.is_none());
    Ok(())
}

#[test]
fn only_invited_hosts_join_and_removed_ones_are_shut_out() -> TestResult {
    run(admission())
}

async fn echo(Extension(peer): Extension<Peer>, mut request: Request) -> Response {
    if request.headers().contains_key("upgrade") {
        let upgrade = hyper::upgrade::on(&mut request);
        tokio::spawn(async move {
            if let Ok(upgraded) = upgrade.await {
                let mut stream = hyper_util::rt::TokioIo::new(upgraded);
                let mut buffer = [0; 5];
                if stream.read_exact(&mut buffer).await.is_ok() {
                    buffer.reverse();
                    let _ = stream.write_all(&buffer).await;
                }
            }
        });
        let mut response = Response::new(Body::empty());
        *response.status_mut() = axum::http::StatusCode::SWITCHING_PROTOCOLS;
        response.headers_mut().insert(
            "upgrade",
            axum::http::HeaderValue::from_static(crate::TUNNEL_PROTOCOL),
        );
        response.headers_mut().insert(
            "connection",
            axum::http::HeaderValue::from_static("upgrade"),
        );
        return response;
    }
    Response::new(Body::from(format!("hello {}", peer.name)))
}

async fn conversation() -> TestResult {
    let mut hosts = three_hosts().await?;
    hosts[1]
        .cluster()?
        .serve_requests(Router::new().route("/echo", get(echo)));
    let request = Request::get("/echo").body(Body::empty())?;
    let response = hosts[0].cluster()?.request("beta", request).await?;
    let body = response.into_body().collect().await?.to_bytes();
    assert_eq!(body.as_ref(), b"hello alpha");
    let mut tunnel = hosts[2].cluster()?.open_tunnel("beta", "/echo").await?;
    tunnel.write_all(b"abcde").await?;
    let mut answer = [0; 5];
    tunnel.read_exact(&mut answer).await?;
    assert_eq!(&answer, b"edcba");
    assert!(
        hosts[2]
            .cluster()?
            .open_tunnel("beta", "/other")
            .await
            .is_err()
    );
    assert!(
        hosts[0]
            .cluster()?
            .open_tunnel("nobody", "/echo")
            .await
            .is_err()
    );

    // Someone without a certificate only gets to the join methods.
    let token = hosts[0].cluster()?.invite()?;
    let anonymous =
        crate::rpc::RpcClient::anonymous(&token.ca_pem, "beta", &hosts[1].address.to_string())?;
    let refused = anonymous
        .call::<_, u64>(crate::rpc::READ_INDEX, &(), Duration::from_secs(5))
        .await;
    assert!(
        matches!(refused, Err(CoreError::Forbidden(_))),
        "{refused:?}"
    );

    // Reports of all hosts reach all hosts, and a silent one is noticed.
    for _ in 0..2 {
        for host in &hosts {
            let cluster = host.cluster()?;
            cluster.heartbeat(status(cluster.node_name())).await?;
        }
    }
    let nodes = hosts[0].cluster()?.nodes();
    assert!(
        nodes
            .iter()
            .all(|node| node.online && node.status.is_some())
    );
    assert!(hosts[0].cluster()?.lease_until() > Instant::now());
    let leader = hosts[0].cluster()?.leader().ok_or("no leader")?;
    let silent = hosts
        .iter()
        .position(|host| {
            host.cluster()
                .is_ok_and(|cluster| cluster.node_name() != leader)
        })
        .ok_or("no follower")?;
    let silent_name = hosts[silent].cluster()?.node_name().to_owned();
    hosts[silent].switch_off();
    let observer = hosts.iter().find(|host| host.cluster.is_some());
    let cluster = observer.ok_or("no host left")?.cluster()?;
    let start = Instant::now();
    loop {
        cluster.heartbeat(status(cluster.node_name())).await?;
        let nodes = cluster.nodes();
        let node = nodes.iter().find(|node| node.name == silent_name);
        if node.ok_or("the host is not listed")?.lease_expired {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(start.elapsed() > lease().duration);
    Ok(())
}

#[test]
fn hosts_exchange_requests_tunnels_and_reports() -> TestResult {
    run(conversation())
}

/// A host is not missing just because the leader has been waiting for longer than it exists.
async fn arrival() -> TestResult {
    let first = Host::first("alpha")?;
    let cluster = first.cluster()?;
    cluster.heartbeat(status("alpha")).await?;
    tokio::time::sleep(lease().duration + lease().grace + Duration::from_millis(200)).await;
    let _second = Host::joining("beta", &cluster.invite()?).await?;
    cluster.heartbeat(status("alpha")).await?;
    let nodes = cluster.nodes();
    let new = nodes.iter().find(|node| node.name == "beta");
    let new = new.ok_or("the new host is not listed")?;
    assert!(!new.online && !new.lease_expired);
    Ok(())
}

#[test]
fn new_hosts_have_time_to_report() -> TestResult {
    run(arrival())
}

/// The cluster can do without a host that is about to be switched off.
async fn retirement() -> TestResult {
    let mut hosts = three_hosts().await?;
    let leader = hosts
        .iter()
        .position(|host| host.cluster().is_ok_and(Cluster::is_leader))
        .ok_or("there is no leader")?;
    let retired = (leader + 1) % hosts.len();
    let last = (leader + 2) % hosts.len();
    let name = hosts[retired].cluster()?.node_name().to_owned();
    let refused = hosts[last].cluster()?.retire(&name).await;
    assert!(refused.is_err(), "only the leader can decide this");
    hosts[leader].cluster()?.retire(&name).await?;
    hosts[leader].cluster()?.retire(&name).await?;
    assert_eq!(voters(&hosts[leader]), 2);
    // It still hears about everything.
    hosts[leader]
        .store
        .put_project_quota(&quota("after-retirement"))?;
    let store = Arc::clone(&hosts[retired].store);
    eventually("the news", || {
        store
            .get_project_quota("after-retirement")
            .is_ok_and(|found| found.is_some())
    })
    .await?;
    hosts[retired].switch_off();
    // It does not get its vote back while it is gone.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(voters(&hosts[leader]), 2);
    hosts[leader]
        .store
        .put_project_quota(&quota("without-it"))?;
    Ok(())
}

#[test]
fn hosts_can_be_retired() -> TestResult {
    run(retirement())
}

#[test]
fn a_new_cluster_adopts_what_the_host_had() -> TestResult {
    let (dir, store) = (TempDir::new()?, new_store()?);
    store.put_project_quota(&quota("prod"))?;
    store.put_node(&status("old-name").node)?;
    let workload: Workload = serde_json::from_str(
        r#"{"id":"7f1c5a36-6f43-4c5d-93c8-7f1f64e1a001","vmid":100,"project_id":"prod",
            "name":"web","kind":"kvm_vm","status":"running","node":"old-name","vcpus":1,
            "memory":{"value":512,"unit":"MB"},"ip_address":null,"tailscale_dns":null,
            "shielded_vtpm":false}"#,
    )?;
    store.create_workload_checked(&workload)?;
    Identity::create(
        dir.path(),
        &store,
        "new-name",
        "192.0.2.1:8443",
        "the-shared-session-key".to_owned().into(),
    )?;
    let workloads = store.list_workloads()?;
    assert!(workloads.iter().all(|workload| workload.node == "new-name"));
    assert_eq!(workloads.len(), 1);
    let nodes = store.list_nodes()?;
    let names: Vec<&str> = nodes.iter().map(|node| node.name.as_str()).collect();
    assert_eq!(names, ["new-name"]);
    Ok(())
}
