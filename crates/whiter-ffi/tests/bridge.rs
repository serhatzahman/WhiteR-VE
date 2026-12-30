//! What the phone does, against a cluster in memory.

#[path = "../../whiter-iac/tests/iac/common.rs"]
mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;
use whiter_client::{ApiRequest, Method};

use common::{Server, TestResult, approve_everything, run};
use whiter_ffi::{
    Action, ActionWatcher, BridgeError, Change, Happening, Kind, Metric, NetworkLink, NewWorkload,
    PastRange, Profile, QuestionKind, Role, SnapshotPhase, SourceFile, Status, Upkeep, Urgency,
    WorkloadSource, check_tunnel, log_in, resume,
};

#[derive(Default)]
struct Watcher {
    shares: Mutex<Vec<Option<f32>>>,
    asked: AtomicBool,
}

impl ActionWatcher for Watcher {
    fn working(&self, share: Option<f32>) {
        let mut shares = self.shares.lock().unwrap_or_else(PoisonError::into_inner);
        shares.push(share);
    }

    fn awaits_approval(&self) {
        self.asked.store(true, Ordering::SeqCst);
    }
}

fn profile(server: &Server) -> Profile {
    Profile {
        name: "test".to_owned(),
        addresses: vec![server.endpoint.clone()],
        certificate: None,
        tunnel: None,
    }
}

fn image() -> SourceFile {
    SourceFile {
        file: "debian.qcow2".to_owned(),
        title: "Debian".to_owned(),
        version: None,
        size: 1,
        catalog_id: None,
    }
}

fn machine(vmid: u32, source: WorkloadSource) -> NewWorkload {
    NewWorkload {
        source,
        vmid,
        name: format!("w-{vmid}"),
        project: "web".to_owned(),
        host: None,
        vcpus: 2,
        memory_mib: 2048,
        disk_gib: 20,
        pool: "local".to_owned(),
        bridge: Some("vmbr0".to_owned()),
        vlan: Some(100),
        is_windows: false,
        has_vtpm: false,
        user: Some("whiter".to_owned()),
        ssh_keys: Vec::new(),
        password: None,
        tailscale_key: None,
        start: true,
    }
}

#[test]
fn a_login_lasts_until_it_ends() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let try_in = |password: &str| {
            let password = password.to_owned();
            log_in(profile(&server), "admin".to_owned(), password, None)
        };
        let refused = try_in("wrong-password").await;
        assert!(matches!(
            refused,
            Err(BridgeError::Refused { status: 401, .. })
        ));
        let login = try_in("admin-secret-password").await?;
        assert_eq!(login.user.role, Role::Admin);

        let again = resume(profile(&server), login.token).await?;
        assert_eq!(again.state().await?.name, "test");
        let stale = resume(profile(&server), "stale".to_owned()).await?;
        assert!(matches!(stale.state().await, Err(BridgeError::LoggedOut)));

        let nowhere = Profile {
            addresses: vec!["http://127.0.0.1:1".to_owned()],
            ..profile(&server)
        };
        let answer = log_in(nowhere, "a".to_owned(), "b".to_owned(), None).await;
        assert!(matches!(answer, Err(BridgeError::Unreachable { .. })));
        Ok(())
    })
}

#[test]
fn a_phone_can_join_a_tunnel() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let cluster = resume(profile(&server), server.token.clone()).await?;
        let join = |tunnel: &str, address: &str| {
            cluster.join_tunnel(tunnel.to_owned(), "phone".to_owned(), address.to_owned())
        };
        assert!(join("wg0", "home.example.com").await.is_err());
        let body = Value::from_iter([
            ("address", Value::from("10.8.0.1/24")),
            ("listen_port", Value::from(51820)),
        ]);
        let request = ApiRequest::new(Method::PUT, &["wireguard", "wg0"]).body(body);
        server.client.call(&request).await?;

        assert!(join("wg0", "not a name:port").await.is_err());
        let access = join("wg0", "home.example.com").await?;
        assert!(access.address.starts_with("http://10.8.0.1:"));
        assert!(
            access
                .configuration
                .contains("Endpoint = home.example.com:51820")
        );
        check_tunnel(access.configuration.clone())?;
        assert!(check_tunnel("[Interface]".to_owned()).is_err());
        let second = join("wg0", "home.example.com").await?;
        assert!(second.configuration.contains("Address = 10.8.0.3/32"));
        let tunnels = cluster.tunnels().await?;
        assert_eq!(tunnels.first().map(|tunnel| tunnel.peers.len()), Some(2));

        // Addresses that are not in the tunnel are reached without it.
        let profile = Profile {
            tunnel: Some(access.configuration),
            ..profile(&server)
        };
        let inside = resume(profile, server.token.clone()).await?;
        assert_eq!(inside.state().await?.name, "test");
        let live = inside.watch().await?;
        assert!(matches!(live.next().await?, Some(Change::Load { .. })));
        Ok(())
    })
}

#[test]
fn another_address_is_found_without_a_new_login() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let gone = Profile {
            addresses: vec!["http://127.0.0.1:1".to_owned()],
            ..profile(&server)
        };
        let cluster = resume(gone.clone(), server.token.clone()).await?;
        assert!(cluster.state().await.is_err());
        cluster.reconnect(gone).await?;
        assert!(cluster.state().await.is_err());

        let mut both = profile(&server);
        both.addresses.insert(0, "http://127.0.0.1:1".to_owned());
        cluster.reconnect(both).await?;
        assert_eq!(cluster.address(), server.endpoint);
        assert_eq!(cluster.state().await?.name, "test");
        Ok(())
    })
}

#[test]
fn workloads_are_made_and_controlled() -> TestResult {
    run(async {
        let server = Server::start(true).await?;
        let cluster = resume(profile(&server), server.token.clone()).await?;
        let watcher = Arc::new(Watcher::default());
        let live = cluster.watch().await?;
        assert!(matches!(live.next().await?, Some(Change::Load { .. })));

        let options = cluster.create_options().await?;
        assert_eq!(options.free_vmid, 100);
        assert!(options.projects.contains(&"web".to_owned()));
        let container = WorkloadSource::Container { template: image() };
        let system = WorkloadSource::Image { image: image() };
        for (vmid, source) in [
            (100, WorkloadSource::Empty),
            (101, container),
            (102, system),
        ] {
            cluster
                .create(machine(vmid, source), Arc::clone(&watcher) as _)
                .await?;
        }
        let made = cluster.workloads().await?;
        let kinds: Vec<_> = made.iter().map(|known| (known.vmid, known.kind)).collect();
        assert_eq!(
            kinds,
            [(100, Kind::Vm), (101, Kind::Container), (102, Kind::Vm)]
        );
        for one in &made {
            assert_eq!(one.networks, ["vmbr0"], "{}", one.name);
            assert!(!one.uses_host_network);
            let disks: Vec<_> = one.disks.iter().map(|disk| disk.size >> 30).collect();
            assert_eq!(disks, [20]);
        }
        // Other things happen as well.
        while !matches!(live.next().await?, Some(Change::Workloads)) {}

        let act = |action| cluster.run(action, Arc::clone(&watcher) as _);
        act(Action::Snapshot {
            vmid: 102,
            name: Some("first".to_owned()),
            description: "before the update".to_owned(),
        })
        .await?;
        let known = cluster.details(102).await?.snapshots;
        let known: Vec<_> = known.iter().map(|one| (&*one.name, one.phase)).collect();
        assert_eq!(known, [("first", SnapshotPhase::Ready)]);

        // Someone else has to agree.
        let colleague = server.colleague().await?;
        let approvals = tokio::spawn(approve_everything(colleague, 7));
        act(Action::Isolate { vmid: 100 }).await?;
        assert!(watcher.asked.load(Ordering::SeqCst));
        let status = async || -> Result<_, BridgeError> {
            let known = cluster.workloads().await?;
            Ok(known.first().map(|known| known.status))
        };
        assert_eq!(status().await?, Some(Status::Isolated));
        act(Action::Release { vmid: 100 }).await?;
        assert_ne!(status().await?, Some(Status::Isolated));
        // Into the recycle bin, back again, and then away for good.
        let delete = || Action::Delete {
            vmid: 101,
            keep_days: Some(7),
        };
        act(delete()).await?;
        let binned = cluster.deleted().await?;
        let binned: Vec<_> = binned.iter().map(|one| (one.vmid, one.kind)).collect();
        assert_eq!(binned, [(101, Kind::Container)]);
        let what = Upkeep::RestoreDeleted { vmid: 101 };
        act(Action::Upkeep { what }).await?;
        assert!(cluster.deleted().await?.is_empty());
        assert_eq!(cluster.workloads().await?.len(), 3);
        act(delete()).await?;
        act(Action::Purge { vmid: 101 }).await?;
        assert!(cluster.deleted().await?.is_empty());
        let shield = cluster.backup_shield().await?;
        assert_eq!((shield.missing, shield.good), (2, 0));
        let exposed: Vec<u32> = shield.exposed.iter().map(|one| one.vmid).collect();
        assert_eq!(exposed, [100, 102]);
        let (vmid, name) = (102, "first".to_owned());
        act(Action::Stop { vmid, force: true }).await?;
        act(Action::RestoreSnapshot {
            vmid,
            name: name.clone(),
        })
        .await?;
        act(Action::DeleteSnapshot { vmid, name }).await?;
        assert!(cluster.details(vmid).await?.snapshots.is_empty());
        let approved = approvals.await??;
        assert_eq!(
            approved,
            [
                "workload.isolate",
                "workload.delete",
                "workload.delete",
                "workload.delete",
                "workload.stop",
                "workload.restore_snapshot",
                "workload.delete_snapshot"
            ]
        );
        cluster.workload_past(vmid, PastRange::Day).await?;
        let past = cluster.hosts_past(PastRange::Hour).await?;
        assert_eq!(past.until - past.since, 60 * 60);

        let summary = cluster.summary().await?;
        assert_eq!((summary.total, summary.open_approvals), (2, 0));
        let details = cluster.details(100).await?;
        assert!(!details.audit.is_empty());
        let missing = act(Action::Start { vmid: 999 }).await;
        assert!(matches!(
            missing,
            Err(BridgeError::Refused { status: 404, .. })
        ));
        Ok(())
    })
}

#[test]
fn requests_of_others_are_answered() -> TestResult {
    run(async {
        let server = Server::start(true).await?;
        let cluster = resume(profile(&server), server.token.clone()).await?;
        let empty = machine(100, WorkloadSource::Empty);
        cluster.create(empty, Arc::new(Watcher::default())).await?;
        let access = cluster.listen("Phone\n".to_owned()).await?;
        let phone = resume(profile(&server), access.token).await?;
        assert_eq!(phone.notices(0, 0).await?.last, 0);
        assert!(matches!(
            phone.workloads().await,
            Err(BridgeError::Refused { status: 403, .. })
        ));

        let colleague = server.colleague().await?;
        let workload = colleague.workload(100).await?;
        let wanted = tokio::spawn(async move {
            let consent = whiter_client::Consent {
                wait: Duration::from_secs(30),
                always: false,
            };
            let stop = whiter_client::Guarded::delete(&workload);
            colleague.call_guarded(&stop, consent, |_| {}).await
        });
        let news = phone.notices(0, 20).await?;
        let heard = news.notices.first().ok_or("nothing was heard")?;
        assert_eq!((news.last, heard.urgency), (1, Urgency::Warning));
        assert!(
            matches!(&heard.what, Happening::ApprovalWaiting { action, .. } if action == "workload.delete"),
            "{heard:?}"
        );
        let ticket = loop {
            if let Some(ticket) = cluster.approvals().await?.pop() {
                break ticket;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(
            (ticket.requested_by.as_str(), ticket.action.as_str()),
            ("colleague", "workload.delete")
        );
        cluster.deny(ticket.id).await?;
        assert!(wanted.await?.is_err());
        assert!(cluster.approvals().await?.is_empty());
        assert_eq!(cluster.workloads().await?.len(), 1);

        phone.stop_listening(access.id).await?;
        let ended = phone.notices(0, 0).await;
        assert!(matches!(ended, Err(BridgeError::LoggedOut)), "{ended:?}");
        Ok(())
    })
}

#[test]
fn settings_are_changed() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let cluster = resume(profile(&server), server.token.clone()).await?;
        let act = |action| cluster.run(action, Arc::new(Watcher::default()));
        act(Action::AddAlert {
            project: "web".to_owned(),
            metric: Metric::Temperature,
            threshold: 70.0,
            duration_secs: 60,
        })
        .await?;
        let mut alerts = cluster.alerts().await?;
        assert_eq!(alerts.len(), 1);
        let id = alerts.pop().map(|alert| alert.id).unwrap_or_default();
        act(Action::DeleteAlert { id }).await?;
        assert!(cluster.alerts().await?.is_empty());

        assert!(cluster.projects().await?.contains(&"web".to_owned()));
        assert!(cluster.tokens().await?.is_empty());
        assert!(cluster.repositories().await?.is_empty());
        let body = Value::from_iter([
            ("description", Value::from("lab")),
            ("address", Value::from("10.20.0.1/24")),
            ("nat", Value::from(true)),
        ]);
        let request = ApiRequest::new(Method::PUT, &["networks", "vmbr9"]).body(body);
        server.client.call(&request).await?;
        let networks = cluster.networks().await?;
        let made = networks.iter().find(|network| network.name == "vmbr9");
        assert!(made.is_some_and(|network| {
            network.link == NetworkLink::Internal && network.has_nat && !network.is_vlan_aware
        }));
        assert!(cluster.publications().await?.is_empty());
        cluster.tunnels().await?;
        cluster.tasks().await?;
        cluster.energy().await?;

        let (old, new) = ("admin-secret-password", "another-secret-password");
        cluster
            .change_password(old.to_owned(), new.to_owned())
            .await?;
        let ended = cluster.workloads().await;
        assert!(matches!(ended, Err(BridgeError::LoggedOut)), "{ended:?}");
        Ok(())
    })
}

#[test]
fn applications_are_installed() -> TestResult {
    run(async {
        let server = Server::start(true).await?;
        let cluster = resume(profile(&server), server.token.clone()).await?;
        let apps = cluster.apps().await?;
        let app = apps.iter().find(|app| app.id == "jellyfin");
        let app = app.ok_or("there is no jellyfin")?;
        let answers = app.questions.iter().map(|question| {
            let answer = match question.kind {
                QuestionKind::Password => Some("a-long-password".to_owned()),
                QuestionKind::Timezone => Some("Europe/Istanbul".to_owned()),
                _ => question.proposal.clone(),
            };
            (question.name.clone(), answer.unwrap_or_default())
        });
        let install = Action::InstallApp {
            app: app.id.clone(),
            name: "films".to_owned(),
            project: "web".to_owned(),
            host: None,
            pool: "local".to_owned(),
            disk_gib: 20,
            values: answers.collect(),
        };
        cluster.run(install, Arc::new(Watcher::default())).await?;
        let installed = cluster.installed_apps().await?;
        let known = installed.first().ok_or("nothing is installed")?;
        assert_eq!(known.app, "jellyfin");
        assert!(known.links.iter().all(|link| link.is_page));
        let labels = Action::SetLabels {
            vmid: known.vmid,
            tags: vec!["home".to_owned()],
            notes: "Films of the family".to_owned(),
        };
        cluster.run(labels, Arc::new(Watcher::default())).await?;
        let labelled = cluster.workloads().await?;
        let found = labelled.iter().find(|one| one.vmid == known.vmid);
        let found = found.ok_or("the application is gone")?;
        assert_eq!(found.tags, ["home"]);
        assert_eq!(found.notes, "Films of the family");
        assert!(cluster.app_updates().await?.is_empty());
        let update = Action::UpdateStack {
            vmid: known.vmid,
            safe: false,
        };
        cluster.run(update, Arc::new(Watcher::default())).await?;
        Ok(())
    })
}
