//! What a cluster reports without being asked, and consoles of workloads. Both are WebSockets
//! with the same certificate check as all other requests.

use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::ServerName;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use whiter_core::{
    AlertEvent, BoxedStream, ClusterNode, FlowEvent, Notice, Workload, WorkloadStatus,
    WorkloadUsage,
};

use crate::pinning::{is_pin_mismatch, public_tls_config};
use crate::{ApiRequest, ClientError, Guarded, Method, WhiteRClient, address_of, connect_tcp};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// The server sends a snapshot every few seconds, so a connection without anything is dead.
const SILENCE: Duration = Duration::from_secs(90);
const CONSOLE_BUFFER: usize = 256 * 1024;
/// Limit of the server for one message.
const MAX_CONSOLE_MESSAGE: usize = 32 * 1024;

type Socket = WebSocketStream<BoxedStream>;

/// Something that has just happened, or how things are at the moment.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveEvent {
    ClusterSnapshot {
        cluster: String,
        nodes: Vec<ClusterNode>,
        workloads_total: usize,
        workloads_running: usize,
        #[serde(default)]
        usage: Vec<WorkloadUsage>,
    },
    WorkloadCreated {
        workload: Box<Workload>,
    },
    WorkloadStateChanged {
        vmid: u32,
        status: WorkloadStatus,
    },
    WorkloadDeleted {
        vmid: u32,
    },
    AlertTriggered {
        event: AlertEvent,
    },
    FlowObserved {
        flow: ObservedFlow,
    },
    AuditAppended {
        sequence: u64,
        actor: String,
        action: String,
        target: String,
        outcome: String,
    },
    /// People should hear about this.
    NoticeAdded {
        notice: Box<Notice>,
    },
    /// Of a newer server.
    #[serde(other)]
    Unknown,
}

/// Decision of a firewall.
#[derive(Debug, Clone, Deserialize)]
pub struct ObservedFlow {
    pub project_id: String,
    #[serde(flatten)]
    pub event: FlowEvent,
}

/// Everything that happens, in the order in which it does.
pub struct LiveEvents(Socket);

impl LiveEvents {
    /// `None` once the server has ended the connection, for example because the login has expired.
    pub async fn next(&mut self) -> Result<Option<LiveEvent>, ClientError> {
        loop {
            let message = tokio::time::timeout(SILENCE, self.0.next()).await;
            let message = message.map_err(|_| broken("the server has gone silent"))?;
            match message {
                Some(Ok(Message::Text(text))) => {
                    let event = serde_json::from_str(&text);
                    return event.map(Some).map_err(|err| {
                        ClientError::UnexpectedAnswer(format!("cannot understand an event: {err}"))
                    });
                }
                None | Some(Ok(Message::Close(_))) => return Ok(None),
                Some(Ok(_)) => {}
                Some(Err(err)) if is_end(&err) => return Ok(None),
                Some(Err(err)) => return Err(broken(err)),
            }
        }
    }
}

/// Connection to a shell, a serial console, or a screen.
pub struct Console {
    pub input: ConsoleInput,
    pub output: ConsoleOutput,
}

pub struct ConsoleInput(SplitSink<Socket, Message>);

pub struct ConsoleOutput(SplitStream<Socket>);

impl ConsoleInput {
    pub async fn send(&mut self, data: &[u8]) -> Result<(), ClientError> {
        for part in data.chunks(MAX_CONSOLE_MESSAGE) {
            let message = Message::binary(part.to_vec());
            self.0.send(message).await.map_err(broken)?;
        }
        Ok(())
    }

    /// Has no effect on a serial console.
    pub async fn resize(&mut self, cols: u16, rows: u16) -> Result<(), ClientError> {
        let size = Value::from_iter([("cols", cols), ("rows", rows)]).to_string();
        self.0.send(Message::text(size)).await.map_err(broken)
    }

    pub async fn close(&mut self) {
        let _ = self.0.close().await;
    }
}

impl ConsoleOutput {
    /// `None` at the end of the shell, or once the access was revoked.
    pub async fn next(&mut self) -> Result<Option<Vec<u8>>, ClientError> {
        loop {
            match self.0.next().await {
                Some(Ok(Message::Binary(data))) => return Ok(Some(data.into())),
                None | Some(Ok(Message::Close(_))) => return Ok(None),
                Some(Ok(_)) => {}
                Some(Err(err)) if is_end(&err) => return Ok(None),
                Some(Err(err)) => return Err(broken(err)),
            }
        }
    }
}

impl Console {
    /// For protocols that do not care how their bytes are cut.
    pub fn into_stream(self) -> BoxedStream {
        let (near, far) = tokio::io::duplex(CONSOLE_BUFFER);
        let Self {
            mut input,
            mut output,
        } = self;
        let (mut from_near, mut to_near) = tokio::io::split(far);
        tokio::spawn(async move {
            let shown = async {
                while let Ok(Some(data)) = output.next().await {
                    if to_near.write_all(&data).await.is_err() {
                        break;
                    }
                }
            };
            let typed = async {
                let mut buffer = vec![0; MAX_CONSOLE_MESSAGE];
                while let Ok(count @ 1..) = from_near.read(&mut buffer).await {
                    let data = buffer.get(..count).unwrap_or_default();
                    if input.send(data).await.is_err() {
                        break;
                    }
                }
            };
            tokio::select! {
                () = shown => {}
                () = typed => {}
            }
            input.close().await;
        });
        Box::pin(near)
    }
}

fn broken(err: impl std::fmt::Display) -> ClientError {
    ClientError::Connection(err.to_string())
}

/// Whether it is only the usual way in which connections end.
fn is_end(err: &WsError) -> bool {
    matches!(
        err,
        WsError::ConnectionClosed
            | WsError::AlreadyClosed
            | WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake)
    )
}

impl Guarded {
    /// A shell in a container, or the serial console of a VM. The answer is for
    /// [`WhiteRClient::open_terminal`].
    pub fn terminal(workload: &Workload, service: Option<&str>, cols: u16, rows: u16) -> Self {
        let path = ["workloads", &workload.vmid.to_string(), "terminal"];
        let size = [("cols", cols), ("rows", rows)].map(|(name, size)| (name, Value::from(size)));
        let service = service.map(|service| ("service", Value::from(service)));
        let body = Value::from_iter(size.into_iter().chain(service));
        let request = ApiRequest::new(Method::POST, &path).body(body);
        Self::on_workload(workload, "exec", request)
    }

    /// The screen of a VM with its keyboard and mouse. The answer is for
    /// [`WhiteRClient::open_display`].
    pub fn display(workload: &Workload) -> Self {
        let path = ["workloads", &workload.vmid.to_string(), "display"];
        let request = ApiRequest::new(Method::POST, &path);
        Self::on_workload(workload, "exec", request)
    }
}

impl WhiteRClient {
    /// Begins with a snapshot. `flows` adds every decision of the firewalls.
    pub async fn watch(&self, flows: bool) -> Result<LiveEvents, ClientError> {
        let request = ApiRequest::get(&["ws"]).query("flows", flows.to_string());
        Ok(LiveEvents(self.open_socket(&request).await?))
    }

    /// `permission` is the answer to [`Guarded::terminal`]. It can be used once, within seconds.
    pub async fn open_terminal(&self, permission: &Value) -> Result<Console, ClientError> {
        self.open_console("terminal", permission).await
    }

    /// `permission` is the answer to [`Guarded::display`]. What follows is the remote framebuffer
    /// protocol.
    pub async fn open_display(&self, permission: &Value) -> Result<Console, ClientError> {
        self.open_console("display", permission).await
    }

    async fn open_console(&self, kind: &str, permission: &Value) -> Result<Console, ClientError> {
        let ticket = permission.get("ticket").and_then(Value::as_str);
        let ticket =
            ticket.ok_or_else(|| ClientError::UnexpectedAnswer("no ticket in it".to_owned()))?;
        let request = ApiRequest::get(&[kind]).query("ticket", ticket);
        let (input, output) = self.open_socket(&request).await?.split();
        Ok(Console {
            input: ConsoleInput(input),
            output: ConsoleOutput(output),
        })
    }

    async fn open_socket(&self, request: &ApiRequest) -> Result<Socket, ClientError> {
        let opening = tokio::time::timeout(HANDSHAKE_TIMEOUT, self.handshake(request));
        opening
            .await
            .map_err(|_| broken("the server does not answer"))?
    }

    async fn handshake(&self, request: &ApiRequest) -> Result<Socket, ClientError> {
        let url = self.url(request)?;
        let (host, port) = address_of(&self.endpoint)?;
        let stream = connect_tcp(self.tunnel(), &host, port)
            .await
            .map_err(broken)?;
        // Keys and mouse movements must not wait for each other.
        let _ = stream.set_nodelay(true);
        let is_secure = url.scheme() == "https";
        let stream: BoxedStream = if is_secure {
            let config = match &self.tls_sha256_pin {
                Some(pin) => crate::pinned_tls_config(pin)?,
                None => public_tls_config()?,
            };
            let name = ServerName::try_from(host)
                .map_err(|err| ClientError::InvalidEndpoint(err.to_string()))?;
            let stream = TlsConnector::from(Arc::new(config))
                .connect(name, stream)
                .await;
            Box::pin(stream.map_err(|err| {
                if is_pin_mismatch(&err) {
                    ClientError::TlsPinMismatch(self.endpoint.clone())
                } else {
                    broken(err)
                }
            })?)
        } else {
            Box::pin(stream)
        };

        let address = url.as_str().replacen("http", "ws", 1);
        let mut handshake = address.into_client_request().map_err(broken)?;
        // A ticket already says who it is for.
        if let Some(token) = self
            .bearer_token
            .as_ref()
            .filter(|_| !request.query.iter().any(|(name, _)| name == "ticket"))
        {
            let mut value = HeaderValue::try_from(format!("Bearer {}", token.as_str()))
                .map_err(|_| ClientError::Profile("the token is malformed".to_owned()))?;
            value.set_sensitive(true);
            handshake.headers_mut().insert("authorization", value);
        }
        match tokio_tungstenite::client_async(handshake, stream).await {
            Ok((socket, _)) => Ok(socket),
            Err(WsError::Http(answer)) => {
                let status = answer.status();
                let body = answer.body().as_deref().unwrap_or_default();
                Err(crate::rejection(status, &String::from_utf8_lossy(body)))
            }
            Err(err) => Err(broken(err)),
        }
    }
}
