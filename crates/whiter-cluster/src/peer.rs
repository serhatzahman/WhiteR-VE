//! HTTP requests and raw tunnels to other hosts.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderValue, Request, Response, StatusCode, Uri, header};
use http_body_util::BodyExt;
use hyper::upgrade::{OnUpgrade, Upgraded};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tracing::debug;
use whiter_core::{CoreError, CoreResult};

use crate::identity::certificate_name;
use crate::raft::Cluster;

/// Value of the `Upgrade` header for tunnels.
pub const TUNNEL_PROTOCOL: &str = "whiter-tunnel";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

pub type PeerBody = hyper::body::Incoming;
/// Bytes to and from a program on another host.
pub type Tunnel = TokioIo<Upgraded>;

fn unreachable(node: &str, err: impl std::fmt::Display) -> CoreError {
    CoreError::Unavailable(format!("node '{node}' cannot be reached: {err}"))
}

impl Cluster {
    /// Whether another host answers right now. Hosts that have just failed count as online for a
    /// while.
    pub async fn is_reachable(&self, node: &str) -> bool {
        let Ok(member) = self.inner.member(node) else {
            return false;
        };
        let connect = TcpStream::connect(&member.address);
        matches!(
            tokio::time::timeout(PROBE_TIMEOUT, connect).await,
            Ok(Ok(_))
        )
    }

    /// Sends a request to the router another host has given to [`Cluster::serve_requests`].
    /// Upgrades such as WebSockets work as usual.
    pub async fn request(
        &self,
        node: &str,
        mut request: Request<Body>,
    ) -> CoreResult<Response<PeerBody>> {
        let member = self.inner.member(node)?;
        let connect = async {
            let stream = TcpStream::connect(&member.address)
                .await
                .map_err(|err| unreachable(node, err))?;
            let _ = stream.set_nodelay(true);
            let config = Arc::new(self.inner.identity.client_config()?);
            let name = ServerName::try_from(certificate_name(node))
                .map_err(|err| unreachable(node, err))?;
            let stream = TlsConnector::from(config)
                .connect(name, stream)
                .await
                .map_err(|err| unreachable(node, err))?;
            hyper::client::conn::http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|err| unreachable(node, err))
        };
        let (mut sender, connection) = tokio::time::timeout(CONNECT_TIMEOUT, connect)
            .await
            .map_err(|_| unreachable(node, "no answer"))??;
        tokio::spawn(connection.with_upgrades());

        let path = request.uri().path_and_query().cloned();
        *request.uri_mut() = path.map_or_else(|| Uri::from_static("/"), Uri::from);
        *request.version_mut() = axum::http::Version::HTTP_11;
        let host = HeaderValue::from_str(&certificate_name(node));
        let host = host.map_err(|err| unreachable(node, err))?;
        request.headers_mut().insert(header::HOST, host);
        sender
            .send_request(request)
            .await
            .map_err(|err| unreachable(node, err))
    }

    /// Passes the request of a client on to another host, including WebSockets.
    pub async fn forward(
        &self,
        node: &str,
        mut request: Request<Body>,
    ) -> CoreResult<Response<Body>> {
        let client = request.extensions_mut().remove::<OnUpgrade>();
        let mut response = self.request(node, request).await?;
        if let Some(client) = client
            && response.status() == StatusCode::SWITCHING_PROTOCOLS
        {
            let host = hyper::upgrade::on(&mut response);
            tokio::spawn(async move {
                let relayed = async {
                    let (host, client) = (host.await?, client.await?);
                    let (mut host, mut client) = (TokioIo::new(host), TokioIo::new(client));
                    let relay = tokio::io::copy_bidirectional(&mut host, &mut client);
                    // Connections that are cut are nothing special.
                    let _ = relay.await;
                    Ok::<_, hyper::Error>(())
                };
                if let Err(err) = relayed.await {
                    debug!(error = %err, "failed to connect a client to another host");
                }
            });
        }
        Ok(response.map(Body::new))
    }

    /// Opens a tunnel to `path` on another host, which has to answer the upgrade.
    pub async fn open_tunnel(&self, node: &str, path: &str) -> CoreResult<Tunnel> {
        let request = Request::get(path)
            .header(header::CONNECTION, "upgrade")
            .header(header::UPGRADE, TUNNEL_PROTOCOL)
            .body(Body::empty())
            .map_err(|err| unreachable(node, err))?;
        let response = self.request(node, request).await?;
        if response.status() != StatusCode::SWITCHING_PROTOCOLS {
            let status = response.status();
            let body = response.into_body().collect().await;
            let body = body.map(|body| body.to_bytes()).unwrap_or_default();
            let text = String::from_utf8_lossy(&body);
            return Err(CoreError::Conflict(format!(
                "node '{node}' refused a tunnel ({status}): {text}"
            )));
        }
        let upgraded = hyper::upgrade::on(response)
            .await
            .map_err(|err| unreachable(node, err))?;
        Ok(TokioIo::new(upgraded))
    }
}
