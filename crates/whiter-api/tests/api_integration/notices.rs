//! What people hear about without looking.

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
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

/// A mail server that accepts everything, and passes on what it was told.
async fn mail_server() -> Result<(u16, mpsc::UnboundedReceiver<String>), TestError> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let (sender, receiver) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let mut stream = BufReader::new(stream);
            let mut said = String::new();
            let mut is_content = false;
            let mut answer = "220 test\r\n";
            loop {
                if stream.write_all(answer.as_bytes()).await.is_err() {
                    break;
                }
                let mut line = String::new();
                if stream.read_line(&mut line).await.unwrap_or_default() == 0 {
                    break;
                }
                said += &line;
                answer = match line.trim_end() {
                    "." => "250 thanks\r\n",
                    _ if is_content => "",
                    "DATA" => "354 go on\r\n",
                    "QUIT" => "221 bye\r\n",
                    _ => "250 fine\r\n",
                };
                is_content = (is_content || line.starts_with("DATA")) && line.trim_end() != ".";
            }
            let _ = sender.send(said);
        }
    });
    Ok((port, receiver))
}

#[test]
fn people_get_mails() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(true)).await?;
        let operator = app.user("olga", "operator", "prod-core").await?;
        let uri = "/api/v1/notices/mail";
        let (port, mut mails) = mail_server().await?;
        let settings = |change: &[(&str, Value)]| -> Result<Value, TestError> {
            let mut settings: Value = serde_json::from_str(
                r#"{"server": "127.0.0.1", "security": "none", "from": "whiter@example.com",
                    "to": ["Ann <ann@example.com>", "bob@example.com"]}"#,
            )?;
            let fields = settings.as_object_mut().ok_or("no object")?;
            fields.insert("port".to_owned(), Value::from(port));
            for (name, value) in change {
                fields.insert((*name).to_owned(), value.clone());
            }
            Ok(settings)
        };
        for wrong in [
            settings(&[("to", Value::Array(Vec::new()))])?,
            settings(&[("to", Value::from(vec!["a\r\nBcc: x@example.com"]))])?,
            settings(&[("from", Value::from("nobody"))])?,
            settings(&[("server", Value::from("a b"))])?,
            settings(&[
                ("username", Value::from("me")),
                ("password", Value::from("x")),
            ])?,
            settings(&[
                ("username", Value::from("me")),
                ("security", Value::from("tls")),
            ])?,
        ] {
            let sent = wrong.to_string();
            let (status, _) = app.send(Method::PUT, uri, &app.admin, Some(wrong)).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{sent}");
        }
        let test = format!("{uri}/test");
        let (status, _) = app.send(Method::POST, &test, &app.admin, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        for (method, path) in [
            (Method::GET, uri),
            (Method::DELETE, uri),
            (Method::POST, &test),
        ] {
            let (status, _) = app.send(method, path, &operator, None).await?;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }

        let (status, body) = app
            .send(Method::PUT, uri, &app.admin, Some(settings(&[])?))
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = app.send(Method::POST, &test, &app.admin, None).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let mail = mails.recv().await.ok_or("no mail")?;
        assert!(mail.contains("RCPT TO:<bob@example.com>"), "{mail}");

        ask_for_approval(&app, &operator).await?;
        let mail = tokio::time::timeout(Duration::from_secs(10), mails.recv()).await?;
        let mail = mail.ok_or("no mail")?;
        assert!(
            mail.contains("Warning: olga waits for an approval"),
            "{mail}"
        );

        // Passwords are kept for the server they belong to, and nobody sees them again.
        let account = [
            ("security", Value::from("tls")),
            ("username", Value::from("me")),
        ];
        let mut with_password = account.to_vec();
        with_password.push(("password", Value::from("very secret")));
        let (status, body) = app
            .send(
                Method::PUT,
                uri,
                &app.admin,
                Some(settings(&with_password)?),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.to_string().contains("secret"));
        let mut critical = account.to_vec();
        critical.push(("critical_only", Value::from(true)));
        let (status, _) = app
            .send(Method::PUT, uri, &app.admin, Some(settings(&critical)?))
            .await?;
        assert_eq!(status, StatusCode::OK);
        critical.push(("server", Value::from("mail.example.com")));
        let (status, _) = app
            .send(Method::PUT, uri, &app.admin, Some(settings(&critical)?))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // This server does not speak TLS, which has to be visible.
        let (status, _) = app.send(Method::POST, &test, &app.admin, None).await?;
        assert_eq!(status, StatusCode::CONFLICT);
        let (_, view) = app.send(Method::GET, uri, &app.admin, None).await?;
        assert!(view.get("problem").is_some_and(Value::is_string), "{view}");
        let (status, _) = app.send(Method::DELETE, uri, &app.admin, None).await?;
        assert_eq!(status, StatusCode::OK);
        let (_, view) = app.send(Method::GET, uri, &app.admin, None).await?;
        assert_eq!(view.get("settings"), Some(&Value::Null));
        Ok(())
    })
}
