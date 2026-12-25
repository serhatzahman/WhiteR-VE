//! What callers can learn about projects and data they have no access to.

use axum::http::{Method, StatusCode};
use serde_json::Value;

use crate::support::{
    METRICS_TOKEN, TestApp, TestResult, has_event, json_obj, run_async, send_json, test_config,
    vm_spec,
};

#[test]
fn foreign_workloads_look_nonexistent() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        app.add_project("team-a").await?;
        let outsider = app.user("op-a", "operator", "team-a").await?;

        for (method, suffix) in [
            (Method::GET, ""),
            (Method::DELETE, ""),
            (Method::POST, "/start"),
            (Method::POST, "/stop"),
            (Method::POST, "/isolate"),
            (Method::POST, "/unisolate"),
        ] {
            let ask = async |vmid: u32| {
                app.send(
                    method.clone(),
                    &format!("/api/v1/workloads/{vmid}{suffix}"),
                    &outsider,
                    None,
                )
                .await
            };
            let (status, foreign) = ask(100).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {suffix}");
            assert!(!foreign.to_string().contains("prod-core"));
            let (_, missing) = ask(999).await?;
            assert_eq!(
                foreign.to_string().replace("100", "999"),
                missing.to_string()
            );
        }
        assert!(has_event(
            &app.audit_trail().await?,
            "workload.delete",
            "denied"
        ));
        Ok(())
    })
}

#[test]
fn alert_evaluation_is_a_dry_run_for_operators() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let viewer = app.user("viewer", "read_only", "prod-core").await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        let (status, _) = app
            .send(
                Method::POST,
                "/api/v1/alerts",
                &operator,
                Some(json_obj([
                    ("project_id", Value::from("prod-core")),
                    ("metric", Value::from("cpu_pct")),
                    ("threshold", Value::from(80.0)),
                    ("duration_secs", Value::from(30u64)),
                ])),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED);

        let sample = json_obj([
            ("node_name", Value::from("pve-01")),
            ("cpu_pct", Value::from(95.0)),
            ("zfs_capacity_pct", Value::from(1.0)),
            ("nvme_temp_c", Value::from(1.0)),
        ]);
        let evaluate = "/api/v1/alerts/evaluate";
        let mut events = app.state.telemetry_tx.subscribe();
        let (status, _) = app
            .send(Method::POST, evaluate, &viewer, Some(sample.clone()))
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, triggered) = app
            .send(Method::POST, evaluate, &operator, Some(sample))
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(triggered.as_array().map(Vec::len), Some(1));
        assert!(events.try_recv().is_err(), "dry run was broadcast");
        Ok(())
    })
}

#[test]
fn metrics_need_a_token_and_group_their_families() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        let mut second_node = app.state.host_os.sample_local_node()?;
        second_node.name = "second-node".to_owned();
        app.state.store.put_node(&second_node)?;

        let scrape = async |token: Option<&str>| {
            send_json(&app.router, Method::GET, "/metrics", token, None).await
        };
        assert_eq!(scrape(None).await?.0, StatusCode::UNAUTHORIZED);
        assert_eq!(scrape(Some(&operator)).await?.0, StatusCode::FORBIDDEN);
        assert_eq!(scrape(Some(&app.admin)).await?.0, StatusCode::OK);
        assert_eq!(
            scrape(Some("metrics-scrape-token-0124")).await?.0,
            StatusCode::UNAUTHORIZED
        );
        let (status, body) = scrape(Some(METRICS_TOKEN)).await?;
        assert_eq!(status, StatusCode::OK);
        let text = body.as_str().ok_or("metrics are not text")?;

        // Each family is one HELP line, one TYPE line, then all of its samples.
        let mut seen = Vec::new();
        let mut current = "";
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("# HELP ") {
                current = rest.split(' ').next().unwrap_or_default();
                assert!(!seen.contains(&current), "{current} is repeated");
                seen.push(current);
            } else if let Some(rest) = line.strip_prefix("# TYPE ") {
                assert_eq!(rest.split(' ').next(), Some(current));
            } else {
                let name = line.split(['{', ' ']).next().unwrap_or_default();
                assert_eq!(name, current, "sample outside its family");
            }
        }
        for name in [
            "whiter_auth_failures_total",
            "whiter_jit_consumptions_total",
            "whiter_webhook_failures_total",
        ] {
            assert!(seen.contains(&name), "{name} is missing");
        }
        assert_eq!(text.matches("whiter_node_cpu_usage_pct{").count(), 2);
        assert!(text.contains("whiter_auth_failures_total 1\n"));
        Ok(())
    })
}

#[test]
fn audit_log_is_paged_newest_first_for_admins_only() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        let (status, _) = app
            .send(Method::GET, "/api/v1/audit", &operator, None)
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        app.send(
            Method::POST,
            "/api/v1/workloads",
            &operator,
            Some(vm_spec(300, "prod-core", "app-01")),
        )
        .await?;

        let total = app.state.audit.count()?;
        let mut uri = "/api/v1/audit?limit=2".to_owned();
        let mut sequences = Vec::new();
        loop {
            let (status, page) = app.send(Method::GET, &uri, &app.admin, None).await?;
            assert_eq!(status, StatusCode::OK);
            let records = page
                .get("records")
                .and_then(Value::as_array)
                .ok_or("missing records")?;
            assert!(records.len() <= 2);
            sequences.extend(
                records
                    .iter()
                    .filter_map(|record| record.get("sequence").and_then(Value::as_u64)),
            );
            let Some(cursor) = page.get("next_before_seq").and_then(Value::as_u64) else {
                break;
            };
            uri = format!("/api/v1/audit?limit=2&before_seq={cursor}");
        }
        assert_eq!(sequences, (1..=total).rev().collect::<Vec<_>>());
        Ok(())
    })
}
