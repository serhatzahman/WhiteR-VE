//! Accepts connections and limits what a single client can use up.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hyper::body::Incoming;
use hyper::{Request, service::service_fn};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tracing::{debug, warn};

use crate::forward::Forwarder;

const MAX_CONNECTIONS: usize = 4096;
const MAX_PER_CLIENT: usize = 256;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Also ends connections on which no further request arrives.
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);
const PING_INTERVAL: Duration = Duration::from_secs(30);
const PING_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_STREAMS: u32 = 128;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const RETRY_DELAY: Duration = Duration::from_millis(200);

/// Number of open connections by address.
#[derive(Default)]
struct Clients {
    open: Mutex<HashMap<IpAddr, usize>>,
}

struct ClientPermit {
    clients: Arc<Clients>,
    address: IpAddr,
}

impl Clients {
    fn admit(self: &Arc<Self>, address: IpAddr) -> Option<ClientPermit> {
        let address = group(address);
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let count = open.entry(address).or_default();
        // The local entrance has only one client, which speaks for many.
        if *count >= MAX_PER_CLIENT && !address.is_loopback() {
            return None;
        }
        *count += 1;
        Some(ClientPermit {
            clients: Arc::clone(self),
            address,
        })
    }
}

impl Drop for ClientPermit {
    fn drop(&mut self) {
        let mut open = self
            .clients
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = open.get_mut(&self.address) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.address);
            }
        }
    }
}

/// One IPv6 client usually controls a whole /64.
fn group(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(v6) if !v6.is_loopback() => {
            let prefix = u128::from(v6) & (u128::MAX << 64);
            IpAddr::V6(prefix.into())
        }
        other => other,
    }
}

/// Serves until the task is aborted, which also closes all connections.
pub(crate) async fn run(
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    forwarder: Arc<Forwarder>,
) {
    let clients = Arc::new(Clients::default());
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        // Until there is a free slot, new clients wait in the queue of the kernel.
        let Ok(slot) = Arc::clone(&slots).acquire_owned().await else {
            return;
        };
        while connections.try_join_next().is_some() {}
        let (stream, address) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(err) => {
                // Usually there are too many open files, and trying again at once would not help.
                warn!(error = %err, "the proxy failed to accept a connection");
                tokio::time::sleep(RETRY_DELAY).await;
                continue;
            }
        };
        let Some(client) = clients.admit(address.ip()) else {
            debug!(client = %address, "too many connections");
            continue;
        };
        let (tls, forwarder) = (tls.clone(), Arc::clone(&forwarder));
        connections.spawn(async move {
            let _permits = (slot, client);
            serve(stream, address, tls, forwarder).await;
        });
    }
}

async fn serve(
    stream: TcpStream,
    client: SocketAddr,
    tls: Option<TlsAcceptor>,
    forwarder: Arc<Forwarder>,
) {
    let _ = stream.set_nodelay(true);
    match tls {
        None => serve_http(stream, client, forwarder).await,
        Some(tls) => {
            let handshake = tokio::time::timeout(HANDSHAKE_TIMEOUT, tls.accept(stream));
            match handshake.await {
                Ok(Ok(stream)) => serve_http(stream, client, forwarder).await,
                Ok(Err(err)) => debug!(%client, error = %err, "TLS handshake failed"),
                Err(_) => debug!(%client, "TLS handshake took too long"),
            }
        }
    }
}

async fn serve_http<S>(stream: S, client: SocketAddr, forwarder: Arc<Forwarder>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |request: Request<Incoming>| {
        let forwarder = Arc::clone(&forwarder);
        async move { Ok::<_, Infallible>(forwarder.handle(request, client.ip()).await) }
    });
    let mut server = auto::Builder::new(TokioExecutor::new());
    server
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .max_buf_size(MAX_HEADER_BYTES);
    server
        .http2()
        .timer(TokioTimer::new())
        .keep_alive_interval(PING_INTERVAL)
        .keep_alive_timeout(PING_TIMEOUT)
        .max_concurrent_streams(MAX_STREAMS)
        .max_header_list_size(u32::try_from(MAX_HEADER_BYTES).unwrap_or(u32::MAX));
    let connection = server.serve_connection_with_upgrades(TokioIo::new(stream), service);
    if let Err(err) = connection.await {
        debug!(%client, error = %err, "connection ended with an error");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_are_counted_per_client() -> Result<(), std::net::AddrParseError> {
        let clients = Arc::new(Clients::default());
        let one: IpAddr = "2001:db8::1".parse()?;
        let same: IpAddr = "2001:db8::2".parse()?;
        let mut permits: Vec<_> = (0..MAX_PER_CLIENT).map(|_| clients.admit(one)).collect();
        assert!(permits.iter().all(Option::is_some));
        assert!(clients.admit(same).is_none());
        assert!(clients.admit("192.0.2.1".parse()?).is_some());
        permits.pop();
        assert!(clients.admit(same).is_some());
        drop(permits);
        let open = clients.open.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(open.is_empty());
        Ok(())
    }
}
