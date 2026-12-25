//! WebSocket authentication, scoping, and session lifetime.

use std::net::SocketAddr;
use std::time::Duration;

use axum::http::{Method, StatusCode, header};
use futures_util::StreamExt;
use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::support::{
    TestApp, TestError, TestResult, run_async, send_json, test_config, text, vm_spec,
};

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

const FRAME_TIMEOUT: Duration = Duration::from_secs(20);

pub async fn serve(app: &TestApp) -> Result<SocketAddr, TestError> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let service = app
        .router
        .clone()
        .into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, service).await });
    Ok(addr)
}

pub async fn connect(
    addr: SocketAddr,
    query: &str,
    bearer: Option<&str>,
) -> Result<WsStream, WsError> {
    let mut request = format!("ws://{addr}/api/v1/ws{query}").into_client_request()?;
    if let Some(token) = bearer {
        request
            .headers_mut()
            .insert(header::AUTHORIZATION, format!("Bearer {token}").parse()?);
    }
    Ok(connect_async(request).await?.0)
}

/// HTTP status of a refused handshake.
fn refusal(result: Result<WsStream, WsError>) -> Option<StatusCode> {
    match result {
        Err(WsError::Http(response)) => Some(response.status()),
        _ => None,
    }
}

/// Next JSON frame, or `None` once the server closed the connection.
pub async fn next_event(stream: &mut WsStream) -> Result<Option<Value>, TestError> {
    loop {
        match tokio::time::timeout(FRAME_TIMEOUT, stream.next()).await? {
            Some(Ok(Message::Text(frame))) => return Ok(Some(serde_json::from_str(&frame)?)),
            Some(Ok(Message::Close(_))) | None => return Ok(None),
            Some(Ok(_)) => {}
            Some(Err(err)) => return Err(err.into()),
        }
    }
}

async fn ticket(app: &TestApp, token: &str) -> Result<String, TestError> {
    let (status, body) = app.post("/api/v1/ws/ticket", token).await?;
    assert_eq!(status, StatusCode::OK);
    Ok(text(&body, "ticket"))
}

#[test]
fn websocket_accepts_bearer_or_one_time_ticket_only() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let addr = serve(&app).await?;

        let mut by_header = connect(addr, "", Some(&app.admin)).await?;
        let snapshot = next_event(&mut by_header).await?.ok_or("closed early")?;
        assert_eq!(text(&snapshot, "type"), "cluster_snapshot");

        let query = format!("?ticket={}", ticket(&app, &app.admin).await?);
        let mut by_ticket = connect(addr, &query, None).await?;
        let snapshot = next_event(&mut by_ticket).await?.ok_or("closed early")?;
        assert_eq!(text(&snapshot, "type"), "cluster_snapshot");

        for query in [
            // Already used above.
            query,
            format!("?token={}", app.admin),
            format!("?ticket={}", app.admin),
            String::new(),
        ] {
            assert_eq!(
                refusal(connect(addr, &query, None).await),
                Some(StatusCode::UNAUTHORIZED)
            );
        }
        // Also without a WebSocket handshake.
        let (status, _) = send_json(
            &app.router,
            Method::GET,
            &format!("/api/v1/ws?token={}", app.admin),
            None,
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        Ok(())
    })
}

#[test]
fn websocket_only_shows_permitted_projects_and_audit_to_admins() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        app.add_project("team-a").await?;
        let operator = app.user("op-a", "operator", "team-a").await?;
        let addr = serve(&app).await?;
        let mut scoped = connect(addr, "", Some(&operator)).await?;
        let mut admin = connect(addr, "", Some(&app.admin)).await?;

        let snapshot = next_event(&mut scoped).await?.ok_or("closed early")?;
        assert_eq!(snapshot.get("workloads_total"), Some(&Value::from(0)));
        assert_eq!(snapshot.get("nodes"), Some(&Value::Array(Vec::new())));
        let snapshot = next_event(&mut admin).await?.ok_or("closed early")?;
        assert_eq!(snapshot.get("workloads_total"), Some(&Value::from(1)));

        for (vmid, project) in [(301, "prod-core"), (302, "team-a")] {
            let (status, body) = app
                .send(
                    Method::POST,
                    "/api/v1/workloads",
                    &app.admin,
                    Some(vm_spec(vmid, project, "vm")),
                )
                .await?;
            assert_eq!(status, StatusCode::CREATED, "{body}");
        }
        // The cluster-wide snapshot of the daemon is replaced by a scoped one.
        let broadcast = whiter_api::telemetry::build_cluster_snapshot(&app.state)?;
        app.state.telemetry_tx.send(broadcast)?;

        let created = next_event(&mut scoped).await?.ok_or("closed early")?;
        assert_eq!(text(&created, "type"), "workload_created");
        assert_eq!(created.pointer("/workload/vmid"), Some(&Value::from(302)));
        let snapshot = next_event(&mut scoped).await?.ok_or("closed early")?;
        assert_eq!(text(&snapshot, "type"), "cluster_snapshot");
        assert_eq!(snapshot.get("workloads_total"), Some(&Value::from(1)));

        let mut admin_events = Vec::new();
        while admin_events.last().map(String::as_str) != Some("cluster_snapshot") {
            let event = next_event(&mut admin).await?.ok_or("closed early")?;
            admin_events.push(text(&event, "type"));
        }
        let count = |kind: &str| admin_events.iter().filter(|seen| *seen == kind).count();
        assert_eq!(count("workload_created"), 2);
        assert_eq!(count("audit_appended"), 4);
        Ok(())
    })
}

#[test]
fn websocket_closes_when_the_token_expires_or_is_revoked() -> TestResult {
    run_async(async {
        let mut config = test_config(false);
        config.jwt_ttl_secs = 2;
        let app = TestApp::start(&config).await?;
        let addr = serve(&app).await?;
        let query = format!("?ticket={}", ticket(&app, &app.admin).await?);
        let mut expiring = connect(addr, &query, None).await?;
        assert!(next_event(&mut expiring).await?.is_some());
        assert_eq!(next_event(&mut expiring).await?, None);
        let (status, _) = app
            .send(Method::GET, "/api/v1/workloads", &app.admin, None)
            .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let app = TestApp::start(&test_config(false)).await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        let addr = serve(&app).await?;
        let mut revoked = connect(addr, "", Some(&operator)).await?;
        assert!(next_event(&mut revoked).await?.is_some());
        app.post("/api/v1/auth/users/op/disable", &app.admin)
            .await?;
        assert_eq!(next_event(&mut revoked).await?, None);
        Ok(())
    })
}
