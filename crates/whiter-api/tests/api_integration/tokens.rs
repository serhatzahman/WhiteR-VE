//! Access tokens for programs.

use axum::http::{Method, StatusCode};
use serde_json::Value;

use crate::support::{
    TestApp, TestError, TestResult, USER_PASSWORD, has_event, json_obj, login_token, run_async,
    test_config, text, vm_spec,
};

const TOKENS: &str = "/api/v1/auth/tokens";

fn request(scope: &str, extra: &[(&str, Value)]) -> Value {
    let mut body = json_obj([
        ("name", Value::from("script")),
        ("scope", Value::from(scope)),
    ]);
    if let Some(fields) = body.as_object_mut() {
        for (name, value) in extra {
            fields.insert((*name).to_owned(), value.clone());
        }
    }
    body
}

/// Returns the id of a new token, and the token itself.
async fn token(
    app: &TestApp,
    owner: &str,
    scope: &str,
    extra: &[(&str, Value)],
) -> Result<(String, String), TestError> {
    let body = Some(request(scope, extra));
    let (status, created) = app.send(Method::POST, TOKENS, owner, body).await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    Ok((text(&created, "id"), text(&created, "token")))
}

#[test]
fn a_token_can_do_less_than_its_account() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        app.add_project("other").await?;
        let status = |method: Method, uri: &str, token: &str, body: Option<Value>| {
            let (app, uri, token) = (&app, uri.to_owned(), token.to_owned());
            async move {
                app.send(method, &uri, &token, body)
                    .await
                    .map(|sent| sent.0)
            }
        };
        let create = |vmid: u32, project: &str| Some(vm_spec(vmid, project, "w"));
        let workloads = "/api/v1/workloads";

        let (_, reader) = token(&app, &app.admin, "read_only", &[]).await?;
        assert_eq!(status(Method::GET, workloads, &reader, None).await?, 200);
        let refused = status(Method::POST, workloads, &reader, create(300, "prod-core"));
        assert_eq!(refused.await?, StatusCode::FORBIDDEN);

        let projects = [("projects", Value::from(vec!["other"]))];
        let (_, narrow) = token(&app, &app.admin, "admin", &projects).await?;
        for (vmid, project, expected) in [
            (301, "other", StatusCode::CREATED),
            (302, "prod-core", StatusCode::FORBIDDEN),
        ] {
            let sent = status(Method::POST, workloads, &narrow, create(vmid, project));
            assert_eq!(sent.await?, expected);
        }
        let quotas = "/api/v1/audit";
        assert_eq!(status(Method::GET, quotas, &narrow, None).await?, 403);

        // A project that the account itself cannot use does not help.
        let operator = app.user("olga", "operator", "prod-core").await?;
        let (_, stranger) = token(&app, &operator, "admin", &projects).await?;
        let sent = status(Method::POST, workloads, &stranger, create(303, "other"));
        assert_eq!(sent.await?, StatusCode::FORBIDDEN);

        // Nor does it help to have everything.
        let (id, full) = token(&app, &app.admin, "admin", &[]).await?;
        assert_eq!(status(Method::GET, quotas, &full, None).await?, 200);
        for uri in [
            TOKENS.to_owned(),
            "/api/v1/auth/users".to_owned(),
            "/api/v1/auth/password".to_owned(),
            "/api/v1/auth/totp/enroll".to_owned(),
        ] {
            let body = match uri.as_str() {
                TOKENS => request("admin", &[]),
                "/api/v1/auth/users" => json_obj([
                    ("username", Value::from("mallory")),
                    ("password", Value::from(USER_PASSWORD)),
                    ("role", Value::from("admin")),
                    ("allowed_projects", Value::from(vec!["*"])),
                ]),
                "/api/v1/auth/totp/enroll" => json_obj([]),
                _ => json_obj([
                    ("current_password", Value::from("x")),
                    ("new_password", Value::from(USER_PASSWORD)),
                ]),
            };
            let sent = status(Method::POST, &uri, &full, Some(body)).await?;
            assert_eq!(sent, StatusCode::FORBIDDEN, "{uri}");
        }

        // Others only see their own, and cannot delete those of others.
        let (_, listed) = app.send(Method::GET, TOKENS, &operator, None).await?;
        assert_eq!(listed.as_array().map(Vec::len), Some(1));
        assert!(!listed.to_string().contains("secret"), "{listed}");
        let uri = format!("{TOKENS}/{id}");
        assert_eq!(status(Method::DELETE, &uri, &operator, None).await?, 404);
        assert_eq!(status(Method::DELETE, &uri, &full, None).await?, 200);
        assert_eq!(status(Method::GET, workloads, &full, None).await?, 401);
        let wrong = format!("{}0", reader.get(..reader.len() - 1).unwrap_or_default());
        if wrong != reader {
            assert_eq!(status(Method::GET, workloads, &wrong, None).await?, 401);
        }
        Ok(())
    })
}

#[test]
fn a_token_ends_with_the_password_and_the_account() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let workloads = "/api/v1/workloads";
        let operator = app.user("olga", "operator", "prod-core").await?;
        let (_, access) = token(&app, &operator, "operator", &[]).await?;
        let (status, _) = app.send(Method::GET, workloads, &access, None).await?;
        assert_eq!(status, StatusCode::OK);
        let body = json_obj([
            ("current_password", Value::from(USER_PASSWORD)),
            ("new_password", Value::from("another-long-password")),
        ]);
        let uri = "/api/v1/auth/password";
        let (status, body) = app.send(Method::POST, uri, &operator, Some(body)).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, _) = app.send(Method::GET, workloads, &access, None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let operator = login_token(&app.router, "olga", "another-long-password").await?;
        let (_, access) = token(&app, &operator, "operator", &[]).await?;
        app.post("/api/v1/auth/users/olga/disable", &app.admin)
            .await?;
        let (status, _) = app.send(Method::GET, workloads, &access, None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        for days in [0u64, 367] {
            let body = Some(request("operator", &[("days", Value::from(days))]));
            let (status, _) = app.send(Method::POST, TOKENS, &app.admin, body).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        Ok(())
    })
}

#[test]
fn language_models_cannot_approve_and_are_always_marked() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(true)).await?;
        let mcp = [("mcp", Value::from(true))];
        let (_, model) = token(&app, &app.admin, "admin", &mcp).await?;
        let calls = "/api/v1/audit/tool-calls";
        let call = |tool: &str| {
            Some(json_obj([
                ("tool", Value::from(tool)),
                ("target", Value::from("vm/100")),
            ]))
        };
        // The header is not needed.
        let (status, _) = app
            .send(Method::POST, calls, &model, call("get_workload"))
            .await?;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = app.send(Method::POST, calls, &model, call("x\ny")).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let person = app.send(Method::POST, calls, &app.admin, call("get_workload"));
        assert_eq!(person.await?.0, StatusCode::BAD_REQUEST);

        let ticket = json_obj([
            ("project_id", Value::from("prod-core")),
            ("action", Value::from("workload.stop")),
            (
                "target",
                Value::from(format!("workload:{}", app.workload(100)?.id)),
            ),
        ]);
        let operator = app.user("olga", "operator", "prod-core").await?;
        let requests = "/api/v1/jit/requests";
        let (_, ticket) = app
            .send(Method::POST, requests, &operator, Some(ticket))
            .await?;
        let uri = format!("{requests}/{}/approve", text(&ticket, "id"));
        assert_eq!(app.post(&uri, &model).await?.0, StatusCode::FORBIDDEN);
        assert_eq!(app.post(&uri, &app.admin).await?.0, StatusCode::OK);
        let trail = app.audit_trail().await?;
        assert!(
            has_event(&trail, "mcp.get_workload", "succeeded"),
            "{trail:?}"
        );
        assert!(has_event(&trail, "jit.approve", "denied"), "{trail:?}");
        let (_, records) = app
            .send(Method::GET, "/api/v1/audit", &app.admin, None)
            .await?;
        let records = records.get("records").and_then(Value::as_array);
        let marked = records.into_iter().flatten().any(|record| {
            text(record, "action") == "mcp.get_workload"
                && record.get("via_mcp") == Some(&Value::from(true))
        });
        assert!(marked);
        Ok(())
    })
}
