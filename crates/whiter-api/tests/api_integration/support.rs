//! Shared helpers for the integration tests.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Map, Value};
use tempfile::TempDir;
use tower::ServiceExt;
use uuid::Uuid;
use whiter_api::{
    ApiConfig, AppState, BootstrapAdmin, build_router, seed_default_state, seed_dev_sample_workload,
};
use whiter_audit::RedbAuditSink;
use whiter_backup::PointStore;
use whiter_core::{
    HypervisorBackend, LocalHostOsAdapter, RedbStateStore, StubHypervisorBackend,
    VaultArgon2Params, VaultCipher, Workload,
};

pub type TestError = Box<dyn std::error::Error>;
pub type TestResult = Result<(), TestError>;

pub const ADMIN_PASSWORD: &str = "admin-secret-password";
pub const USER_PASSWORD: &str = "some-user-password";
pub const METRICS_TOKEN: &str = "metrics-scrape-token-0123";

pub fn run_async<F>(fut: F) -> TestResult
where
    F: Future<Output = TestResult>,
{
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(fut)
}

pub fn json_obj<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::Object(Map::from_iter(
        entries.map(|(key, value)| (key.to_owned(), value)),
    ))
}

pub fn test_config(require_jit: bool) -> ApiConfig {
    ApiConfig {
        cluster_name: "whiter-test-01".to_owned(),
        jwt_secret: "integration-test-jwt-secret-key-0123456789"
            .to_owned()
            .into(),
        jwt_issuer: "whiterd-test".to_owned(),
        jwt_ttl_secs: 3600,
        require_jit_for_destructive: require_jit,
        allow_self_approve_breakglass: false,
        metrics_bearer_token: Some(METRICS_TOKEN.to_owned().into()),
        webhook_targets: Vec::new(),
    }
}

pub const ADMIN: BootstrapAdmin<'static> = BootstrapAdmin {
    username: "admin",
    password: ADMIN_PASSWORD,
    must_change_password: false,
};

pub struct TestApp {
    pub state: AppState,
    pub router: Router,
    pub admin: String,
}

impl TestApp {
    /// In-memory API with the running sample VM 100 in project `prod-core`.
    pub async fn start(config: &ApiConfig) -> Result<Self, TestError> {
        Self::with_state(AppState::bootstrap_in_memory(config, &ADMIN)?).await
    }

    pub async fn with_state(state: AppState) -> Result<Self, TestError> {
        seed_dev_sample_workload(state.store.as_ref())?;
        state.reconcile_workloads().await?;
        let router = build_router(state.clone());
        let admin = login_token(&router, "admin", ADMIN_PASSWORD).await?;
        Ok(Self {
            state,
            router,
            admin,
        })
    }

    pub async fn send(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), TestError> {
        send_json(&self.router, method, uri, Some(token), body).await
    }

    /// Does something as the administrator that has to succeed.
    pub async fn call(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let sent = self.send(method, uri, &self.admin, body).await;
        let (status, body) = sent.map_err(|err| err.to_string())?;
        if status.is_success() {
            Ok(body)
        } else {
            Err(format!("{status} {}", text(&body, "error")))
        }
    }

    pub async fn post(&self, uri: &str, token: &str) -> Result<(StatusCode, Value), TestError> {
        self.send(Method::POST, uri, token, None).await
    }

    /// Creates a user limited to `project` and returns their token.
    pub async fn user(
        &self,
        username: &str,
        role: &str,
        project: &str,
    ) -> Result<String, TestError> {
        let (status, body) = self
            .send(
                Method::POST,
                "/api/v1/auth/users",
                &self.admin,
                Some(json_obj([
                    ("username", Value::from(username)),
                    ("password", Value::from(USER_PASSWORD)),
                    ("role", Value::from(role)),
                    ("allowed_projects", Value::from(vec![project])),
                ])),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        login_token(&self.router, username, USER_PASSWORD).await
    }

    pub async fn add_project(&self, project_id: &str) -> TestResult {
        let (status, body) = self
            .send(
                Method::POST,
                "/api/v1/quotas",
                &self.admin,
                Some(json_obj([
                    ("project_id", Value::from(project_id)),
                    ("display_name", Value::from(project_id)),
                    ("max_vcpus", Value::from(4u64)),
                    ("max_memory_mib", Value::from(4096u64)),
                    ("max_storage_gib", Value::from(100u64)),
                    ("allowed_vlans", Value::from(vec![100u64])),
                ])),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(())
    }

    pub fn workload(&self, vmid: u32) -> Result<Workload, TestError> {
        Ok(self
            .state
            .store
            .get_workload(vmid)?
            .ok_or("workload is missing")?)
    }

    /// Audit records as `(action, outcome)`, oldest first.
    pub async fn audit_trail(&self) -> Result<Vec<(String, String)>, TestError> {
        let (status, body) = self
            .send(Method::GET, "/api/v1/audit?limit=1000", &self.admin, None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body.pointer("/verification/valid"),
            Some(&Value::Bool(true))
        );
        let records = body
            .get("records")
            .and_then(Value::as_array)
            .ok_or("missing records")?;
        Ok(records
            .iter()
            .rev()
            .map(|record| (text(record, "action"), text(record, "outcome")))
            .collect())
    }
}

/// String field of a JSON object, or an empty string.
pub fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

pub fn has_event(trail: &[(String, String)], action: &str, outcome: &str) -> bool {
    trail
        .iter()
        .any(|(seen_action, seen_outcome)| seen_action == action && seen_outcome == outcome)
}

pub fn vm_spec(vmid: u32, project_id: &str, name: &str) -> Value {
    json_obj([
        ("vmid", Value::from(vmid)),
        ("project_id", Value::from(project_id)),
        ("name", Value::from(name)),
        ("kind", Value::from("kvm_vm")),
        ("vcpus", Value::from(1u64)),
        (
            "memory",
            json_obj([("value", Value::from(512u64)), ("unit", Value::from("MB"))]),
        ),
    ])
}

pub async fn send_json(
    router: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Result<(StatusCode, Value), TestError> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = match body {
        Some(value) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&value)?))?,
        None => builder.body(Body::empty())?,
    };
    let response = router.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await?;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::from(String::from_utf8_lossy(&bytes).into_owned()))
    };
    Ok((status, value))
}

pub async fn login(
    router: &Router,
    username: &str,
    password: &str,
    totp_code: Option<&str>,
) -> Result<(StatusCode, Value), TestError> {
    send_json(
        router,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json_obj([
            ("username", Value::from(username)),
            ("password", Value::from(password)),
            ("totp_code", Value::from(totp_code)),
        ])),
    )
    .await
}

pub async fn login_token(
    router: &Router,
    username: &str,
    password: &str,
) -> Result<String, TestError> {
    let (status, body) = login(router, username, password, None).await?;
    assert_eq!(status, StatusCode::OK, "login failed: {body}");
    Ok(text(&body, "access_token"))
}

/// A host with an empty simulated hypervisor.
pub struct Host {
    pub app: TestApp,
    pub stub: Arc<StubHypervisorBackend>,
}

pub async fn host(config: &ApiConfig, replicas: Option<&TempDir>) -> Result<Host, TestError> {
    let vault = VaultCipher::with_params("one-passphrase", VaultArgon2Params::fast_for_tests())?;
    let store = Arc::new(RedbStateStore::in_memory(vault)?);
    let host_os = Arc::new(LocalHostOsAdapter::default());
    seed_default_state(store.as_ref(), host_os.as_ref(), Some(&ADMIN))?;
    let stub = Arc::new(StubHypervisorBackend::new());
    let mut state = AppState::new(
        config,
        store,
        Arc::new(RedbAuditSink::in_memory()?),
        Arc::clone(&stub) as Arc<dyn HypervisorBackend>,
        host_os,
    )?;
    if let Some(dir) = replicas {
        let store = PointStore::open(dir.path().join("replicas"), &[9; 32])?;
        state.replicas = Some(Arc::new(store));
    }
    let app = TestApp::with_state(state).await?;
    Ok(Host { app, stub })
}

impl Host {
    pub async fn call(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        self.app.call(method, uri, body).await
    }

    /// Waits for the end of a task.
    pub async fn finish(&self, task: &Value) -> Result<Value, TestError> {
        let uri = format!("/api/v1/tasks/{}", text(task, "id"));
        for _ in 0..600 {
            let task = self.call(Method::GET, &uri, None).await?;
            match text(&task, "state").as_str() {
                "running" => tokio::time::sleep(Duration::from_millis(50)).await,
                "completed" => return Ok(task.get("result").cloned().unwrap_or_default()),
                _ => return Err(text(&task, "error").into()),
            }
        }
        Err("the task does not end".into())
    }

    pub async fn write(&self, id: Uuid, disk: &str, offset: u64, content: &[u8]) -> TestResult {
        Ok(self.stub.disk(id, disk).write(offset, content).await?)
    }

    pub async fn read(&self, id: Uuid, disk: &str, offset: u64) -> Result<[u8; 8], TestError> {
        let mut content = [0; 8];
        self.stub.disk(id, disk).read(offset, &mut content).await?;
        Ok(content)
    }
}
