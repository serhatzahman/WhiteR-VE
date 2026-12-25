//! Shared native client core consumed by `whiter-desktop`, `whiter-cli`, `whiter-mcp`,
//! `whiter-iac`, and `whiter-ffi`.

#![forbid(unsafe_code)]

mod approval;
mod backups;
mod live;
mod pinning;
mod profiles;

use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::net::TcpStream;
use tracing::debug;
use uuid::Uuid;
use whiter_core::Workload;
use zeroize::Zeroizing;

pub use crate::approval::{Consent, Guarded, OpenRequests};
pub use crate::backups::{BackupPoint, BackupRef, StoredBackups};
pub use crate::live::{Console, ConsoleInput, ConsoleOutput, LiveEvent, LiveEvents, ObservedFlow};
pub use crate::pinning::{SeenCertificate, fingerprint, is_pin_mismatch, pinned_tls_config};
pub use crate::profiles::{ConnectionOptions, Profiles, SavedCluster};
pub use reqwest::Method;
pub use whiter_core::{ClusterNode, JitApproval, JitApprovalStatus, UserPublicView, UserRole};

/// How long an address may take to answer before the next one is tried.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const TASK_POLL: Duration = Duration::from_millis(700);

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("network request failed: {0}")]
    Network(#[from] reqwest::Error),
    #[error("the connection has failed: {0}")]
    Connection(String),
    #[error("TLS certificate pin mismatch for endpoint {0}")]
    TlsPinMismatch(String),
    #[error("invalid TLS certificate pin: {0}")]
    InvalidTlsPin(String),
    #[error("failed to configure TLS: {0}")]
    TlsConfig(String),
    #[error("invalid endpoint URL: {0}")]
    InvalidEndpoint(String),
    #[error("no address of cluster '{0}' answers")]
    Unreachable(String),
    #[error("the server refused the request ({status}): {message}")]
    Rejected { status: u16, message: String },
    #[error("the operation has failed: {0}")]
    TaskFailed(String),
    #[error("nobody has approved {what} (request {ticket}): {reason}")]
    NotApproved {
        what: String,
        ticket: Uuid,
        reason: String,
    },
    #[error("unexpected answer of the server: {0}")]
    UnexpectedAnswer(String),
    #[error("{0}")]
    Profile(String),
}

impl ClientError {
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Rejected { status: 404, .. })
    }
}

/// How to reach a cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterProfile {
    pub name: String,
    /// Addresses of the same cluster, most preferred first: usually that in the local network,
    /// then a Tailscale or Headscale name, then an address in a WireGuard network. Several hosts
    /// of a cluster can be listed as well.
    pub endpoints: Vec<String>,
    /// SHA-256 fingerprint of the server certificate as 64 hex digits. If set, only this
    /// certificate is accepted and the public certificate authorities are not consulted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_sha256_pin: Option<String>,
}

/// State of a whole cluster, or of a host that is on its own.
#[derive(Debug, Clone, Deserialize)]
pub struct ClusterOverview {
    pub name: String,
    pub leader: Option<String>,
    /// How many of the hosts that take part in decisions may fail.
    pub tolerated_failures: usize,
    pub nodes: Vec<NodeOverview>,
    /// Workloads that are being moved at the moment.
    pub moving: Vec<u32>,
    /// What needs the attention of people.
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NodeOverview {
    #[serde(flatten)]
    pub node: ClusterNode,
    pub online: bool,
    /// Switched off by the cluster to save energy.
    pub standby: bool,
    pub watts: Option<f32>,
    pub workloads: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Login {
    pub access_token: Zeroizing<String>,
    pub expires_in_secs: u64,
    pub user: UserPublicView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Running,
    Completed,
    Failed,
}

/// A long operation on the server.
#[derive(Debug, Clone, Deserialize)]
pub struct Task {
    pub id: Uuid,
    pub node: String,
    pub action: String,
    pub target: String,
    pub state: TaskState,
    /// Zero while the operation cannot tell.
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub error: Option<String>,
    pub result: Option<Value>,
}

/// A request to the API. Whatever the parts contain, each stays one part of the path.
#[derive(Debug, Clone)]
pub struct ApiRequest {
    pub method: Method,
    pub path: Vec<String>,
    pub query: Vec<(String, String)>,
    pub body: Option<Value>,
    /// Approved request of [`Guarded`].
    pub approval: Option<Uuid>,
}

impl ApiRequest {
    /// `path` begins after `/api/v1`.
    pub fn new<T: AsRef<str>>(method: Method, path: &[T]) -> Self {
        Self {
            method,
            path: path.iter().map(|part| part.as_ref().to_owned()).collect(),
            query: Vec::new(),
            body: None,
            approval: None,
        }
    }

    pub fn get<T: AsRef<str>>(path: &[T]) -> Self {
        Self::new(Method::GET, path)
    }

    #[must_use]
    pub fn query(mut self, name: &str, value: impl Into<String>) -> Self {
        self.query.push((name.to_owned(), value.into()));
        self
    }

    /// Adds the host that has to answer, if there is one to name.
    #[must_use]
    pub fn on(self, node: Option<&str>) -> Self {
        match node {
            Some(node) => self.query("node", node),
            None => self,
        }
    }

    #[must_use]
    pub fn body(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }
}

/// Something a person or a program does over the network of a cluster.
#[derive(Clone)]
pub struct WhiteRClient {
    name: String,
    endpoint: String,
    tls_sha256_pin: Option<String>,
    http: reqwest::Client,
    bearer_token: Option<Zeroizing<String>>,
    via_mcp: bool,
    open_requests: OpenRequests,
}

impl WhiteRClient {
    /// Uses the first address. Fails if it is not an HTTP(S) URL, the pin is malformed, or a pin
    /// is set for an address without TLS, where it could never be checked.
    pub fn new(profile: &ClusterProfile) -> Result<Self, ClientError> {
        let first = profile.endpoints.first().ok_or_else(|| {
            ClientError::InvalidEndpoint(format!("cluster '{}' has no address", profile.name))
        })?;
        Self::with_endpoint(profile, first)
    }

    /// Uses the first address that can be reached now.
    pub async fn connect(profile: &ClusterProfile) -> Result<Self, ClientError> {
        if let [_] = profile.endpoints.as_slice() {
            // The first request explains better why it does not work.
            return Self::new(profile);
        }
        for endpoint in &profile.endpoints {
            let client = Self::with_endpoint(profile, endpoint)?;
            let (host, port) = address_of(endpoint)?;
            let connect = TcpStream::connect((host.as_str(), port));
            match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
                Ok(Ok(_)) => return Ok(client),
                _ => debug!(endpoint, "trying the next address"),
            }
        }
        Err(ClientError::Unreachable(profile.name.clone()))
    }

    fn with_endpoint(profile: &ClusterProfile, endpoint: &str) -> Result<Self, ClientError> {
        let url = parse_endpoint(endpoint)?;
        // The API never redirects, and following one could leave the pinned endpoint.
        let builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT * 3);
        let builder = match &profile.tls_sha256_pin {
            Some(pin) => {
                let tls = pinned_tls_config(pin)?;
                if url.scheme() != "https" {
                    return Err(ClientError::InvalidEndpoint(format!(
                        "{endpoint}: a TLS certificate pin requires https"
                    )));
                }
                builder.use_preconfigured_tls(tls)
            }
            None => builder.use_rustls_tls(),
        };
        Ok(Self {
            name: profile.name.clone(),
            endpoint: endpoint.to_owned(),
            tls_sha256_pin: profile.tls_sha256_pin.clone(),
            http: builder.build()?,
            bearer_token: None,
            via_mcp: false,
            open_requests: OpenRequests::default(),
        })
    }

    #[must_use]
    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(Zeroizing::new(token.into()));
        self
    }

    /// Marks everything in the audit log as done by a language model.
    #[must_use]
    pub fn via_mcp(mut self) -> Self {
        self.via_mcp = true;
        self
    }

    /// Name of the cluster on this side.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub async fn login(
        &self,
        username: &str,
        password: &str,
        totp_code: Option<&str>,
    ) -> Result<Login, ClientError> {
        #[derive(Serialize)]
        struct Credentials<'a> {
            username: &'a str,
            password: &'a str,
            totp_code: Option<&'a str>,
        }
        let url = self.url(&ApiRequest::get(&["auth", "login"]))?;
        let request = self.http.post(url).json(&Credentials {
            username,
            password,
            totp_code,
        });
        Ok(self.send(request).await?.json().await?)
    }

    pub async fn list_workloads(&self) -> Result<Vec<Workload>, ClientError> {
        self.get(&["workloads"]).await
    }

    pub async fn workload(&self, vmid: u32) -> Result<Workload, ClientError> {
        self.get(&["workloads", &vmid.to_string()]).await
    }

    pub async fn list_nodes(&self) -> Result<Vec<ClusterNode>, ClientError> {
        self.get(&["nodes"]).await
    }

    /// Only administrators can see it.
    pub async fn cluster(&self) -> Result<ClusterOverview, ClientError> {
        self.get(&["cluster"]).await
    }

    /// Lets the cluster empty a host, or use it again.
    pub async fn set_maintenance(&self, node: &str, enabled: bool) -> Result<(), ClientError> {
        let path = ["cluster", "nodes", node, "maintenance"];
        let body = Value::from_iter([("enabled", enabled)]);
        self.call(&ApiRequest::new(Method::PUT, &path).body(body))
            .await?;
        Ok(())
    }

    /// Reads something whose form is known.
    pub async fn get<T: DeserializeOwned>(&self, path: &[&str]) -> Result<T, ClientError> {
        let answer = self.call(&ApiRequest::get(path)).await?;
        serde_json::from_value(answer).map_err(|err| ClientError::UnexpectedAnswer(err.to_string()))
    }

    fn url(&self, request: &ApiRequest) -> Result<reqwest::Url, ClientError> {
        let mut url = parse_endpoint(&self.endpoint)?;
        url.path_segments_mut()
            .map_err(|()| ClientError::InvalidEndpoint(self.endpoint.clone()))?
            .pop_if_empty()
            .extend(["api", "v1"])
            .extend(&request.path);
        if !request.query.is_empty() {
            url.query_pairs_mut().extend_pairs(&request.query);
        }
        Ok(url)
    }

    fn prepare(&self, request: &ApiRequest) -> Result<reqwest::RequestBuilder, ClientError> {
        let mut builder = self
            .http
            .request(request.method.clone(), self.url(request)?);
        if let Some(approval) = request.approval {
            builder = builder.header("x-whiter-jit-approval", approval.to_string());
        }
        Ok(match &request.body {
            Some(body) => builder.json(body),
            None => builder,
        })
    }

    /// Sends a request and returns the answer, which is a [`Task`] if it takes longer.
    pub async fn call(&self, request: &ApiRequest) -> Result<Value, ClientError> {
        read_json(self.send(self.prepare(request)?).await?).await
    }

    /// For answers that are files.
    pub async fn download(&self, request: &ApiRequest) -> Result<reqwest::Response, ClientError> {
        self.send(self.prepare(request)?).await
    }

    /// Sends a file, such as an image for the library.
    pub async fn upload(
        &self,
        request: &ApiRequest,
        content: reqwest::Body,
    ) -> Result<Value, ClientError> {
        read_json(self.send(self.prepare(request)?.body(content)).await?).await
    }

    /// Returns the result of an operation right away if `answer` is one, or waits for it if it is
    /// a task. `notify` is told about the progress.
    pub async fn finish(
        &self,
        answer: Value,
        mut notify: impl FnMut(&Task),
    ) -> Result<Value, ClientError> {
        let Some(mut task) = as_task(&answer) else {
            return Ok(answer);
        };
        let uri = ["tasks", &task.id.to_string()].map(str::to_owned);
        let request = ApiRequest::get(&uri).on(Some(&task.node));
        loop {
            notify(&task);
            match task.state {
                TaskState::Running => {}
                TaskState::Completed => return Ok(task.result.unwrap_or_default()),
                TaskState::Failed => {
                    let reason = task.error.unwrap_or_else(|| "no reason given".to_owned());
                    return Err(ClientError::TaskFailed(reason));
                }
            }
            tokio::time::sleep(TASK_POLL).await;
            let answer = self.call(&request).await?;
            task = as_task(&answer).ok_or_else(|| {
                ClientError::UnexpectedAnswer("the task has changed its form".to_owned())
            })?;
        }
    }

    async fn send(
        &self,
        mut request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, ClientError> {
        if let Some(token) = &self.bearer_token {
            request = request.bearer_auth(token.as_str());
        }
        if self.via_mcp {
            request = request.header("x-whiter-via-mcp", "true");
        }
        let response = request.send().await.map_err(|err| {
            if is_pin_mismatch(&err) {
                ClientError::TlsPinMismatch(self.endpoint.clone())
            } else {
                ClientError::Network(err)
            }
        })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let text = response.text().await.unwrap_or_default();
        Err(rejection(status, &text))
    }
}

/// The framework itself answers in plain text, for example to a wrong field.
fn rejection(status: reqwest::StatusCode, text: &str) -> ClientError {
    let message = match serde_json::from_str::<ErrorBody>(text) {
        Ok(body) => body.error,
        Err(_) if text.trim().is_empty() => {
            status.canonical_reason().unwrap_or("no reason").to_owned()
        }
        Err(_) => text.chars().take(500).collect(),
    };
    ClientError::Rejected {
        status: status.as_u16(),
        message,
    }
}

async fn read_json(response: reqwest::Response) -> Result<Value, ClientError> {
    let content = response.bytes().await?;
    if content.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&content).map_err(|err| ClientError::UnexpectedAnswer(err.to_string()))
}

/// Tells tasks from other answers.
pub fn as_task(answer: &Value) -> Option<Task> {
    serde_json::from_value(answer.clone()).ok()
}

fn parse_endpoint(endpoint: &str) -> Result<reqwest::Url, ClientError> {
    let url = reqwest::Url::parse(endpoint)
        .map_err(|err| ClientError::InvalidEndpoint(format!("{endpoint}: {err}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ClientError::InvalidEndpoint(format!(
            "{endpoint}: scheme must be http or https"
        )));
    }
    Ok(url)
}

/// Host and port of an address.
fn address_of(endpoint: &str) -> Result<(String, u16), ClientError> {
    let url = parse_endpoint(endpoint)?;
    let host = url
        .host_str()
        .map(|host| host.trim_matches(['[', ']']).to_owned());
    host.zip(url.port_or_known_default())
        .ok_or_else(|| ClientError::InvalidEndpoint(endpoint.to_owned()))
}

#[derive(Deserialize)]
struct ErrorBody {
    error: String,
}
