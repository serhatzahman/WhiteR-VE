//! A small cluster for tests and for pictures of the pages.

use serde::de::DeserializeOwned;
use whiter_client::{ClusterProfile, LiveEvent, Profiles, UserPublicView, WhiteRClient};
use whiter_core::{ClusterNode, Workload, WorkloadUsage};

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
        Energy = "energy", Alerts = "alerts", Secrets = "secrets", Approvals = "approvals",
        Audit = "audit", Tasks = "tasks", Networks = "networks", Tunnels = "tunnels",
        Tailnet = "tailnet", Routes = "routes", Tokens = "tokens",
        Repositories = "repositories", Plans = "plans", Recoveries = "recoveries",
        Schedules = "schedules", Environments = "environments", Library = "library",
        Catalog = "catalog",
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
            cpu_pct: 12.0 + (workload.vmid % 7) as f32 * 11.0,
            memory_mib: workload.memory.to_mib() * u64::from(3 + workload.vmid % 6) / 10,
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
        backups: stored
            .unwrap_or_default()
            .into_iter()
            .map(|stored| ("nas-01".to_owned(), stored))
            .collect(),
        audit: Vec::new(),
    };
    app.details = Some((100, details));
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
            .is_some_and(|(_, details)| details.policy.is_some())
    );
}
