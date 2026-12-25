//! Broad flows across auth, RBAC, quotas, vault, alerts, JIT, the audit chain, and metrics.

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;
use whiter_core::{HostOsAdapter, HypervisorBackend, WorkloadStatus};

use crate::support::{
    ADMIN_PASSWORD, METRICS_TOKEN, TestApp, TestResult, json_obj, login_token, run_async,
    send_json, test_config,
};

fn json_str_array<const N: usize>(items: [&str; N]) -> Value {
    Value::from(items.to_vec())
}

fn json_u64_array<const N: usize>(items: [u64; N]) -> Value {
    Value::from(items.to_vec())
}

#[test]
fn health_auth_rbac_and_workloads_flow() -> TestResult {
    run_async(async {
        let test_app = TestApp::start(&test_config(false)).await?;
        let app = test_app.router.clone();

        // Public health succeeds without authentication
        let (status, health) = send_json(&app, Method::GET, "/api/v1/health", None, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(health.get("status").and_then(Value::as_str), Some("ok"));
        assert_eq!(
            health.get("hypervisor_backend").and_then(Value::as_str),
            Some("stub-phase1")
        );

        // Protected endpoints reject unauthenticated callers
        let (status, _) = send_json(&app, Method::GET, "/api/v1/workloads", None, None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Invalid password rejected
        let (status, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/auth/login",
            None,
            Some(json_obj([
                ("username", Value::from("admin")),
                ("password", Value::from("wrong-password")),
            ])),
        )
        .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let admin_token = login_token(&app, "admin", ADMIN_PASSWORD).await?;

        // Seed secondary project quota and RBAC users
        let (status, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/quotas",
            Some(&admin_token),
            Some(json_obj([
                ("project_id", Value::from("team-a")),
                ("display_name", Value::from("Team A")),
                ("max_vcpus", Value::from(4u64)),
                ("max_memory_mib", Value::from(4096u64)),
                ("max_storage_gib", Value::from(100u64)),
                ("allowed_vlans", json_u64_array([100])),
            ])),
        )
        .await?;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/auth/users",
            Some(&admin_token),
            Some(json_obj([
                ("username", Value::from("op-a")),
                ("password", Value::from("operator-password-1")),
                ("role", Value::from("operator")),
                ("allowed_projects", json_str_array(["team-a"])),
            ])),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED);

        let (status, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/auth/users",
            Some(&admin_token),
            Some(json_obj([
                ("username", Value::from("viewer")),
                ("password", Value::from("viewer-password-1")),
                ("role", Value::from("read_only")),
                ("allowed_projects", json_str_array(["team-a"])),
            ])),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED);

        let op_token = login_token(&app, "op-a", "operator-password-1").await?;
        let viewer_token = login_token(&app, "viewer", "viewer-password-1").await?;

        // Read-only denied create
        let (status, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/workloads",
            Some(&viewer_token),
            Some(json_obj([
                ("vmid", Value::from(301u64)),
                ("project_id", Value::from("team-a")),
                ("name", Value::from("ro-attempt")),
                ("kind", Value::from("lxc_ct")),
                ("vcpus", Value::from(1u64)),
                (
                    "memory",
                    json_obj([("value", Value::from(512u64)), ("unit", Value::from("MB"))]),
                ),
            ])),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Operator denied cross-project create
        let (status, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/workloads",
            Some(&op_token),
            Some(json_obj([
                ("vmid", Value::from(302u64)),
                ("project_id", Value::from("prod-core")),
                ("name", Value::from("cross-proj")),
                ("kind", Value::from("kvm_vm")),
                ("vcpus", Value::from(1u64)),
                (
                    "memory",
                    json_obj([("value", Value::from(1u64)), ("unit", Value::from("GB"))]),
                ),
            ])),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Operator creates workload inside team-a
        let (status, created) = send_json(
            &app,
            Method::POST,
            "/api/v1/workloads",
            Some(&op_token),
            Some(json_obj([
                ("vmid", Value::from(301u64)),
                ("project_id", Value::from("team-a")),
                ("name", Value::from("app-01")),
                ("kind", Value::from("kvm_vm")),
                ("vcpus", Value::from(3u64)),
                (
                    "memory",
                    json_obj([("value", Value::from(2u64)), ("unit", Value::from("GB"))]),
                ),
                ("auto_start", Value::from(false)),
            ])),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED, "create failed: {created}");

        // Exceeding team-a vCPU quota returns 422
        let (status, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/workloads",
            Some(&op_token),
            Some(json_obj([
                ("vmid", Value::from(302u64)),
                ("project_id", Value::from("team-a")),
                ("name", Value::from("over-quota")),
                ("kind", Value::from("kvm_vm")),
                ("vcpus", Value::from(2u64)),
                (
                    "memory",
                    json_obj([("value", Value::from(512u64)), ("unit", Value::from("MB"))]),
                ),
            ])),
        )
        .await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

        // Start, stop, delete transitions
        let (status, started) = send_json(
            &app,
            Method::POST,
            "/api/v1/workloads/301/start",
            Some(&op_token),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            started.get("status").and_then(Value::as_str),
            Some("running")
        );

        let (status, stopped) = send_json(
            &app,
            Method::POST,
            "/api/v1/workloads/301/stop",
            Some(&op_token),
            Some(json_obj([("force", Value::from(false))])),
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            stopped.get("status").and_then(Value::as_str),
            Some("stopped")
        );

        // Operator sees only team-a workloads
        let (status, list) = send_json(
            &app,
            Method::GET,
            "/api/v1/workloads",
            Some(&op_token),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list.as_array().map(Vec::len), Some(1));

        let (status, _) = send_json(
            &app,
            Method::DELETE,
            "/api/v1/workloads/301",
            Some(&op_token),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK);

        // Audit chain verifies intact after all mutations
        let (status, audit_resp) =
            send_json(&app, Method::GET, "/api/v1/audit", Some(&admin_token), None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            audit_resp
                .get("verification")
                .and_then(|v| v.get("valid"))
                .and_then(Value::as_bool),
            Some(true)
        );
        Ok(())
    })
}

#[test]
fn jit_approval_guards_destructive_delete() -> TestResult {
    run_async(async {
        let test_app = TestApp::start(&test_config(true)).await?;
        let app = test_app.router.clone();
        let admin_token = login_token(&app, "admin", ADMIN_PASSWORD).await?;

        // Delete without JIT returns 428
        let (status, _) = send_json(
            &app,
            Method::DELETE,
            "/api/v1/workloads/100",
            Some(&admin_token),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);

        // Another administrator approves the JIT request
        let workload_id = test_app.workload(100)?.id;
        let approver_token = test_app.user("approver", "admin", "*").await?;
        let (status, jit_req) = send_json(
            &app,
            Method::POST,
            "/api/v1/jit/requests",
            Some(&admin_token),
            Some(json_obj([
                ("project_id", Value::from("prod-core")),
                ("action", Value::from("workload.delete")),
                ("target", Value::from(format!("workload:{workload_id}"))),
                ("ttl_secs", Value::from(300u64)),
            ])),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED);
        let jit_id = jit_req
            .get("id")
            .and_then(Value::as_str)
            .ok_or("missing jit id")?;

        let (status, approved) = send_json(
            &app,
            Method::POST,
            &format!("/api/v1/jit/requests/{jit_id}/approve"),
            Some(&approver_token),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            approved.get("status").and_then(Value::as_str),
            Some("approved")
        );

        // Delete with approved JIT succeeds
        let (status, deleted) = send_json(
            &app,
            Method::DELETE,
            &format!("/api/v1/workloads/100?jit_approval_id={jit_id}"),
            Some(&admin_token),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(deleted.get("vmid").and_then(Value::as_u64), Some(100));

        // Verify audit recorded jit_approved = true
        let (_, audit_resp) =
            send_json(&app, Method::GET, "/api/v1/audit", Some(&admin_token), None).await?;
        let records = audit_resp
            .get("records")
            .and_then(Value::as_array)
            .ok_or("missing records array")?;
        let delete_rec = records
            .iter()
            .find(|r| r.get("action").and_then(Value::as_str) == Some("workload.delete"))
            .ok_or("missing workload.delete audit record")?;
        assert_eq!(
            delete_rec.get("jit_approved").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            audit_resp
                .get("verification")
                .and_then(|v| v.get("valid"))
                .and_then(Value::as_bool),
            Some(true)
        );
        Ok(())
    })
}

#[test]
fn vault_alerts_and_metrics_endpoints() -> TestResult {
    run_async(async {
        let test_app = TestApp::start(&test_config(false)).await?;
        let (state, app) = (test_app.state.clone(), test_app.router.clone());
        let admin_token = login_token(&app, "admin", ADMIN_PASSWORD).await?;

        // Vault stores secret encrypted and never leaks plaintext in responses
        let plaintext = "tskey-auth-very-sensitive-value";
        let (status, vault_resp) = send_json(
            &app,
            Method::POST,
            "/api/v1/vault",
            Some(&admin_token),
            Some(json_obj([
                ("project_id", Value::from("prod-core")),
                ("name", Value::from("tailscale-prod")),
                ("kind", Value::from("tailscale_auth_key")),
                ("secret_value", Value::from(plaintext)),
            ])),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED);
        let post_text = serde_json::to_string(&vault_resp)?;
        assert!(!post_text.contains(plaintext));

        let secret_id_str = vault_resp
            .get("id")
            .and_then(Value::as_str)
            .ok_or("missing secret id")?;
        let secret_id = Uuid::parse_str(secret_id_str)?;

        let (status, vault_list) =
            send_json(&app, Method::GET, "/api/v1/vault", Some(&admin_token), None).await?;
        assert_eq!(status, StatusCode::OK);
        let list_text = serde_json::to_string(&vault_list)?;
        assert!(!list_text.contains(plaintext));

        // Decrypting directly through StateStore recovers original plaintext
        let (_, decrypted) = state
            .store
            .get_secret_plaintext(secret_id)?
            .ok_or("secret not found in store")?;
        assert_eq!(decrypted.as_slice(), plaintext.as_bytes());

        // Create and evaluate alert rule
        let (status, rule) = send_json(
            &app,
            Method::POST,
            "/api/v1/alerts",
            Some(&admin_token),
            Some(json_obj([
                ("project_id", Value::from("prod-core")),
                ("metric", Value::from("cpu_pct")),
                ("threshold", Value::from(80.0)),
                ("duration_secs", Value::from(30u64)),
                ("enabled", Value::from(true)),
            ])),
        )
        .await?;
        assert_eq!(status, StatusCode::CREATED);
        assert!(rule.get("id").is_some());

        let (status, events) = send_json(
            &app,
            Method::POST,
            "/api/v1/alerts/evaluate",
            Some(&admin_token),
            Some(json_obj([
                ("node_name", Value::from("pve-01")),
                ("cpu_pct", Value::from(93.4)),
                ("zfs_capacity_pct", Value::from(50.0)),
                ("nvme_temp_c", Value::from(41.0)),
            ])),
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(events.as_array().map(Vec::len), Some(1));

        // Prometheus /metrics format and counts
        let req = Request::builder()
            .method(Method::GET)
            .uri("/metrics")
            .header(header::AUTHORIZATION, format!("Bearer {METRICS_TOKEN}"))
            .body(Body::empty())?;
        let resp = app.clone().oneshot(req).await?;
        assert_eq!(resp.status(), StatusCode::OK);
        let content_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(content_type.contains("text/plain"));
        let body_text = String::from_utf8(to_bytes(resp.into_body(), 1024 * 1024).await?.to_vec())?;
        assert!(body_text.contains("whiter_workloads_total 1"));
        assert!(body_text.contains("whiter_vault_secrets_total 1"));
        assert!(body_text.contains("whiter_alert_rules_total 1"));
        // Two logins, plus intent and outcome for the secret and for the alert rule.
        assert!(body_text.contains("whiter_audit_records_total 6"));

        // Verify backend trait boundary methods remain accessible via AppState
        let _: Arc<dyn HypervisorBackend> = state.hypervisor;
        let _: Arc<dyn HostOsAdapter> = state.host_os;
        assert_eq!(WorkloadStatus::Running, WorkloadStatus::Running);
        Ok(())
    })
}
