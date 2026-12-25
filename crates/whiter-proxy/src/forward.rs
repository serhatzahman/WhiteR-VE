//! Decides which workload a request is for, and passes it on.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::future::try_join;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::http::uri::{Authority, PathAndQuery, Scheme};
use hyper::{Method, Request, Response, StatusCode, Uri, Version};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tracing::debug;
use uuid::Uuid;
use whiter_core::network::TAILNET_PATH;

use crate::certificates::Certificates;
use crate::routes::{ActiveRoute, Routes};

const CHALLENGE_PATH: &str = "/.well-known/acme-challenge/";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const KEEPALIVE: Duration = Duration::from_secs(60);
const IDLE_TIMEOUT: Duration = Duration::from_secs(20);
/// Time for the workload to begin its answer.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(300);
/// The same if the request has content, which first has to be uploaded.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(6 * 3600);

/// Only concern a single connection.
const HOP_HEADERS: [HeaderName; 6] = [
    header::CONNECTION,
    header::PROXY_AUTHENTICATE,
    header::PROXY_AUTHORIZATION,
    header::TE,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];
const FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
const FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");
const FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");
/// Workloads trust the proxy with these, so nobody else may set them.
const IDENTITY_HEADERS: [HeaderName; 6] = [
    FORWARDED_FOR,
    FORWARDED_HOST,
    FORWARDED_PROTO,
    HeaderName::from_static("x-real-ip"),
    HeaderName::from_static("x-forwarded-port"),
    header::FORWARDED,
];
const TAILSCALE_PREFIX: &str = "tailscale-";

type ResponseBody = BoxBody<Bytes, hyper::Error>;

/// Where a request came in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entrance {
    Http {
        https_port: Option<u16>,
    },
    Https,
    /// Used by Tailscale on this host, which has already identified the client.
    Local,
}

pub(crate) struct Forwarder {
    entrance: Entrance,
    routes: Arc<Routes>,
    certificates: Arc<Certificates>,
    client: Client<HttpConnector, Incoming>,
}

fn answer(status: StatusCode, text: &'static str) -> Response<ResponseBody> {
    let body = Full::new(Bytes::from_static(text.as_bytes()));
    let mut response = Response::new(body.map_err(|never| match never {}).boxed());
    *response.status_mut() = status;
    let content_type = HeaderValue::from_static("text/plain; charset=utf-8");
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    response
}

/// Name the client has asked for, without the port.
fn requested_host<B>(request: &Request<B>) -> Option<String> {
    let from_header = || {
        let value = request.headers().get(header::HOST)?.to_str().ok()?;
        value.parse::<Authority>().ok()
    };
    // HTTP/2 has no Host header.
    let authority = request.uri().authority().cloned().or_else(from_header)?;
    let host = authority.host().trim_end_matches('.');
    Some(host.to_ascii_lowercase())
}

/// Id of the route and the rest of the path.
fn split_local_path(uri: &Uri) -> Option<(Uuid, PathAndQuery)> {
    let rest = uri.path_and_query()?.as_str().strip_prefix(TAILNET_PATH)?;
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (id, path) = rest.split_at_checked(end)?;
    let path = if path.starts_with('/') {
        path.parse().ok()?
    } else {
        format!("/{path}").parse().ok()?
    };
    Some((id.parse().ok()?, path))
}

/// Drops headers for the connection to the client, including those it names itself.
fn remove_hop_headers(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| name.trim().parse().ok())
        .collect();
    for name in named.iter().chain(&HOP_HEADERS) {
        headers.remove(name);
    }
    headers.remove("keep-alive");
}

/// Protocol the client wants to switch to, such as `websocket`.
fn requested_upgrade(headers: &HeaderMap) -> Option<HeaderValue> {
    let connection = headers.get(header::CONNECTION)?.to_str().ok()?;
    let mut options = connection.split(',').map(str::trim);
    options
        .any(|option| option.eq_ignore_ascii_case("upgrade"))
        .then(|| headers.get(header::UPGRADE).cloned())
        .flatten()
}

fn set_upgrade(headers: &mut HeaderMap, protocol: HeaderValue) {
    headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(header::UPGRADE, protocol);
}

/// Tells the workload who has asked, and for what.
fn identify(headers: &mut HeaderMap, client: IpAddr, host: &str, scheme: &'static str) {
    for name in IDENTITY_HEADERS {
        headers.remove(name);
    }
    let tailscale: Vec<HeaderName> = headers
        .keys()
        .filter(|name| name.as_str().starts_with(TAILSCALE_PREFIX))
        .cloned()
        .collect();
    for name in tailscale {
        headers.remove(name);
    }
    if let Ok(client) = HeaderValue::from_str(&client.to_canonical().to_string()) {
        headers.insert(FORWARDED_FOR, client);
    }
    if let Ok(host) = HeaderValue::from_str(host) {
        headers.insert(FORWARDED_HOST, host);
    }
    headers.insert(FORWARDED_PROTO, HeaderValue::from_static(scheme));
}

impl Forwarder {
    pub(crate) fn new(
        entrance: Entrance,
        routes: Arc<Routes>,
        certificates: Arc<Certificates>,
    ) -> Self {
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(CONNECT_TIMEOUT));
        connector.set_keepalive(Some(KEEPALIVE));
        connector.set_nodelay(true);
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(IDLE_TIMEOUT)
            .pool_timer(TokioTimer::new())
            .build(connector);
        Self {
            entrance,
            routes,
            certificates,
            client,
        }
    }

    pub(crate) async fn handle(
        &self,
        mut request: Request<Incoming>,
        client: IpAddr,
    ) -> Response<ResponseBody> {
        if matches!(*request.method(), Method::CONNECT | Method::TRACE) {
            return answer(
                StatusCode::METHOD_NOT_ALLOWED,
                "This method is not allowed.\n",
            );
        }
        let Some(host) = requested_host(&request) else {
            return answer(StatusCode::BAD_REQUEST, "The request has no valid host.\n");
        };
        let route = match self.entrance {
            Entrance::Local => match split_local_path(request.uri()) {
                Some((id, path)) => {
                    *request.uri_mut() = path.into();
                    self.routes.for_tailnet(id)
                }
                None => None,
            },
            Entrance::Http { https_port } => {
                let token = request.uri().path().strip_prefix(CHALLENGE_PATH);
                if let Some(answer) = token.and_then(|token| self.certificates.challenge(token)) {
                    let body = Full::new(Bytes::from(answer));
                    return Response::new(body.map_err(|never| match never {}).boxed());
                }
                let route = self.routes.for_domain(&host);
                if let (Some(port), true) = (https_port, route.as_ref().is_some_and(|r| r.https)) {
                    return redirect(request.uri(), &host, port);
                }
                route
            }
            Entrance::Https => self.routes.for_domain(&host).filter(|route| route.https),
        };
        match route {
            Some(route) => self.forward(request, client, &host, &route).await,
            None => answer(StatusCode::NOT_FOUND, "There is nothing here.\n"),
        }
    }

    async fn forward(
        &self,
        mut request: Request<Incoming>,
        client: IpAddr,
        host: &str,
        route: &ActiveRoute,
    ) -> Response<ResponseBody> {
        let Some(upstream) = route.upstream else {
            let text = "This service is not available at the moment.\n";
            return answer(StatusCode::SERVICE_UNAVAILABLE, text);
        };
        let upgrade = (request.version() == Version::HTTP_11)
            .then(|| requested_upgrade(request.headers()))
            .flatten();
        let from_client = upgrade.is_some().then(|| hyper::upgrade::on(&mut request));

        let authority = request.uri().authority().map(ToString::to_string);
        let path = request.uri().path_and_query().cloned();
        let target = Uri::builder()
            .scheme(Scheme::HTTP)
            .authority(upstream.to_string())
            .path_and_query(path.unwrap_or(PathAndQuery::from_static("/")));
        let Ok(target) = target.build() else {
            return answer(StatusCode::BAD_REQUEST, "The request has no valid path.\n");
        };
        *request.uri_mut() = target;
        *request.version_mut() = Version::HTTP_11;
        let headers = request.headers_mut();
        remove_hop_headers(headers);
        match self.entrance {
            Entrance::Http { .. } => identify(headers, client, host, "http"),
            Entrance::Https => identify(headers, client, host, "https"),
            Entrance::Local => {}
        }
        if let Some(authority) = authority.and_then(|name| HeaderValue::from_str(&name).ok()) {
            headers.insert(header::HOST, authority);
        }
        // HTTP/2 allows several, and HTTP/1 does not.
        let cookies: Vec<&[u8]> = headers
            .get_all(header::COOKIE)
            .iter()
            .map(HeaderValue::as_bytes)
            .collect();
        if cookies.len() > 1
            && let Ok(cookies) = HeaderValue::from_bytes(&cookies.join(b"; ".as_slice()))
        {
            headers.insert(header::COOKIE, cookies);
        }
        if let Some(protocol) = upgrade {
            set_upgrade(headers, protocol);
        }

        let timeout = if request.body().is_end_stream() {
            RESPONSE_TIMEOUT
        } else {
            UPLOAD_TIMEOUT
        };
        let response = tokio::time::timeout(timeout, self.client.request(request)).await;
        let mut response = match response {
            Ok(Ok(response)) => response,
            Ok(Err(err)) => {
                debug!(route = %route.id, %upstream, error = %err, "failed to forward a request");
                let text = "The service does not answer properly.\n";
                return answer(StatusCode::BAD_GATEWAY, text);
            }
            Err(_) => {
                let text = "The service takes too long to answer.\n";
                return answer(StatusCode::GATEWAY_TIMEOUT, text);
            }
        };
        if response.status() == StatusCode::SWITCHING_PROTOCOLS {
            let Some(from_client) = from_client else {
                return answer(
                    StatusCode::BAD_GATEWAY,
                    "The service answered with something else.\n",
                );
            };
            let protocol = response.headers().get(header::UPGRADE).cloned();
            let from_upstream = hyper::upgrade::on(&mut response);
            tokio::spawn(async move {
                let Ok((client, upstream)) = try_join(from_client, from_upstream).await else {
                    return;
                };
                let (mut client, mut upstream) = (TokioIo::new(client), TokioIo::new(upstream));
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            });
            remove_hop_headers(response.headers_mut());
            if let Some(protocol) = protocol {
                set_upgrade(response.headers_mut(), protocol);
            }
        } else {
            remove_hop_headers(response.headers_mut());
        }
        response.map(BodyExt::boxed)
    }
}

fn redirect(uri: &Uri, host: &str, port: u16) -> Response<ResponseBody> {
    let path = uri.path_and_query().map_or("/", PathAndQuery::as_str);
    let port = if port == 443 {
        String::new()
    } else {
        format!(":{port}")
    };
    let mut response = answer(StatusCode::PERMANENT_REDIRECT, "Please use HTTPS.\n");
    if let Ok(location) = HeaderValue::from_str(&format!("https://{host}{port}{path}")) {
        response.headers_mut().insert(header::LOCATION, location);
    }
    response
}
