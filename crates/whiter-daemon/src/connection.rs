//! Both ends of a connection. The web interface depends on how a client has reached this host.

use std::net::SocketAddr;

use axum::extract::connect_info::Connected;
use axum::extract::{ConnectInfo, Request};
use axum::middleware::Next;
use axum::response::Response;
use axum::serve::IncomingStream;
use tokio::net::TcpListener;
use whiter_web::LocalAddr;

use crate::tls::TlsListener;

#[derive(Debug, Clone, Copy)]
pub struct Ends {
    peer: SocketAddr,
    /// `None` if the connection has ended already.
    local: Option<SocketAddr>,
}

impl Connected<IncomingStream<'_, TcpListener>> for Ends {
    fn connect_info(stream: IncomingStream<'_, TcpListener>) -> Self {
        Self {
            peer: *stream.remote_addr(),
            local: stream.io().local_addr().ok(),
        }
    }
}

impl Connected<IncomingStream<'_, TlsListener>> for Ends {
    fn connect_info(stream: IncomingStream<'_, TlsListener>) -> Self {
        Self {
            peer: *stream.remote_addr(),
            local: stream.io().get_ref().0.local_addr().ok(),
        }
    }
}

/// Tells each request about its connection, in the form that the API and the web interface expect.
pub async fn describe(
    ConnectInfo(ends): ConnectInfo<Ends>,
    mut request: Request,
    next: Next,
) -> Response {
    let extensions = request.extensions_mut();
    extensions.insert(ConnectInfo(ends.peer));
    if let Some(local) = ends.local {
        extensions.insert(LocalAddr(local));
    }
    next.run(request).await
}
