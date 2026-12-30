//! Copies between two independent hosts with simulated hypervisors, over a real connection.

use std::net::Ipv4Addr;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::Value;
use tempfile::TempDir;
use whiter_api::build_router;
use whiter_core::{HypervisorBackend, WorkloadStatus};

use crate::support::{
    Host, TestError, TestResult, has_event, host, json_obj, run_async, test_config, text, vm_spec,
};

const MIB: u64 = 1024 * 1024;

impl Host {
    /// Runs a workload's job and returns the id of the new point.
    async fn copy(&self, vmid: u32) -> Result<String, TestError> {
        let uri = format!("/api/v1/workloads/{vmid}/replication");
        let task = self.call(Method::POST, &uri, None).await?;
        Ok(text(&self.finish(&task).await?, "point"))
    }
}

fn job(site: &str, keep: u64) -> Option<Value> {
    Some(json_obj([
        ("site", Value::from(site)),
        ("every_minutes", Value::from(60u64)),
        ("keep", Value::from(keep)),
    ]))
}

#[test]
fn workloads_are_copied_to_another_site_and_started_there() -> TestResult {
    run_async(async {
        let dir = TempDir::new()?;
        let home = host(&test_config(false), None).await?;
        let site = host(&test_config(true), Some(&dir)).await?;
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let url = format!("http://{}", listener.local_addr()?);
        let router = build_router(site.app.state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await });

        // Only sources with a token are let in.
        let sources = "/api/v1/replication/sources";
        assert!(
            home.call(Method::GET, "/api/v1/replication/replicas", None)
                .await
                .is_err()
        );
        let name = json_obj([
            ("name", Value::from("home")),
            ("protect_days", Value::from(0u64)),
        ]);
        let token = site.call(Method::POST, sources, Some(name.clone())).await?;
        let token = text(&token, "token");
        assert!(site.call(Method::POST, sources, Some(name)).await.is_err());
        let listed = site.call(Method::GET, sources, None).await?.to_string();
        assert!(!listed.contains("token"), "{listed}");
        let put_site = |token: &str| {
            let body = json_obj([
                ("url", Value::from(url.as_str())),
                ("token", Value::from(token)),
            ]);
            home.call(Method::PUT, "/api/v1/replication/sites/far", Some(body))
        };
        for wrong in [
            "home.0000",
            "other.x",
            "x",
            &token.replacen("home", "hame", 1),
        ] {
            let refused = put_site(wrong)
                .await
                .err()
                .ok_or("a wrong token was accepted")?;
            assert!(refused.contains("401"), "{refused}");
        }
        put_site(&token).await?;
        let sites = home
            .call(Method::GET, "/api/v1/replication/sites", None)
            .await?;
        assert!(!sites.to_string().contains(&token));

        let mut vm = vm_spec(200, "prod-core", "web");
        if let Some(fields) = vm.as_object_mut() {
            let disk = |size: u64| {
                json_obj([
                    ("type", Value::from("disk")),
                    ("size_gib", Value::from(size)),
                    ("pool", Value::from("local")),
                ])
            };
            let devices = Value::from(vec![disk(1), disk(2)]);
            fields.insert("vm".to_owned(), json_obj([("devices", devices)]));
        }
        home.call(Method::POST, "/api/v1/workloads", Some(vm))
            .await?;
        let id = home.app.workload(200)?.id;
        let key = home.app.state.store.create_workload_key(id)?;
        home.write(id, "disk0", 0, b"system-1").await?;
        home.write(id, "disk1", 8 * MIB, b"data-001").await?;

        let replication = "/api/v1/workloads/200/replication";
        assert!(home.call(Method::GET, replication, None).await.is_err());
        assert!(
            home.call(Method::PUT, replication, job("nowhere", 2))
                .await
                .is_err()
        );
        assert!(
            home.call(Method::PUT, replication, job("far", 0))
                .await
                .is_err()
        );
        home.call(Method::PUT, replication, job("far", 2)).await?;
        let operator = home.app.user("olga", "operator", "prod-core").await?;
        let (status, _) = home.app.post(replication, &operator).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let first = home.copy(200).await?;
        home.call(Method::POST, "/api/v1/workloads/200/start", None)
            .await?;
        home.write(id, "disk0", 0, b"system-2").await?;
        let second = home.copy(200).await?;
        let state = home.call(Method::GET, replication, None).await?;
        assert!(!text(&state, "last_success_utc").is_empty(), "{state}");
        assert_eq!(state.get("last_error"), Some(&Value::Null));

        let replicas = site
            .call(Method::GET, "/api/v1/replication/replicas", None)
            .await?;
        let replica = replicas.get(0).ok_or("there is no copy")?;
        assert_eq!(text(replica, "name"), "web");
        let points = replica.get("points").and_then(Value::as_array);
        let points: Vec<_> = points
            .into_iter()
            .flatten()
            .map(|p| text(p, "id"))
            .collect();
        assert_eq!(points, [first.as_str(), second.as_str()]);
        // The first copy has three chunks with content or less, and the second adds only one.
        let stored = replica.get("stored_bytes").and_then(Value::as_u64);
        assert!(stored.is_some_and(|bytes| bytes < 14 * MIB), "{stored:?}");

        // The site can do without the source.
        home.stub.disk(id, "disk0").write_zeroes(0, 8).await?;
        let promote = format!("/api/v1/replication/replicas/home/{id}/promote");
        let request = |vmid: u32, project: &str, point: Option<&str>| {
            Some(json_obj([
                ("vmid", Value::from(vmid)),
                ("project_id", Value::from(project)),
                ("point", Value::from(point)),
                ("pools", json_obj([("local", Value::from("tank"))])),
            ]))
        };
        let refused = site
            .call(Method::POST, &promote, request(100, "prod-core", None))
            .await?;
        let refused = site
            .finish(&refused)
            .await
            .err()
            .ok_or("vmid 100 was in use")?;
        assert!(refused.to_string().contains("already exists"), "{refused}");
        let task = site
            .call(Method::POST, &promote, request(300, "prod-core", None))
            .await?;
        site.finish(&task).await?;
        let restored = site.app.workload(300)?;
        assert_eq!(
            (restored.id, restored.status),
            (id, WorkloadStatus::Stopped)
        );
        assert!(
            restored
                .vm_config()
                .disks
                .iter()
                .all(|disk| disk.pool == "tank")
        );
        assert_eq!(site.read(id, "disk0", 0).await?, *b"system-2");
        assert_eq!(site.read(id, "disk1", 8 * MIB).await?, *b"data-001");
        assert_eq!(*site.app.state.store.workload_key(id)?, *key);
        site.call(Method::POST, "/api/v1/workloads/300/start", None)
            .await?;

        // Not over the one that is there, and older ones after that has gone.
        let task = site
            .call(Method::POST, &promote, request(301, "prod-core", None))
            .await?;
        assert!(site.finish(&task).await.is_err());
        let restored = site.app.workload(300)?;
        site.stub
            .stop_workload(300, id, whiter_core::StopMode::Force, 1)
            .await?;
        site.stub.delete_workload(300, id).await?;
        site.app
            .state
            .store
            .delete_workload_if(300, id, &restored.project_id)?;
        let task = request(301, "prod-core", Some(&first));
        let task = site.call(Method::POST, &promote, task).await?;
        site.finish(&task).await?;
        assert_eq!(site.read(id, "disk0", 0).await?, *b"system-1");

        // Deleting copies needs a second person here.
        let replica = format!("/api/v1/replication/replicas/home/{id}");
        let refused = site.call(Method::DELETE, &replica, None).await;
        assert!(refused.is_err_and(|err| err.contains("428")));
        let ticket = json_obj([
            ("project_id", Value::from("*")),
            ("action", Value::from("replica.delete")),
            ("target", Value::from(format!("replica:home/{id}"))),
        ]);
        site.call(Method::POST, "/api/v1/jit/requests", Some(ticket))
            .await?;

        // A source that is not wanted any more, and one that cannot be reached.
        site.call(Method::DELETE, "/api/v1/replication/sources/home", None)
            .await?;
        assert!(home.copy(200).await.is_err());
        server.abort();
        let _ = server.await;
        assert!(home.copy(200).await.is_err());
        let state = home.call(Method::GET, replication, None).await?;
        assert!(!text(&state, "last_error").is_empty(), "{state}");
        assert!(!text(&state, "last_success_utc").is_empty(), "{state}");
        let site_uri = "/api/v1/replication/sites/far";
        assert!(home.call(Method::DELETE, site_uri, None).await.is_err());
        home.call(Method::DELETE, replication, None).await?;
        home.call(Method::DELETE, site_uri, None).await?;

        let trail = home.app.audit_trail().await?;
        assert!(has_event(&trail, "workload.replicate", "succeeded"));
        assert!(has_event(&trail, "workload.replicate", "failed"));
        let trail = site.app.audit_trail().await?;
        for action in ["replica.receive", "replica.promote"] {
            assert!(
                has_event(&trail, action, "succeeded"),
                "{action}: {trail:?}"
            );
        }
        Ok(())
    })
}

#[test]
fn due_copies_run_by_themselves() -> TestResult {
    run_async(async {
        let dir = TempDir::new()?;
        let home = host(&test_config(false), None).await?;
        let site = host(&test_config(false), Some(&dir)).await?;
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let url = format!("http://{}", listener.local_addr()?);
        let router = build_router(site.app.state.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let name = json_obj([("name", Value::from("home"))]);
        let sources = "/api/v1/replication/sources";
        let token = site.call(Method::POST, sources, Some(name)).await?;
        let body = json_obj([
            ("url", Value::from(url)),
            ("token", Value::from(text(&token, "token"))),
        ]);
        home.call(Method::PUT, "/api/v1/replication/sites/far", Some(body))
            .await?;
        let replication = "/api/v1/workloads/100/replication";
        home.call(Method::PUT, replication, job("far", 1)).await?;

        home.app.state.replicate_due().await?;
        let mut state = Value::Null;
        for _ in 0..200 {
            state = home.call(Method::GET, replication, None).await?;
            if state.get("running") == Some(&Value::Bool(false)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let first = text(&state, "last_success_utc");
        assert!(!first.is_empty(), "{state}");
        // The next one is not due yet.
        home.app.state.replicate_due().await?;
        let state = home.call(Method::GET, replication, None).await?;
        assert_eq!(state.get("running"), Some(&Value::Bool(false)));

        // The job ends with the workload.
        let deleted = home
            .call(Method::DELETE, "/api/v1/workloads/100", None)
            .await;
        deleted?;
        home.app.state.replicate_due().await?;
        let replicas = site
            .call(Method::GET, "/api/v1/replication/replicas", None)
            .await?;
        assert_eq!(replicas.as_array().map(Vec::len), Some(1));
        Ok(())
    })
}

#[test]
fn a_plan_starts_copies_in_order_and_can_be_tried_out() -> TestResult {
    const PLANS: &str = "/api/v1/replication/plans";
    run_async(async {
        let dir = TempDir::new()?;
        let home = host(&test_config(false), None).await?;
        let site = host(&test_config(false), Some(&dir)).await?;
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let url = format!("http://{}", listener.local_addr()?);
        let router = build_router(site.app.state.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let name = json_obj([("name", Value::from("home"))]);
        let sources = "/api/v1/replication/sources";
        let token = site.call(Method::POST, sources, Some(name)).await?;
        let body = json_obj([
            ("url", Value::from(url)),
            ("token", Value::from(text(&token, "token"))),
        ]);
        home.call(Method::PUT, "/api/v1/replication/sites/far", Some(body))
            .await?;

        let mut ids = Vec::new();
        for (vmid, name) in [(200, "web"), (201, "db")] {
            let mut vm = vm_spec(vmid, "prod-core", name);
            if let Some(fields) = vm.as_object_mut() {
                let disk = json_obj([
                    ("type", Value::from("disk")),
                    ("size_gib", Value::from(1u64)),
                    ("pool", Value::from("local")),
                ]);
                let network = json_obj([("mode", Value::from("user"))]);
                let nic = json_obj([("type", Value::from("nic")), ("network", network)]);
                let devices = Value::from(vec![disk, nic]);
                fields.insert("vm".to_owned(), json_obj([("devices", devices)]));
            }
            home.call(Method::POST, "/api/v1/workloads", Some(vm))
                .await?;
            let id = home.app.workload(vmid)?.id;
            home.write(id, "disk0", 0, name.as_bytes()).await?;
            let replication = format!("/api/v1/workloads/{vmid}/replication");
            home.call(Method::PUT, &replication, job("far", 2)).await?;
            home.copy(vmid).await?;
            ids.push(id);
        }
        let (web, db) = (ids[0], ids[1]);

        let step = |id: uuid::Uuid, vmid: u32, order: u64| {
            json_obj([
                ("source", Value::from("home")),
                ("workload", Value::from(id.to_string())),
                ("vmid", Value::from(vmid)),
                ("order", Value::from(order)),
                ("pools", json_obj([("local", Value::from("tank"))])),
            ])
        };
        let plan = |steps: Vec<Value>| {
            Some(json_obj([
                ("name", Value::from("Office")),
                ("project_id", Value::from("prod-core")),
                ("steps", Value::from(steps)),
            ]))
        };
        // The database first, although the list names it last.
        let wanted = plan(vec![step(web, 300, 2), step(db, 301, 1)]);
        let operator = site.app.user("olga", "operator", "prod-core").await?;
        let (status, _) = site
            .app
            .send(Method::POST, PLANS, &operator, wanted.clone())
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for wrong in [
            plan(Vec::new()),
            plan(vec![step(web, 300, 1), step(db, 300, 2)]),
            plan(vec![step(web, 300, 1), step(web, 301, 2)]),
            plan(vec![step(web, 5, 1)]),
        ] {
            let refused = site.call(Method::POST, PLANS, wrong).await;
            assert!(refused.is_err_and(|err| err.contains("400")));
        }
        let made = site.call(Method::POST, PLANS, wanted.clone()).await?;
        let id = text(&made, "id");
        let run = format!("{PLANS}/{id}/run");
        let clean_up = format!("{PLANS}/{id}/clean-up");
        assert!(site.call(Method::POST, &clean_up, None).await.is_err());

        // A test makes copies that reach nobody, under names of their own.
        let test = Some(json_obj([("test", Value::from(true))]));
        let task = site.call(Method::POST, &run, test.clone()).await?;
        let result = site.finish(&task).await?;
        let order: Vec<_> = result["made"].as_array().into_iter().flatten().collect();
        let numbers: Vec<_> = order.iter().map(|made| made["vmid"].clone()).collect();
        assert_eq!(numbers, [Value::from(301), Value::from(300)], "{result}");
        for (vmid, name, original) in [(300, "web-test", web), (301, "db-test", db)] {
            let tried = site.app.workload(vmid)?;
            assert_eq!(tried.name, name);
            assert_ne!(tried.id, original);
            assert_eq!(tried.status, WorkloadStatus::Running);
            let config = tried.vm_config();
            assert!(!config.nics.is_empty());
            let is_cut_off =
                |nic: &whiter_core::NicSpec| nic.network == whiter_core::NicNetwork::Isolated;
            assert!(config.nics.iter().all(is_cut_off), "{config:?}");
            assert!(config.disks.iter().all(|disk| disk.pool == "tank"));
        }
        let tried = site.app.workload(300)?.id;
        assert_eq!(&site.read(tried, "disk0", 0).await?[..3], b"web");
        // Not a second time over the first.
        let again = site.call(Method::POST, &run, test.clone()).await;
        assert!(again.is_err_and(|err| err.contains("409")));
        let real = Some(json_obj([("test", Value::from(false))]));
        let again = site.call(Method::POST, &run, real.clone()).await;
        assert!(again.is_err_and(|err| err.contains("409")));

        let cleaned = site.call(Method::POST, &clean_up, None).await?;
        assert_eq!(
            cleaned["last_run"]["made"],
            Value::from(Vec::<Value>::new())
        );
        assert!(site.app.workload(300).is_err());
        assert!(site.app.workload(301).is_err());

        // The real thing keeps who the workloads are.
        let task = site.call(Method::POST, &run, real).await?;
        site.finish(&task).await?;
        for (vmid, name, original) in [(300, "web", web), (301, "db", db)] {
            let recovered = site.app.workload(vmid)?;
            assert_eq!((recovered.name.as_str(), recovered.id), (name, original));
            assert_eq!(recovered.status, WorkloadStatus::Running);
            let is_cut_off =
                |nic: &whiter_core::NicSpec| nic.network == whiter_core::NicNetwork::Isolated;
            assert!(!recovered.vm_config().nics.iter().any(is_cut_off));
        }
        // What is there already stops a plan, and the plan says so.
        let task = site
            .call(
                Method::POST,
                &run,
                Some(json_obj([("test", Value::from(false))])),
            )
            .await?;
        assert!(site.finish(&task).await.is_err());
        let plans = site.call(Method::GET, PLANS, None).await?;
        let problem = text(&plans[0]["last_run"], "problem");
        assert!(problem.contains("workload 301"), "{plans}");

        let changed = site
            .call(
                Method::PUT,
                &format!("{PLANS}/{id}"),
                plan(vec![step(web, 300, 1)]),
            )
            .await?;
        assert_eq!(changed["steps"].as_array().map(Vec::len), Some(1));
        assert!(!text(&changed["last_run"], "started_utc").is_empty());
        site.call(Method::DELETE, &format!("{PLANS}/{id}"), None)
            .await?;
        let plans = site.call(Method::GET, PLANS, None).await?;
        assert_eq!(plans.as_array().map(Vec::len), Some(0));
        let trail = site.app.audit_trail().await?;
        for action in ["recovery.plan", "recovery.test", "recovery.run"] {
            assert!(has_event(&trail, action, "succeeded"), "{action}");
        }
        assert!(has_event(&trail, "recovery.run", "failed"));
        Ok(())
    })
}
