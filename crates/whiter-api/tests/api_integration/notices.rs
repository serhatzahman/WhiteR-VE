//! What people hear about without looking.

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use serde_json::Value;
use whiter_api::telemetry::TelemetryEvent;

use crate::support::{TestApp, TestError, TestResult, json_obj, run_async, test_config, text};

const NOTICES: &str = "/api/v1/notices";

async fn heard(app: &TestApp, token: &str, after: u64) -> Result<(u64, Vec<String>), TestError> {
    let uri = format!("{NOTICES}?after={after}");
    let (status, answer) = app.send(Method::GET, &uri, token, None).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let last = answer.get("last").and_then(Value::as_u64).ok_or("last")?;
    let notices = answer.get("notices").and_then(Value::as_array);
    let kinds = notices.ok_or("no list")?.iter();
    Ok((last, kinds.map(|notice| text(notice, "kind")).collect()))
}

async fn ask_for_approval(app: &TestApp, token: &str) -> TestResult {
    let body = json_obj([
        ("project_id", Value::from("prod-core")),
        ("action", Value::from("workload.stop")),
        (
            "target",
            Value::from(format!("workload:{}", app.workload(100)?.id)),
        ),
    ]);
    let uri = "/api/v1/jit/requests";
    let (status, answer) = app.send(Method::POST, uri, token, Some(body)).await?;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    Ok(())
}

#[test]
fn whoever_waits_hears_about_it_at_once() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(true)).await?;
        app.add_project("other").await?;
        let operator = app.user("olga", "operator", "prod-core").await?;
        let stranger = app.user("stefan", "operator", "other").await?;
        assert_eq!(heard(&app, &app.admin, 0).await?, (0, Vec::new()));
        let mut events = app.state.telemetry_tx.subscribe();

        let begin = Instant::now();
        let uri = format!("{NOTICES}?after=0&wait=60");
        let waiting = app.send(Method::GET, &uri, &app.admin, None);
        let asking = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            ask_for_approval(&app, &operator).await
        };
        let (answer, asked) = futures_util::future::join(waiting, asking).await;
        asked?;
        let (_, answer) = answer?;
        assert!(begin.elapsed() < Duration::from_secs(30));
        let notice = answer.pointer("/notices/0").ok_or("nothing was told")?;
        assert_eq!(text(notice, "kind"), "approval_waiting");
        assert_eq!(text(notice, "requested_by"), "olga");
        let name = app.workload(100)?.name;
        assert_eq!(text(notice, "target"), format!("{name} (100)"));
        assert_eq!(text(notice, "severity"), "warning");
        let mut told = false;
        while let Ok(event) = events.try_recv() {
            told |= matches!(event, TelemetryEvent::NoticeAdded { .. });
        }
        assert!(told);

        // Neither whoever has asked, nor people who have nothing to do with it.
        assert_eq!(heard(&app, &operator, 0).await?, (1, Vec::new()));
        assert_eq!(heard(&app, &stranger, 0).await?, (1, Vec::new()));
        assert_eq!(heard(&app, &app.admin, 1).await?, (1, Vec::new()));
        // Someone remembers a number of an older installation.
        assert_eq!(heard(&app, &app.admin, 99).await?.1.len(), 1);
        Ok(())
    })
}

#[test]
fn a_lost_phone_can_only_listen() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(true)).await?;
        let operator = app.user("olga", "operator", "prod-core").await?;
        ask_for_approval(&app, &operator).await?;
        let tokens = "/api/v1/auth/tokens";
        let body = json_obj([
            ("name", Value::from("phone")),
            ("scope", Value::from("notices")),
            ("days", Value::from(365)),
        ]);
        let (status, made) = app
            .send(Method::POST, tokens, &app.admin, Some(body))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        let phone = text(&made, "token");
        assert_eq!(heard(&app, &phone, 0).await?.1, ["approval_waiting"]);
        for (method, uri) in [
            (Method::GET, "/api/v1/workloads"),
            (Method::GET, "/api/v1/jit/requests"),
            (Method::GET, tokens),
            (Method::GET, "/api/v1/audit"),
            (Method::POST, "/api/v1/ws/ticket"),
            (Method::GET, "/api/v1/ws"),
        ] {
            let (status, answer) = app.send(method, uri, &phone, None).await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {answer}");
        }
        let own = format!("{tokens}/{}", text(&made, "id"));
        let (status, _) = app.send(Method::DELETE, &own, &phone, None).await?;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = app.send(Method::GET, NOTICES, &phone, None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        Ok(())
    })
}
