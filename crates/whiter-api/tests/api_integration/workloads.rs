//! Lifecycle races, isolation, input validation, rollback, and the audit intent rule.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use serde_json::Value;
use uuid::Uuid;
use whiter_api::AppState;
use whiter_audit::{
    AuditDraft, AuditError, AuditRecord, AuditSink, AuditVerificationReport, RedbAuditSink,
};
use whiter_core::{
    CoreError, CoreResult, HypervisorBackend, HypervisorCapabilities, StopMode,
    StubHypervisorBackend, Workload, WorkloadStatus,
};

use crate::support::{
    ADMIN, TestApp, TestResult, has_event, json_obj, run_async, send_json, test_config, text,
    vm_spec,
};

#[test]
fn deleted_workload_does_not_come_back_when_racing_with_start() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        for round in 0..10u32 {
            let vmid = 200 + round;
            let (status, body) = app
                .send(
                    Method::POST,
                    "/api/v1/workloads",
                    &app.admin,
                    Some(vm_spec(vmid, "prod-core", "racer")),
                )
                .await?;
            assert_eq!(status, StatusCode::CREATED, "{body}");

            let mut requests = tokio::task::JoinSet::new();
            for index in 0..8 {
                let (router, token) = (app.router.clone(), app.admin.clone());
                let (method, uri) = if index == 3 {
                    (Method::DELETE, format!("/api/v1/workloads/{vmid}"))
                } else {
                    (Method::POST, format!("/api/v1/workloads/{vmid}/start"))
                };
                requests.spawn(async move {
                    send_json(&router, method.clone(), &uri, Some(&token), None)
                        .await
                        .map(|(status, _)| (method, status))
                        .map_err(|err| err.to_string())
                });
            }
            for result in requests.join_all().await {
                let (method, status) = result?;
                if method == Method::DELETE {
                    assert_eq!(status, StatusCode::OK);
                }
            }
            assert!(app.state.store.get_workload(vmid)?.is_none());
            assert_eq!(app.state.hypervisor.runtime_state(vmid).await?, None);
        }
        Ok(())
    })
}

#[test]
fn isolated_workload_must_be_unisolated_before_start() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        for (operation, expected, state_after) in [
            ("unisolate", StatusCode::CONFLICT, "running"),
            ("isolate", StatusCode::OK, "isolated"),
            ("start", StatusCode::CONFLICT, "isolated"),
            ("unisolate", StatusCode::OK, "stopped"),
            ("start", StatusCode::OK, "running"),
        ] {
            let (status, _) = app
                .post(&format!("/api/v1/workloads/100/{operation}"), &app.admin)
                .await?;
            assert_eq!(status, expected, "{operation}");
            let (_, workload) = app
                .send(Method::GET, "/api/v1/workloads/100", &app.admin, None)
                .await?;
            assert_eq!(text(&workload, "status"), state_after, "{operation}");
        }
        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "workload.start", "failed"));
        assert!(has_event(&trail, "workload.unisolate", "succeeded"));

        // Workloads that are not stopped, isolated ones included, can still be deleted.
        app.post("/api/v1/workloads/100/isolate", &app.admin)
            .await?;
        let (status, _) = app
            .send(Method::DELETE, "/api/v1/workloads/100", &app.admin, None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(app.state.hypervisor.runtime_state(100).await?, None);
        Ok(())
    })
}

#[test]
fn qemu_option_injection_is_rejected() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        for (vmid, project, name) in [
            (300, "prod-core", "x,debug-threads=on\n"),
            (300, "prod-core,x=y", "valid"),
            (0, "prod-core", "valid"),
        ] {
            let (status, _) = app
                .send(
                    Method::POST,
                    "/api/v1/workloads",
                    &app.admin,
                    Some(vm_spec(vmid, project, name)),
                )
                .await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{name:?}");
        }
        assert_eq!(app.state.store.list_workloads()?.len(), 1);
        assert!(!has_event(
            &app.audit_trail().await?,
            "workload.create",
            "intent"
        ));
        Ok(())
    })
}

/// Stub backend whose `define` and `start` can be made to fail.
#[derive(Default)]
struct FlakyHypervisor {
    inner: StubHypervisorBackend,
    fail_define: AtomicBool,
    fail_start: AtomicBool,
}

fn fail_if(flag: &AtomicBool) -> CoreResult<()> {
    if flag.load(Ordering::SeqCst) {
        return Err(CoreError::Hypervisor("secret-backend-detail".to_owned()));
    }
    Ok(())
}

#[async_trait]
impl HypervisorBackend for FlakyHypervisor {
    fn backend_name(&self) -> &'static str {
        "flaky"
    }

    fn capabilities(&self) -> HypervisorCapabilities {
        self.inner.capabilities()
    }

    async fn define_workload(&self, spec: &Workload) -> CoreResult<()> {
        fail_if(&self.fail_define)?;
        self.inner.define_workload(spec).await
    }

    async fn start_workload(&self, vmid: u32, id: Uuid) -> CoreResult<()> {
        fail_if(&self.fail_start)?;
        self.inner.start_workload(vmid, id).await
    }

    async fn stop_workload(
        &self,
        vmid: u32,
        id: Uuid,
        mode: StopMode,
        timeout_secs: u64,
    ) -> CoreResult<()> {
        self.inner.stop_workload(vmid, id, mode, timeout_secs).await
    }

    async fn delete_workload(&self, vmid: u32, id: Uuid) -> CoreResult<()> {
        self.inner.delete_workload(vmid, id).await
    }

    async fn isolate_workload(&self, vmid: u32, id: Uuid) -> CoreResult<()> {
        self.inner.isolate_workload(vmid, id).await
    }

    async fn unisolate_workload(&self, vmid: u32, id: Uuid) -> CoreResult<()> {
        self.inner.unisolate_workload(vmid, id).await
    }

    async fn runtime_state(&self, vmid: u32) -> CoreResult<Option<WorkloadStatus>> {
        self.inner.runtime_state(vmid).await
    }

    async fn list_running(&self) -> CoreResult<Vec<u32>> {
        self.inner.list_running().await
    }
}

#[test]
fn failed_create_is_rolled_back_and_hides_internal_details() -> TestResult {
    run_async(async {
        let hypervisor = Arc::new(FlakyHypervisor::default());
        let mut state = AppState::bootstrap_in_memory(&test_config(false), &ADMIN)?;
        state.hypervisor = hypervisor.clone();
        let app = TestApp::with_state(state).await?;
        let mut spec = vm_spec(300, "prod-core", "app-01");
        if let Some(fields) = spec.as_object_mut() {
            fields.insert("auto_start".to_owned(), Value::Bool(true));
        }
        let create = async || {
            app.send(
                Method::POST,
                "/api/v1/workloads",
                &app.admin,
                Some(spec.clone()),
            )
            .await
        };

        for flag in [&hypervisor.fail_define, &hypervisor.fail_start] {
            flag.store(true, Ordering::SeqCst);
            let (status, body) = create().await?;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert!(!body.to_string().contains("secret-backend-detail"));
            Uuid::parse_str(&text(&body, "request_id"))?;
            assert!(app.state.store.get_workload(300)?.is_none());
            assert_eq!(app.state.hypervisor.runtime_state(300).await?, None);
            flag.store(false, Ordering::SeqCst);
        }
        assert!(has_event(
            &app.audit_trail().await?,
            "workload.create",
            "failed"
        ));

        let (status, created) = create().await?;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(text(&created, "status"), "running");
        assert_eq!(app.workload(300)?.status, WorkloadStatus::Running);

        // A failed start leaves the stored state untouched and can be retried.
        app.post("/api/v1/workloads/300/stop", &app.admin).await?;
        hypervisor.fail_start.store(true, Ordering::SeqCst);
        let (status, _) = app.post("/api/v1/workloads/300/start", &app.admin).await?;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(app.workload(300)?.status, WorkloadStatus::Stopped);
        hypervisor.fail_start.store(false, Ordering::SeqCst);
        let (status, _) = app.post("/api/v1/workloads/300/start", &app.admin).await?;
        assert_eq!(status, StatusCode::OK);
        Ok(())
    })
}

/// Audit log that stops accepting records on demand.
struct FullAuditLog {
    inner: RedbAuditSink,
    full: AtomicBool,
}

impl AuditSink for FullAuditLog {
    fn append(&self, record: AuditRecord) -> Result<(), AuditError> {
        self.inner.append(record)
    }

    fn record_event(&self, draft: AuditDraft) -> Result<AuditRecord, AuditError> {
        if self.full.load(Ordering::SeqCst) {
            return Err(AuditError::Storage("disk full".to_owned()));
        }
        self.inner.record_event(draft)
    }

    fn list_records(
        &self,
        limit: Option<usize>,
        before_seq: Option<u64>,
    ) -> Result<Vec<AuditRecord>, AuditError> {
        self.inner.list_records(limit, before_seq)
    }

    fn count(&self) -> Result<u64, AuditError> {
        self.inner.count()
    }

    fn verify_chain(&self) -> Result<AuditVerificationReport, AuditError> {
        self.inner.verify_chain()
    }

    fn verifying_key_hex(&self) -> String {
        self.inner.verifying_key_hex()
    }
}

#[test]
fn nothing_changes_when_the_intent_cannot_be_recorded() -> TestResult {
    run_async(async {
        let audit = Arc::new(FullAuditLog {
            inner: RedbAuditSink::in_memory()?,
            full: AtomicBool::new(false),
        });
        let mut state = AppState::bootstrap_in_memory(&test_config(false), &ADMIN)?;
        state.audit = audit.clone();
        let app = TestApp::with_state(state).await?;

        audit.full.store(true, Ordering::SeqCst);
        for (method, uri, body) in [
            (
                Method::POST,
                "/api/v1/workloads",
                Some(vm_spec(300, "prod-core", "app-01")),
            ),
            (Method::DELETE, "/api/v1/workloads/100", None),
            (Method::POST, "/api/v1/workloads/100/stop", None),
            (
                Method::POST,
                "/api/v1/vault",
                Some(json_obj([
                    ("project_id", Value::from("prod-core")),
                    ("name", Value::from("key")),
                    ("kind", Value::from("ssh_key")),
                    ("secret_value", Value::from("value")),
                ])),
            ),
        ] {
            let (status, _) = app.send(method, uri, &app.admin, body).await?;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{uri}");
        }
        assert_eq!(app.state.store.list_workloads()?.len(), 1);
        assert_eq!(app.workload(100)?.status, WorkloadStatus::Running);
        assert!(app.state.store.list_secrets(None)?.is_empty());
        Ok(())
    })
}

#[test]
fn tags_and_notes_are_kept_with_the_workload() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let uri = "/api/v1/workloads/100/labels";
        let labels = |tags: &[&str], notes: &str| {
            let tags: Vec<Value> = tags.iter().map(|tag| Value::from(*tag)).collect();
            Some(json_obj([
                ("tags", Value::from(tags)),
                ("notes", Value::from(notes)),
            ]))
        };
        let body = labels(&["iş ", "ev", "ev"], "Backs up\r\nthe photos");
        let changed = app.call(Method::PUT, uri, body).await?;
        assert_eq!(
            changed.get("labels"),
            Some(&json_obj([
                ("tags", Value::from(vec!["ev", "iş"])),
                ("notes", Value::from("Backs up\nthe photos")),
            ]))
        );
        assert_eq!(app.workload(100)?.labels.tags.len(), 2);
        let refused = app.call(Method::PUT, uri, labels(&["a,b"], "")).await;
        assert!(refused.is_err());

        // They do not change what is isolated.
        app.post("/api/v1/workloads/100/isolate", &app.admin)
            .await?;
        app.call(Method::PUT, uri, labels(&[], "")).await?;
        assert!(app.workload(100)?.labels.is_empty());

        app.add_project("other").await?;
        for (name, role, project, expected) in [
            ("eve", "operator", "other", StatusCode::NOT_FOUND),
            ("rita", "read_only", "prod-core", StatusCode::FORBIDDEN),
        ] {
            let token = app.user(name, role, project).await?;
            let body = labels(&["x"], "");
            let (status, _) = app.send(Method::PUT, uri, &token, body).await?;
            assert_eq!(status, expected);
        }
        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "workload.labels", "succeeded"));
        Ok(())
    })
}
