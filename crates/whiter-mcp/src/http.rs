//! Streamable HTTP. Each request is answered with JSON, or with a stream of events if the client
//! wants to know about the progress of a call.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Result, bail};
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::stream;
use serde_json::Value;
use subtle::ConstantTimeEq;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use zeroize::Zeroizing;

use crate::protocol::{
    Era, HEADER_MISMATCH, LEGACY, METHOD_NOT_FOUND, Message, Request, RpcError, Server, response,
};

const VERSION: &str = "mcp-protocol-version";
const METHOD: &str = "mcp-method";
const NAME: &str = "mcp-name";
const MIN_TOKEN_CHARS: usize = 16;

#[derive(Clone)]
struct Shared {
    server: Arc<Server>,
    token: Arc<Zeroizing<String>>,
}

pub async fn serve(
    server: Arc<Server>,
    address: SocketAddr,
    token: Zeroizing<String>,
) -> Result<()> {
    if !address.ip().is_loopback() {
        bail!("{address} can be reached from other computers, use an address such as 127.0.0.1");
    }
    if token.len() < MIN_TOKEN_CHARS {
        bail!("the token in WHITER_MCP_TOKEN needs at least {MIN_TOKEN_CHARS} characters");
    }
    let listener = tokio::net::TcpListener::bind(address).await?;
    eprintln!(
        "whiter-mcp: listening on http://{}/mcp",
        listener.local_addr()?
    );
    let shared = Shared {
        server,
        token: Arc::new(token),
    };
    let router = Router::new()
        .route("/mcp", post(receive))
        .with_state(shared);
    let stop = async {
        // Without a signal handler, the signal ends the program anyway.
        let _ = tokio::signal::ctrl_c().await;
    };
    Ok(axum::serve(listener, router)
        .with_graceful_shutdown(stop)
        .await?)
}

/// Whether a page of this computer sent the request, or no page at all.
fn is_local(origin: &HeaderValue) -> bool {
    let uri = origin
        .to_str()
        .ok()
        .and_then(|text| text.parse::<Uri>().ok());
    let host = uri.as_ref().and_then(Uri::host);
    host.is_some_and(|host| {
        let address = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>();
        host == "localhost" || address.is_ok_and(|address| address.is_loopback())
    })
}

fn answer(status: StatusCode, message: &Value) -> Response {
    let json = [(header::CONTENT_TYPE, "application/json")];
    (status, json, message.to_string()).into_response()
}

async fn receive(State(shared): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    if headers
        .get(header::ORIGIN)
        .is_some_and(|origin| !is_local(origin))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "));
    if !given.is_some_and(|given| given.ct_eq(shared.token.as_bytes()).into()) {
        let challenge = [(header::WWW_AUTHENTICATE, "Bearer")];
        return (StatusCode::UNAUTHORIZED, challenge).into_response();
    }
    let request = match Message::parse(&body) {
        Err(error) => return answer(StatusCode::BAD_REQUEST, &error),
        Ok(Message::Notification { .. } | Message::Response) => {
            return StatusCode::ACCEPTED.into_response();
        }
        Ok(Message::Request(request)) => request,
    };
    let era = request.era().and_then(|era| {
        check_headers(&request, era, &headers)?;
        Ok(era)
    });
    let era = match era {
        Ok(era) => era,
        Err(error) => return answer(StatusCode::BAD_REQUEST, &error.response(request.id)),
    };

    if request.method == "tools/call" && request.progress_token().is_some() {
        return stream(shared.server, request);
    }
    let result = shared.server.answer(&request, &|_| {}).await;
    let status = match &result {
        Err(error) if era == Era::Modern && error.code == METHOD_NOT_FOUND => StatusCode::NOT_FOUND,
        _ => StatusCode::OK,
    };
    answer(status, &response(request.id, result))
}

/// Others on the way may have decided by the headers, so that they must not lie.
fn check_headers(request: &Request, era: Era, headers: &HeaderMap) -> Result<(), RpcError> {
    let version = headers.get(VERSION).map(HeaderValue::as_bytes);
    if era == Era::Legacy {
        // It is only known after `initialize`, and clients did not always send it.
        let is_known = |version: &[u8]| LEGACY.iter().any(|known| known.as_bytes() == version);
        return match version {
            Some(version) if request.method != "initialize" && !is_known(version) => {
                let version = String::from_utf8_lossy(version);
                Err(RpcError::unsupported_version(&version))
            }
            _ => Ok(()),
        };
    }
    let wanted = [
        (VERSION, request.version().and_then(Value::as_str)),
        (METHOD, Some(request.method.as_str())),
        (
            NAME,
            request
                .tool_name()
                .filter(|_| request.method == "tools/call"),
        ),
    ];
    for (name, wanted) in wanted {
        let Some(wanted) = wanted else {
            continue;
        };
        let given = headers.get(name).and_then(decode);
        if given.as_deref() != Some(wanted.as_bytes()) {
            let message =
                format!("Header mismatch: {name} is not '{wanted}', which the body contains");
            return Err(RpcError::new(HEADER_MISMATCH, message));
        }
    }
    Ok(())
}

/// Values that do not fit in a header are written as `=?base64?...?=`.
fn decode(value: &HeaderValue) -> Option<Vec<u8>> {
    let value = value.as_bytes();
    let encoded = value
        .strip_prefix(b"=?base64?")
        .and_then(|rest| rest.strip_suffix(b"?="));
    match encoded {
        Some(encoded) => STANDARD.decode(encoded).ok(),
        None => Some(value.to_vec()),
    }
}

fn stream(server: Arc<Server>, request: Request) -> Response {
    let (out, messages) = mpsc::unbounded_channel::<Value>();
    // Is dropped together with the stream if the client goes away, and that ends the call.
    let mut call = JoinSet::new();
    call.spawn(async move {
        let send = |message| {
            let _ = out.send(message);
        };
        let result = server.answer(&request, &send).await;
        send(response(request.id.clone(), result));
    });
    let events = stream::unfold((messages, call), |(mut messages, call)| async {
        let message = messages.recv().await?;
        let event = Event::default().data(message.to_string());
        Some((Ok::<_, Infallible>(event), (messages, call)))
    });
    let unbuffered = [("x-accel-buffering", "no")];
    (
        unbuffered,
        Sse::new(events).keep_alive(KeepAlive::default()),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_of_others_are_told_apart() {
        for (origin, expected) in [
            ("http://localhost:6274", true),
            ("http://127.0.0.1", true),
            ("http://[::1]:80", true),
            ("https://example.com", false),
            ("http://localhost.example.com", false),
            ("null", false),
        ] {
            assert_eq!(
                is_local(&HeaderValue::from_static(origin)),
                expected,
                "{origin}"
            );
        }
    }

    #[test]
    fn encoded_headers_are_read() {
        let decoded = |text| decode(&HeaderValue::from_static(text));
        assert_eq!(decoded("plain"), Some(b"plain".to_vec()));
        assert_eq!(
            decoded("=?base64?IHBhZGRlZCA=?="),
            Some(b" padded ".to_vec())
        );
        assert_eq!(decoded("=?base64?*?="), None);
    }
}
