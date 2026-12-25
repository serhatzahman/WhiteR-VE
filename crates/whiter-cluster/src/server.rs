//! The port hosts use among themselves.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use openraft::storage::Snapshot;
use prost::Message;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;
use tracing::{debug, warn};
use whiter_core::{CoreError, CoreResult, Record, Records};

use crate::identity::{fingerprint, storage_error};
use crate::raft::Inner;
use crate::rpc::{self, SnapshotHeader, SnapshotMessage, decode, encode};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONNECTIONS: usize = 1024;

/// A certificate that is not accepted any more, because its host was removed.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Revoked {
    pub(crate) certificate: String,
    pub(crate) name: String,
}

impl Record for Revoked {
    const KIND: &'static str = "revoked_member";

    fn key(&self) -> String {
        self.certificate.clone()
    }
}

/// Host that sent a request, proven by its certificate. Found in the extensions of requests that
/// the router given to [`crate::Cluster::serve_requests`] gets from this port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub name: String,
    pub address: SocketAddr,
}

pub(crate) fn serve(
    inner: Arc<Inner>,
    listener: std::net::TcpListener,
) -> CoreResult<impl Future<Output = ()> + Send> {
    let config = inner.identity.server_config()?;
    listener
        .set_nonblocking(true)
        .map_err(|err| storage_error("failed to set up the cluster port", err))?;
    let acceptor = TlsAcceptor::from(Arc::new(config));
    Ok(async move {
        let listener = match TcpListener::from_std(listener) {
            Ok(listener) => listener,
            Err(err) => {
                warn!(error = %err, "failed to listen for other hosts");
                return;
            }
        };
        let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        while let Ok(permit) = Arc::clone(&permits).acquire_owned().await {
            let (stream, address) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(err) => {
                    warn!(error = %err, "failed to accept a connection of another host");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            let (inner, acceptor) = (Arc::clone(&inner), acceptor.clone());
            tokio::spawn(async move {
                let _permit = permit;
                if let Err(err) = connection(inner, acceptor, stream, address).await {
                    debug!(%address, error = err, "a connection of another host ended");
                }
            });
        }
    })
}

async fn connection(
    inner: Arc<Inner>,
    acceptor: TlsAcceptor,
    stream: TcpStream,
    address: SocketAddr,
) -> Result<(), String> {
    let _ = stream.set_nodelay(true);
    let stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream))
        .await
        .map_err(|_| "the handshake timed out".to_owned())?
        .map_err(|err| err.to_string())?;
    let certificate = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
        .map(|certificate| fingerprint(certificate));
    let service = service_fn(move |request: Request<Incoming>| {
        let (inner, certificate) = (Arc::clone(&inner), certificate.clone());
        async move {
            let request = request.map(Body::new);
            Ok::<_, Infallible>(answer(inner, certificate, address, request).await)
        }
    });
    auto::Builder::new(TokioExecutor::new())
        .serve_connection_with_upgrades(TokioIo::new(stream), service)
        .await
        .map_err(|err| err.to_string())
}

async fn answer(
    inner: Arc<Inner>,
    certificate: Option<String>,
    address: SocketAddr,
    request: Request<Body>,
) -> Response {
    let prefix = format!("/{}/", rpc::SERVICE);
    if let Some(method) = request.uri().path().strip_prefix(&prefix) {
        let method = method.to_owned();
        return answer_rpc(inner, certificate, &method, request).await;
    }
    forward_request(&inner, certificate, address, request).await
}

/// Name of a current member with this certificate.
fn member_name(inner: &Inner, certificate: Option<&String>) -> Option<String> {
    let members = inner.members();
    let member = members
        .into_iter()
        .find(|(_, member)| Some(&member.certificate) == certificate);
    member.map(|(_, member)| member.name)
}

/// Hands a request to the rest of the daemon, whose work must not slow down the agreement.
async fn forward_request(
    inner: &Inner,
    certificate: Option<String>,
    address: SocketAddr,
    mut request: Request<Body>,
) -> Response {
    let Some(name) = member_name(inner, certificate.as_ref()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some((router, handle)) = inner.router.get() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    request.extensions_mut().insert(Peer { name, address });
    let answer = handle.spawn(router.clone().oneshot(request)).await;
    match answer {
        Ok(Ok(response)) => response,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn is_revoked(inner: &Inner, certificate: &str) -> bool {
    match inner.store.record::<Revoked>(certificate) {
        Ok(revoked) => revoked.is_some(),
        Err(err) => {
            warn!(error = %err, "failed to check a certificate");
            true
        }
    }
}

async fn answer_rpc(
    inner: Arc<Inner>,
    certificate: Option<String>,
    method: &str,
    request: Request<Body>,
) -> Response {
    let cluster_id = inner.identity.settings.cluster_id;
    let is_open = matches!(method, rpc::INSPECT | rpc::JOIN);
    // Agreement itself has to work with members this host does not know about yet, because that is
    // how it learns about them. Their certificate proves that they were admitted.
    let is_agreement = matches!(method, rpc::APPEND | rpc::VOTE | rpc::SNAPSHOT);
    let is_allowed = match &certificate {
        _ if is_open => true,
        None => false,
        Some(certificate) if is_agreement => !is_revoked(&inner, certificate),
        certificate => member_name(&inner, certificate.as_ref()).is_some(),
    };
    let method = method.to_owned();
    let answer = move |payload: Vec<u8>| {
        let (inner, method) = (Arc::clone(&inner), method.clone());
        async move {
            if !is_allowed {
                return Err(CoreError::Forbidden(
                    "this host is not a member of the cluster".to_owned(),
                ));
            }
            dispatch(&inner, &method, &payload).await
        }
    };
    rpc::respond(request, (!is_open).then_some(cluster_id), answer).await
}

fn raft_failed(err: impl std::fmt::Display) -> CoreError {
    CoreError::Unavailable(err.to_string())
}

async fn dispatch(inner: &Arc<Inner>, method: &str, payload: &[u8]) -> CoreResult<Vec<u8>> {
    match method {
        rpc::APPEND => {
            let answer = inner.raft.append_entries(decode(payload)?).await;
            encode(&answer.map_err(raft_failed)?)
        }
        rpc::VOTE => {
            let answer = inner.raft.vote(decode(payload)?).await;
            encode(&answer.map_err(raft_failed)?)
        }
        rpc::SNAPSHOT => {
            let message = SnapshotMessage::decode(payload)
                .map_err(|_| CoreError::Validation("the snapshot is damaged".to_owned()))?;
            let header: SnapshotHeader = decode(&message.header)?;
            let snapshot = Snapshot {
                meta: header.meta,
                snapshot: Box::new(std::io::Cursor::new(message.content)),
            };
            let answer = inner
                .raft
                .install_full_snapshot(header.vote, snapshot)
                .await;
            encode(&answer.map_err(raft_failed)?)
        }
        rpc::PROPOSE => encode(&inner.write_as_leader(decode(payload)?).await?),
        rpc::READ_INDEX => encode(&inner.read_index().await?),
        rpc::HEARTBEAT => encode(&inner.receive_heartbeat(decode(payload)?).await?),
        rpc::REMOVE => {
            let name: String = decode(payload)?;
            encode(&inner.remove_member(&name).await?)
        }
        rpc::INSPECT => encode(&inner.inspect(decode(payload)?)?),
        rpc::JOIN => encode(&inner.admit(decode(payload)?).await?),
        _ => Err(CoreError::Unsupported("unknown method".to_owned())),
    }
}
