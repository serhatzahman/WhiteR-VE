//! What the dialogs send, answered by the real API.

#[path = "../../../crates/whiter-iac/tests/iac/common.rs"]
mod common;

use std::time::Duration;

use iced::futures::channel::mpsc;
use serde_json::Value;
use uuid::Uuid;
use whiter_client::{ClientError, WhiteRClient};

use crate::app::{App, COMMON, Message};
use crate::data::{LibraryItem, Topic};
use crate::dialogs::{self, Dialog, New, people};
use crate::form::Edit;
use crate::session::{self, Credentials};
use crate::{sample, work};

use common::{Server, TestError, TestResult, approve_everything, profile, run};

/// The application with a real server behind it.
struct Desk {
    server: Server,
    app: App,
    client: WhiteRClient,
    colleague: WhiteRClient,
    /// Dialogs whose requests are understood, but which this server has no hardware for.
    unavailable: Vec<String>,
    /// This server has none of its own.
    library: Vec<LibraryItem>,
}

impl Desk {
    async fn new() -> Result<Self, TestError> {
        let server = Server::start(true).await?;
        let credentials = Credentials {
            username: "admin".to_owned(),
            password: "admin-secret-password".to_owned().into(),
            code: None,
            remember: false,
        };
        let session = session::login(profile(&server.endpoint), credentials).await?;
        let mut app = sample::app();
        let _ = app.update(Message::LogOut);
        app.data = crate::data::Data::default();
        let client = session.client.clone();
        app.enter_for_test(session);
        let colleague = server.colleague().await?;
        let mut desk = Self {
            server,
            app,
            client,
            colleague,
            unavailable: Vec::new(),
            library: Vec::new(),
        };
        desk.load(Topic::ALL).await?;
        Ok(desk)
    }

    async fn load(&mut self, topics: &[Topic]) -> TestResult {
        let topics = topics.iter().map(|topic| topic.load(&self.client, None));
        for loaded in futures_util::future::join_all(topics).await {
            self.app.data.put(loaded?);
        }
        // The hosts are part of what is told first.
        let first = self.client.watch(false).await?.next().await?;
        self.app.data.note(first.ok_or("no snapshot")?);
        Ok(())
    }

    /// Fills in a dialog, submits it, and does what it asks for.
    async fn send(&mut self, dialog: Dialog, values: &[(&str, &str)]) -> Result<Value, TestError> {
        let name = format!("{dialog:?}");
        // Nobody has looked at the pages that show the rest.
        self.app.data = crate::data::Data::default();
        self.load(&COMMON).await?;
        self.load(dialog.topics()).await?;
        if dialog.topics().contains(&Topic::Library) {
            self.app.data.library.value = Some(self.library.clone());
        }
        let form = dialogs::build(&self.app, &dialog).ok_or("the dialog does not open")?;
        let mut form = values
            .iter()
            .fold(form, |form, (name, value)| form.preset(name, value));
        let Some(Message::Run(operation)) = form.edit(Edit::Submit) else {
            return Err(format!("{name}: incomplete").into());
        };
        self.run_as(&name, operation).await
    }

    async fn run(&mut self, operation: work::Operation) -> Result<Value, TestError> {
        let name = operation.title.clone();
        self.run_as(&name, operation).await
    }

    async fn run_as(&mut self, name: &str, operation: work::Operation) -> Result<Value, TestError> {
        let is_guarded = operation
            .calls
            .iter()
            .any(|call| matches!(call, work::Call::Guarded(_)));
        let approver =
            is_guarded.then(|| tokio::spawn(approve_everything(self.colleague.clone(), 1)));
        let (mut progress, _ignored) = mpsc::channel(64);
        let work = work::run_all(&self.client, operation.calls, &mut progress);
        let answer = tokio::time::timeout(Duration::from_secs(30), work).await?;
        if let Some(approver) = approver {
            approver.abort();
        }
        let answer = match answer {
            Ok(answer) => answer,
            Err(ClientError::Rejected {
                status: 501 | 503,
                message,
                ..
            }) => {
                self.unavailable.push(format!("{name}: {message}"));
                Value::Null
            }
            Err(err) => return Err(format!("{name}: {err}").into()),
        };
        self.load(Topic::ALL).await?;
        Ok(answer)
    }

    fn vmid(&self, name: &str) -> Result<u32, TestError> {
        let mut all = self.app.data.workloads.all().iter();
        let found = all.find(|workload| workload.name == name);
        Ok(found.ok_or_else(|| format!("there is no {name}"))?.vmid)
    }

    fn id(&self, answer: &Value) -> Result<Uuid, TestError> {
        let id = answer.get("id").and_then(Value::as_str).ok_or("no id")?;
        Ok(id.parse()?)
    }
}

#[test]
fn everything_that_is_loaded_is_understood() -> TestResult {
    run(async {
        let desk = Desk::new().await?;
        for (topic, error) in desk.app.data.errors() {
            assert!(!error.contains("unexpected answer"), "{topic:?}: {error}");
        }
        Ok(())
    })
}

#[test]
fn projects_accounts_and_rules_are_accepted() -> TestResult {
    run(async {
        let mut desk = Desk::new().await?;
        let quota = [("id", "lab"), ("name", "Lab"), ("vlans", "10, 20")];
        desk.send(Dialog::Quota(None), &quota).await?;
        desk.send(Dialog::Quota(Some("lab".to_owned())), &[("vcpus", "8")])
            .await?;
        let lab = desk
            .app
            .data
            .quotas
            .all()
            .iter()
            .find(|quota| quota.project_id == "lab");
        let lab = lab.ok_or("the project is missing")?;
        assert_eq!((lab.max_vcpus, lab.max_memory_mib), (8, 32 * 1024));
        assert_eq!(lab.allowed_vlans, [10, 20]);

        let user = [
            ("name", "ayse"),
            ("password", "a-long-password"),
            ("role", "operator"),
            ("projects", "lab"),
        ];
        desk.send(Dialog::User, &user).await?;
        let ayse = || "ayse".to_owned();
        let rights = [("role", "read_only"), ("every", "true")];
        desk.send(Dialog::EditUser(ayse()), &rights).await?;
        let reset = [("password", "another-long-password")];
        desk.send(Dialog::ResetUser(ayse()), &reset).await?;
        desk.send(Dialog::DisableUser(ayse()), &[]).await?;
        let mut users = desk.app.data.users.all().iter();
        let user = users.find(|user| user.username == "ayse");
        let user = user.ok_or("the user is missing")?;
        assert_eq!(user.allowed_projects, ["*"]);
        assert!(user.disabled && user.must_change_password);
        let enable = people::put_user(user, false, String::new());
        desk.run(enable).await?;

        let sso = [
            ("client", "whiter"),
            ("secret", "a-secret-of-the-provider"),
            ("address", "https://pve.example.com"),
            ("domains", "example.com"),
            ("create", "true"),
            ("role", "operator"),
            ("projects", "lab"),
        ];
        desk.send(Dialog::Sso, &sso).await?;
        // The secret stays without being entered again.
        desk.send(Dialog::Sso, &[("name", "Company")]).await?;
        let known = desk.app.data.sso.value.as_ref();
        let known = known.and_then(|known| known.settings.as_ref());
        let known = known.ok_or("nothing is set up")?;
        assert_eq!((known.name.as_str(), known.domains.len()), ("Company", 1));
        let created = known.new_users.as_ref().ok_or("nobody is created")?;
        assert_eq!(created.allowed_projects, ["lab"]);
        let offer = desk.app.data.sso_offer.value.as_ref();
        assert!(offer.is_some_and(|offer| offer.name.is_some()));
        desk.send(Dialog::RemoveSso(String::new()), &[]).await?;

        let mail = [
            ("server", "smtp.example.com"),
            ("security", "start_tls"),
            ("username", "whiter"),
            ("password", "secret"),
            ("from", "whiter@example.com"),
            ("to", "a@example.com, b@example.com"),
        ];
        desk.send(Dialog::Mail, &mail).await?;
        desk.send(Dialog::Mail, &[("critical", "true")]).await?;
        let known = desk.app.data.mail.value.as_ref();
        let known = known.and_then(|known| known.settings.as_ref());
        let known = known.ok_or("no mail is sent")?;
        assert_eq!((known.port, known.to.len()), (587, 2));
        assert!(known.critical_only && known.username.is_some());
        desk.send(Dialog::RemoveMail, &[]).await?;

        let token = [("name", "assistant"), ("projects", "lab")];
        let made = desk.send(Dialog::Token, &token).await?;
        assert!(
            made.get("token").and_then(Value::as_str).is_some(),
            "{made}"
        );
        let token = desk.app.data.tokens.all().first().ok_or("no token")?.id;
        desk.send(Dialog::DeleteToken(token, String::new()), &[])
            .await?;

        let key =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ+Zv8yPXQ2n9cDkq0m8bJz0p5w6Qe1hY3uK7rVtWxYz a";
        let ssh = [
            ("name", "laptop"),
            ("project", "web"),
            ("kind", "ssh_key"),
            ("key", key),
        ];
        let made = desk.send(Dialog::Secret, &ssh).await?;
        let password = [
            ("name", "root"),
            ("project", "web"),
            ("kind", "guest_password"),
            ("value", "a-long-password"),
        ];
        desk.send(Dialog::Secret, &password).await?;
        desk.send(Dialog::DeleteSecret(desk.id(&made)?, String::new()), &[])
            .await?;
        assert_eq!(desk.app.data.secrets.all().len(), 1);

        for metric in ["cpu_pct", "zfs_capacity_pct", "nvme_temp_c"] {
            desk.send(Dialog::Alert, &[("metric", metric), ("threshold", "70,5")])
                .await?;
        }
        let alert = desk.app.data.alerts.all().first().ok_or("no rule")?.id;
        desk.send(Dialog::DeleteAlert(alert), &[]).await?;

        desk.send(
            Dialog::EnergyPrice,
            &[("price", "2,60"), ("currency", "try")],
        )
        .await?;
        let password = [
            ("old", "admin-secret-password"),
            ("new", "another-long-password"),
            ("again", "another-long-password"),
        ];
        desk.send(
            Dialog::SecondFactor,
            &[("password", "admin-secret-password")],
        )
        .await?;
        assert!(desk.unavailable.is_empty(), "{:#?}", desk.unavailable);
        // Ends the login, so that nothing can be loaded afterwards.
        let changed = desk.send(Dialog::Password, &password).await;
        assert!(changed.is_err_and(|err| err.to_string().contains("401")));
        let old = WhiteRClient::new(&profile(&desk.server.endpoint))?;
        let old = old.with_bearer_token(desk.server.token.as_str());
        let refused = old.get::<Value>(&["cluster"]).await;
        assert!(matches!(
            refused,
            Err(ClientError::Rejected { status: 401, .. })
        ));
        Ok(())
    })
}

#[test]
fn networks_and_backups_are_accepted() -> TestResult {
    run(async {
        let mut desk = Desk::new().await?;
        let nat = [
            ("name", "vmbr1"),
            ("address", "10.10.0.1/24"),
            ("nat", "true"),
        ];
        desk.send(Dialog::Network, &nat).await?;
        let vlan = [
            ("name", "vmbr2"),
            ("type", "vlan"),
            ("interface", "eno1"),
            ("tag", "20"),
        ];
        desk.send(Dialog::Network, &vlan).await?;
        let uplink = [("name", "vmbr3"), ("type", "uplink"), ("interface", "eno2")];
        desk.send(Dialog::Network, &uplink).await?;
        let vxlan = [
            ("name", "vmbr4"),
            ("type", "vxlan"),
            ("vni", "4000"),
            ("local", "10.0.0.1"),
            ("peers", "10.0.0.2, 10.0.0.3"),
            ("project", "web"),
        ];
        desk.send(Dialog::Network, &vxlan).await?;
        assert_eq!(desk.app.data.networks.all().len(), 4);
        desk.send(Dialog::DeleteNetwork("vmbr4".to_owned()), &[])
            .await?;

        desk.send(Dialog::Tunnel, &[]).await?;
        let peer = [
            ("name", "wg1"),
            ("address", "10.98.0.1/24"),
            ("port", "51821"),
            ("peer", "phone"),
            ("key", "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg="),
            ("allowed", "10.98.0.2/32"),
        ];
        desk.send(Dialog::Tunnel, &peer).await?;
        desk.send(Dialog::DeleteTunnel("wg0".to_owned()), &[])
            .await?;
        desk.send(
            Dialog::Tailnet,
            &[("key", "tskey-auth-abc"), ("advertise", "10.0.0.0/24")],
        )
        .await?;
        desk.send(Dialog::LeaveTailnet, &[]).await?;

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("nas").display().to_string();
        let repository = [("name", "nas-01"), ("path", path.as_str())];
        let made = desk.send(Dialog::Repository, &repository).await?;
        assert!(
            made.get("recovery_key").and_then(Value::as_str).is_some(),
            "{made}"
        );
        // Nobody answers there, but the server has understood everything.
        let cloud = [
            ("name", "cloud"),
            ("place", "s3"),
            ("endpoint", "http://127.0.0.1:1"),
            ("bucket", "backups"),
            ("access", "k"),
            ("secret", "s"),
        ];
        desk.send(Dialog::Repository, &cloud).await?;
        let nas = [
            ("name", "nas-02"),
            ("place", "sftp"),
            ("server", "127.0.0.1"),
            ("port", "1"),
            ("user", "u"),
            ("directory", "backups"),
            ("password", "p"),
        ];
        desk.send(Dialog::Repository, &nas).await?;
        let place = [("host", "127.0.0.1"), ("user", "u"), ("directory", "b")];
        let place = place.map(|(name, value)| (name, Value::from(value)));
        let kind = [("kind", Value::from("sftp")), ("port", Value::from(1u16))];
        let settings = Value::from_iter([
            ("remote", place.into_iter().chain(kind).collect()),
            ("access", Value::from_iter([("password", "p")])),
            ("retention", Value::from_iter([("last", 1)])),
        ]);
        let trust = Dialog::TrustHost("nas-02".to_owned(), settings, "SHA256:x".to_owned());
        desk.send(trust, &[]).await?;
        assert_eq!(desk.unavailable.len(), 3, "{:#?}", desk.unavailable);
        assert!(
            desk.unavailable
                .drain(..)
                .all(|reason| reason.contains("cannot be reached"))
        );
        let path = directory.path().join("usb").display().to_string();
        desk.send(
            Dialog::Repository,
            &[("name", "usb"), ("path", path.as_str())],
        )
        .await?;
        assert_eq!(desk.app.data.repositories.all().len(), 2);
        let everything = [
            ("name", "nightly"),
            ("repository", "nas-01"),
            ("copy", "usb"),
        ];
        desk.send(Dialog::Plan, &everything).await?;
        let project = [("name", "web"), ("which", "projects"), ("projects", "web")];
        desk.send(Dialog::Plan, &project).await?;
        desk.send(Dialog::CopyRepository("nas-01".to_owned()), &[])
            .await?;
        for plan in ["nightly", "web"] {
            desk.send(Dialog::DeletePlan(plan.to_owned()), &[]).await?;
        }
        desk.send(Dialog::ForgetRepository("usb".to_owned()), &[])
            .await?;
        assert_eq!(desk.app.data.repositories.all().len(), 1);
        assert!(desk.unavailable.is_empty(), "{:#?}", desk.unavailable);
        Ok(())
    })
}

#[test]
fn workloads_are_created_and_changed() -> TestResult {
    run(async {
        let mut desk = Desk::new().await?;
        let file = |kind: &str, name: &str| LibraryItem {
            kind: kind.to_owned(),
            name: name.to_owned(),
            size_bytes: 1,
        };
        desk.library = vec![
            file("container_template", "debian.tar.zst"),
            file("image", "debian.qcow2"),
            file("iso", "windows.iso"),
        ];
        let password = [
            ("name", "root"),
            ("project", "web"),
            ("kind", "guest_password"),
            ("value", "a-long-password"),
        ];
        let made = desk.send(Dialog::Secret, &password).await?;
        let password = desk.id(&made)?.to_string();
        let container = [
            ("name", "dns-01"),
            ("project", "web"),
            ("network", "other"),
            ("bridge", "vmbr0"),
            ("vlan", "100"),
            ("password", password.as_str()),
        ];
        desk.send(Dialog::Create(New::Container), &container)
            .await?;
        desk.send(
            Dialog::Create(New::Stack),
            &[("name", "shop"), ("project", "web")],
        )
        .await?;
        let nobody = [("name", "app-01"), ("project", "web"), ("network", "user")];
        let incomplete = desk.send(Dialog::Create(New::Vm), &nobody).await;
        assert!(incomplete.is_err_and(|err| err.to_string().contains("incomplete")));
        let ready = [
            ("name", "app-01"),
            ("project", "web"),
            ("network", "user"),
            ("password", password.as_str()),
            ("firmware", "uefi_secure_boot"),
            ("vtpm", "true"),
            ("dynamic", "true"),
            ("encrypt", "true"),
        ];
        desk.send(Dialog::Create(New::Vm), &ready).await?;
        let windows = [
            ("name", "office-01"),
            ("project", "web"),
            ("network", "isolated"),
            ("source", "iso"),
            ("guest", "windows"),
            ("password", password.as_str()),
        ];
        desk.send(Dialog::Create(New::Vm), &windows).await?;
        desk.send(Dialog::Memory(desk.vmid("app-01")?), &[]).await?;
        let limits = [("vcpus", "2"), ("cpu_limit", "150"), ("cpu_cores", "0-1")];
        desk.send(Dialog::Limits(desk.vmid("dns-01")?), &limits)
            .await?;
        let mut known = desk.app.data.workloads.all().iter();
        let control = known
            .find(|one| one.name == "dns-01")
            .map(|one| &one.cpu_control);
        let control = control.map(|control| (control.limit_percent, control.cores.clone()));
        assert_eq!(control, Some((Some(150), vec![0, 1])));
        let vm = [
            ("name", "web-01"),
            ("project", "web"),
            ("source", "empty"),
            ("network", "user"),
            ("size", "small"),
        ];
        desk.send(Dialog::Create(New::Vm), &vm).await?;
        assert_eq!(desk.app.data.workloads.all().len(), 5);
        let vmid = desk.vmid("web-01")?;
        let schedule = [
            ("name", "evening"),
            ("vmids", "100"),
            ("do", "stop_workloads"),
        ];
        desk.send(Dialog::Schedule, &schedule).await?;
        let node = [
            ("name", "night"),
            ("do", "enter_maintenance"),
            ("times", "custom"),
            ("calendar", "30 1 * * 1-5"),
        ];
        desk.send(Dialog::Schedule, &node).await?;
        desk.send(Dialog::Route, &[("domain", "app.example.com")])
            .await?;
        desk.send(Dialog::Route, &[("tailnet", "443")]).await?;
        let policy = [
            ("ha", "true"),
            ("priority", "high"),
            ("order", "2"),
            ("delay", "30"),
        ];
        desk.send(Dialog::Policy(vmid), &policy).await?;
        let path = ["workloads", &vmid.to_string(), "policy"];
        let policy: whiter_client::Policy = desk.client.get(&path).await?;
        assert_eq!((policy.start_order, policy.start_delay_secs), (2, 30));
        desk.send(Dialog::Attach(vmid), &[("size", "5")]).await?;
        desk.send(
            Dialog::Attach(vmid),
            &[("type", "nic"), ("network", "isolated")],
        )
        .await?;
        desk.send(
            Dialog::Attach(vmid),
            &[("type", "usb"), ("usb", "046d:c52b")],
        )
        .await?;
        desk.send(
            Dialog::Attach(vmid),
            &[("type", "pci"), ("address", "0000:01:00.0")],
        )
        .await?;
        let node = desk.app.data.nodes().first().ok_or("no host")?.name.clone();
        desk.send(Dialog::Benchmark(node.clone()), &[]).await?;
        desk.send(Dialog::BootEnvironment, &[]).await?;
        desk.send(Dialog::Maintenance(node), &[]).await?;
        desk.send(Dialog::Isolate(vmid), &[]).await?;
        desk.send(Dialog::Stop(vmid), &[("way", "force")]).await?;
        desk.send(Dialog::Rescue(vmid), &[]).await?;
        desk.send(Dialog::Stop(vmid), &[("way", "force")]).await?;
        desk.send(Dialog::Template(vmid), &[]).await?;
        let linked = [("linked", "false")];
        desk.send(Dialog::Clone(vmid, None), &linked).await?;
        let binned = |desk: &Desk| -> Vec<u32> {
            let deleted = desk.app.data.deleted.all().iter();
            deleted.map(|one| one.vmid).collect()
        };
        // A template is gone at once.
        desk.send(Dialog::Delete(vmid), &[]).await?;
        assert!(binned(&desk).is_empty());
        // Anything else waits in the recycle bin for a week, unless someone removes it before.
        let other = desk.vmid("dns-01")?;
        desk.send(Dialog::Delete(other), &[]).await?;
        assert_eq!(binned(&desk), [other]);
        desk.send(Dialog::PurgeDeleted(other), &[]).await?;
        assert!(binned(&desk).is_empty());
        let mut unavailable = desk.unavailable.iter();
        let is_expected =
            |what: &String| what.starts_with("Route") || what.starts_with("BootEnvironment");
        assert!(unavailable.all(is_expected), "{:#?}", desk.unavailable);
        Ok(())
    })
}

#[test]
fn disks_grow_and_workloads_are_copied() -> TestResult {
    run(async {
        let mut desk = Desk::new().await?;
        let compose = "services:\n  web:\n    image: nginx:1.27\n    ports:\n      - \"8080:80\"\n";
        let stack = [
            ("name", "shop"),
            ("project", "web"),
            ("compose", compose),
            ("start", "false"),
        ];
        desk.send(Dialog::Create(New::Stack), &stack).await?;
        let vmid = desk.vmid("shop")?;
        let disk = |app: &App| {
            let workload = app.data.workload(vmid)?;
            workload.stack.as_ref().map(|stack| stack.disk.size_gib)
        };
        let size = disk(&desk.app).ok_or("no disk")?;
        let root = whiter_core::ROOT_DISK.to_owned();
        let same = [("size", &*size.to_string())];
        let refused = desk.send(Dialog::GrowDisk(vmid, root.clone()), &same);
        assert!(refused.await.is_err());
        desk.send(Dialog::GrowDisk(vmid, root), &[]).await?;
        assert_eq!(disk(&desk.app), Some(size + 10));

        desk.send(Dialog::Snapshot(vmid), &[("name", "before")])
            .await?;
        let before = Dialog::Clone(vmid, Some("before".to_owned()));
        desk.send(before, &[("name", "shop-old")]).await?;
        desk.send(Dialog::Clone(vmid, None), &[]).await?;
        assert!(desk.vmid("shop-old")? != desk.vmid("shop-copy")?);
        assert!(desk.unavailable.is_empty(), "{:#?}", desk.unavailable);
        Ok(())
    })
}

/// What needs programs of a Linux host is only understood here.
#[test]
fn folders_and_the_battery_are_accepted() -> TestResult {
    run(async {
        let mut desk = Desk::new().await?;
        let node = desk.app.data.nodes().first().ok_or("no host")?.name.clone();
        let account = [("name", "ayse"), ("password", "a-long-password")];
        desk.send(Dialog::ShareAccount(None), &account).await?;
        let share = [("name", "films"), ("project", "web")];
        let made = desk.send(Dialog::Share(None), &share).await;
        // Folders of a host have other names there.
        if let Err(err) = &made {
            let reason = err.to_string();
            assert!(cfg!(windows) && reason.contains("absolute"), "{reason}");
        }
        let films = || (node.clone(), "films".to_owned());
        if !desk.app.data.shares.all().is_empty() {
            let readers = [("accounts", "ayse"), ("read_only", "true")];
            desk.send(Dialog::Share(Some(films())), &readers).await?;
            let known = &desk.app.data.shares.all().first().ok_or("no share")?.share;
            assert_eq!(known.accounts, ["ayse"]);
            assert!(known.read_only);
            let (node, name) = films();
            desk.send(Dialog::RemoveShare(node, name), &[]).await?;
        }
        if !desk.app.data.share_accounts.all().is_empty() {
            let ayse = || (node.clone(), "ayse".to_owned());
            let password = [("password", "another-long-password")];
            desk.send(Dialog::ShareAccount(Some(ayse())), &password)
                .await?;
            let (node, name) = ayse();
            desk.send(Dialog::RemoveShareAccount(node, name), &[])
                .await?;
        }

        desk.send(Dialog::Ups, &[("minutes", "5")]).await?;
        let remote = [("way", "server"), ("address", "192.168.1.5")];
        desk.send(Dialog::Ups, &remote).await?;
        if desk
            .app
            .data
            .ups
            .value
            .as_ref()
            .is_some_and(|ups| ups.settings.is_some())
        {
            desk.send(Dialog::RemoveUps, &[]).await?;
        }
        let update = Dialog::InstallUpdate("99.0.0".to_owned());
        desk.send(update, &[]).await?;

        let logs = [
            ("server", "127.0.0.1"),
            ("port", "5514"),
            ("protocol", "tcp"),
        ];
        desk.send(Dialog::Syslog, &logs).await?;
        let known = desk.app.data.syslog.value.as_ref();
        let known = known.and_then(|syslog| syslog.settings.as_ref());
        let known = known.map(|known| (known.server.as_str(), known.port, known.protocol.as_str()));
        assert_eq!(known, Some(("127.0.0.1", 5514, "tcp")));
        desk.send(Dialog::RemoveSyslog, &[]).await?;
        let known = desk.app.data.syslog.value.as_ref();
        assert!(known.is_some_and(|syslog| syslog.settings.is_none()));
        // The server of the tests has no web interface, so the page offers no choice.
        let access = desk.app.data.web_access.value.as_ref();
        assert_eq!(access.map(|known| known.fixed), Some(true));
        let refused = desk.send(Dialog::WebAccess(true), &[]).await;
        let reason = refused.err().map(|err| err.to_string());
        let reason = reason.unwrap_or_default();
        assert!(
            reason.ends_with("the web interface is switched off on this host"),
            "{reason}"
        );
        // The server of the tests manages no host and never asks for updates.
        let is_expected = |one: &String| {
            one.ends_with("the physical host is not managed by this daemon")
                || one.ends_with("this server does not look for updates")
        };
        assert!(
            desk.unavailable.iter().all(is_expected),
            "{:#?}",
            desk.unavailable
        );
        Ok(())
    })
}

#[test]
fn applications_are_installed_and_updated() -> TestResult {
    run(async {
        let mut desk = Desk::new().await?;
        assert!(desk.app.data.apps.all().len() > 10);
        for offer in desk.app.data.apps.all().to_vec() {
            // Every question fits into the dialog.
            let dialog = Dialog::InstallApp(offer.id.clone());
            assert!(dialogs::build(&desk.app, &dialog).is_some(), "{}", offer.id);
            let asked = offer.settings.iter().filter(|one| one.label.is_some());
            assert!(asked.count() <= dialogs::apps::SLOTS.len(), "{}", offer.id);
        }
        let refused = desk.send(Dialog::InstallApp("minecraft".to_owned()), &[]);
        assert!(refused.await.is_err());
        let values = [("name", "films"), ("project", "web"), ("disk", "20")];
        let install = Dialog::InstallApp("jellyfin".to_owned());
        let password = [("app-2", "a-long-password")];
        let values: Vec<_> = values.into_iter().chain(password).collect();
        desk.send(install, &values).await?;
        let vmid = desk.vmid("films")?;
        let known = desk.app.data.installed.all();
        assert!(known.iter().any(|known| known.vmid == vmid));
        desk.send(Dialog::UpdateStack(vmid), &[]).await?;
        Ok(())
    })
}
