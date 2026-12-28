//! Updates of stacks that are taken back if they do not work, with simulated services.

use axum::http::{Method, StatusCode};
use serde_json::Value;
use whiter_core::{
    HypervisorBackend, ImageUpdate, NoticeFeed, NoticeKind, ServiceStatus, WorkloadStatus,
};

use crate::support::{Host, TestError, TestResult, host, json_obj, run_async, test_config, text};

const STACK: &str = "/api/v1/workloads/300";

fn web(state: &str, exit_code: Option<i32>) -> Vec<ServiceStatus> {
    vec![ServiceStatus {
        name: "web".to_owned(),
        image: "docker.io/library/nginx:1".to_owned(),
        state: state.to_owned(),
        health: None,
        exit_code,
        restarts: 0,
        error: None,
        ports: Vec::new(),
    }]
}

fn newer() -> Vec<ImageUpdate> {
    vec![ImageUpdate {
        service: "web".to_owned(),
        image: "docker.io/library/nginx:1".to_owned(),
    }]
}

/// A host whose stack 300 has a newer image, after which its service does `after`.
async fn with_stack(after: Vec<ServiceStatus>) -> Result<Host, TestError> {
    let home = host(&test_config(false), None).await?;
    let body = r#"{"vmid": 300, "project_id": "prod-core", "name": "web", "kind": "oci_compose",
        "vcpus": 1, "memory": {"value": 256, "unit": "MB"}, "auto_start": true,
        "stack": {"compose": "one", "disk": {"size_gib": 5, "pool": "local"}}}"#;
    home.run("/api/v1/workloads", serde_json::from_str(body)?)
        .await?;
    home.stub
        .plan_update(web("running", None), newer(), after)?;
    Ok(home)
}

impl Host {
    async fn state_of_web(&self) -> Result<String, TestError> {
        let id = self.app.workload(300)?.id;
        let services = self.stub.service_status(300, id).await?;
        Ok(services
            .first()
            .map(|web| web.state.clone())
            .unwrap_or_default())
    }

    async fn snapshots(&self) -> Result<usize, TestError> {
        let uri = format!("{STACK}/snapshots");
        let known = self.call(Method::GET, &uri, None).await?;
        let known = known.get("snapshots").and_then(Value::as_array);
        Ok(known.map(Vec::len).unwrap_or_default())
    }

    fn notices(&self) -> Result<Vec<NoticeKind>, TestError> {
        let feed = NoticeFeed::load(self.app.state.store.as_ref())?;
        Ok(feed.notices.into_iter().map(|notice| notice.what).collect())
    }
}

#[test]
fn updates_are_found_and_installed() -> TestResult {
    run_async(async {
        let home = with_stack(web("running", None)).await?;
        let list = || home.call(Method::GET, "/api/v1/apps/updates", None);
        assert_eq!(list().await?, Value::Array(Vec::new()));
        let check = format!("{STACK}/update/check");
        for _ in 0..2 {
            let found = home.call(Method::POST, &check, None).await?;
            let service = found.pointer("/images/0/service");
            assert_eq!(service.and_then(Value::as_str), Some("web"));
        }
        // Only told once.
        let told = home.notices()?;
        let update = NoticeKind::AppUpdate {
            vmid: 300,
            name: "web".to_owned(),
        };
        assert_eq!(told.iter().filter(|what| **what == update).count(), 1);
        let listed = list().await?;
        assert_eq!(listed.pointer("/0/vmid"), Some(&Value::from(300)));

        // Only for those who may see it.
        home.app.add_project("other").await?;
        let stranger = home.app.user("eve", "operator", "other").await?;
        let uri = "/api/v1/apps/updates";
        let (_, seen) = home.app.send(Method::GET, uri, &stranger, None).await?;
        assert_eq!(seen, Value::Array(Vec::new()));
        let (status, _) = home.app.post(&check, &stranger).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let updated = home.run(&format!("{STACK}/update"), json_obj([])).await?;
        assert_eq!(text(&updated, "status"), "running");
        assert_eq!(list().await?, Value::Array(Vec::new()));
        assert_eq!(home.snapshots().await?, 0);
        Ok(())
    })
}

#[test]
fn an_update_that_does_not_work_is_taken_back() -> TestResult {
    run_async(async {
        let home = with_stack(web("exited", Some(3))).await?;
        let id = home.app.workload(300)?.id;
        home.write(id, "rootfs", 0, b"content1").await?;
        home.call(Method::POST, &format!("{STACK}/update/check"), None)
            .await?;
        let failed = home.run(&format!("{STACK}/update"), json_obj([])).await;
        let reason = failed.err().map(|err| err.to_string()).unwrap_or_default();
        assert!(reason.contains("taken back"), "{reason}");
        assert!(reason.contains("web has ended with code 3"), "{reason}");

        assert_eq!(home.state_of_web().await?, "running");
        assert_eq!(home.app.workload(300)?.status, WorkloadStatus::Running);
        assert_eq!(&home.read(id, "rootfs", 0).await?, b"content1");
        assert_eq!(home.snapshots().await?, 0);
        let is_undone = |what: &NoticeKind| matches!(what, NoticeKind::UpdateUndone { vmid: 300, reason, .. } if reason.contains("code 3"));
        assert!(home.notices()?.iter().any(is_undone));
        // It is still there for another attempt, without a net if that is what they want.
        let listed = home.call(Method::GET, "/api/v1/apps/updates", None).await?;
        assert_eq!(
            listed.pointer("/0/images/0/service"),
            Some(&Value::from("web"))
        );
        let unsafely = json_obj([("safe", Value::from(false))]);
        home.run(&format!("{STACK}/update"), unsafely).await?;
        assert_eq!(home.state_of_web().await?, "exited");
        Ok(())
    })
}
