//! Per-request metadata (`request_id`, client address) and internal error logging.

use std::convert::Infallible;
use std::net::SocketAddr;

use axum::extract::{ConnectInfo, FromRequestParts, Request};
use axum::http::HeaderValue;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::Response;
use tracing::error;
use uuid::Uuid;
use whiter_cluster::Peer;

use crate::cluster::{HEADER_CLIENT, HEADER_SYSTEM, SystemCall};
use crate::error::{InternalErrorDetail, internal_error_response};

pub const HEADER_REQUEST_ID: &str = "x-request-id";

/// Server-assigned request identity recorded in the audit log and in error responses.
#[derive(Debug, Clone)]
pub struct RequestMeta {
    pub request_id: String,
    pub client: Option<SocketAddr>,
}

impl RequestMeta {
    fn new(client: Option<SocketAddr>) -> Self {
        Self {
            request_id: Uuid::new_v4().to_string(),
            client,
        }
    }

    /// For what nobody has requested.
    pub(crate) fn internal() -> Self {
        Self::new(None)
    }

    pub fn source_ip(&self) -> Option<String> {
        self.client.map(|addr| addr.ip().to_canonical().to_string())
    }
}

impl<S: Sync> FromRequestParts<S> for RequestMeta {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(parts
            .extensions
            .get::<Self>()
            .cloned()
            .unwrap_or_else(|| Self::new(None)))
    }
}

/// Reads the client address from `ConnectInfo<SocketAddr>`, assigns the request id, returns it in
/// `x-request-id`, and logs internal error details that the client only sees as a generic message.
///
/// Another host of the cluster has already done the first two and says who the client is.
pub(crate) async fn track_request(mut request: Request, next: Next) -> Response {
    let is_from_peer = request.extensions().get::<Peer>().is_some();
    let headers = request.headers_mut();
    let sent_client = headers.remove(HEADER_CLIENT);
    let sent_reason = headers.remove(HEADER_SYSTEM);
    let meta = if is_from_peer {
        let text = |value: &HeaderValue| value.to_str().map(str::to_owned).ok();
        let client = sent_client.as_ref().and_then(text);
        let mut meta = RequestMeta::new(client.and_then(|client| client.parse().ok()));
        let id = headers.get(HEADER_REQUEST_ID).and_then(text);
        if let Some(id) = id.filter(|id| Uuid::parse_str(id).is_ok()) {
            meta.request_id = id;
        }
        if let Some(reason) = sent_reason.as_ref().and_then(text) {
            request.extensions_mut().insert(SystemCall(reason));
        }
        meta
    } else {
        let client = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(addr)| *addr);
        RequestMeta::new(client)
    };
    let request_id = meta.request_id.clone();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    request.extensions_mut().insert(meta);

    let mut response = next.run(request).await;
    if let Some(InternalErrorDetail(detail)) = response.extensions_mut().remove() {
        error!(%request_id, %method, %path, error = %detail, "request failed with internal error");
        response = internal_error_response(Some(&request_id));
    }
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        response.headers_mut().insert(HEADER_REQUEST_ID, value);
    }
    response
}
