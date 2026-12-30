//! Optional web interface of `whiterd`.
//!
//! The pages are static files inside the binary. They use the same API as the desktop and Android
//! clients, and hold no rights of their own: everything still needs a login. Unless configured
//! otherwise, they are only handed out to connections through Tailscale or WireGuard.

#![forbid(unsafe_code)]

mod access;
mod files;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::header::{
    ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
    REFERRER_POLICY, VARY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

pub use access::Gate;
use files::{BUILD, File};
pub use whiter_core::WebAccess;

/// Address of this host that a client has connected to. The server adds it to each request, next to
/// `ConnectInfo<SocketAddr>` with the address of the client.
#[derive(Debug, Clone, Copy)]
pub struct LocalAddr(pub SocketAddr);

/// `xterm.js` sets its colors with a style element, and noVNC draws pointers as `data:` images.
/// Scripts only ever come from this host.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
     img-src 'self' data: blob:; font-src 'self'; connect-src 'self'; base-uri 'none'; \
     form-action 'none'; frame-ancestors 'none'";

const REFUSAL: &str = "\
WhiteR VE\n\n\
The web interface only answers through Tailscale or WireGuard, or on the host itself.\n\
Connect to that network first and open the address that this host has in it.\n\n\
To open it from the network at home as well, an administrator switches that on: in the app for\n\
Windows, Linux, or Android under Settings, Web interface, or on the host with\n\
whiterctl web access lan\n\n\
Web arayüzü yalnızca Tailscale veya WireGuard üzerinden ya da sunucunun kendisinde açılır.\n\
Önce o ağa bağlanın ve sunucunun oradaki adresini açın.\n\n\
Evdeki ağdan da açılması için bir yönetici bunu açar: Windows, Linux veya Android\n\
uygulamasında Ayarlar, Web arayüzü bölümünden ya da sunucuda şu komutla:\n\
whiterctl web access lan\n";

/// The pages. Merge them with the API, which they expect at the same address.
pub fn router(gate: Gate) -> Router {
    if gate.configured() == WebAccess::Off {
        return Router::new();
    }
    let gate = Arc::new(gate);
    Router::new()
        .route("/", get(index))
        .route("/web/{build}/{*name}", get(file))
        .route_layer(middleware::from_fn_with_state(gate.clone(), guard))
        .with_state(gate)
}

async fn guard(State(gate): State<Arc<Gate>>, request: Request, next: Next) -> Response {
    let extensions = request.extensions();
    let peer = extensions.get::<ConnectInfo<SocketAddr>>();
    let local = extensions.get::<LocalAddr>();
    let admitted = match peer {
        Some(ConnectInfo(peer)) => {
            gate.admits(peer.ip(), local.map(|local| local.0.ip()))
                .await
        }
        None => false,
    };
    let mut response = if admitted {
        next.run(request).await
    } else {
        tracing::debug!(?peer, ?local, "refused to show the web interface");
        let plain = [(CONTENT_TYPE, "text/plain; charset=utf-8")];
        (StatusCode::FORBIDDEN, plain, REFUSAL).into_response()
    };
    let headers = response.headers_mut();
    for (name, value) in [
        (CONTENT_SECURITY_POLICY, POLICY),
        (X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (REFERRER_POLICY, "no-referrer"),
        (
            HeaderName::from_static("cross-origin-opener-policy"),
            "same-origin",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn index(State(gate): State<Arc<Gate>>) -> Response {
    let Some(page) = File::find("index.html").and_then(File::text) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let page = page
        .replace("{{build}}", &BUILD)
        .replace("{{access}}", gate.access().name());
    let headers = [
        (CONTENT_TYPE, "text/html; charset=utf-8"),
        // Names the files of this version, which can be kept for ever.
        (CACHE_CONTROL, "no-store"),
    ];
    (headers, page).into_response()
}

async fn file(Path((build, name)): Path<(String, String)>, request: HeaderMap) -> Response {
    let file = File::find(&name).filter(|_| build == *BUILD && name != "index.html");
    let Some(file) = file else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let accepts_gzip = request
        .get(ACCEPT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(',').any(|coding| coding.trim() == "gzip"));
    let headers = [
        (CONTENT_TYPE, file.media_type()),
        (CACHE_CONTROL, "private, max-age=31536000, immutable"),
    ];
    match file.compressed().filter(|_| accepts_gzip) {
        Some(content) => {
            let coding = [(CONTENT_ENCODING, "gzip"), (VARY, "accept-encoding")];
            (headers, coding, content).into_response()
        }
        None => (headers, file.content).into_response(),
    }
}

#[cfg(test)]
mod tests;
