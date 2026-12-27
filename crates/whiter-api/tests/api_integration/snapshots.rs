//! Snapshots through the API, with simulated disks.

use axum::http::{Method, StatusCode};
use serde_json::Value;
use whiter_core::{Records, SnapshotState, WorkloadSnapshots};

use crate::support::{
    Host, TestError, TestResult, has_event, host, json_obj, run_async, test_config, text, vm_spec,
};

const SNAPSHOTS: &str = "/api/v1/workloads/300/snapshots";

async fn with_vm(jit: bool) -> Result<Host, TestError> {
    let host = host(&test_config(jit), None).await?;
    let mut spec = vm_spec(300, "prod-core", "files");
    let disk = json_obj([
        ("type", Value::from("disk")),
        ("pool", Value::from("local")),
        ("size_gib", Value::from(4)),
    ]);
    if let Value::Object(fields) = &mut spec {
        let vm = json_obj([("devices", Value::from(vec![disk.clone(), disk]))]);
        fields.insert("vm".to_owned(), vm);
    }
    host.call(Method::POST, "/api/v1/workloads", Some(spec))
        .await?;
    Ok(host)
}

async fn take(host: &Host, name: &str) -> Result<Value, String> {
    let body = json_obj([
        ("name", Value::from(name)),
        ("description", Value::from("before the update")),
    ]);
    host.call(Method::POST, SNAPSHOTS, Some(body)).await
}

#[test]
fn a_workload_goes_back_to_what_it_was() -> TestResult {
    run_async(async {
        let host = with_vm(false).await?;
        let id = host.app.workload(300)?.id;
        host.write(id, "disk1", 0, b"original").await?;
        host.call(Method::POST, "/api/v1/workloads/300/start", None)
            .await?;
        let taken = take(&host, "first").await?;
        assert_eq!(text(&taken, "state"), "ready");
        assert_eq!(text(&taken, "content"), "power_loss");
        assert_eq!(text(&taken, "created_by"), "admin");
        assert!(take(&host, "first").await.is_err());
        assert!(take(&host, "../first").await.is_err());
        // Without a name, it is the time.
        let unnamed = host
            .call(Method::POST, SNAPSHOTS, Some(json_obj([])))
            .await?;
        assert!(text(&unnamed, "name").starts_with("20"), "{unnamed}");

        host.write(id, "disk1", 0, b"replaced").await?;
        let restore = format!("{SNAPSHOTS}/first/restore");
        let refused = host.call(Method::POST, &restore, None).await;
        assert!(refused.is_err_and(|err| err.contains("has to be stopped")));
        host.call(Method::POST, "/api/v1/workloads/300/stop", None)
            .await?;
        let task = host.call(Method::POST, &restore, None).await?;
        host.finish(&task).await?;
        assert_eq!(&host.read(id, "disk1", 0).await?, b"original");
        let missing = format!("{SNAPSHOTS}/other/restore");
        assert!(host.call(Method::POST, &missing, None).await.is_err());

        // Disks with snapshots stay where they are, and what they are.
        for (method, path, body) in [
            (Method::DELETE, "devices/disk0", None),
            (Method::POST, "template", None),
            (
                Method::POST,
                "disks/disk0/move",
                Some(json_obj([("target_pool", Value::from("slow"))])),
            ),
        ] {
            let uri = format!("/api/v1/workloads/300/{path}");
            let refused = host.call(method, &uri, body).await;
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|err| err.contains("has snapshots")),
                "{path}: {refused:?}"
            );
        }

        for name in ["first", &text(&unnamed, "name")] {
            host.call(Method::DELETE, &format!("{SNAPSHOTS}/{name}"), None)
                .await?;
        }
        let left = host.call(Method::GET, SNAPSHOTS, None).await?;
        assert_eq!(left.get("snapshots"), Some(&Value::Array(Vec::new())));
        host.call(Method::DELETE, "/api/v1/workloads/300/devices/disk0", None)
            .await?;

        take(&host, "last").await?;
        host.call(Method::DELETE, "/api/v1/workloads/300", None)
            .await?;
        assert!(
            host.app
                .state
                .store
                .record::<WorkloadSnapshots>(&id.to_string())?
                .is_none()
        );
        let trail = host.app.audit_trail().await?;
        assert!(has_event(&trail, "workload.take_snapshot", "succeeded"));
        assert!(has_event(&trail, "workload.restore_snapshot", "succeeded"));
        assert!(has_event(&trail, "workload.delete_snapshot", "succeeded"));
        Ok(())
    })
}

#[test]
fn interrupted_work_is_finished_before_anything_else() -> TestResult {
    run_async(async {
        let host = with_vm(false).await?;
        let id = host.app.workload(300)?.id;
        take(&host, "first").await?;
        take(&host, "second").await?;
        let store = &host.app.state.store;
        // Like after a crash of the daemon.
        store.change_record::<WorkloadSnapshots>(&id.to_string(), |known| {
            known.restoring = Some("first".to_owned());
            known.change("second", |snapshot| {
                snapshot.state = SnapshotState::Incomplete;
            })
        })?;
        let start = "/api/v1/workloads/300/start";
        let refused = host.call(Method::POST, start, None).await;
        assert!(refused.is_err_and(|err| err.contains("repeated")));
        assert!(take(&host, "third").await.is_err());
        let needed = host
            .call(Method::DELETE, &format!("{SNAPSHOTS}/first"), None)
            .await;
        assert!(needed.is_err());
        let incomplete = format!("{SNAPSHOTS}/second/restore");
        let refused = host.call(Method::POST, &incomplete, None).await;
        assert!(refused.is_err_and(|err| err.contains("not complete")));
        host.call(Method::DELETE, &format!("{SNAPSHOTS}/second"), None)
            .await?;
        let again = format!("{SNAPSHOTS}/first/restore");
        let task = host.call(Method::POST, &again, None).await?;
        host.finish(&task).await?;
        host.call(Method::POST, start, None).await?;
        Ok(())
    })
}

#[test]
fn losing_data_needs_a_ticket_for_exactly_that_snapshot() -> TestResult {
    run_async(async {
        let host = with_vm(true).await?;
        let id = host.app.workload(300)?.id;
        for name in ["first", "second"] {
            take(&host, name).await?;
        }
        let reader = host.app.user("reader", "read_only", "prod-core").await?;
        let (status, _) = host.app.send(Method::GET, SNAPSHOTS, &reader, None).await?;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = host
            .app
            .send(Method::POST, SNAPSHOTS, &reader, Some(json_obj([])))
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let second = host.app.user("second", "admin", "*").await?;
        let ticket = async |action: &str, target: String| {
            let request = json_obj([
                ("project_id", Value::from("prod-core")),
                ("action", Value::from(action)),
                ("target", Value::from(target)),
            ]);
            let ticket = host
                .call(Method::POST, "/api/v1/jit/requests", Some(request))
                .await?;
            let ticket = text(&ticket, "id");
            let approve = format!("/api/v1/jit/requests/{ticket}/approve");
            let approved = host.app.post(&approve, &second).await;
            assert!(approved.is_ok_and(|(status, _)| status == StatusCode::OK));
            Ok::<_, String>(ticket)
        };
        let delete = "workload.delete_snapshot";
        assert!(ticket(delete, format!("workload:{id}")).await.is_err());
        assert!(ticket(delete, format!("workload:{id}/none")).await.is_err());
        let id_of = ticket(delete, format!("workload:{id}/first")).await?;
        let with = |name: &str, suffix: &str| {
            format!("{SNAPSHOTS}/{name}{suffix}?jit_approval_id={id_of}")
        };
        let bare = format!("{SNAPSHOTS}/first");
        for (method, uri) in [
            (Method::DELETE, bare),
            (Method::DELETE, with("second", "")),
            (Method::POST, with("first", "/restore")),
        ] {
            let refused = host.call(method, &uri, None).await;
            assert!(
                refused.as_ref().is_err_and(|err| err.starts_with("428")),
                "{uri}: {refused:?}"
            );
        }
        host.call(Method::DELETE, &with("first", ""), None).await?;
        let restore = "workload.restore_snapshot";
        let id_of = ticket(restore, format!("workload:{id}/second")).await?;
        let uri = format!("{SNAPSHOTS}/second/restore?jit_approval_id={id_of}");
        let task = host.call(Method::POST, &uri, None).await?;
        host.finish(&task).await?;
        Ok(())
    })
}
