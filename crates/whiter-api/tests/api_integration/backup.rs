//! Backups into repositories in temporary directories, with a simulated hypervisor.

use std::path::Path;
use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::Value;
use tempfile::TempDir;
use uuid::Uuid;
use whiter_backup::HostConfig;
use whiter_core::store::StateDump;
use whiter_core::{
    HypervisorBackend, NoticeFeed, NoticeKind, StubHypervisorBackend, WorkloadStatus,
};
use whiter_host::{HostControl, SimulatedHost};

use crate::support::{
    Host, TestError, TestResult, has_event, host, json_obj, run_async, test_config, text, vm_spec,
};

const REPOSITORIES: &str = "/api/v1/backup/repositories";
const PLANS: &str = "/api/v1/backup/plans";

fn repository(path: &Path, last: u64, extra: &[(&str, Value)]) -> Option<Value> {
    let mut body = json_obj([
        ("path", Value::from(path.to_string_lossy())),
        ("retention", json_obj([("last", Value::from(last))])),
    ]);
    if let Some(fields) = body.as_object_mut() {
        for (name, value) in extra {
            fields.insert((*name).to_owned(), value.clone());
        }
    }
    Some(body)
}

impl Host {
    async fn add_repository(&self, name: &str, body: Option<Value>) -> Result<Value, String> {
        self.call(Method::PUT, &format!("{REPOSITORIES}/{name}"), body)
            .await
    }

    pub(crate) async fn add_vm(&self, vmid: u32, name: &str) -> Result<Uuid, TestError> {
        let mut vm = vm_spec(vmid, "prod-core", name);
        if let Some(fields) = vm.as_object_mut() {
            let disk = json_obj([
                ("type", Value::from("disk")),
                ("size_gib", Value::from(1u64)),
                ("pool", Value::from("local")),
            ]);
            let devices = json_obj([("devices", Value::from(vec![disk]))]);
            fields.insert("vm".to_owned(), devices);
        }
        self.call(Method::POST, "/api/v1/workloads", Some(vm))
            .await?;
        Ok(self.app.workload(vmid)?.id)
    }

    /// Runs something that takes longer, and returns its result.
    pub(crate) async fn run(&self, uri: &str, body: Value) -> Result<Value, TestError> {
        let task = self.call(Method::POST, uri, Some(body)).await?;
        self.finish(&task).await
    }

    pub(crate) async fn back_up(&self, vmid: u32, repository: &str) -> Result<String, TestError> {
        let uri = format!("/api/v1/workloads/{vmid}/backup");
        let body = json_obj([("repository", Value::from(repository))]);
        Ok(text(&self.run(&uri, body).await?, "point"))
    }

    /// The points of every workload in a repository, oldest first.
    pub(crate) async fn points(&self, repository: &str) -> Result<Vec<String>, TestError> {
        let uri = format!("{REPOSITORIES}/{repository}/backups");
        let listed = self.call(Method::GET, &uri, None).await?;
        let replicas = listed.as_array().cloned().unwrap_or_default();
        let points = replicas
            .iter()
            .filter_map(|replica| replica.get("points")?.as_array());
        Ok(points.flatten().map(|point| text(point, "id")).collect())
    }

    async fn ticket(&self, action: &str, target: &str) -> Result<String, TestError> {
        let body = json_obj([
            ("project_id", Value::from("*")),
            ("action", Value::from(action)),
            ("target", Value::from(target)),
        ]);
        let uri = "/api/v1/jit/requests";
        Ok(text(&self.call(Method::POST, uri, Some(body)).await?, "id"))
    }
}

#[test]
fn a_backup_outlives_its_cluster() -> TestResult {
    run_async(async {
        let dir = TempDir::new()?;
        let path = dir.path().join("repository");
        let home = host(&test_config(true), None).await?;
        let created = home
            .add_repository("main", repository(&path, 2, &[]))
            .await?;
        let key = text(&created, "recovery_key");
        assert!(!key.is_empty(), "{created}");
        // It is only shown once.
        let changed = home
            .add_repository("main", repository(&path, 2, &[]))
            .await?;
        assert!(changed.get("recovery_key").is_none());
        let listed = home.call(Method::GET, REPOSITORIES, None).await?;
        assert!(!listed.to_string().contains(&key));

        let id = home.add_vm(200, "web").await?;
        let workload_key = home.app.state.store.create_workload_key(id)?;
        home.write(id, "disk0", 0, b"system-1").await?;
        let first = home.back_up(200, "main").await?;
        home.write(id, "disk0", 0, b"system-2").await?;
        let second = home.back_up(200, "main").await?;
        assert_eq!(home.points("main").await?, [first.clone(), second.clone()]);
        // The oldest one goes.
        let third = home.back_up(200, "main").await?;
        assert_eq!(home.points("main").await?, [second.clone(), third]);

        let point = format!("{REPOSITORIES}/main/backups/{id}/{second}");
        home.run(&format!("{point}/check"), json_obj([])).await?;
        // The original still exists, so only a copy is possible.
        let restore = |vmid: u32, as_copy: bool| {
            json_obj([
                ("vmid", Value::from(vmid)),
                ("as_copy", Value::from(as_copy)),
                ("start", Value::from(true)),
            ])
        };
        let uri = format!("{point}/restore");
        assert!(home.run(&uri, restore(201, false)).await.is_err());
        home.run(&uri, restore(201, true)).await?;
        let copy = home.app.workload(201)?;
        assert_ne!(copy.id, id);
        assert_eq!(copy.status, WorkloadStatus::Running);
        assert_eq!(&home.read(copy.id, "disk0", 0).await?, b"system-2");

        // Another cluster needs the key.
        let away = host(&test_config(false), None).await?;
        let refused = away.add_repository("old", repository(&path, 2, &[])).await;
        assert!(refused.is_err_and(|err| err.contains("recovery key")));
        let with_key = [("recovery_key", Value::from(key.as_str()))];
        away.add_repository("old", repository(&path, 2, &with_key))
            .await?;
        away.run(
            &format!("{REPOSITORIES}/old/backups/{id}/{second}/restore"),
            json_obj([("vmid", Value::from(300u64))]),
        )
        .await?;
        let restored = away.app.workload(300)?;
        assert_eq!(
            (restored.id, restored.node),
            (id, away.app.state.node.clone())
        );
        assert_eq!(&away.read(id, "disk0", 0).await?, b"system-2");
        assert_eq!(*away.app.state.store.workload_key(id)?, *workload_key);

        // Deleting needs a second person.
        let refused = home.call(Method::DELETE, &point, None).await;
        assert!(refused.is_err_and(|err| err.contains("JIT")));
        let ticket = home
            .ticket("backup.delete", &format!("backup:main/{id}/{second}"))
            .await?;
        let wrong = home
            .ticket("backup.forget_repository", "repository:main")
            .await?;
        let second_admin = home.app.user("bob", "admin", "*").await?;
        for ticket in [&ticket, &wrong] {
            let uri = format!("/api/v1/jit/requests/{ticket}/approve");
            let (status, body) = home.app.post(&uri, &second_admin).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        let delete = |ticket: &str| format!("{point}?jit_approval_id={ticket}");
        assert!(
            home.call(Method::DELETE, &delete(&wrong), None)
                .await
                .is_err()
        );
        home.call(Method::DELETE, &delete(&ticket), None).await?;
        assert!(!home.points("main").await?.contains(&second));

        let trail = home.app.audit_trail().await?;
        for action in ["workload.backup", "backup.restore", "backup.delete"] {
            assert!(
                has_event(&trail, action, "succeeded"),
                "{action}: {trail:?}"
            );
        }
        Ok(())
    })
}

#[test]
fn operators_only_reach_the_backups_of_their_projects() -> TestResult {
    run_async(async {
        let dir = TempDir::new()?;
        let home = host(&test_config(false), None).await?;
        home.app.add_project("other").await?;
        home.add_repository("main", repository(&dir.path().join("r"), 1, &[]))
            .await?;
        let id = home.add_vm(200, "web").await?;
        let point = home.back_up(200, "main").await?;
        let stranger = home.app.user("eve", "operator", "other").await?;
        let own = home.app.user("olga", "operator", "prod-core").await?;
        let backups = format!("{REPOSITORIES}/main/backups");
        for (token, expected) in [(&stranger, 0), (&own, 1)] {
            let (status, listed) = home.app.send(Method::GET, &backups, token, None).await?;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(listed.as_array().map(Vec::len), Some(expected));
        }
        let files = format!("{backups}/{id}/{point}/files");
        let (status, _) = home.app.send(Method::GET, &files, &stranger, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, listed) = home.app.send(Method::GET, &files, &own, None).await?;
        assert_eq!(status, StatusCode::OK, "{listed}");
        assert!(listed.to_string().contains("disk0"), "{listed}");
        // The settings of a repository concern everyone.
        let body = repository(&dir.path().join("x"), 1, &[]);
        let uri = format!("{REPOSITORIES}/x");
        let (status, _) = home.app.send(Method::PUT, &uri, &own, body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        Ok(())
    })
}

#[test]
fn protected_backups_cannot_be_deleted_by_anyone() -> TestResult {
    run_async(async {
        let dir = TempDir::new()?;
        let home = host(&test_config(false), None).await?;
        let path = dir.path().join("r");
        let days = [("protect_days", Value::from(7u64))];
        home.add_repository("main", repository(&path, 1, &days))
            .await?;
        let id = home.add_vm(200, "web").await?;
        let first = home.back_up(200, "main").await?;
        // Neither by the rules, nor after they were changed, nor directly.
        home.back_up(200, "main").await?;
        home.add_repository("main", repository(&path, 1, &[]))
            .await?;
        home.back_up(200, "main").await?;
        assert_eq!(home.points("main").await?.len(), 3);
        let uri = format!("{REPOSITORIES}/main/backups/{id}/{first}");
        let refused = home.call(Method::DELETE, &uri, None).await;
        assert!(refused.is_err_and(|err| err.contains("409")));
        for body in [
            repository(Path::new("relative"), 1, &[]),
            repository(&path, 0, &[]),
            repository(&path, 1, &[("immutable", Value::from(true))]),
            repository(&path, 1, &[("removable", Value::from("../../sda"))]),
        ] {
            assert!(home.add_repository("bad", body).await.is_err());
        }
        Ok(())
    })
}

/// Waits until a plan has a result for every one of its workloads.
async fn plan_results(home: &Host, plan: &str, count: usize) -> Result<Vec<Value>, TestError> {
    let uri = format!("{PLANS}/{plan}/status");
    for _ in 0..200 {
        let status = home.call(Method::GET, &uri, None).await?;
        let results = status.get("results").and_then(Value::as_array);
        let results = results.cloned().unwrap_or_default();
        let is_done = |result: &Value| !text(result, "last_success").is_empty();
        if results.iter().filter(|result| is_done(result)).count() == count {
            return Ok(results);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Err("the plan does not end".into())
}

#[test]
fn plans_back_up_what_they_select() -> TestResult {
    run_async(async {
        let dir = TempDir::new()?;
        let mut home = host(&test_config(false), None).await?;
        let node = home.app.state.node.clone();
        home.app.state.config_source = Some(Arc::new(move || {
            Ok(HostConfig {
                node: node.clone(),
                cluster_name: "c".to_owned(),
                created_utc: String::new(),
                version: String::new(),
                state: StateDump {
                    version: 1,
                    records: Vec::new(),
                },
                files: Vec::new(),
            })
        }));
        home.app.router = whiter_api::build_router(home.app.state.clone());
        let created = home
            .add_repository("main", repository(&dir.path().join("a"), 3, &[]))
            .await?;
        home.add_repository("second", repository(&dir.path().join("b"), 3, &[]))
            .await?;
        for (vmid, name) in [(200, "web"), (201, "db"), (202, "scratch")] {
            home.add_vm(vmid, name).await?;
        }
        let plan = |calendar: &str| {
            let select = json_obj([
                ("projects", Value::from(vec!["prod-core"])),
                ("except_vmids", Value::from(vec![100u32, 202])),
            ]);
            Some(json_obj([
                ("repository", Value::from("main")),
                ("copy_to", Value::from("second")),
                ("calendar", Value::from(calendar)),
                ("timezone", Value::from("Europe/Istanbul")),
                ("select", select),
                ("host_config", Value::from(true)),
            ]))
        };
        let uri = format!("{PLANS}/nightly");
        assert!(
            home.call(Method::PUT, &uri, plan("nonsense"))
                .await
                .is_err()
        );
        home.call(Method::PUT, &uri, plan("0 2 1 1 *")).await?;
        // Not due yet.
        home.app.state.back_up_due().await?;
        assert_eq!(home.points("main").await?.len(), 0);
        home.call(Method::POST, &format!("{uri}/run"), None).await?;
        home.app.state.back_up_due().await?;
        let results = plan_results(&home, "nightly", 3).await?;
        for result in &results {
            assert_eq!(result.get("last_error"), Some(&Value::Null), "{result}");
            assert_eq!(result.get("copy_error"), Some(&Value::Null), "{result}");
        }
        // Nothing is repeated.
        home.app.state.back_up_due().await?;
        assert_eq!(home.points("main").await?.len(), 2);
        assert_eq!(home.points("second").await?.len(), 2);

        // Two copies on the host of the workloads are a weak protection, and none is none.
        let protection = home
            .call(Method::GET, "/api/v1/backup/protection", None)
            .await?;
        let of = |vmid: u32| {
            let list = protection.get("workloads").and_then(Value::as_array);
            let found = list.and_then(|list| {
                let is_it = |one: &&Value| one.get("vmid") == Some(&Value::from(vmid));
                list.iter().find(is_it)
            });
            found.cloned().unwrap_or_default()
        };
        assert_eq!(text(&of(200), "level"), "weak", "{protection}");
        assert_eq!(of(200)["copies"].as_array().map(Vec::len), Some(2));
        assert_eq!(text(&of(200)["copies"][0], "place"), "same_host");
        let gaps = of(200)["gaps"].to_string();
        assert!(gaps.contains("same_host") && gaps.contains("no_offsite"));
        assert!(!gaps.contains("single_copy"), "{gaps}");
        assert_eq!(text(&of(202), "level"), "none");
        assert_eq!(protection.get("none"), Some(&Value::from(2)));
        assert_eq!(protection.get("weak"), Some(&Value::from(2)));
        assert_eq!(protection.get("score"), Some(&Value::from(20)));

        // The recovery key opens the settings.
        let configs = format!("{REPOSITORIES}/main/configs");
        let listed = home.call(Method::GET, &configs, None).await?;
        let config = listed.get(0).ok_or("the settings are missing")?;
        let file = dir
            .path()
            .join("a/configs")
            .join(text(config, "node"))
            .join(format!(
                "{}.whiterconfig",
                config.get("taken").ok_or("no time")?
            ));
        let archive = std::fs::read(file)?;
        let opened = HostConfig::open(&archive, &text(&created, "recovery_key"))?;
        assert_eq!(opened.node, home.app.state.node);

        let refused = home
            .call(Method::DELETE, &format!("{REPOSITORIES}/second"), None)
            .await;
        assert!(refused.is_err_and(|err| err.contains("nightly")));

        // Nobody watches a plan, so people are told if it does not work.
        assert!(NoticeFeed::load(&*home.app.state.store)?.notices.is_empty());
        std::fs::remove_dir_all(dir.path().join("b"))?;
        home.call(Method::POST, &format!("{uri}/run"), None).await?;
        home.app.state.back_up_due().await?;
        for _ in 0..600 {
            if NoticeFeed::load(&*home.app.state.store)?.last >= 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let feed = NoticeFeed::load(&*home.app.state.store)?;
        let mut names: Vec<&str> = Vec::new();
        for notice in &feed.notices {
            if let NoticeKind::CopyFailed { name, plan, .. } = &notice.what {
                assert_eq!(plan, "nightly");
                names.push(name);
            }
        }
        names.sort_unstable();
        assert_eq!(names, ["db", "web"], "{feed:?}");
        home.call(Method::DELETE, &uri, None).await?;
        home.call(Method::DELETE, &format!("{REPOSITORIES}/second"), None)
            .await?;
        Ok(())
    })
}

#[test]
fn a_disk_is_only_connected_while_it_is_needed() -> TestResult {
    run_async(async {
        let dir = TempDir::new()?;
        let mut home = host(&test_config(false), None).await?;
        let machine = Arc::new(SimulatedHost::default());
        home.app.state.host = Some(Arc::clone(&machine) as Arc<dyn HostControl>);
        home.app.router = whiter_api::build_router(home.app.state.clone());
        let (main, vault) = (dir.path().join("main"), dir.path().join("vault"));
        home.add_repository("main", repository(&main, 3, &[]))
            .await?;
        let removable = [("removable", Value::from("0a1b-2c3d"))];
        let body = repository(&vault, 3, &removable);
        assert!(home.add_repository("vault", body.clone()).await.is_err());
        machine.plug_in("0a1b-2c3d");
        home.add_repository("vault", body).await?;
        assert!(!machine.is_disk_connected(&vault).await?);

        home.add_vm(200, "web").await?;
        home.back_up(200, "main").await?;
        let newest = home.back_up(200, "main").await?;
        let uri = format!("{REPOSITORIES}/main/copy");
        let body = json_obj([("to", Value::from("vault"))]);
        for expected in [1u64, 0] {
            let copied = home.run(&uri, body.clone()).await?;
            assert_eq!(copied.get("points"), Some(&Value::from(expected)));
        }
        assert_eq!(home.points("vault").await?, [newest]);
        assert!(!machine.is_disk_connected(&vault).await?);

        // Until someone wants it to stay.
        let connect = format!("{REPOSITORIES}/vault/connect");
        home.call(Method::POST, &connect, None).await?;
        home.points("vault").await?;
        assert!(machine.is_disk_connected(&vault).await?);
        let eject = format!("{REPOSITORIES}/vault/eject");
        home.call(Method::POST, &eject, None).await?;
        assert!(!machine.is_disk_connected(&vault).await?);
        Ok(())
    })
}

#[test]
fn a_backup_without_a_system_fails_its_test() -> TestResult {
    run_async(async {
        let dir = TempDir::new()?;
        let mut home = host(&test_config(false), None).await?;
        home.app.state.recovery_dir = Some(dir.path().join("s"));
        home.app.router = whiter_api::build_router(home.app.state.clone());
        home.add_repository("main", repository(&dir.path().join("r"), 3, &[]))
            .await?;
        let id = home.add_vm(200, "web").await?;
        let point = home.back_up(200, "main").await?;
        let test = format!("{REPOSITORIES}/main/backups/{id}/{point}/test");
        let result = home
            .run(&test, json_obj([("wait_secs", Value::from(1u64))]))
            .await?;
        assert_eq!(text(&result, "outcome"), "failed", "{result}");
        // Nothing is left of it, and nobody has seen it.
        let traces = home.stub.traces().await?;
        assert!(
            traces.contains(&(200, id)) && traces.len() == 2,
            "{traces:?}"
        );
        let recoveries = "/api/v1/backup/recoveries";
        let left = home.call(Method::GET, recoveries, None).await?;
        assert_eq!(left, Value::Array(Vec::new()));
        let uri = format!("{REPOSITORIES}/main/backups");
        let listed = home.call(Method::GET, &uri, None).await?;
        assert!(listed.to_string().contains("\"outcome\":\"failed\""));
        Ok(())
    })
}

#[cfg(unix)]
#[test]
fn a_vm_runs_from_its_backup_until_it_is_settled() -> TestResult {
    run_async(async {
        let dir = TempDir::new()?;
        let mut home = host(&test_config(false), None).await?;
        home.app.state.recovery_dir = Some(dir.path().join("s"));
        home.app.router = whiter_api::build_router(home.app.state.clone());
        home.add_repository("main", repository(&dir.path().join("r"), 1, &[]))
            .await?;
        let id = home.add_vm(200, "web").await?;
        let point = home.back_up(200, "main").await?;
        let restore = |vmid: u32, settle: bool| {
            json_obj([
                ("vmid", Value::from(vmid)),
                ("as_copy", Value::from(true)),
                ("instant", Value::from(true)),
                ("settle", Value::from(settle)),
            ])
        };
        let backup = format!("{REPOSITORIES}/main/backups/{id}/{point}");
        for (vmid, settle) in [(201, false), (202, true), (203, false)] {
            home.run(&format!("{backup}/restore"), restore(vmid, settle))
                .await?;
            assert_eq!(home.app.workload(vmid)?.status, WorkloadStatus::Running);
        }
        let recovering = || async {
            let uri = "/api/v1/backup/recoveries";
            let listed = home.call(Method::GET, uri, None).await?;
            let listed = listed.as_array().cloned().unwrap_or_default();
            let vmids = listed.iter().filter_map(|r| r.get("vmid")?.as_u64());
            let mut vmids: Vec<_> = vmids.collect();
            vmids.sort_unstable();
            Ok::<_, TestError>(vmids)
        };
        assert_eq!(recovering().await?, [201, 202, 203]);
        // The backup is needed, whatever the rules say.
        home.back_up(200, "main").await?;
        assert!(home.points("main").await?.contains(&point));
        assert!(home.call(Method::DELETE, &backup, None).await.is_err());

        home.app.state.care_for_recoveries().await?;
        for _ in 0..100 {
            if recovering().await? == [201, 203] {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(recovering().await?, [201, 203]);
        home.run("/api/v1/workloads/201/settle", Value::Null)
            .await?;
        assert!(
            home.run("/api/v1/workloads/201/settle", Value::Null)
                .await
                .is_err()
        );
        home.call(Method::DELETE, "/api/v1/workloads/203", None)
            .await?;
        assert_eq!(recovering().await?, [0u64; 0]);
        home.call(Method::DELETE, &backup, None).await?;
        assert!(!home.points("main").await?.contains(&point));
        Ok(())
    })
}

/// How much a backup of VM 200 has to read.
async fn read_bytes(home: &Host, repository: &str) -> Result<(String, u64), TestError> {
    let body = json_obj([("repository", Value::from(repository))]);
    let done = home.run("/api/v1/workloads/200/backup", body).await?;
    let read = done.get("read_bytes").and_then(Value::as_u64);
    Ok((text(&done, "point"), read.ok_or("unknown")?))
}

#[test]
fn only_changes_are_read_while_a_vm_keeps_running() -> TestResult {
    const CHUNK: u64 = 4 * 1024 * 1024;
    const ALL: u64 = StubHypervisorBackend::DISK_BYTES as u64;
    run_async(async {
        let dir = TempDir::new()?;
        let home = host(&test_config(false), None).await?;
        for name in ["main", "other"] {
            home.add_repository(name, repository(&dir.path().join(name), 9, &[]))
                .await?;
        }
        let id = home.add_vm(200, "web").await?;
        home.write(id, "disk0", 0, b"system-1").await?;
        home.write(id, "disk0", CHUNK, b"photos-1").await?;
        // Nobody watches a stopped VM.
        assert_eq!(read_bytes(&home, "main").await?.1, ALL);
        assert_eq!(read_bytes(&home, "main").await?.1, ALL);
        let start = "/api/v1/workloads/200/start";
        home.call(Method::POST, start, None).await?;
        assert_eq!(read_bytes(&home, "main").await?.1, ALL);
        assert_eq!(read_bytes(&home, "main").await?.1, 0);

        home.write(id, "disk0", CHUNK + 9, b"photos-2").await?;
        let (point, read) = read_bytes(&home, "main").await?;
        assert_eq!(read, CHUNK);
        // Another repository knows nothing yet, and does not disturb the first one.
        assert_eq!(read_bytes(&home, "other").await?.1, ALL);
        home.write(id, "disk0", 2 * CHUNK, b"at last.").await?;
        assert_eq!(read_bytes(&home, "main").await?.1, ALL - 2 * CHUNK);
        assert_eq!(read_bytes(&home, "other").await?.1, ALL - 2 * CHUNK);

        // What was not read is there nevertheless.
        let uri = format!("{REPOSITORIES}/main/backups/{id}/{point}");
        home.run(&format!("{uri}/check"), json_obj([])).await?;
        let copy = json_obj([("vmid", Value::from(201)), ("as_copy", Value::from(true))]);
        home.run(&format!("{uri}/restore"), copy).await?;
        let copy = home.app.workload(201)?.id;
        for (offset, content) in [
            (0, b"system-1"),
            (CHUNK, b"photos-1"),
            (CHUNK + 9, b"photos-2"),
            (2 * CHUNK, &[0; 8]),
        ] {
            assert_eq!(&home.read(copy, "disk0", offset).await?, content);
        }

        // Without knowledge, everything is read again.
        let marks = home.stub.export_marks(200, id).await?;
        assert_eq!(marks.len(), 2, "one for each repository");
        home.stub.drop_export_marks(200, id, &marks).await?;
        assert_eq!(read_bytes(&home, "main").await?.1, ALL);
        Ok(())
    })
}
