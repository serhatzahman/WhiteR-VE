//! Password policy, token revocation, TOTP enrollment, and login throttling.

use axum::http::{Method, StatusCode};
use chrono::Utc;
use serde_json::Value;
use whiter_api::{AppState, BootstrapAdmin, build_router};
use whiter_core::generate_totp_code;

use crate::support::{
    ADMIN_PASSWORD, TestApp, TestResult, USER_PASSWORD, has_event, json_obj, login, login_token,
    run_async, send_json, test_config, text,
};

fn password_change(current: &str, new: &str) -> Option<Value> {
    Some(json_obj([
        ("current_password", Value::from(current)),
        ("new_password", Value::from(new)),
    ]))
}

#[test]
fn short_jwt_secret_is_rejected() {
    let mut config = test_config(false);
    config.jwt_secret = "x".repeat(31).into();
    let admin = BootstrapAdmin {
        username: "admin",
        password: ADMIN_PASSWORD,
        must_change_password: false,
    };
    assert!(AppState::bootstrap_in_memory(&config, &admin).is_err());
}

#[test]
fn pending_password_change_blocks_everything_else() -> TestResult {
    run_async(async {
        let state = AppState::bootstrap_in_memory(
            &test_config(false),
            &BootstrapAdmin {
                username: "admin",
                password: ADMIN_PASSWORD,
                must_change_password: true,
            },
        )?;
        let router = build_router(state);
        let token = login_token(&router, "admin", ADMIN_PASSWORD).await?;

        for (method, uri) in [
            (Method::GET, "/api/v1/workloads"),
            (Method::GET, "/api/v1/audit"),
            (Method::GET, "/metrics"),
            (Method::GET, "/api/v1/ws"),
            (Method::POST, "/api/v1/ws/ticket"),
            (Method::POST, "/api/v1/auth/totp/enroll"),
        ] {
            let (status, _) = send_json(&router, method, uri, Some(&token), None).await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
        }
        let (status, _) =
            send_json(&router, Method::GET, "/api/v1/health", Some(&token), None).await?;
        assert_eq!(status, StatusCode::OK);

        let change = async |body| {
            send_json(
                &router,
                Method::POST,
                "/api/v1/auth/password",
                Some(&token),
                body,
            )
            .await
        };
        let new_password = "a-brand-new-password";
        let (status, _) = change(password_change("wrong-password", new_password)).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = change(password_change(ADMIN_PASSWORD, ADMIN_PASSWORD)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, user) = change(password_change(ADMIN_PASSWORD, new_password)).await?;
        assert_eq!(status, StatusCode::OK, "{user}");
        assert_eq!(user.get("must_change_password"), Some(&Value::Bool(false)));

        // The change revoked the token it was made with, and the old password.
        let (status, _) = send_json(
            &router,
            Method::GET,
            "/api/v1/workloads",
            Some(&token),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = login(&router, "admin", ADMIN_PASSWORD, None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let token = login_token(&router, "Admin", new_password).await?;
        let (status, _) = send_json(
            &router,
            Method::GET,
            "/api/v1/workloads",
            Some(&token),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        Ok(())
    })
}

#[test]
fn disabling_a_user_revokes_their_token() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let operator = app.user("op", "operator", "prod-core").await?;

        let (status, _) = app
            .post("/api/v1/auth/users/admin/disable", &operator)
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = app
            .post("/api/v1/auth/users/admin/disable", &app.admin)
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = app
            .post("/api/v1/auth/users/nobody/disable", &app.admin)
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, user) = app
            .post("/api/v1/auth/users/op/disable", &app.admin)
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(user.get("disabled"), Some(&Value::Bool(true)));

        let (status, _) = app
            .send(Method::GET, "/api/v1/workloads", &operator, None)
            .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, body) = login(&app.router, "op", USER_PASSWORD, None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(text(&body, "error"), "invalid credentials");

        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "user.disable", "denied"));
        assert!(has_event(&trail, "user.disable", "intent"));
        assert!(has_event(&trail, "user.disable", "succeeded"));
        assert!(has_event(&trail, "auth.login", "failed"));
        Ok(())
    })
}

#[test]
fn administrators_change_accounts_of_others() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        let users = "/api/v1/auth/users";
        let (status, _) = app.send(Method::GET, users, &operator, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let all = app.call(Method::GET, users, None).await?;
        let names = all.as_array().ok_or("no list")?.iter();
        let names: Vec<String> = names.map(|user| text(user, "username")).collect();
        assert_eq!(names, ["admin", "op"]);
        assert!(!all.to_string().contains("argon2"));

        let access = json_obj([
            ("role", Value::from("read_only")),
            ("allowed_projects", Value::from(vec!["web"])),
        ]);
        let own = format!("{users}/admin");
        let refused = app.call(Method::PUT, &own, Some(access.clone())).await;
        assert!(refused.is_err_and(|err| err.starts_with("409")));
        let path = format!("{users}/op");
        let changed = app.call(Method::PUT, &path, Some(access)).await?;
        assert_eq!(text(&changed, "role"), "read_only");
        // What the old token allowed is no longer true.
        let list = "/api/v1/workloads";
        let (status, _) = app.send(Method::GET, list, &operator, None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let reset = json_obj([
            ("password", Value::from("for-one-login")),
            ("forget_second_factor", Value::from(true)),
        ]);
        app.call(Method::POST, &format!("{path}/reset"), Some(reset))
            .await?;
        let (status, _) = login(&app.router, "op", USER_PASSWORD, None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, session) = login(&app.router, "op", "for-one-login", None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            session.pointer("/user/must_change_password"),
            Some(&Value::Bool(true))
        );
        Ok(())
    })
}

#[test]
fn totp_enrollment_takes_two_steps_and_codes_work_once() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        let confirm = async |token: &str, code: &str| {
            app.send(
                Method::POST,
                "/api/v1/auth/totp/confirm",
                token,
                Some(json_obj([("code", Value::from(code))])),
            )
            .await
        };

        let (status, _) = confirm(&operator, "123456").await?;
        assert_eq!(status, StatusCode::CONFLICT, "nothing is pending yet");

        let (status, enrollment) = app.post("/api/v1/auth/totp/enroll", &operator).await?;
        assert_eq!(status, StatusCode::OK);
        let secret = text(&enrollment, "secret_base32");
        whiter_core::validate_totp_secret_base32(&secret)?;

        // Not active before it is confirmed.
        login_token(&app.router, "op", USER_PASSWORD).await?;
        let (status, _) = confirm(&operator, "not-a-code").await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let now = u64::try_from(Utc::now().timestamp())?;
        let confirm_code = generate_totp_code(&secret, now)?;
        let (status, user) = confirm(&operator, &confirm_code).await?;
        assert_eq!(status, StatusCode::OK, "{user}");
        assert_eq!(user.get("mfa_enabled"), Some(&Value::Bool(true)));

        let (status, _) = app
            .send(Method::GET, "/api/v1/workloads", &operator, None)
            .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "old token still works");

        // Missing, already used, and wrong codes are indistinguishable from a wrong password.
        for code in [None, Some(confirm_code.as_str()), Some("abcdef")] {
            let (status, body) = login(&app.router, "op", USER_PASSWORD, code).await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{code:?}");
            assert_eq!(text(&body, "error"), "invalid credentials");
        }

        // The following time step is within the accepted clock skew.
        let next_code = generate_totp_code(&secret, now + 30)?;
        let (status, body) = login(&app.router, "op", USER_PASSWORD, Some(&next_code)).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let token = text(&body, "access_token");
        let (status, _) = login(&app.router, "op", USER_PASSWORD, Some(&next_code)).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "code was accepted twice");

        // A stolen token alone cannot replace the second factor.
        let (status, _) = app.post("/api/v1/auth/totp/enroll", &token).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = app
            .send(
                Method::POST,
                "/api/v1/auth/totp/enroll",
                &token,
                Some(json_obj([("current_password", Value::from(USER_PASSWORD))])),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        Ok(())
    })
}

#[test]
fn repeated_login_failures_are_throttled_per_account() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        app.user("op", "operator", "prod-core").await?;

        for _ in 0..5 {
            let (status, body) = login(&app.router, "op", "wrong-password", None).await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(text(&body, "error"), "invalid credentials");
        }
        // Even the right password, and any spelling of the name, is refused now.
        for name in ["op", " OP "] {
            let (status, _) = login(&app.router, name, USER_PASSWORD, None).await?;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        }
        login_token(&app.router, "admin", ADMIN_PASSWORD).await?;

        let (status, body) = login(&app.router, "no-such-user", "wrong-password", None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(text(&body, "error"), "invalid credentials");
        Ok(())
    })
}

#[test]
fn accounts_cannot_be_created_with_a_totp_secret() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let (status, _) = app
            .send(
                Method::POST,
                "/api/v1/auth/users",
                &app.admin,
                Some(json_obj([
                    ("username", Value::from("op")),
                    ("password", Value::from(USER_PASSWORD)),
                    ("role", Value::from("operator")),
                    ("allowed_projects", Value::from(vec!["prod-core"])),
                    ("totp_secret_base32", Value::from("GEZDGNBVGY3TQOJQ")),
                ])),
            )
            .await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(app.state.store.get_user("op")?.is_none());
        Ok(())
    })
}
