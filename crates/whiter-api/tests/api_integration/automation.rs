//! Policies, vApps, the calendar, energy, and the host itself, on a host of its own.

use std::sync::Arc;
use std::time::Instant;

use axum::http::{Method, StatusCode};
use chrono::{TimeDelta, Utc};
use serde_json::Value;
use whiter_api::AppState;
use whiter_core::{Records, UpsStatus, WorkloadStatus};
use whiter_ha::{EnergyDay, ScheduledAction, WorkloadPolicy};
use whiter_host::SimulatedHost;

use crate::support::{
    ADMIN, TestApp, TestError, TestResult, has_event, json_obj, run_async, test_config, text,
    vm_spec,
};

async fn app(require_jit: bool) -> Result<(TestApp, Arc<SimulatedHost>), TestError> {
    let mut state = AppState::bootstrap_in_memory(&test_config(require_jit), &ADMIN)?;
    let host = Arc::new(SimulatedHost::default());
    state.host = Some(Arc::clone(&host) as _);
    Ok((TestApp::with_state(state).await?, host))
}

async fn add_vms(app: &TestApp, vmids: &[u32]) -> TestResult {
    for vmid in vmids {
        let spec = vm_spec(*vmid, "prod-core", &format!("vm-{vmid}"));
        let (status, body) = app
            .send(Method::POST, "/api/v1/workloads", &app.admin, Some(spec))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    Ok(())
}

async fn finish(app: &TestApp, task: &Value) -> Result<Value, TestError> {
    let uri = format!("/api/v1/tasks/{}", text(task, "id"));
    for _ in 0..200 {
        let (_, task) = app.send(Method::GET, &uri, &app.admin, None).await?;
        if text(&task, "state") != "running" {
            return Ok(task);
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    Err("the task never ended".into())
}

fn statuses(app: &TestApp, vmids: &[u32]) -> Result<Vec<WorkloadStatus>, TestError> {
    vmids
        .iter()
        .map(|vmid| app.workload(*vmid).map(|workload| workload.status))
        .collect()
}

#[test]
fn important_workloads_restart_unless_they_were_stopped_on_purpose() -> TestResult {
    run_async(async {
        let (app, _) = app(false).await?;
        let uri = "/api/v1/workloads/100/policy";
        let policy = json_obj([
            ("high_availability", Value::from(true)),
            ("priority", Value::from("normal")),
        ]);
        let (status, body) = app
            .send(Method::PUT, uri, &app.admin, Some(policy.clone()))
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body.get("wanted"), Some(&Value::from(true)));

        // It ends without anyone asking for it.
        let workload = app.workload(100)?;
        let hypervisor = &app.state.hypervisor;
        let force = whiter_core::StopMode::Force;
        hypervisor.stop_workload(100, workload.id, force, 1).await?;
        app.state.refresh_workloads().await?;
        assert_eq!(app.workload(100)?.status, WorkloadStatus::Stopped);
        app.state.keep_running().await?;
        assert_eq!(app.workload(100)?.status, WorkloadStatus::Running);

        let (status, _) = app.post("/api/v1/workloads/100/stop", &app.admin).await?;
        assert_eq!(status, StatusCode::OK);
        app.state.keep_running().await?;
        assert_eq!(app.workload(100)?.status, WorkloadStatus::Stopped);

        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "workload.start", "succeeded"));
        // Only administrators can push others aside, and others do not even see the workload.
        let user = app.user("otto", "operator", "prod-core").await?;
        let stranger = app.user("olga", "operator", "other").await?;
        let high = json_obj([("priority", Value::from("high"))]);
        for (token, body, expected) in [
            (&user, high, StatusCode::FORBIDDEN),
            (&user, policy.clone(), StatusCode::OK),
            (&stranger, policy, StatusCode::NOT_FOUND),
        ] {
            let (status, _) = app.send(Method::PUT, uri, token, Some(body)).await?;
            assert_eq!(status, expected);
        }
        // Nothing is left of it afterwards.
        let (status, _) = app
            .send(Method::DELETE, "/api/v1/workloads/100", &app.admin, None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert!(app.state.store.records::<WorkloadPolicy>()?.is_empty());
        Ok(())
    })
}

#[test]
fn vapps_start_in_order_and_stop_in_reverse() -> TestResult {
    run_async(async {
        let (app, _) = app(true).await?;
        add_vms(&app, &[201, 202, 203]).await?;
        let member = |vmid: u32, order: u32| {
            json_obj([("vmid", Value::from(vmid)), ("order", Value::from(order))])
        };
        let vapp = |members: Vec<Value>| {
            json_obj([
                ("project_id", Value::from("prod-core")),
                ("name", Value::from("Web shop")),
                ("members", Value::from(members)),
            ])
        };
        let uri = "/api/v1/cluster/vapps";
        let wrong = vapp(vec![member(999, 0)]);
        let (status, _) = app.send(Method::POST, uri, &app.admin, Some(wrong)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let good = vapp(vec![member(203, 2), member(201, 1), member(202, 1)]);
        let (status, created) = app.send(Method::POST, uri, &app.admin, Some(good)).await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let app_uri = format!("{uri}/{}", text(&created, "id"));

        let (status, task) = app.post(&format!("{app_uri}/start"), &app.admin).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{task}");
        assert_eq!(text(&finish(&app, &task).await?, "state"), "completed");
        assert_eq!(
            statuses(&app, &[201, 202, 203])?,
            [WorkloadStatus::Running; 3]
        );

        // One ticket is enough for all of them.
        let stop = format!("{app_uri}/stop");
        let (status, _) = app.post(&stop, &app.admin).await?;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
        let ticket = approved(&app, "vapp.stop", &format!("vapp:{}", text(&created, "id"))).await?;
        let stop = format!("{stop}?jit_approval_id={ticket}");
        let (status, task) = app.post(&stop, &app.admin).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{task}");
        assert_eq!(text(&finish(&app, &task).await?, "state"), "completed");
        assert_eq!(
            statuses(&app, &[201, 202, 203])?,
            [WorkloadStatus::Stopped; 3]
        );
        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "vapp.stop", "succeeded"));

        let stranger = app.user("olga", "operator", "other").await?;
        let (status, _) = app.post(&format!("{app_uri}/start"), &stranger).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        Ok(())
    })
}

/// A ticket of the administrator that another one has approved.
async fn approved(app: &TestApp, action: &str, target: &str) -> Result<String, TestError> {
    let project = if target.starts_with("node:") {
        "*"
    } else {
        "prod-core"
    };
    let request = json_obj([
        ("project_id", Value::from(project)),
        ("action", Value::from(action)),
        ("target", Value::from(target)),
    ]);
    let (status, ticket) = app
        .send(
            Method::POST,
            "/api/v1/jit/requests",
            &app.admin,
            Some(request),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    let id = text(&ticket, "id");
    app.state.store.transition_jit_approval(
        id.parse()?,
        whiter_core::JitApprovalStatus::Pending,
        whiter_core::JitApprovalStatus::Approved,
        "someone-else",
        false,
        &Utc::now().to_rfc3339(),
    )?;
    Ok(id)
}

#[test]
fn the_calendar_does_everything_once() -> TestResult {
    run_async(async {
        let (app, _) = app(true).await?;
        add_vms(&app, &[201, 202]).await?;
        let uri = "/api/v1/cluster/schedules";
        let entry = |name: &str, action: Value| {
            Some(json_obj([
                ("project_id", Value::from("prod-core")),
                ("name", Value::from(name)),
                ("calendar", Value::from("*/5 * * * *")),
                ("timezone", Value::from("Europe/Istanbul")),
                ("action", action),
            ]))
        };
        let action = |what: &str| {
            json_obj([
                ("do", Value::from(what)),
                ("vmids", Value::from(vec![201, 202])),
            ])
        };
        let (status, created) = app
            .send(
                Method::POST,
                uri,
                &app.admin,
                entry("Morning", action("start_workloads")),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert!(!text(&created, "next_run").is_empty());
        // Stopping has to be approved, but only when the entry is made.
        let evening = || entry("Evening", action("stop_workloads"));
        let (status, _) = app.send(Method::POST, uri, &app.admin, evening()).await?;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
        let ticket = approved(&app, "schedule.create", "schedule:Evening").await?;
        let with_ticket = format!("{uri}?jit_approval_id={ticket}");
        let (status, evening) = app
            .send(Method::POST, &with_ticket, &app.admin, evening())
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{evening}");

        let id = text(&created, "id");
        let make_due = |id: &str, minutes: i64| {
            app.state
                .store
                .change_record::<ScheduledAction>(id, |entry| {
                    entry.done_until = Utc::now() - TimeDelta::minutes(minutes);
                    Ok(())
                })
        };
        let wait_for = |wanted: WorkloadStatus| {
            let app = &app;
            async move {
                for _ in 0..200 {
                    if statuses(app, &[201, 202])? == [wanted; 2] {
                        return Ok(());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                Err(TestError::from("the entry was not carried out"))
            }
        };
        make_due(&id, 6)?;
        app.state.lead().await;
        wait_for(WorkloadStatus::Running).await?;
        make_due(&text(&evening, "id"), 6)?;
        app.state.lead().await;
        wait_for(WorkloadStatus::Stopped).await?;
        // Nothing is due any more.
        app.state.lead().await;
        let entry = app.state.store.record::<ScheduledAction>(&id)?;
        let entry = entry.ok_or("the entry is gone")?;
        assert!(Utc::now() - entry.done_until < TimeDelta::minutes(1));
        assert_eq!(statuses(&app, &[201, 202])?, [WorkloadStatus::Stopped; 2]);

        // What was missed long ago is not made up for.
        make_due(&id, 600)?;
        app.state
            .store
            .change_record::<ScheduledAction>(&id, |entry| {
                entry.calendar = format!(
                    "{} {} * * *",
                    0,
                    (Utc::now() - TimeDelta::hours(5)).format("%H")
                );
                entry.timezone = "UTC".to_owned();
                Ok(())
            })?;
        app.state.lead().await;
        let entry = app.state.store.record::<ScheduledAction>(&id)?;
        let problem = entry.and_then(|entry| entry.last_error);
        assert!(problem.is_some_and(|problem| problem.contains("no host")));
        assert_eq!(statuses(&app, &[201, 202])?, [WorkloadStatus::Stopped; 2]);

        // Operators can plan for their projects, but not for hosts.
        let user = app.user("otto", "operator", "prod-core").await?;
        let maintenance = json_obj([
            ("name", Value::from("Patch day")),
            ("calendar", Value::from("0 3 * * 0")),
            ("timezone", Value::from("UTC")),
            (
                "action",
                json_obj([
                    ("do", Value::from("enter_maintenance")),
                    ("node", Value::from(app.state.node.as_str())),
                ]),
            ),
        ]);
        let (status, _) = app
            .send(Method::POST, uri, &user, Some(maintenance.clone()))
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = app
            .send(Method::POST, uri, &app.admin, Some(maintenance))
            .await?;
        assert_eq!(status, StatusCode::CREATED);
        let (_, seen) = app.send(Method::GET, uri, &user, None).await?;
        assert_eq!(seen.as_array().map(Vec::len), Some(2));
        let off = json_obj([("enabled", Value::from(false))]);
        let (status, body) = app
            .send(Method::PUT, &format!("{uri}/{id}"), &user, Some(off))
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.get("next_run"), Some(&Value::Null));
        let (status, _) = app
            .send(Method::DELETE, &format!("{uri}/{id}"), &user, None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        Ok(())
    })
}

#[test]
fn energy_has_a_price() -> TestResult {
    run_async(async {
        let (app, _) = app(false).await?;
        let uri = "/api/v1/cluster/energy";
        let (_, view) = app.send(Method::GET, uri, &app.admin, None).await?;
        let nothing = view.get("kwh").and_then(Value::as_f64);
        assert!(nothing.is_some_and(f64::is_sign_positive), "{view}");
        let today = Utc::now().date_naive();
        let mut day = EnergyDay::new(&app.state.node, today);
        day.add(2500.0, 3600);
        app.state.store.put_record(&day)?;
        let mut old = EnergyDay::new(&app.state.node, today - TimeDelta::days(40));
        old.add(9000.0, 3600);
        app.state.store.put_record(&old)?;
        let price = json_obj([
            ("per_kwh", Value::from(2.0)),
            ("currency", Value::from("TRY")),
        ]);
        let (status, _) = app
            .send(
                Method::PUT,
                &format!("{uri}/price"),
                &app.admin,
                Some(price),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        for (query, kwh) in [("", 2.5), ("?days=60", 11.5)] {
            let (status, view) = app
                .send(Method::GET, &format!("{uri}{query}"), &app.admin, None)
                .await?;
            assert_eq!(status, StatusCode::OK);
            let number = |key: &str| view.get(key).and_then(Value::as_f64).unwrap_or(-1.0);
            assert!((number("kwh") - kwh).abs() < 1e-6, "{view}");
            assert!((number("cost") - kwh * 2.0).abs() < 1e-6, "{view}");
        }
        Ok(())
    })
}

#[test]
fn administrators_look_after_the_host() -> TestResult {
    run_async(async {
        let (app, host) = app(true).await?;
        let environments = "/api/v1/host/boot-environments";
        let new = json_obj([
            ("name", Value::from("updated")),
            ("update", Value::from(true)),
        ]);
        let (status, task) = app
            .send(Method::POST, environments, &app.admin, Some(new))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{task}");
        assert_eq!(text(&finish(&app, &task).await?, "state"), "completed");
        let (status, list) = app
            .post(&format!("{environments}/updated/try"), &app.admin)
            .await?;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert_eq!(list.pointer("/1/next"), Some(&Value::from(true)));
        let (status, _) = app
            .send(
                Method::DELETE,
                &format!("{environments}/initial"),
                &app.admin,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "it is running");

        // The sample VM still runs, so the host cannot restart.
        let node = app.state.node.clone();
        let power = "/api/v1/host/power";
        let reboot = || Some(json_obj([("action", Value::from("reboot"))]));
        let (status, _) = app.send(Method::POST, power, &app.admin, reboot()).await?;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
        let target = format!("node:{node}");
        for (is_empty, expected) in [(false, StatusCode::CONFLICT), (true, StatusCode::OK)] {
            if is_empty {
                let workload = app.workload(100)?;
                let force = whiter_core::StopMode::Force;
                let hypervisor = &app.state.hypervisor;
                hypervisor.stop_workload(100, workload.id, force, 1).await?;
            }
            let ticket = approved(&app, "node.power_off", &target).await?;
            let uri = format!("{power}?jit_approval_id={ticket}");
            let (status, body) = app.send(Method::POST, &uri, &app.admin, reboot()).await?;
            assert_eq!(status, expected, "{body}");
        }
        assert_eq!(host.take_actions(), ["reboot"]);

        let profile = "/api/v1/cluster/host-profiles/base";
        let toml = |text: &str| Some(json_obj([("toml", Value::from(text))]));
        let bad = toml("[packages]\ninstalled = [\"--purge\"]");
        let (status, _) = app.send(Method::PUT, profile, &app.admin, bad).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let good = toml("timezone = \"UTC\"");
        let (status, _) = app.send(Method::PUT, profile, &app.admin, good).await?;
        assert_eq!(status, StatusCode::OK);
        let apply = "/api/v1/host/profiles/base";
        let (status, task) = app.post(apply, &app.admin).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{task}");
        assert_eq!(text(&finish(&app, &task).await?, "state"), "completed");
        assert_eq!(host.take_actions(), ["apply base"]);

        let user = app.user("otto", "operator", "prod-core").await?;
        for uri in [environments, "/api/v1/host/health", "/api/v1/cluster"] {
            let (status, _) = app.send(Method::GET, uri, &user, None).await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
        }
        Ok(())
    })
}

#[test]
fn a_host_ends_in_time_when_the_power_fails() -> TestResult {
    run_async(async {
        let (app, host) = app(false).await?;
        let uri = "/api/v1/host/ups";
        let settings: Value = serde_json::from_str(
            r#"{"source": {"kind": "usb"}, "after_secs": 300, "min_charge_pct": 40,
                "cut_outlets": true}"#,
        )?;
        // A device that does not answer would be no help.
        let (status, body) = app
            .send(Method::PUT, uri, &app.admin, Some(settings.clone()))
            .await?;
        assert!(status.is_server_error(), "{body}");
        let battery = |on_battery, charge| UpsStatus {
            on_battery,
            charge_pct: Some(charge),
            ..UpsStatus::default()
        };
        host.set_ups(battery(false, 100));
        let (status, body) = app
            .send(Method::PUT, uri, &app.admin, Some(settings.clone()))
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let operator = app.user("operator", "operator", "prod-core").await?;
        for method in [Method::GET, Method::PUT, Method::DELETE] {
            let body = (method == Method::PUT).then(|| settings.clone());
            let (status, _) = app.send(method, uri, &operator, body).await?;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }

        let policy = json_obj([("autostart", Value::from(true))]);
        let of_vm = "/api/v1/workloads/100/policy";
        app.send(Method::PUT, of_vm, &app.admin, Some(policy))
            .await?;
        assert_eq!(app.workload(100)?.status, WorkloadStatus::Running);
        host.take_actions();
        host.set_ups(battery(true, 80));
        app.state.watch_power(Instant::now()).await?;
        assert!(host.take_actions().is_empty());
        let (_, view) = app.send(Method::GET, uri, &app.admin, None).await?;
        assert_eq!(
            view.pointer("/status/charge_pct"),
            Some(&Value::from(80)),
            "{view}"
        );
        assert!(view.get("on_battery_secs").is_some());

        host.set_ups(battery(true, 40));
        app.state.watch_power(Instant::now()).await?;
        assert_eq!(host.take_actions(), ["cut outlets", "shut_down"]);
        assert!(app.state.hypervisor.list_running().await?.is_empty());
        // Nothing starts any more, but the workload is still wanted.
        app.state.refresh_workloads().await?;
        app.state.keep_running().await?;
        assert!(app.state.hypervisor.list_running().await?.is_empty());
        let start = "/api/v1/workloads/100/start";
        let (status, _) = app.send(Method::POST, start, &app.admin, None).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        let (_, policy) = app.send(Method::GET, of_vm, &app.admin, None).await?;
        assert_eq!(policy.get("wanted"), Some(&Value::from(true)));

        let (_, notices) = app
            .send(Method::GET, "/api/v1/notices", &app.admin, None)
            .await?;
        let notices = notices.to_string();
        assert!(notices.contains("power_lost") && notices.contains("powering_off"));
        let (status, _) = app.send(Method::DELETE, uri, &app.admin, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(host.take_actions(), ["forget the UPS"]);
        Ok(())
    })
}

#[test]
fn workloads_have_a_place_in_the_row_of_starts() -> TestResult {
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let uri = "/api/v1/workloads/100/policy";
        let policy = |order: Option<u16>, wait: Option<u32>| {
            let mut policy = json_obj([("autostart", Value::from(true))]);
            if let Some(fields) = policy.as_object_mut() {
                if let Some(order) = order {
                    fields.insert("start_order".to_owned(), Value::from(order));
                }
                if let Some(wait) = wait {
                    fields.insert("start_delay_secs".to_owned(), Value::from(wait));
                }
            }
            Some(policy)
        };
        let (status, _) = app
            .send(Method::PUT, uri, &app.admin, policy(Some(1), Some(3601)))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, stored) = app
            .send(Method::PUT, uri, &app.admin, policy(Some(2), Some(30)))
            .await?;
        assert_eq!(status, StatusCode::OK, "{stored}");
        assert_eq!(stored.get("start_order"), Some(&Value::from(2)));
        assert_eq!(stored.get("start_delay_secs"), Some(&Value::from(30)));
        // Programs that know nothing about the row leave it as it is.
        let (_, stored) = app
            .send(Method::PUT, uri, &app.admin, policy(None, None))
            .await?;
        assert_eq!(stored.get("start_order"), Some(&Value::from(2)));
        assert_eq!(stored.get("start_delay_secs"), Some(&Value::from(30)));
        Ok(())
    })
}
