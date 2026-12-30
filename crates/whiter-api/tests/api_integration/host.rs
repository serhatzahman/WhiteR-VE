//! Disks that become storage pools, the bridges of the host, and who may open the web pages.

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::Value;
use tempfile::TempDir;
use whiter_api::{AppState, seed_first_project};
use whiter_core::{
    RedbStateStore, StateStore, UnavailableBackend, VaultArgon2Params, VaultCipher, WebAccess,
    WorkloadStatus,
};
use whiter_host::SimulatedHost;

use crate::support::{
    ADMIN, TestApp, TestError, TestResult, has_event, json_obj, run_async, test_config, text,
    vm_spec,
};

const PROJECT: &str = "prod-core";
const BLANK: &str = "/dev/disk/by-id/simulated-sdb";
const USED: &str = "/dev/disk/by-id/simulated-sdc";
const DISKS: &str = "/api/v1/host/disks";
const POOLS: &str = "/api/v1/host/pools";
const ACCESS: &str = "/api/v1/web/access";

struct Fixture {
    app: TestApp,
    machine: Arc<SimulatedHost>,
    dir: TempDir,
}

impl Fixture {
    async fn new(web_access: Option<WebAccess>) -> Result<Self, TestError> {
        let dir = TempDir::new()?;
        let machine = Arc::new(SimulatedHost::default());
        let mut state = AppState::bootstrap_in_memory(&test_config(false), &ADMIN)?;
        state.host = Some(Arc::clone(&machine) as _);
        state.added_pools = Some(dir.path().join("storage-pools"));
        state.bridges = vec!["vmbr0".to_owned()];
        state.web_access = web_access;
        let app = TestApp::with_state(state).await?;
        Ok(Self { app, machine, dir })
    }

    fn remembered(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("storage-pools")).unwrap_or_default()
    }
}

fn pool(name: &str, disk: &str, erase: bool) -> Option<Value> {
    Some(json_obj([
        ("name", Value::from(name)),
        ("disk", Value::from(disk)),
        ("erase", Value::from(erase)),
    ]))
}

fn access(wanted: &str) -> Option<Value> {
    Some(json_obj([("access", Value::from(wanted))]))
}

#[test]
fn a_disk_that_nothing_uses_becomes_a_storage_pool() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(None).await?;
        let app = &fixture.app;
        let operator = app.user("op", "operator", PROJECT).await?;

        let disks = app.call(Method::GET, DISKS, None).await?;
        assert_eq!(disks.as_array().map(Vec::len), Some(2), "{disks}");
        assert_eq!(disks.pointer("/0/id").and_then(Value::as_str), Some(BLANK));
        assert_eq!(
            disks.pointer("/0/content").and_then(Value::as_str),
            Some("")
        );

        // Disks are a matter of the whole host.
        let (status, _) = app.send(Method::GET, DISKS, &operator, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = app
            .send(Method::POST, POOLS, &operator, pool("tank", BLANK, false))
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Nothing is erased unless that was asked for.
        let (status, body) = app
            .send(Method::POST, POOLS, &app.admin, pool("tank", USED, false))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let (status, _) = app
            .send(Method::POST, POOLS, &app.admin, pool("Tank!", BLANK, false))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let known = app.call(Method::GET, "/api/v1/storage/pools", None).await?;
        let taken = known.pointer("/0/name").and_then(Value::as_str);
        let taken = taken.ok_or("the host has no storage pool")?;
        let (status, body) = app
            .send(Method::POST, POOLS, &app.admin, pool(taken, BLANK, false))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(fixture.machine.take_actions().is_empty());
        assert_eq!(fixture.remembered(), "");

        let (status, made) = app
            .send(Method::POST, POOLS, &app.admin, pool("tank", BLANK, false))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        assert_eq!(text(&made, "location"), "zfs:tank/disks");
        assert_eq!(made.get("restarts"), Some(&Value::from(true)));
        // The service finds the pool when it starts again.
        assert_eq!(fixture.remembered(), "tank=zfs:tank/disks\n");
        assert_eq!(
            fixture.machine.take_actions(),
            [
                format!("create_disk_pool tank {BLANK}"),
                "restart_service".to_owned()
            ]
        );
        let disks = app.call(Method::GET, DISKS, None).await?;
        assert_eq!(disks.as_array().map(Vec::len), Some(1), "{disks}");
        assert_eq!(disks.pointer("/0/id").and_then(Value::as_str), Some(USED));

        let (status, made) = app
            .send(Method::POST, POOLS, &app.admin, pool("archive", USED, true))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        assert_eq!(
            fixture.remembered(),
            "tank=zfs:tank/disks\narchive=zfs:archive/disks\n"
        );
        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "host.create_pool", "succeeded"));
        assert!(has_event(&trail, "host.create_pool", "denied"));
        Ok(())
    })
}

#[test]
fn the_bridges_of_the_host_are_offered_to_everyone_who_creates() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(None).await?;
        let operator = fixture.app.user("op", "operator", PROJECT).await?;
        let uri = "/api/v1/host/bridges";
        let (status, bridges) = fixture.app.send(Method::GET, uri, &operator, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bridges, Value::from(vec!["vmbr0"]));
        Ok(())
    })
}

#[test]
fn administrators_choose_who_may_open_the_web_pages() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(Some(WebAccess::Vpn)).await?;
        let app = &fixture.app;
        let operator = app.user("op", "operator", PROJECT).await?;
        let (status, now) = app.send(Method::GET, ACCESS, &operator, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text(&now, "access"), "vpn");
        assert_eq!(now.get("fixed"), Some(&Value::from(false)));

        let (status, _) = app
            .send(Method::PUT, ACCESS, &operator, access("lan"))
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // Only the options of the host switch the pages off.
        let (status, _) = app
            .send(Method::PUT, ACCESS, &app.admin, access("off"))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let now = app.call(Method::GET, ACCESS, None).await?;
        assert_eq!(text(&now, "access"), "vpn");

        let now = app.call(Method::PUT, ACCESS, access("lan")).await?;
        assert_eq!(text(&now, "access"), "lan");
        let now = app.call(Method::GET, ACCESS, None).await?;
        assert_eq!(text(&now, "access"), "lan");
        let now = app.call(Method::PUT, ACCESS, access("vpn")).await?;
        assert_eq!(text(&now, "access"), "vpn");
        assert!(has_event(
            &app.audit_trail().await?,
            "web.access",
            "succeeded"
        ));

        // A host that was started without the pages keeps them off.
        let fixture = Fixture::new(None).await?;
        let app = &fixture.app;
        let now = app.call(Method::GET, ACCESS, None).await?;
        assert_eq!(text(&now, "access"), "off");
        assert_eq!(now.get("fixed"), Some(&Value::from(true)));
        let (status, _) = app
            .send(Method::PUT, ACCESS, &app.admin, access("lan"))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
        Ok(())
    })
}

#[test]
fn a_host_that_is_set_up_for_real_begins_with_one_neutral_project() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(None).await?;
        let store = fixture.app.state.store.as_ref();
        // The example of the tests is there already, and stays alone.
        seed_first_project(store)?;
        let before = store.list_project_quotas()?;
        assert!(before.iter().all(|quota| quota.project_id != "default"));

        // A store that nothing has been written to yet.
        let params = VaultArgon2Params::fast_for_tests();
        let empty = RedbStateStore::in_memory(VaultCipher::with_params("a-passphrase", params)?)?;
        let store: &dyn StateStore = &empty;
        seed_first_project(store)?;
        seed_first_project(store)?;
        let quotas = store.list_project_quotas()?;
        assert_eq!(quotas.len(), 1);
        assert_eq!(quotas[0].project_id, "default");

        // What is created first on a new host is something with a network card in the network
        // of the host, so the project has to allow that.
        fixture.app.state.store.put_project_quota(&quotas[0])?;
        let mut first = vm_spec(210, "default", "first");
        let card =
            r#"{"devices": [{"type": "nic", "network": {"mode": "bridge", "bridge": "vmbr0"}}]}"#;
        let entries = first.as_object_mut().ok_or("not an object")?;
        entries.insert("vm".to_owned(), serde_json::from_str(card)?);
        let created = fixture
            .app
            .call(Method::POST, "/api/v1/workloads", Some(first));
        created.await?;
        let stored = fixture.app.state.store.get_workload(210)?;
        assert_eq!(
            stored.map(|workload| workload.project_id),
            Some("default".to_owned())
        );
        Ok(())
    })
}

#[test]
fn a_host_that_cannot_run_virtual_machines_does_not_call_them_running() -> TestResult {
    run_async(async {
        // The example virtual machine was running when hardware virtualization was switched off.
        let mut state = AppState::bootstrap_in_memory(&test_config(false), &ADMIN)?;
        state.hypervisor = Arc::new(UnavailableBackend::new("no hardware virtualization"));
        let app = TestApp::with_state(state).await?;
        let status = || -> Result<Option<WorkloadStatus>, TestError> {
            let stored = app.state.store.get_workload(100)?;
            Ok(stored.map(|workload| workload.status))
        };
        assert_eq!(status()?, Some(WorkloadStatus::Stopped));

        // Looking again finds nothing to complain about, and starting says why it cannot.
        app.state.refresh_workloads().await?;
        assert_eq!(status()?, Some(WorkloadStatus::Stopped));
        let start = "/api/v1/workloads/100/start";
        let (code, body) = app.post(start, &app.admin).await?;
        assert!(!code.is_success(), "{code} {body}");
        assert!(text(&body, "error").contains("no hardware virtualization"));
        assert_eq!(status()?, Some(WorkloadStatus::Stopped));
        Ok(())
    })
}
