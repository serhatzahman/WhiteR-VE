//! A small cluster for tests and for pictures of the pages.

use serde::de::DeserializeOwned;
use whiter_client::{ClusterProfile, LiveEvent, Profiles, UserPublicView, WhiteRClient};
use whiter_core::{
    ClusterNode, HistoryPoint, HistoryRange, HistoryView, Traffic, Workload, WorkloadUsage,
};

use crate::app::{App, Paths};
use crate::data::{Details, Loaded};
use crate::i18n::Language;
use crate::prefs::Preferences;
use crate::session::Session;

const WORKLOADS: &str = include_str!("sample/workloads.json");
const CLUSTER: &str = include_str!("sample/cluster.json");

/// One part of the sample.
fn part<T: DeserializeOwned>(content: &str, name: &str) -> Result<T, String> {
    let all: serde_json::Value = serde_json::from_str(content).map_err(|err| err.to_string())?;
    let part = all.get(name).cloned().unwrap_or_default();
    serde_json::from_value(part).map_err(|err| format!("{name}: {err}"))
}

pub fn node(name: &str, cpu_usage_pct: f32) -> ClusterNode {
    ClusterNode {
        name: name.to_owned(),
        cpu_usage_pct,
        memory_used_mib: 83_000,
        memory_total_mib: 131_072,
        maintenance_mode: false,
        active_zfs_boot_env: "rpool/ROOT/whiter-1".to_owned(),
        smart_health_pct: 97,
        disk_iops: 1_240.0,
    }
}

pub fn workloads() -> Vec<Workload> {
    serde_json::from_str(WORKLOADS).unwrap_or_default()
}

/// Someone who may do everything is logged in to a cluster with two hosts.
pub fn app() -> App {
    let nowhere = std::env::temp_dir().join(format!("whiter-{}", uuid::Uuid::new_v4()));
    let paths = Paths {
        preferences: nowhere.join("desktop.json"),
        clusters: nowhere.join("clusters.toml"),
    };
    let prefs = Preferences {
        language: Language::Tr,
        ..Preferences::default()
    };
    let mut app = App::new(prefs, paths, Profiles::default());
    let profile = ClusterProfile {
        name: "whiter-prod-01".to_owned(),
        endpoints: vec!["https://10.0.0.11:8006".to_owned()],
        tls_sha256_pin: Some("ab".repeat(32)),
    };
    let user: Result<UserPublicView, _> = part(CLUSTER, "user");
    if let (Ok(client), Ok(user)) = (WhiteRClient::new(&profile), user) {
        app.enter_for_test(Session { client, user });
    }
    fill(&mut app);
    app
}

macro_rules! load {
    ($app:ident: $($topic:ident = $name:literal),+ $(,)?) => {
        $($app.data.put(Loaded::$topic(part(CLUSTER, $name)));)+
    };
}

fn fill(app: &mut App) {
    app.data.put(Loaded::Workloads(Ok(workloads())));
    load!(app:
        Cluster = "cluster", Quotas = "quotas", Pools = "pools", Health = "health",
        Energy = "energy", Alerts = "alerts", Notices = "notices", Secrets = "secrets", Approvals = "approvals",
        Audit = "audit", Tasks = "tasks", Networks = "networks", Tunnels = "tunnels",
        Tailnet = "tailnet", Routes = "routes", Tokens = "tokens",
        Repositories = "repositories", Plans = "plans", Recoveries = "recoveries",
        Schedules = "schedules", Environments = "environments", Library = "library",
        Catalog = "catalog", Apps = "apps", Installed = "installed",
    );
    for step in 0..crate::data::HISTORY {
        let wave = (step as f32 / 9.0).sin();
        let mut nodes = vec![
            node("pve-01", 38.0 + wave * 22.0),
            node("pve-02", 21.0 - wave * 9.0),
        ];
        for (index, node) in nodes.iter_mut().enumerate() {
            node.disk_iops = 900.0 + wave * 640.0 + index as f32 * 300.0;
        }
        let usage = workloads().into_iter().map(|workload| WorkloadUsage {
            vmid: workload.vmid,
            // Of one processor, like the server says it.
            cpu_pct: (6.0 + (workload.vmid % 7) as f32 * 11.0) * f32::from(workload.vcpus),
            memory_mib: workload.memory.to_mib() * u64::from(3 + workload.vmid % 6) / 10,
            traffic: Traffic::default(),
        });
        app.data.note(LiveEvent::ClusterSnapshot {
            cluster: "whiter-prod-01".to_owned(),
            nodes,
            workloads_total: 0,
            workloads_running: 0,
            usage: usage.collect(),
        });
    }
    app.data.live.is_connected = true;
    let flows: Result<Vec<_>, _> = part(CLUSTER, "flows");
    app.data.live.flows = flows.unwrap_or_default().into();
    let stored = part(CLUSTER, "backups");
    app.repository = Some(("nas-01".to_owned(), Some(stored.clone())));
    app.selected = Some(100);
    let details = Details {
        addresses: vec!["10.10.0.20".to_owned()],
        services: Vec::new(),
        policy: part(CLUSTER, "policy").ok(),
        snapshots: part(CLUSTER, "snapshots").ok(),
        backups: stored
            .unwrap_or_default()
            .into_iter()
            .map(|stored| ("nas-01".to_owned(), stored))
            .collect(),
        audit: Vec::new(),
    };
    app.details = Some((100, details));
}

/// A day with a quiet night and a pause.
pub fn history() -> HistoryView {
    let range = HistoryRange::Day;
    let step_secs = range.step_secs();
    let since = 1_789_970_400;
    let points = (0..288).filter(|index| !(96..104).contains(index));
    let points = points.map(|index| {
        let hour = index as f32 / 12.0;
        let busy = 0.55 - 0.45 * (hour / 24.0 * std::f32::consts::TAU).cos();
        let noise = 0.5 + 0.5 * (index as f32 * 1.7).sin() * (index as f32 * 0.31).cos();
        let bytes = |scale: f32| ((busy * 0.7 + noise * 0.3) * scale) as u64;
        let traffic = Traffic {
            disk_read: bytes(9e6),
            disk_written: bytes(4e6),
            net_received: bytes(21e5),
            net_sent: bytes(63e5),
        };
        let load = busy * 62.0 + noise * 12.0;
        let at = since + index * step_secs;
        let memory = 5200 + bytes(1400.0);
        HistoryPoint {
            cpu_max_pct: Some(load * 1.25 + 4.0),
            ..HistoryPoint::new(at, load, memory, Some(traffic), Some(70.0 + load))
        }
    });
    HistoryView {
        range,
        step_secs,
        since,
        until: since + range.secs(),
        points: points.collect(),
    }
}

#[test]
fn everything_in_the_sample_can_be_read() {
    let app = app();
    let data = &app.data;
    assert_eq!(
        app.session
            .as_ref()
            .map(|session| session.user.username.as_str()),
        Some("admin")
    );
    assert!(data.workloads.all().iter().any(|known| known.vmid == 100));
    let errors = [
        &data.cluster.error,
        &data.quotas.error,
        &data.pools.error,
        &data.health.error,
        &data.energy.error,
        &data.alerts.error,
        &data.secrets.error,
        &data.approvals.error,
        &data.audit.error,
        &data.tasks.error,
        &data.networks.error,
        &data.tunnels.error,
        &data.tailnet.error,
        &data.routes.error,
        &data.tokens.error,
        &data.repositories.error,
        &data.plans.error,
        &data.recoveries.error,
        &data.schedules.error,
        &data.environments.error,
        &data.library.error,
        &data.catalog.error,
    ];
    let errors: Vec<_> = errors.into_iter().flatten().collect();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(!data.live.flows.is_empty());
    assert!(matches!(&app.repository, Some((_, Some(Ok(stored)))) if !stored.is_empty()));
    assert!(
        app.details
            .is_some_and(|(_, details)| details.policy.is_some() && details.snapshots().count() > 1)
    );
    assert!(
        data.networks
            .all()
            .iter()
            .any(|known| !known.leases.is_empty())
    );
}
