//! The history of the host and its workloads through the API.

use std::sync::Arc;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use chrono::Utc;
use serde_json::Value;
use whiter_core::{
    HOST_SERIES, History, HistoryPoint, HistoryRange, NoticeFeed, NoticeKind, SelfFencing,
    pool_series,
};

use crate::support::{TestResult, host, run_async, test_config};

const OF_HOST: &str = "/api/v1/host/history";
const OF_VM: &str = "/api/v1/workloads/100/history";

fn loads(view: &Value) -> Vec<f64> {
    let points = view.get("points").and_then(Value::as_array);
    let points = points.into_iter().flatten();
    points
        .filter_map(|point| point.get("cpu_pct")?.as_f64())
        .collect()
}

#[test]
fn the_past_is_remembered_for_those_who_may_see_it() -> TestResult {
    run_async(async {
        let mut host = host(&test_config(false), None).await?;
        let app = &mut host.app;
        let (status, _) = app.send(Method::GET, OF_HOST, &app.admin, None).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "nobody measures");

        let history = Arc::new(History::in_memory()?);
        app.state.history = Some(Arc::clone(&history));
        app.router = whiter_api::build_router(app.state.clone());
        let vm = app.state.store.get_workload(100)?.ok_or("no VM")?.id;
        let now = u64::try_from(Utc::now().timestamp())?;
        for series in [HOST_SERIES, &vm.to_string(), "deleted"] {
            history.note(series, &HistoryPoint::new(now - 300, 25.0, 100, None, None));
        }
        // The next look at the host ends those minutes and writes them down.
        app.state
            .sample_status(Vec::new(), SelfFencing::Daemon)
            .await?;
        let mut view = Value::Null;
        for _ in 0..100 {
            view = app.call(Method::GET, OF_VM, None).await?;
            if !loads(&view).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(loads(&view), [25.0]);
        assert_eq!(view.get("step_secs"), Some(&Value::from(300)));
        for range in HistoryRange::ALL {
            let uri = format!("{OF_HOST}?range={}", range.as_str());
            let view = app.call(Method::GET, &uri, None).await?;
            assert_eq!(loads(&view), [25.0], "{range:?}");
            assert_eq!(view.get("range"), Some(&Value::from(range.as_str())));
        }
        let mut is_forgotten = false;
        for _ in 0..100 {
            let deleted = history.view("deleted", HistoryRange::Hour, now)?;
            is_forgotten = deleted.points.is_empty();
            if is_forgotten {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(is_forgotten);

        let uri = format!("{OF_VM}?range=century");
        let (status, _) = app.send(Method::GET, &uri, &app.admin, None).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let reader = app.user("reader", "read_only", "prod-core").await?;
        let (status, _) = app.send(Method::GET, OF_VM, &reader, None).await?;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = app.send(Method::GET, OF_HOST, &reader, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        app.add_project("other").await?;
        let stranger = app.user("stranger", "read_only", "other").await?;
        let (status, _) = app.send(Method::GET, OF_VM, &stranger, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        Ok(())
    })
}

#[test]
fn people_hear_in_time_about_pools_that_become_full() -> TestResult {
    const GIB: u64 = 1 << 30;
    run_async(async {
        let mut host = host(&test_config(false), None).await?;
        let app = &mut host.app;
        let history = Arc::new(History::in_memory()?);
        app.state.history = Some(Arc::clone(&history));
        app.router = whiter_api::build_router(app.state.clone());
        let now = u64::try_from(Utc::now().timestamp())?;
        // 100 GiB more every day, and 512 GiB are left.
        for hour in (1..120).rev() {
            let used = 512 * GIB - hour * 100 * GIB / 24;
            let point = HistoryPoint::of_storage(now - hour * 3600, used);
            history.note(&pool_series("local"), &point);
        }
        let pools = app.state.hypervisor.storage_pools().await?;
        app.state
            .sample_status(pools.clone(), SelfFencing::Daemon)
            .await?;
        let mut days = None;
        for _ in 0..100 {
            let listed = app.call(Method::GET, "/api/v1/storage/pools", None).await?;
            days = listed
                .pointer("/0/forecast/full_in_days")
                .and_then(Value::as_u64);
            if days.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(matches!(days, Some(4 | 5)), "{days:?}");
        let is_told = |what: &NoticeKind| matches!(what, NoticeKind::StorageFilling { pool, .. } if pool == "local");
        let mut feed = NoticeFeed::default();
        for _ in 0..100 {
            feed = NoticeFeed::load(app.state.store.as_ref())?;
            if !feed.notices.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(feed.notices.iter().any(|notice| is_told(&notice.what)));
        // Other hosts hear about it with the state of this one.
        let status = app.state.sample_status(pools, SelfFencing::Daemon).await?;
        assert!(status.pools.iter().all(|pool| pool.forecast.is_some()));

        let uri = "/api/v1/storage/pools/local/history?range=week";
        let reader = app.user("reader", "read_only", "prod-core").await?;
        let (status, view) = app.send(Method::GET, uri, &reader, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(view.pointer("/points/0/storage_gib").is_some(), "{view}");
        let uri = "/api/v1/storage/pools/nope/history";
        let (status, _) = app.send(Method::GET, uri, &reader, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        Ok(())
    })
}
