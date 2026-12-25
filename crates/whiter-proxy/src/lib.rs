//! Reverse proxy in front of workloads: name-based routes over HTTP and HTTPS with automatic
//! certificates, and a local entrance for the tailnet.

#![forbid(unsafe_code)]

mod certificates;
mod forward;
mod routes;
mod server;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::task::JoinSet;
use uuid::Uuid;
use whiter_core::network::TAILNET_PATH;
use whiter_core::{CoreError, CoreResult, StateStore};

pub use certificates::{AcmeConfig, CertificateState, LETS_ENCRYPT};
pub use routes::ActiveRoute;

use crate::certificates::Certificates;
use crate::forward::{Entrance, Forwarder};
use crate::routes::Routes;

#[derive(Debug, Clone, Default)]
pub struct ProxyConfig {
    /// Also needed for HTTPS, because certificate authorities check there who owns a domain.
    pub http: Option<SocketAddr>,
    pub https: Option<SocketAddr>,
    /// Without it routes cannot use HTTPS.
    pub acme: Option<AcmeConfig>,
}

impl ProxyConfig {
    fn offers_https(&self) -> bool {
        self.http.is_some() && self.https.is_some() && self.acme.is_some()
    }
}

/// Runs until it is dropped.
pub struct Proxy {
    routes: Arc<Routes>,
    certificates: Arc<Certificates>,
    has_public_entrance: bool,
    offers_https: bool,
    http: Option<SocketAddr>,
    https: Option<SocketAddr>,
    local: SocketAddr,
    _tasks: JoinSet<()>,
}

async fn listen(address: SocketAddr) -> CoreResult<(TcpListener, SocketAddr)> {
    let failed =
        |err| CoreError::Hypervisor(format!("the proxy cannot listen on {address}: {err}"));
    let listener = TcpListener::bind(address).await.map_err(failed)?;
    let address = listener.local_addr().map_err(failed)?;
    Ok((listener, address))
}

impl Proxy {
    /// Opens all entrances. Private keys and certificates are kept in `store`.
    pub async fn start(config: ProxyConfig, store: Arc<dyn StateStore>) -> CoreResult<Self> {
        let offers_https = config.offers_https();
        let routes = Arc::new(Routes::default());
        let certificates = Arc::new(Certificates::new(config.acme, store)?);
        let mut tasks = JoinSet::new();

        let (listener, local) = listen((Ipv4Addr::LOCALHOST, 0).into()).await?;
        let forwarder = |entrance| {
            Arc::new(Forwarder::new(
                entrance,
                Arc::clone(&routes),
                Arc::clone(&certificates),
            ))
        };
        tasks.spawn(server::run(listener, None, forwarder(Entrance::Local)));
        let mut https = None;
        if let Some(address) = config.https {
            let (listener, address) = listen(address).await?;
            let tls = certificates.tls_acceptor()?;
            tasks.spawn(server::run(listener, Some(tls), forwarder(Entrance::Https)));
            https = Some(address);
        }
        let mut http = None;
        if let Some(address) = config.http {
            let (listener, address) = listen(address).await?;
            let https_port = https.map(|address| address.port());
            let entrance = Entrance::Http { https_port };
            tasks.spawn(server::run(listener, None, forwarder(entrance)));
            http = Some(address);
        }
        if offers_https {
            tasks.spawn(certificates::run(
                Arc::clone(&certificates),
                Arc::clone(&routes),
            ));
        }
        Ok(Self {
            routes,
            certificates,
            has_public_entrance: http.is_some() || https.is_some(),
            offers_https,
            http,
            https,
            local,
            _tasks: tasks,
        })
    }

    /// Whether routes with a domain can be reached.
    pub fn has_public_entrance(&self) -> bool {
        self.has_public_entrance
    }

    pub fn offers_https(&self) -> bool {
        self.offers_https
    }

    pub fn http_address(&self) -> Option<SocketAddr> {
        self.http
    }

    pub fn https_address(&self) -> Option<SocketAddr> {
        self.https
    }

    /// Replaces all routes. Requests that are being served are not interrupted.
    pub fn set_routes(&self, routes: Vec<ActiveRoute>) {
        self.routes.replace(routes);
    }

    /// Where Tailscale has to forward requests for a route to.
    pub fn local_target(&self, route: Uuid) -> String {
        format!("http://{}{TAILNET_PATH}{route}", self.local)
    }

    /// `None` for domains nobody has asked a certificate for yet.
    pub fn certificate(&self, domain: &str) -> Option<CertificateState> {
        self.certificates.state(domain)
    }
}
