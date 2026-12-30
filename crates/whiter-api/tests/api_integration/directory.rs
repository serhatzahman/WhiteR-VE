//! Signing in with the password of a directory, and sending what happens to a log server.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use serde_json::Value;
use tokio::net::UdpSocket;
use tokio::time::timeout;
use whiter_api::AppState;
use whiter_api::directory::{Directory, DirectorySettings, Found};

use crate::support::{
    ADMIN, ADMIN_PASSWORD, TestApp, TestError, TestResult, USER_PASSWORD, has_event, json_obj,
    login, run_async, test_config, text,
};

const SETTINGS: &str = "/api/v1/auth/directory";
const USERS: &str = "/api/v1/auth/users";
const ADMINS: &str = "CN=VE Admins,OU=Groups,DC=example,DC=org";
const READER: &str = "cn=reader,dc=example,dc=org";
const READER_PASSWORD: &str = "reader-password";

struct Person {
    password: &'static str,
    groups: Vec<String>,
}

/// A directory that lives in memory.
#[derive(Default)]
struct Fake {
    people: Mutex<BTreeMap<String, Person>>,
    is_down: AtomicBool,
    /// What the server has shown to look for people.
    shown: Mutex<Vec<String>>,
}

fn name_of(username: &str) -> String {
    format!("cn={username},ou=people,dc=example,dc=org")
}

impl Fake {
    fn people(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Person>> {
        self.people.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(&self, username: &str, password: &'static str, groups: &[&str]) {
        let groups = groups.iter().map(|group| (*group).to_owned()).collect();
        let person = Person { password, groups };
        self.people().insert(username.to_owned(), person);
    }

    fn shown(&self) -> Vec<String> {
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *shown)
    }
}

#[async_trait]
impl Directory for Fake {
    async fn find(
        &self,
        settings: &DirectorySettings,
        bind_password: Option<&str>,
        username: &str,
    ) -> Result<Option<Found>, String> {
        if self.is_down.load(Ordering::SeqCst) {
            return Err("cannot reach the directory: nobody answers".to_owned());
        }
        let reader = settings.bind_dn.clone().unwrap_or_default();
        let shown = format!("{reader} {}", bind_password.unwrap_or_default());
        let mut seen = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        seen.push(shown);
        Ok(self.people().get(username).map(|person| Found {
            dn: name_of(username),
            groups: person.groups.clone(),
        }))
    }

    async fn sign_in(
        &self,
        _settings: &DirectorySettings,
        dn: &str,
        password: &str,
    ) -> Result<bool, String> {
        let people = self.people();
        let mut known = people.iter();
        Ok(known.any(|(name, person)| name_of(name) == dn && person.password == password))
    }
}

struct Fixture {
    app: TestApp,
    directory: Arc<Fake>,
}

impl Fixture {
    async fn new() -> Result<Self, TestError> {
        let directory = Arc::new(Fake::default());
        let mut state = AppState::bootstrap_in_memory(&test_config(false), &ADMIN)?;
        state.directory = Some(Arc::clone(&directory) as _);
        let app = TestApp::with_state(state).await?;
        Ok(Self { app, directory })
    }

    async fn sign_in(&self, username: &str, password: &str) -> Result<StatusCode, TestError> {
        Ok(login(&self.app.router, username, password, None).await?.0)
    }

    async fn role_of(&self, username: &str) -> Result<String, String> {
        let users = self.app.call(Method::GET, USERS, None).await?;
        let users = users.as_array().cloned().unwrap_or_default();
        let found = users.iter().find(|user| text(user, "username") == username);
        Ok(found.map(|user| text(user, "role")).unwrap_or_default())
    }
}

fn settings(admin_group: bool, wanted: bool) -> Value {
    let new_users = json_obj([
        ("role", Value::from("operator")),
        ("allowed_projects", Value::from(vec!["prod-core"])),
    ]);
    json_obj([
        ("url", Value::from("ldaps://dc.example.org")),
        ("base_dn", Value::from("dc=example,dc=org")),
        ("bind_dn", Value::from(READER)),
        ("bind_password", Value::from(READER_PASSWORD)),
        ("admin_group", Value::from(admin_group.then_some(ADMINS))),
        ("new_users", wanted.then_some(new_users).into()),
    ])
}

#[test]
fn people_of_the_directory_get_an_account_when_they_sign_in() -> TestResult {
    run_async(async {
        let fixture = Fixture::new().await?;
        let app = &fixture.app;
        fixture.directory.add("ayse", "ayse-in-the-directory", &[]);

        // Without settings, the directory is not asked at all.
        let status = fixture.sign_in("ayse", "ayse-in-the-directory").await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(fixture.directory.shown().is_empty());

        let saved = app
            .call(Method::PUT, SETTINGS, Some(settings(true, true)))
            .await?;
        assert!(!saved.to_string().contains(READER_PASSWORD), "{saved}");
        let read = app.call(Method::GET, SETTINGS, None).await?;
        assert!(!read.to_string().contains(READER_PASSWORD), "{read}");
        assert_eq!(text(&read["settings"], "user_attribute"), "sAMAccountName");

        for wrong in ["", "something else", ADMIN_PASSWORD] {
            let status = fixture.sign_in("ayse", wrong).await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{wrong}");
        }
        assert_eq!(fixture.role_of("ayse").await?, "");

        let (status, body) = login(&app.router, "ayse", "ayse-in-the-directory", None).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let token = text(&body, "access_token");
        assert_eq!(fixture.role_of("ayse").await?, "operator");
        let shown = fixture.directory.shown();
        assert!(
            shown.contains(&format!("{READER} {READER_PASSWORD}")),
            "{shown:?}"
        );
        // The account is like every other one.
        let (status, body) = app
            .send(Method::GET, "/api/v1/workloads", &token, None)
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, _) = app.send(Method::GET, USERS, &token, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(has_event(
            &app.audit_trail().await?,
            "user.create",
            "succeeded"
        ));

        // A second time, the same account is used.
        let status = fixture.sign_in("ayse", "ayse-in-the-directory").await?;
        assert_eq!(status, StatusCode::OK);

        // Nobody answers: no way in, and administrators see why.
        fixture.directory.is_down.store(true, Ordering::SeqCst);
        let status = fixture.sign_in("ayse", "ayse-in-the-directory").await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let read = app.call(Method::GET, SETTINGS, None).await?;
        assert!(text(&read, "problem").contains("nobody answers"), "{read}");
        // Accounts of the cluster itself do not need the directory.
        let status = fixture.sign_in("admin", ADMIN_PASSWORD).await?;
        assert_eq!(status, StatusCode::OK);
        fixture.directory.is_down.store(false, Ordering::SeqCst);

        // Without the directory, its people stay but cannot sign in.
        app.call(Method::DELETE, SETTINGS, None).await?;
        let status = fixture.sign_in("ayse", "ayse-in-the-directory").await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(fixture.role_of("ayse").await?, "operator");
        Ok(())
    })
}

#[test]
fn a_group_of_the_directory_makes_administrators() -> TestResult {
    run_async(async {
        let fixture = Fixture::new().await?;
        let app = &fixture.app;
        let directory = &fixture.directory;
        directory.add("deniz", "deniz-in-the-directory", &[ADMINS]);
        directory.add(
            "can",
            "can-in-the-directory",
            &["CN=Others,DC=example,DC=org"],
        );

        // Only the group gets in.
        app.call(Method::PUT, SETTINGS, Some(settings(true, false)))
            .await?;
        let status = fixture.sign_in("can", "can-in-the-directory").await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(fixture.role_of("can").await?, "");
        let status = fixture.sign_in("deniz", "deniz-in-the-directory").await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(fixture.role_of("deniz").await?, "admin");

        let asked = json_obj([("username", Value::from("Deniz"))]);
        let found = app
            .call(Method::POST, "/api/v1/auth/directory/test", Some(asked))
            .await?;
        assert_eq!(found["found"], Value::from(true), "{found}");
        assert_eq!(text(&found, "role"), "admin");
        let asked = json_obj([("username", Value::from("nobody"))]);
        let found = app
            .call(Method::POST, "/api/v1/auth/directory/test", Some(asked))
            .await?;
        assert_eq!(found["found"], Value::from(false), "{found}");

        // Out of the group, the role goes at the next sign-in.
        app.call(Method::PUT, SETTINGS, Some(settings(true, true)))
            .await?;
        directory.add("deniz", "deniz-in-the-directory", &[]);
        let status = fixture.sign_in("deniz", "deniz-in-the-directory").await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(fixture.role_of("deniz").await?, "operator");
        Ok(())
    })
}

#[test]
fn accounts_of_the_cluster_are_not_taken_over() -> TestResult {
    run_async(async {
        let fixture = Fixture::new().await?;
        let app = &fixture.app;
        app.user("bob", "read_only", "prod-core").await?;
        app.call(Method::PUT, SETTINGS, Some(settings(true, true)))
            .await?;
        // Somebody in the directory has the name of an account that was made here.
        fixture
            .directory
            .add("bob", "bob-in-the-directory", &[ADMINS]);
        fixture
            .directory
            .add("admin", "admin-in-the-directory", &[ADMINS]);

        for (name, password) in [
            ("bob", "bob-in-the-directory"),
            ("admin", "admin-in-the-directory"),
        ] {
            let status = fixture.sign_in(name, password).await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{name}");
        }
        assert_eq!(fixture.role_of("bob").await?, "read_only");
        assert_eq!(fixture.sign_in("bob", USER_PASSWORD).await?, StatusCode::OK);

        // A disabled account of the directory stays out.
        fixture.directory.add("ece", "ece-in-the-directory", &[]);
        let status = fixture.sign_in("ece", "ece-in-the-directory").await?;
        assert_eq!(status, StatusCode::OK);
        let disable = format!("{USERS}/ece/disable");
        app.call(Method::POST, &disable, None).await?;
        let status = fixture.sign_in("ece", "ece-in-the-directory").await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        Ok(())
    })
}

#[test]
fn directory_settings_are_checked() -> TestResult {
    run_async(async {
        let fixture = Fixture::new().await?;
        let app = &fixture.app;
        let operator = app.user("op", "operator", "prod-core").await?;
        let (status, _) = app.send(Method::GET, SETTINGS, &operator, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let change = |key: &str, value: Value| {
            let mut settings = settings(true, true);
            if let Some(fields) = settings.as_object_mut() {
                fields.insert(key.to_owned(), value);
            }
            settings
        };
        for (key, value) in [
            ("url", Value::from("https://dc.example.org")),
            ("base_dn", Value::from("")),
            ("user_attribute", Value::from("uid)(objectClass=*")),
            ("ca_certificate", Value::from("not a certificate")),
            ("bind_password", Value::from("")),
            ("surprise", Value::from(1)),
        ] {
            let (status, body) = app
                .send(Method::PUT, SETTINGS, &app.admin, Some(change(key, value)))
                .await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{key}: {body}");
        }
        let (status, body) = app
            .send(
                Method::PUT,
                SETTINGS,
                &app.admin,
                Some(settings(false, false)),
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        app.call(Method::PUT, SETTINGS, Some(settings(true, true)))
            .await?;
        // The password stays when nothing about the server changes.
        let mut same = settings(true, true);
        if let Some(fields) = same.as_object_mut() {
            fields.remove("bind_password");
            fields.insert("user_attribute".to_owned(), Value::from("uid"));
        }
        app.call(Method::PUT, SETTINGS, Some(same.clone())).await?;
        fixture.directory.add("ayse", "ayse-in-the-directory", &[]);
        fixture.sign_in("ayse", "ayse-in-the-directory").await?;
        let shown = fixture.directory.shown();
        assert_eq!(shown, vec![format!("{READER} {READER_PASSWORD}")]);
        // It is never sent to another server.
        if let Some(fields) = same.as_object_mut() {
            fields.insert("url".to_owned(), Value::from("ldaps://other.example.org"));
        }
        let (status, body) = app
            .send(Method::PUT, SETTINGS, &app.admin, Some(same))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        Ok(())
    })
}

async fn next_line(socket: &UdpSocket) -> Result<String, TestError> {
    let mut buffer = [0u8; 4096];
    let length = timeout(Duration::from_secs(5), socket.recv(&mut buffer)).await??;
    Ok(String::from_utf8_lossy(&buffer[..length]).into_owned())
}

#[test]
fn what_happens_is_sent_to_a_log_server() -> TestResult {
    const SYSLOG: &str = "/api/v1/syslog";
    run_async(async {
        let app = TestApp::start(&test_config(false)).await?;
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        let port = socket.local_addr()?.port();
        let (status, _) = app
            .send(Method::POST, "/api/v1/syslog/test", &app.admin, None)
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let settings = |server: &str| {
            json_obj([
                ("server", Value::from(server)),
                ("port", Value::from(port)),
                ("protocol", Value::from("udp")),
            ])
        };
        for wrong in ["", "log server", "a\nb"] {
            let (status, body) = app
                .send(Method::PUT, SYSLOG, &app.admin, Some(settings(wrong)))
                .await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{wrong}: {body}");
        }
        let operator = app.user("op", "operator", "prod-core").await?;
        let (status, _) = app
            .send(Method::PUT, SYSLOG, &operator, Some(settings("127.0.0.1")))
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);

        app.call(Method::PUT, SYSLOG, Some(settings("127.0.0.1")))
            .await?;
        app.call(Method::POST, "/api/v1/syslog/test", None).await?;
        // Everything that is done from now on arrives, the change of the settings included.
        let mut lines = Vec::new();
        while !lines
            .iter()
            .any(|line: &String| line.contains("syslog.test"))
        {
            lines.push(next_line(&socket).await?);
        }
        let all = lines.join("\n");
        assert!(all.contains("Messages of WhiteR VE arrive"), "{all}");
        assert!(lines.iter().all(|line| line.starts_with('<')), "{all}");
        assert!(lines.iter().all(|line| !line.contains('\n')), "{all}");
        let audited = lines.iter().find(|line| line.contains("syslog.test"));
        let audited = audited.cloned().unwrap_or_default();
        assert!(audited.contains("actor='admin'"), "{audited}");
        assert!(audited.contains(" whiter-ve - audit - "), "{audited}");

        app.call(Method::DELETE, SYSLOG, None).await?;
        let read = app.call(Method::GET, SYSLOG, None).await?;
        assert_eq!(read["settings"], Value::Null, "{read}");
        Ok(())
    })
}
