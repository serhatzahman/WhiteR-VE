//! JIT approval tickets guarding destructive workload operations.

use axum::http::{Method, StatusCode};
use serde_json::Value;
use whiter_core::WorkloadStatus;

use crate::support::{
    TestApp, TestError, TestResult, has_event, json_obj, run_async, test_config, text, vm_spec,
};

const PROJECT: &str = "prod-core";

fn ticket_request(action: &str, target: &str) -> Option<Value> {
    Some(json_obj([
        ("project_id", Value::from(PROJECT)),
        ("action", Value::from(action)),
        ("target", Value::from(target)),
    ]))
}

/// Requests a ticket for VM 100 and returns its id.
async fn request_ticket(app: &TestApp, token: &str, action: &str) -> Result<String, TestError> {
    let target = format!("workload:{}", app.workload(100)?.id);
    let (status, ticket) = app
        .send(
            Method::POST,
            "/api/v1/jit/requests",
            token,
            ticket_request(action, &target),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    Ok(text(&ticket, "id"))
}

async fn decide(
    app: &TestApp,
    token: &str,
    id: &str,
    decision: &str,
) -> Result<(StatusCode, Value), TestError> {
    app.post(&format!("/api/v1/jit/requests/{id}/{decision}"), token)
        .await
}

async fn approved_ticket(app: &TestApp, token: &str, action: &str) -> Result<String, TestError> {
    let id = request_ticket(app, token, action).await?;
    let (status, ticket) = decide(app, &app.admin, &id, "approve").await?;
    assert_eq!(status, StatusCode::OK, "{ticket}");
    assert_eq!(text(&ticket, "status"), "approved");
    Ok(id)
}

#[test]
fn sixteen_concurrent_requests_consume_a_ticket_once() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(true)).await?;
        let operator = app.user("op", "operator", PROJECT).await?;
        let id = approved_ticket(&app, &operator, "workload.stop").await?;
        let workload = app.workload(100)?;

        // Directly against the store: every caller races for the ticket itself.
        let tasks: Vec<_> = (0..16)
            .map(|_| {
                let store = app.state.store.clone();
                let ticket = id.parse();
                let target = format!("workload:{}", workload.id);
                std::thread::spawn(move || {
                    let now = chrono::Utc::now().to_rfc3339();
                    ticket.is_ok_and(|ticket| {
                        store
                            .consume_jit_approval(
                                ticket,
                                "op",
                                PROJECT,
                                "workload.stop",
                                &target,
                                &now,
                            )
                            .is_ok()
                    })
                })
            })
            .collect();
        let consumed = tasks
            .into_iter()
            .filter_map(|task| task.join().ok())
            .filter(|consumed| *consumed)
            .count();
        assert_eq!(consumed, 1);

        // Through the API, with a ticket that stays applicable: stop and start in parallel.
        let id = approved_ticket(&app, &operator, "workload.stop").await?;
        let uri = format!("/api/v1/workloads/100/stop?jit_approval_id={id}");
        let mut requests = tokio::task::JoinSet::new();
        for _ in 0..16 {
            let (router, token, uri) = (app.router.clone(), operator.clone(), uri.clone());
            requests.spawn(async move {
                let stopped =
                    crate::support::send_json(&router, Method::POST, &uri, Some(&token), None)
                        .await
                        .map(|(status, _)| status)
                        .map_err(|err| err.to_string());
                // Make the next stop possible again, so only the ticket can prevent it.
                let _ = crate::support::send_json(
                    &router,
                    Method::POST,
                    "/api/v1/workloads/100/start",
                    Some(&token),
                    None,
                )
                .await;
                stopped
            });
        }
        let statuses = requests
            .join_all()
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let succeeded = statuses.iter().filter(|s| **s == StatusCode::OK).count();
        assert_eq!(succeeded, 1, "{statuses:?}");
        assert!(statuses.iter().all(|status| matches!(
            *status,
            StatusCode::OK | StatusCode::PRECONDITION_REQUIRED | StatusCode::CONFLICT
        )));
        Ok(())
    })
}

#[test]
fn self_approval_is_refused_unless_breakglass_is_enabled() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(true)).await?;
        let id = request_ticket(&app, &app.admin, "workload.stop").await?;
        let (status, _) = decide(&app, &app.admin, &id, "approve").await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(has_event(
            &app.audit_trail().await?,
            "jit.approve",
            "denied"
        ));

        let second_admin = app.user("admin-2", "admin", "*").await?;
        let (status, _) = decide(&app, &second_admin, &id, "approve").await?;
        assert_eq!(status, StatusCode::OK);

        let mut config = test_config(true);
        config.allow_self_approve_breakglass = true;
        let app = TestApp::start(&config).await?;
        let id = request_ticket(&app, &app.admin, "workload.stop").await?;
        let (status, _) = decide(&app, &app.admin, &id, "approve").await?;
        assert_eq!(status, StatusCode::OK);
        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "jit.breakglass_approve", "succeeded"));
        assert!(!has_event(&trail, "jit.approve", "succeeded"));
        Ok(())
    })
}

#[test]
fn tickets_say_whether_their_owner_may_approve_them() -> TestResult {
    run_async(async {
        for allowed in [false, true] {
            let mut config = test_config(true);
            config.allow_self_approve_breakglass = allowed;
            let app = TestApp::start(&config).await?;
            let target = format!("workload:{}", app.workload(100)?.id);
            let request = ticket_request("workload.stop", &target);
            let (status, ticket) = app
                .send(Method::POST, "/api/v1/jit/requests", &app.admin, request)
                .await?;
            assert_eq!(status, StatusCode::CREATED, "{ticket}");
            assert_eq!(ticket.get("self_approval"), Some(&Value::from(allowed)));
            let (_, tickets) = app
                .send(Method::GET, "/api/v1/jit/requests", &app.admin, None)
                .await?;
            let listed = tickets.pointer("/0/self_approval");
            assert_eq!(listed, Some(&Value::from(allowed)), "{tickets}");
        }
        Ok(())
    })
}

#[test]
fn every_destructive_operation_needs_its_own_ticket() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(true)).await?;
        let operator = app.user("op", "operator", PROJECT).await?;
        let other = app.user("other", "operator", PROJECT).await?;

        for (method, uri) in [
            (Method::POST, "/api/v1/workloads/100/stop"),
            (Method::POST, "/api/v1/workloads/100/isolate"),
            (Method::DELETE, "/api/v1/workloads/100"),
        ] {
            let (status, _) = app.send(method, uri, &operator, None).await?;
            assert_eq!(status, StatusCode::PRECONDITION_REQUIRED, "{uri}");
        }
        for force in [false, true] {
            let (status, _) = app
                .send(
                    Method::POST,
                    "/api/v1/workloads/100/stop",
                    &operator,
                    Some(json_obj([("force", Value::from(force))])),
                )
                .await?;
            assert_eq!(status, StatusCode::PRECONDITION_REQUIRED, "force={force}");
        }
        assert_eq!(app.workload(100)?.status, WorkloadStatus::Running);

        let stop = |id: &str| format!("/api/v1/workloads/100/stop?jit_approval_id={id}");
        let pending = request_ticket(&app, &operator, "workload.stop").await?;
        let delete_ticket = approved_ticket(&app, &operator, "workload.delete").await?;
        let stop_ticket = approved_ticket(&app, &operator, "workload.stop").await?;
        for (id, token, expected) in [
            (
                "00000000-0000-4000-8000-000000000000",
                &operator,
                StatusCode::PRECONDITION_REQUIRED,
            ),
            (&pending, &operator, StatusCode::PRECONDITION_REQUIRED),
            (&delete_ticket, &operator, StatusCode::PRECONDITION_REQUIRED),
            (&stop_ticket, &other, StatusCode::FORBIDDEN),
            (&stop_ticket, &operator, StatusCode::OK),
        ] {
            let (status, body) = app.post(&stop(id), token).await?;
            assert_eq!(status, expected, "{body}");
        }

        // Used up, even though the workload could be stopped again.
        app.post("/api/v1/workloads/100/start", &operator).await?;
        let (status, _) = app.post(&stop(&stop_ticket), &operator).await?;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);

        // A failed precondition does not cost the ticket.
        let isolate_ticket = approved_ticket(&app, &operator, "workload.isolate").await?;
        let isolate = format!("/api/v1/workloads/100/isolate?jit_approval_id={isolate_ticket}");
        let (status, _) = app.post(&isolate, &operator).await?;
        assert_eq!(status, StatusCode::OK);
        let second = approved_ticket(&app, &operator, "workload.isolate").await?;
        let (status, _) = app
            .post(
                &format!("/api/v1/workloads/100/isolate?jit_approval_id={second}"),
                &operator,
            )
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
        let ticket = app
            .state
            .store
            .get_jit_approval(second.parse()?)?
            .ok_or("ticket is missing")?;
        assert_eq!(ticket.status, whiter_core::JitApprovalStatus::Approved);
        Ok(())
    })
}

#[test]
fn ticket_does_not_apply_to_a_new_workload_with_the_same_vmid() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(true)).await?;
        let operator = app.user("op", "operator", PROJECT).await?;
        let first = approved_ticket(&app, &operator, "workload.delete").await?;
        let second = approved_ticket(&app, &operator, "workload.delete").await?;
        let delete = |id: &str| format!("/api/v1/workloads/100?jit_approval_id={id}");

        let (status, _) = app
            .send(Method::DELETE, &delete(&first), &operator, None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = app
            .send(
                Method::POST,
                "/api/v1/workloads",
                &operator,
                Some(vm_spec(100, PROJECT, "replacement")),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED);

        let (status, _) = app
            .send(Method::DELETE, &delete(&second), &operator, None)
            .await?;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
        assert_eq!(app.workload(100)?.name, "replacement");
        Ok(())
    })
}

#[test]
fn tickets_can_be_listed_denied_and_only_target_existing_workloads() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(true)).await?;
        let operator = app.user("op", "operator", PROJECT).await?;
        let outsider = app.user("outsider", "operator", "team-a").await?;
        let workload_target = format!("workload:{}", app.workload(100)?.id);

        for (action, target, expected) in [
            ("workload.stop", "vm/100", StatusCode::BAD_REQUEST),
            ("workload.stop", "workload:100", StatusCode::BAD_REQUEST),
            (
                "vault.delete",
                workload_target.as_str(),
                StatusCode::BAD_REQUEST,
            ),
            (
                "workload.stop",
                "workload:00000000-0000-4000-8000-000000000000",
                StatusCode::NOT_FOUND,
            ),
        ] {
            let (status, _) = app
                .send(
                    Method::POST,
                    "/api/v1/jit/requests",
                    &operator,
                    ticket_request(action, target),
                )
                .await?;
            assert_eq!(status, expected, "{action} {target}");
        }

        let id = approved_ticket(&app, &operator, "workload.stop").await?;
        let (status, listed) = app
            .send(Method::GET, "/api/v1/jit/requests", &operator, None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed.pointer("/0/id").and_then(Value::as_str), Some(&*id));
        let (_, listed) = app
            .send(Method::GET, "/api/v1/jit/requests", &outsider, None)
            .await?;
        assert_eq!(listed, Value::Array(Vec::new()));

        // Denying also revokes an approval that has not been used yet.
        let (status, _) = decide(&app, &operator, &id, "deny").await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, denied) = decide(&app, &app.admin, &id, "deny").await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text(&denied, "status"), "denied");
        let (status, _) = app
            .post(
                &format!("/api/v1/workloads/100/stop?jit_approval_id={id}"),
                &operator,
            )
            .await?;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
        let (status, _) = decide(&app, &app.admin, &id, "approve").await?;
        assert_eq!(status, StatusCode::CONFLICT);
        Ok(())
    })
}
