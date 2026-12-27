//! A cluster in memory that answers over HTTP. Also used by the tests of other clients.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use whiter_api::{ApiConfig, AppCatalog, AppState, BootstrapAdmin, build_router};
use whiter_client::{ApiRequest, ClientError, ClusterProfile, JitApproval, Method, WhiteRClient};
use whiter_core::StubNetworkBackend;

pub type TestError = Box<dyn std::error::Error + Send + Sync>;
pub type TestResult = Result<(), TestError>;

const PASSWORD: &str = "admin-secret-password";

pub fn run<F: Future<Output = TestResult>>(test: F) -> TestResult {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(test)
}

pub struct Server {
    pub endpoint: String,
    /// Of the administrator, like `client`.
    pub token: String,
    pub client: WhiteRClient,
}

pub fn profile(endpoint: &str) -> ClusterProfile {
    ClusterProfile {
        name: "test".to_owned(),
        endpoints: vec![endpoint.to_owned()],
        tls_sha256_pin: None,
    }
}

impl Server {
    /// Has the projects `web` and `*`, and nothing else.
    pub async fn start(require_jit: bool) -> Result<Self, TestError> {
        let config = ApiConfig {
            cluster_name: "test".to_owned(),
            jwt_secret: "integration-test-jwt-secret-key-0123456789"
                .to_owned()
                .into(),
            jwt_issuer: "test".to_owned(),
            jwt_ttl_secs: 3600,
            require_jit_for_destructive: require_jit,
            allow_self_approve_breakglass: false,
            metrics_bearer_token: None,
            webhook_targets: Vec::new(),
        };
        let admin = BootstrapAdmin {
            username: "admin",
            password: PASSWORD,
            must_change_password: false,
        };
        let mut state = AppState::bootstrap_in_memory(&config, &admin)?;
        state.apps = Some(Arc::new(AppCatalog::open(None)?));
        state.network = Some(Arc::new(StubNetworkBackend::default()));
        state.history = Some(Arc::new(whiter_core::History::in_memory()?));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, build_router(state)).await });

        let client = WhiteRClient::new(&profile(&endpoint))?;
        let login = client.login("admin", PASSWORD, None).await?;
        let server = Self {
            client: client.with_bearer_token(login.access_token.as_str()),
            token: login.access_token.to_string(),
            endpoint,
        };
        let quota = Value::from_iter([
            ("project_id", Value::from("web")),
            ("display_name", Value::from("Web")),
            ("max_vcpus", Value::from(16)),
            ("max_memory_mib", Value::from(32768)),
            ("max_storage_gib", Value::from(500)),
            ("allowed_vlans", Value::from(vec![1, 100])),
        ]);
        let request = ApiRequest::new(Method::POST, &["quotas"]).body(quota);
        server.client.call(&request).await?;
        Ok(server)
    }

    /// Another administrator, who can approve what the first one wants.
    pub async fn colleague(&self) -> Result<WhiteRClient, TestError> {
        let user = Value::from_iter([
            ("username", Value::from("colleague")),
            ("password", Value::from(PASSWORD)),
            ("role", Value::from("admin")),
            ("allowed_projects", Value::from(vec!["*"])),
        ]);
        let request = ApiRequest::new(Method::POST, &["auth", "users"]).body(user);
        self.client.call(&request).await?;
        let client = WhiteRClient::new(&profile(&self.endpoint))?;
        let login = client.login("colleague", PASSWORD, None).await?;
        Ok(client.with_bearer_token(login.access_token.as_str()))
    }
}

/// Approves everything that is asked for from now on, and returns what it was.
pub async fn approve_everything(
    client: WhiteRClient,
    count: usize,
) -> Result<Vec<String>, ClientError> {
    let mut approved = Vec::new();
    while approved.len() < count {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let tickets: Vec<JitApproval> = client.get(&["jit", "requests"]).await?;
        for ticket in tickets {
            if ticket.status == whiter_client::JitApprovalStatus::Pending {
                let id = ticket.id.to_string();
                let path = ["jit", "requests", &id, "approve"];
                client.call(&ApiRequest::new(Method::POST, &path)).await?;
                approved.push(ticket.action);
            }
        }
    }
    Ok(approved)
}
