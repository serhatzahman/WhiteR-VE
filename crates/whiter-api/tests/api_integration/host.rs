//! Disks that become storage pools, the bridges of the host, and who may open the web pages.

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::Value;
use tempfile::TempDir;
use whiter_api::{AppState, seed_first_project};
use whiter_core::{
    RedbStateStore, StateStore, UnavailableBackend, VaultArgon2Params, VaultCipher, WebAccess,
    WorkloadStatus,
};
use whiter_host::SimulatedHost;

use crate::support::{
    ADMIN, TestApp, TestError, TestResult, has_event, json_obj, run_async, test_config, text,
    vm_spec,
};

const PROJECT: &str = "prod-core";
const BLANK: &str = "/dev/disk/by-id/simulated-sdb";
const USED: &str = "/dev/disk/by-id/simulated-sdc";
const DISKS: &str = "/api/v1/host/disks";
const POOLS: &str = "/api/v1/host/pools";
const ACCESS: &str = "/api/v1/web/access";

struct Fixture {
    app: TestApp,
    machine: Arc<SimulatedHost>,
    dir: TempDir,
}

impl Fixture {
    async fn new(web_access: Option<WebAccess>) -> Result<Self, TestError> {
        let dir = TempDir::new()?;
        let machine = Arc::new(SimulatedHost::default());
        let mut state = AppState::bootstrap_in_memory(&test_config(false), &ADMIN)?;
        state.host = Some(Arc::clone(&machine) as _);
        state.added_pools = Some(dir.path().join("storage-pools"));
        state.bridges = vec!["vmbr0".to_owned()];
        state.web_access = web_access;
        let app = TestApp::with_state(state).await?;
        Ok(Self { app, machine, dir })
    }

    fn remembered(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("storage-pools")).unwrap_or_default()
    }
}

fn pool(name: &str, disk: &str, erase: bool) -> Option<Value> {
    Some(json_obj([
        ("name", Value::from(name)),
        ("disk", Value::from(disk)),
        ("erase", Value::from(erase)),
    ]))
}

fn access(wanted: &str) -> Option<Value> {
    Some(json_obj([("access", Value::from(wanted))]))
}

#[test]
fn a_disk_that_nothing_uses_becomes_a_storage_pool() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(None).await?;
        let app = &fixture.app;
        let operator = app.user("op", "operator", PROJECT).await?;

        let disks = app.call(Method::GET, DISKS, None).await?;
        assert_eq!(disks.as_array().map(Vec::len), Some(2), "{disks}");
        assert_eq!(disks.pointer("/0/id").and_then(Value::as_str), Some(BLANK));
        assert_eq!(
            disks.pointer("/0/content").and_then(Value::as_str),
            Some("")
        );

        // Disks are a matter of the whole host.
        let (status, _) = app.send(Method::GET, DISKS, &operator, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = app
            .send(Method::POST, POOLS, &operator, pool("tank", BLANK, false))
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Nothing is erased unless that was asked for.
        let (status, body) = app
            .send(Method::POST, POOLS, &app.admin, pool("tank", USED, false))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let (status, _) = app
            .send(Method::POST, POOLS, &app.admin, pool("Tank!", BLANK, false))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let known = app.call(Method::GET, "/api/v1/storage/pools", None).await?;
        let taken = known.pointer("/0/name").and_then(Value::as_str);
        let taken = taken.ok_or("the host has no storage pool")?;
        let (status, body) = app
            .send(Method::POST, POOLS, &app.admin, pool(taken, BLANK, false))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(fixture.machine.take_actions().is_empty());
        assert_eq!(fixture.remembered(), "");

        let (status, made) = app
            .send(Method::POST, POOLS, &app.admin, pool("tank", BLANK, false))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        assert_eq!(text(&made, "location"), "zfs:tank/disks");
        assert_eq!(made.get("restarts"), Some(&Value::from(true)));
        // The service finds the pool when it starts again.
        assert_eq!(fixture.remembered(), "tank=zfs:tank/disks\n");
        assert_eq!(
            fixture.machine.take_actions(),
            [
                format!("create_disk_pool tank {BLANK}"),
                "restart_service".to_owned()
            ]
        );
        let disks = app.call(Method::GET, DISKS, None).await?;
        assert_eq!(disks.as_array().map(Vec::len), Some(1), "{disks}");
        assert_eq!(disks.pointer("/0/id").and_then(Value::as_str), Some(USED));

        let (status, made) = app
            .send(Method::POST, POOLS, &app.admin, pool("archive", USED, true))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        assert_eq!(
            fixture.remembered(),
            "tank=zfs:tank/disks\narchive=zfs:archive/disks\n"
        );
        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "host.create_pool", "succeeded"));
        assert!(has_event(&trail, "host.create_pool", "denied"));
        Ok(())
    })
}

#[test]
fn updates_of_the_operating_system_are_counted() -> TestResult {
    const UPDATES: &str = "/api/v1/host/system-updates";
    run_async(async {
        let fixture = Fixture::new(None).await?;
        let app = &fixture.app;
        let operator = app.user("op", "operator", PROJECT).await?;
        let (status, _) = app.send(Method::GET, UPDATES, &operator, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let found = app.call(Method::GET, UPDATES, None).await?;
        assert_eq!(found.get("pending"), Some(&Value::from(3)), "{found}");
        assert_eq!(found.get("security"), Some(&Value::from(1)));
        let first = found.pointer("/packages/0/name").and_then(Value::as_str);
        assert_eq!(first, Some("openssl"));
        // Counting does not ask the archives, which needs the network.
        assert!(fixture.machine.take_actions().is_empty());
        let now = format!("{UPDATES}?refresh=true");
        app.call(Method::GET, &now, None).await?;
        assert_eq!(fixture.machine.take_actions(), ["refresh_system_updates"]);

        // The checkup warns because one of them closes a security hole.
        let checkup = app.call(Method::GET, "/api/v1/host/checkup", None).await?;
        let findings = checkup.get("findings").and_then(Value::as_array);
        let mut findings = findings.into_iter().flatten();
        let finding = findings.find(|one| text(one, "name") == "system_updates");
        let finding = finding.ok_or("the updates are not part of the checkup")?;
        assert_eq!(text(finding, "status"), "warn", "{finding}");
        assert_eq!(text(finding, "value"), "3");
        assert!(fixture.machine.take_actions().is_empty());
        Ok(())
    })
}

const FOLDERS: &str = "/api/v1/host/network-folders";
const ISCSI: &str = "/api/v1/host/iscsi";

fn folder(name: &str, kind: &str, server: &str, more: &[(&str, Value)]) -> Option<Value> {
    // An export of NFS is a path, and a share has a name.
    let path = if kind == "nfs" {
        "/volume1/machines"
    } else {
        "media/films"
    };
    let mut folder = json_obj([
        ("name", Value::from(name)),
        ("kind", Value::from(kind)),
        ("server", Value::from(server)),
        ("path", Value::from(path)),
    ]);
    for (key, value) in more {
        if let Some(fields) = folder.as_object_mut() {
            fields.insert((*key).to_owned(), value.clone());
        }
    }
    Some(folder)
}

#[test]
fn a_folder_of_another_computer_is_mounted_and_holds_disks() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(None).await?;
        let app = &fixture.app;
        let operator = app.user("op", "operator", PROJECT).await?;
        let pool = [("pool", Value::from(true))];
        let nas = folder("nas", "nfs", "192.168.1.20", &pool);

        let (status, _) = app.send(Method::GET, FOLDERS, &operator, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = app
            .send(Method::POST, FOLDERS, &operator, nas.clone())
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let wrong = [
            folder("Nas!", "nfs", "192.168.1.20", &[]),
            folder("nas", "nfs", "192.168.1.20; rm", &[]),
            // An account needs its password, and NFS takes none.
            folder("nas", "smb", "nas.lan", &[("username", "serhat".into())]),
            folder("nas", "nfs", "nas.lan", &[("username", "serhat".into())]),
            folder("nas", "nfs", "nas.lan", &[("shared", true.into())]),
        ];
        for wrong in wrong {
            let (status, body) = app
                .send(Method::POST, FOLDERS, &app.admin, wrong.clone())
                .await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{wrong:?}: {body}");
        }
        // A server that does not answer leaves nothing behind.
        let away = folder("nas", "nfs", "gone.example", &pool);
        let (status, body) = app.send(Method::POST, FOLDERS, &app.admin, away).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(text(&body, "error").contains("does not answer"), "{body}");
        assert!(fixture.machine.take_actions().is_empty());
        assert_eq!(fixture.remembered(), "");

        let (status, made) = app.send(Method::POST, FOLDERS, &app.admin, nas).await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        let directory = made.pointer("/folder/directory").and_then(Value::as_str);
        assert_eq!(directory, Some("/mnt/whiter/nas"));
        assert_eq!(made.pointer("/folder/connected"), Some(&true.into()));
        let location = made.pointer("/pool/location").and_then(Value::as_str);
        assert_eq!(location, Some("/mnt/whiter/nas/disks"));
        assert_eq!(fixture.remembered(), "nas=/mnt/whiter/nas/disks\n");
        assert_eq!(
            fixture.machine.take_actions(),
            ["add_network_folder nas", "restart_service"]
        );

        // A share with an account, for files only. Its password is not shown again.
        let account = [
            ("username", Value::from("OFFICE\\serhat")),
            ("password", Value::from("a share password")),
        ];
        let films = folder("films", "smb", "nas.lan", &account);
        let (status, made) = app.send(Method::POST, FOLDERS, &app.admin, films).await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        assert!(made.get("pool").is_none(), "{made}");
        assert!(!made.to_string().contains("a share password"));
        assert_eq!(fixture.machine.take_actions(), ["add_network_folder films"]);
        let listed = app.call(Method::GET, FOLDERS, None).await?;
        assert_eq!(listed.as_array().map(Vec::len), Some(2), "{listed}");
        assert!(!listed.to_string().contains("a share password"));

        // Hosts of a cluster that all see the folder share the pool.
        let shared = [("pool", Value::from(true)), ("shared", Value::from(true))];
        let both = folder("both", "nfs", "192.168.1.20", &shared);
        let (status, made) = app.send(Method::POST, FOLDERS, &app.admin, both).await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        assert!(
            fixture
                .remembered()
                .ends_with("both=shared:/mnt/whiter/both/disks\n")
        );
        fixture.machine.take_actions();

        // The disks of workloads would go with the folder.
        let (status, body) = app
            .send(Method::DELETE, &format!("{FOLDERS}/nas"), &app.admin, None)
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let (status, body) = app
            .send(Method::DELETE, &format!("{FOLDERS}/both"), &app.admin, None)
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let (status, _) = app
            .send(Method::DELETE, &format!("{FOLDERS}/none"), &app.admin, None)
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(fixture.machine.take_actions().is_empty());
        let (status, body) = app
            .send(
                Method::DELETE,
                &format!("{FOLDERS}/films"),
                &app.admin,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(
            fixture.machine.take_actions(),
            ["remove_network_folder films"]
        );

        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "host.add_network_folder", "succeeded"));
        assert!(has_event(&trail, "host.add_network_folder", "denied"));
        assert!(has_event(&trail, "host.remove_network_folder", "succeeded"));
        Ok(())
    })
}

#[test]
fn disks_of_a_server_are_reached_over_iscsi() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(None).await?;
        let app = &fixture.app;
        let operator = app.user("op", "operator", PROJECT).await?;
        let discover = format!("{ISCSI}/discover");
        let sessions = format!("{ISCSI}/sessions");
        let portal = |portal: &str| Some(json_obj([("portal", Value::from(portal))]));
        let login = |target: &str, more: &[(&str, &str)]| {
            let mut login = json_obj([
                ("portal", Value::from("192.168.1.20")),
                ("target", Value::from(target)),
            ]);
            for (key, value) in more {
                if let Some(fields) = login.as_object_mut() {
                    fields.insert((*key).to_owned(), Value::from(*value));
                }
            }
            Some(login)
        };

        let (status, _) = app.send(Method::GET, ISCSI, &operator, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let before = app.call(Method::GET, ISCSI, None).await?;
        assert!(text(&before, "initiator").starts_with("iqn."), "{before}");
        assert_eq!(before.pointer("/sessions"), Some(&Value::Array(Vec::new())));

        let (status, _) = app
            .send(Method::POST, &discover, &app.admin, portal("nas lan"))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, found) = app
            .send(Method::POST, &discover, &app.admin, portal("192.168.1.20"))
            .await?;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(found.as_array().map(Vec::len), Some(2), "{found}");
        let disks = found.pointer("/0/target").and_then(Value::as_str);
        let disks = disks.ok_or("no target was found")?.to_owned();
        let archive = found.pointer("/1/target").and_then(Value::as_str);
        let archive = archive.ok_or("only one target was found")?.to_owned();

        let (status, _) = app
            .send(Method::POST, &sessions, &operator, login(&disks, &[]))
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = app
            .send(Method::POST, &sessions, &app.admin, login("disks", &[]))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, session) = app
            .send(Method::POST, &sessions, &app.admin, login(&disks, &[]))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{session}");
        assert_eq!(text(&session, "target"), disks);
        // The server is named with its port, the way the sessions of the host name it.
        assert_eq!(text(&session, "portal"), "192.168.1.20:3260");
        let disk = session.pointer("/disks/0").and_then(Value::as_str);
        assert!(disk.is_some_and(|disk| disk.contains("lun-0")), "{session}");

        // The second one asks who this host is.
        let (status, body) = app
            .send(Method::POST, &sessions, &app.admin, login(&archive, &[]))
            .await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(text(&body, "error").contains("account"), "{body}");
        let half = login(&archive, &[("username", "whiter")]);
        let (status, _) = app.send(Method::POST, &sessions, &app.admin, half).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let account = [("username", "whiter"), ("password", "secret-of-twelve")];
        let (status, session) = app
            .send(
                Method::POST,
                &sessions,
                &app.admin,
                login(&archive, &account),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{session}");
        assert!(!session.to_string().contains("secret-of-twelve"));
        let now = app.call(Method::GET, ISCSI, None).await?;
        let open = now.pointer("/sessions").and_then(Value::as_array);
        assert_eq!(open.map(Vec::len), Some(2), "{now}");

        let gone = format!("{sessions}?portal=192.168.1.20&target={archive}");
        let (status, body) = app.send(Method::DELETE, &gone, &app.admin, None).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (status, _) = app.send(Method::DELETE, &gone, &app.admin, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            fixture.machine.take_actions(),
            [
                format!("log_in_iscsi {disks}"),
                format!("log_in_iscsi {archive}"),
                format!("log_out_iscsi {archive}")
            ]
        );
        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "host.log_in_iscsi", "succeeded"));
        assert!(has_event(&trail, "host.log_out_iscsi", "succeeded"));
        Ok(())
    })
}

fn disks_of(pools: &Value, pool: &str) -> Vec<String> {
    let found = pools.as_array().into_iter().flatten();
    let mut found = found.filter(|known| text(known, "name") == pool);
    let groups = found
        .next()
        .and_then(|pool| pool.get("groups")?.as_array().cloned());
    let disks = groups.into_iter().flatten().flat_map(|group| {
        let disks = group.get("disks").and_then(Value::as_array).cloned();
        disks
            .into_iter()
            .flatten()
            .map(|disk| text(&disk, "device"))
    });
    disks.collect()
}

#[test]
fn pools_get_more_disks_and_lose_them_again() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(None).await?;
        let app = &fixture.app;
        let operator = app.user("op", "operator", PROJECT).await?;
        let (status, _) = app.send(Method::GET, POOLS, &operator, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // The pool that the host starts from is one disk.
        let pools = app.call(Method::GET, POOLS, None).await?;
        let first = "/dev/disk/by-id/simulated-sda-part2";
        assert_eq!(disks_of(&pools, "rpool"), [first]);
        assert_eq!(pools.pointer("/0/system"), Some(&Value::from(true)));
        assert_eq!(text(&pools[0]["groups"][0], "layout"), "disk");

        let disks = "/api/v1/host/pools/rpool/disks";
        let another = |disk: &str, erase: bool| {
            Some(json_obj([
                ("disk", Value::from(disk)),
                ("erase", Value::from(erase)),
            ]))
        };
        let (status, _) = app
            .send(Method::POST, disks, &operator, another(BLANK, false))
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // Nothing is erased unless that was asked for, and options are not names of disks.
        let (status, body) = app
            .send(Method::POST, disks, &app.admin, another(USED, false))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let (status, _) = app
            .send(Method::POST, disks, &app.admin, another("-f", false))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = app
            .send(
                Method::POST,
                "/api/v1/host/pools/nowhere/disks",
                &app.admin,
                another(BLANK, false),
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, pools) = app
            .send(Method::POST, disks, &app.admin, another(BLANK, false))
            .await?;
        assert_eq!(status, StatusCode::OK, "{pools}");
        assert_eq!(disks_of(&pools, "rpool"), [first, BLANK]);
        assert_eq!(text(&pools[0]["groups"][0], "layout"), "mirror");
        // A disk of a pool is not spare any more.
        let spare = app.call(Method::GET, DISKS, None).await?;
        assert_eq!(spare.as_array().map(Vec::len), Some(1), "{spare}");

        let replace = json_obj([
            ("device", Value::from(first)),
            ("disk", Value::from(USED)),
            ("erase", Value::from(true)),
        ]);
        let uri = "/api/v1/host/pools/rpool/replace";
        let (status, pools) = app
            .send(Method::POST, uri, &app.admin, Some(replace))
            .await?;
        assert_eq!(status, StatusCode::OK, "{pools}");
        assert_eq!(disks_of(&pools, "rpool"), [BLANK, USED]);

        let uri = format!("{disks}?device={USED}");
        let (status, pools) = app.send(Method::DELETE, &uri, &app.admin, None).await?;
        assert_eq!(status, StatusCode::OK, "{pools}");
        assert_eq!(disks_of(&pools, "rpool"), [BLANK]);
        // The last disk of a pool stays.
        let uri = format!("{disks}?device={BLANK}");
        let (status, body) = app.send(Method::DELETE, &uri, &app.admin, None).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");

        let uri = "/api/v1/host/pools/rpool/scrub";
        let start = json_obj([("stop", Value::from(false))]);
        let (status, pools) = app.send(Method::POST, uri, &app.admin, Some(start)).await?;
        assert_eq!(status, StatusCode::OK, "{pools}");
        assert_eq!(pools.pointer("/0/scan/running"), Some(&Value::from(true)));
        let uri = "/api/v1/host/pools/rpool/check";
        let never = json_obj([("monthly", Value::from(false))]);
        let (status, pools) = app.send(Method::PUT, uri, &app.admin, Some(never)).await?;
        assert_eq!(status, StatusCode::OK, "{pools}");
        assert_eq!(pools.pointer("/0/monthly_check"), Some(&Value::from(false)));

        let actions = fixture.machine.take_actions();
        assert!(
            actions.contains(&format!("attach_pool_disk rpool {BLANK}")),
            "{actions:?}"
        );
        assert!(actions.contains(&format!("replace_pool_disk rpool {first} {USED}")));
        assert!(actions.contains(&format!("detach_pool_disk rpool {USED}")));
        assert!(actions.contains(&"scrub_pool rpool start".to_owned()));
        assert!(actions.contains(&"check_pool_monthly rpool false".to_owned()));
        let trail = app.audit_trail().await?;
        for action in ["attach", "replace", "detach"] {
            assert!(
                has_event(&trail, &format!("host.{action}_pool_disk"), "succeeded"),
                "{action}"
            );
        }
        assert!(has_event(&trail, "host.attach_pool_disk", "denied"));
        assert!(has_event(&trail, "host.scrub_pool", "succeeded"));
        Ok(())
    })
}

#[test]
fn the_bridges_of_the_host_are_offered_to_everyone_who_creates() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(None).await?;
        let operator = fixture.app.user("op", "operator", PROJECT).await?;
        let uri = "/api/v1/host/bridges";
        let (status, bridges) = fixture.app.send(Method::GET, uri, &operator, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bridges, Value::from(vec!["vmbr0"]));
        Ok(())
    })
}

#[test]
fn administrators_choose_who_may_open_the_web_pages() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(Some(WebAccess::Vpn)).await?;
        let app = &fixture.app;
        let operator = app.user("op", "operator", PROJECT).await?;
        let (status, now) = app.send(Method::GET, ACCESS, &operator, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text(&now, "access"), "vpn");
        assert_eq!(now.get("fixed"), Some(&Value::from(false)));

        let (status, _) = app
            .send(Method::PUT, ACCESS, &operator, access("lan"))
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // Only the options of the host switch the pages off.
        let (status, _) = app
            .send(Method::PUT, ACCESS, &app.admin, access("off"))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let now = app.call(Method::GET, ACCESS, None).await?;
        assert_eq!(text(&now, "access"), "vpn");

        let now = app.call(Method::PUT, ACCESS, access("lan")).await?;
        assert_eq!(text(&now, "access"), "lan");
        let now = app.call(Method::GET, ACCESS, None).await?;
        assert_eq!(text(&now, "access"), "lan");
        let now = app.call(Method::PUT, ACCESS, access("vpn")).await?;
        assert_eq!(text(&now, "access"), "vpn");
        assert!(has_event(
            &app.audit_trail().await?,
            "web.access",
            "succeeded"
        ));

        // A host that was started without the pages keeps them off.
        let fixture = Fixture::new(None).await?;
        let app = &fixture.app;
        let now = app.call(Method::GET, ACCESS, None).await?;
        assert_eq!(text(&now, "access"), "off");
        assert_eq!(now.get("fixed"), Some(&Value::from(true)));
        let (status, _) = app
            .send(Method::PUT, ACCESS, &app.admin, access("lan"))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
        Ok(())
    })
}

#[test]
fn a_host_that_is_set_up_for_real_begins_with_one_neutral_project() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(None).await?;
        let store = fixture.app.state.store.as_ref();
        // The example of the tests is there already, and stays alone.
        seed_first_project(store)?;
        let before = store.list_project_quotas()?;
        assert!(before.iter().all(|quota| quota.project_id != "default"));

        // A store that nothing has been written to yet.
        let params = VaultArgon2Params::fast_for_tests();
        let empty = RedbStateStore::in_memory(VaultCipher::with_params("a-passphrase", params)?)?;
        let store: &dyn StateStore = &empty;
        seed_first_project(store)?;
        seed_first_project(store)?;
        let quotas = store.list_project_quotas()?;
        assert_eq!(quotas.len(), 1);
        assert_eq!(quotas[0].project_id, "default");

        // What is created first on a new host is something with a network card in the network
        // of the host, so the project has to allow that.
        fixture.app.state.store.put_project_quota(&quotas[0])?;
        let mut first = vm_spec(210, "default", "first");
        let card =
            r#"{"devices": [{"type": "nic", "network": {"mode": "bridge", "bridge": "vmbr0"}}]}"#;
        let entries = first.as_object_mut().ok_or("not an object")?;
        entries.insert("vm".to_owned(), serde_json::from_str(card)?);
        let created = fixture
            .app
            .call(Method::POST, "/api/v1/workloads", Some(first));
        created.await?;
        let stored = fixture.app.state.store.get_workload(210)?;
        assert_eq!(
            stored.map(|workload| workload.project_id),
            Some("default".to_owned())
        );
        Ok(())
    })
}

#[test]
fn a_host_that_cannot_run_virtual_machines_does_not_call_them_running() -> TestResult {
    run_async(async {
        // The example virtual machine was running when hardware virtualization was switched off.
        let mut state = AppState::bootstrap_in_memory(&test_config(false), &ADMIN)?;
        state.hypervisor = Arc::new(UnavailableBackend::new("no hardware virtualization"));
        let app = TestApp::with_state(state).await?;
        let status = || -> Result<Option<WorkloadStatus>, TestError> {
            let stored = app.state.store.get_workload(100)?;
            Ok(stored.map(|workload| workload.status))
        };
        assert_eq!(status()?, Some(WorkloadStatus::Stopped));

        // Looking again finds nothing to complain about, and starting says why it cannot.
        app.state.refresh_workloads().await?;
        assert_eq!(status()?, Some(WorkloadStatus::Stopped));
        let start = "/api/v1/workloads/100/start";
        let (code, body) = app.post(start, &app.admin).await?;
        assert!(!code.is_success(), "{code} {body}");
        assert!(text(&body, "error").contains("no hardware virtualization"));
        assert_eq!(status()?, Some(WorkloadStatus::Stopped));
        Ok(())
    })
}

#[test]
fn a_checkup_says_what_is_missing_and_what_is_wrong() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(Some(WebAccess::Lan)).await?;
        let app = &fixture.app;
        let uri = "/api/v1/host/checkup";
        let operator = app.user("op", "operator", PROJECT).await?;
        let (status, _) = app.send(Method::GET, uri, &operator, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let checkup = app.call(Method::GET, uri, None).await?;
        let status_of = |checkup: &Value, name: &str| {
            let findings = checkup.get("findings").and_then(Value::as_array);
            let found = findings.and_then(|findings| {
                let is_it = |one: &&Value| text(one, "name") == name;
                findings.iter().find(is_it)
            });
            found.map(|finding| text(finding, "status"))
        };
        // The system is on a single disk, nobody has a second factor, and nothing is backed up.
        let warn = Some("warn".to_owned());
        assert_eq!(status_of(&checkup, "pool_redundancy"), warn, "{checkup}");
        assert_eq!(status_of(&checkup, "second_factor"), warn);
        assert_eq!(status_of(&checkup, "backup_plan"), warn);
        assert_eq!(status_of(&checkup, "mail"), warn);
        assert_eq!(
            status_of(&checkup, "backup_coverage"),
            Some("fail".to_owned())
        );
        assert_eq!(status_of(&checkup, "web_access"), Some("hint".to_owned()));
        assert_eq!(status_of(&checkup, "pool_state"), Some("ok".to_owned()));
        let score = checkup.get("score").and_then(Value::as_u64).unwrap_or(100);
        assert!(score < 100, "{checkup}");
        let done = checkup.get("setup_done").and_then(Value::as_u64);
        let total = checkup.get("setup_total").and_then(Value::as_u64);
        assert!(done < total, "{checkup}");

        // A mirror takes one warning away.
        let disks = "/api/v1/host/pools/rpool/disks";
        let another = json_obj([("disk", Value::from(BLANK)), ("erase", Value::from(false))]);
        app.call(Method::POST, disks, Some(another)).await?;
        let checkup = app.call(Method::GET, uri, None).await?;
        assert_eq!(
            status_of(&checkup, "pool_redundancy"),
            Some("ok".to_owned())
        );

        // A pool that was not there when the host started counts, although no pool of the
        // hypervisor has that name.
        let before = checkup.get("score").and_then(Value::as_u64);
        let missing = [("pool-tank".to_owned(), "its disk is gone".to_owned())];
        app.state.note_host_problems(&missing.into())?;
        let checkup = app.call(Method::GET, uri, None).await?;
        let findings = checkup.get("findings").and_then(Value::as_array);
        let about_tank = findings
            .into_iter()
            .flatten()
            .find(|one| text(one, "name") == "storage_online" && text(one, "subject") == "tank");
        let status = about_tank.map(|one| text(one, "status"));
        assert_eq!(status, Some("fail".to_owned()), "{checkup}");
        assert!(checkup.get("score").and_then(Value::as_u64) < before);
        // It is forgotten when the pool is back.
        app.state.note_host_problems(&Default::default())?;
        let checkup = app.call(Method::GET, uri, None).await?;
        assert_eq!(checkup.get("score").and_then(Value::as_u64), before);
        Ok(())
    })
}

#[test]
fn a_support_bundle_holds_logs_and_no_names_of_workloads() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(None).await?;
        let app = &fixture.app;
        let uri = "/api/v1/host/support-bundle";
        let operator = app.user("op", "operator", PROJECT).await?;
        let (status, _) = app.send(Method::POST, uri, &operator, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let request = axum::http::Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header("authorization", format!("Bearer {}", app.admin))
            .body(axum::body::Body::empty())?;
        let response = tower::ServiceExt::oneshot(app.router.clone(), request).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let named = response.headers().get("content-disposition");
        let named = named.and_then(|value| value.to_str().ok()).unwrap_or("");
        assert!(named.contains("whiter-support-") && named.ends_with(".tar.gz\""));
        let packed = axum::body::to_bytes(response.into_body(), 16 << 20).await?;
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(&packed[..]));
        let mut files = std::collections::BTreeMap::new();
        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.to_string_lossy().into_owned();
            let name = path.split_once('/').map_or("", |(_, name)| name).to_owned();
            let mut text = String::new();
            std::io::Read::read_to_string(&mut entry, &mut text)?;
            files.insert(name, text);
        }
        assert!(files.contains_key("logs/whiterd.txt"), "{files:?}");
        assert!(files.contains_key("whiter/checkup.json"));
        let about = files.get("whiter/about.txt").ok_or("nothing about it")?;
        assert!(about.contains("version: "));
        let workloads = files.get("whiter/workloads.txt").ok_or("no workloads")?;
        assert!(workloads.contains("100 "), "{workloads}");
        let name = app.workload(100)?.name;
        assert!(files.values().all(|text| !text.contains(&name)), "{name}");
        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "host.support_bundle", "succeeded"));
        Ok(())
    })
}

#[test]
fn several_network_cards_become_one_connection() -> TestResult {
    const UPLINK: &str = "/api/v1/host/uplink";
    run_async(async {
        let fixture = Fixture::new(None).await?;
        let app = &fixture.app;
        let operator = app.user("op", "operator", PROJECT).await?;
        let cards = |names: &[&str], mode: Option<&str>| {
            let mut wanted = json_obj([("cards", Value::from(names.to_vec()))]);
            if let (Some(fields), Some(mode)) = (wanted.as_object_mut(), mode) {
                fields.insert("mode".to_owned(), Value::from(mode));
            }
            Some(wanted)
        };
        for (method, body) in [
            (Method::GET, None),
            (Method::PUT, cards(&["enp1s0", "enp2s0"], None)),
        ] {
            let (status, _) = app.send(method, UPLINK, &operator, body).await?;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }

        let now = app.call(Method::GET, UPLINK, None).await?;
        let used = |uplink: &Value| -> Vec<String> {
            let cards = uplink["cards"].as_array().cloned().unwrap_or_default();
            let used = cards.iter().filter(|card| card["uplink"] == true);
            used.map(|card| text(card, "name")).collect()
        };
        assert_eq!(used(&now), ["enp1s0"], "{now}");
        assert_eq!(now["mode"], Value::Null, "{now}");

        for (wanted, expected) in [
            (cards(&[], None), StatusCode::BAD_REQUEST),
            (cards(&["enp9s0"], None), StatusCode::BAD_REQUEST),
            (cards(&["enp1s0", "enp1s0"], None), StatusCode::BAD_REQUEST),
            (
                cards(&["enp1s0", "enp2s0"], Some("fastest")),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            let label = format!("{wanted:?}");
            let (status, body) = app.send(Method::PUT, UPLINK, &app.admin, wanted).await?;
            assert_eq!(status, expected, "{label}: {body}");
        }

        let bonded = app
            .call(
                Method::PUT,
                UPLINK,
                cards(&["enp1s0", "enp2s0"], Some("lacp")),
            )
            .await?;
        assert_eq!(used(&bonded), ["enp1s0", "enp2s0"], "{bonded}");
        assert_eq!(text(&bonded, "mode"), "lacp");
        // One card again needs no bond.
        let single = app
            .call(Method::PUT, UPLINK, cards(&["enp2s0"], None))
            .await?;
        assert_eq!(used(&single), ["enp2s0"], "{single}");
        assert_eq!(single["mode"], Value::Null, "{single}");
        let trail = app.audit_trail().await?;
        assert!(has_event(&trail, "host.set_uplink", "succeeded"));
        assert!(has_event(&trail, "host.set_uplink", "denied"));
        Ok(())
    })
}
