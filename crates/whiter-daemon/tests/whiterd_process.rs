//! Runs the real `whiterd` binary to check secret handling, exposure rules, and HTTPS startup.

#[path = "whiterd_process/cluster.rs"]
mod cluster;
#[path = "whiterd_process/settings.rs"]
mod settings;

use std::fs;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use serde_json::{Map, Value};

type TestError = Box<dyn std::error::Error>;
type TestResult = Result<(), TestError>;

const ADMIN_PASSWORD: &str = "one-time-admin-password";
const NEW_PASSWORD: &str = "operator-chosen-password";

/// `whiterd` without any configuration inherited from the environment of the test run.
fn whiterd() -> Command {
    // Tests that need a special host are run where cargo has not been.
    let program = std::env::var_os("WHITER_TEST_DAEMON");
    let mut command = Command::new(program.unwrap_or(env!("CARGO_BIN_EXE_whiterd").into()));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("WHITER_") {
            command.env_remove(name);
        }
    }
    command.stdin(Stdio::null());
    command
}

/// A port for a daemon that is started afterwards. Ports that the system chooses do not work well
/// for that: it may give them to an outgoing connection of another test before the daemon starts.
fn free_port(address: IpAddr) -> std::io::Result<u16> {
    // Below the ranges for outgoing connections of Linux and Windows.
    const FIRST: u16 = 20_000;
    const COUNT: u16 = 12_000;
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let start = std::process::id() % u32::from(COUNT);
    let start = u16::try_from(start).unwrap_or_default();
    let mut result = Err(std::io::ErrorKind::AddrInUse.into());
    for _ in 0..100 {
        let step = NEXT.fetch_add(1, Ordering::Relaxed) % COUNT;
        let port = FIRST + (start + step) % COUNT;
        result = TcpListener::bind((address, port)).map(|_| port);
        if result.is_ok() {
            break;
        }
    }
    result
}

fn output_text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn help_does_not_reveal_secrets_from_the_environment() -> TestResult {
    let secrets = [
        ("WHITER_JWT_SECRET", "leaked-jwt-secret-0123456789abcdef"),
        ("WHITER_VAULT_PASSPHRASE", "leaked-vault-passphrase"),
        ("WHITER_ADMIN_PASSWORD", "leaked-admin-password"),
        ("WHITER_METRICS_TOKEN", "leaked-metrics-token"),
    ];
    for flag in ["--help", "-h"] {
        let output = whiterd().envs(secrets).arg(flag).output()?;
        assert!(output.status.success());
        let text = output_text(&output);
        for (name, value) in secrets {
            assert!(text.contains(name), "{name} is undocumented in {flag}");
            assert!(!text.contains(value), "{flag} leaks {name}");
        }
        // The values that used to be built in.
        assert!(!text.contains("whiter-dev-"));
    }
    Ok(())
}

#[test]
fn unsafe_exposure_and_missing_secrets_are_refused() -> TestResult {
    let dir = tempfile::tempdir()?;
    let data_dir = dir.path().join("data");
    for (args, reason) in [
        (&["--bind", "0.0.0.0:0"][..], "without TLS"),
        (&["--dev", "--bind", "0.0.0.0:0"][..], "loopback"),
        (&["--bind", "127.0.0.1:0"][..], "WHITER_VAULT_PASSPHRASE"),
    ] {
        let output = whiterd()
            .args(args)
            .arg("--data-dir")
            .arg(&data_dir)
            .output()?;
        assert!(!output.status.success(), "{args:?} was accepted");
        let text = output_text(&output);
        assert!(text.contains(reason), "{args:?}: {text}");
    }
    assert!(!data_dir.exists(), "refused starts must not leave state");
    Ok(())
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn json_obj<const N: usize>(entries: [(&str, &str); N]) -> Value {
    Value::Object(Map::from_iter(
        entries.map(|(key, value)| (key.to_owned(), Value::from(value))),
    ))
}

async fn wait_until_ready(client: &reqwest::Client, base: &str) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match client.get(format!("{base}/api/v1/health")).send().await {
            Ok(response) if response.status().is_success() => return Ok(()),
            Err(err) if Instant::now() > deadline => return Err(err.into()),
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

async fn login(client: &reqwest::Client, base: &str, password: &str) -> Result<String, TestError> {
    let body: Value = client
        .post(format!("{base}/api/v1/auth/login"))
        .json(&json_obj([("username", "admin"), ("password", password)]))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(body
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or("missing access_token")?
        .to_owned())
}

fn write(dir: &Path, name: &str, content: &str) -> Result<std::path::PathBuf, std::io::Error> {
    let path = dir.join(name);
    fs::write(&path, content)?;
    Ok(path)
}

#[test]
fn production_start_serves_https_and_forces_password_change() -> TestResult {
    let dir = tempfile::tempdir()?;
    let data_dir = dir.path().join("data");
    let generated = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()])?;
    let certificate = generated.cert.pem();
    let port = free_port(Ipv4Addr::LOCALHOST.into())?;
    let base = format!("https://127.0.0.1:{port}");

    let child = whiterd()
        .env("WHITER_BIND", format!("127.0.0.1:{port}"))
        .env("WHITER_DATA_DIR", &data_dir)
        .env("WHITER_HYPERVISOR", "stub")
        .env(
            "WHITER_TLS_CERT",
            write(dir.path(), "cert.pem", &certificate)?,
        )
        .env(
            "WHITER_TLS_KEY",
            write(dir.path(), "key.pem", &generated.key_pair.serialize_pem())?,
        )
        .env(
            "WHITER_VAULT_PASSPHRASE_FILE",
            write(dir.path(), "vault", "test vault passphrase\n")?,
        )
        .env(
            "WHITER_ADMIN_PASSWORD_FILE",
            write(dir.path(), "admin", &format!("{ADMIN_PASSWORD}\n"))?,
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let _daemon = Daemon(child);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .add_root_certificate(reqwest::Certificate::from_pem(certificate.as_bytes())?)
            .build()?;
        wait_until_ready(&client, &base).await?;
        assert_eq!(fs::read_to_string(data_dir.join("jwt.key"))?.len(), 64);

        let workloads = |token: String| {
            client
                .get(format!("{base}/api/v1/workloads"))
                .bearer_auth(token)
                .send()
        };
        let first_token = login(&client, &base, ADMIN_PASSWORD).await?;
        assert_eq!(
            workloads(first_token.clone()).await?.status(),
            StatusCode::FORBIDDEN
        );
        let refused = client
            .post(format!("{base}/api/v1/auth/password"))
            .bearer_auth(&first_token)
            .json(&json_obj([
                ("current_password", "not the password"),
                ("new_password", NEW_PASSWORD),
            ]))
            .send()
            .await?;
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
        // The web interface tells a wrong password from an ended session with it.
        assert_eq!(
            refused.json::<Value>().await?.get("error"),
            Some(&Value::from("invalid credentials"))
        );
        client
            .post(format!("{base}/api/v1/auth/password"))
            .bearer_auth(&first_token)
            .json(&json_obj([
                ("current_password", ADMIN_PASSWORD),
                ("new_password", NEW_PASSWORD),
            ]))
            .send()
            .await?
            .error_for_status()?;

        let token = login(&client, &base, NEW_PASSWORD).await?;
        let listed = workloads(token.clone()).await?;
        assert_eq!(listed.status(), StatusCode::OK);
        // No sample workload outside --dev.
        assert_eq!(listed.json::<Value>().await?, Value::Array(Vec::new()));

        // The TLS listener passes the client address on to the audit log.
        let audit: Value = client
            .get(format!("{base}/api/v1/audit?limit=1"))
            .bearer_auth(token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(
            audit
                .pointer("/records/0/source_ip")
                .and_then(Value::as_str),
            Some("127.0.0.1")
        );

        let page = client.get(&base).send().await?.error_for_status()?;
        assert!(page.headers().contains_key("content-security-policy"));
        assert!(page.text().await?.contains("WhiteR VE"));
        Ok(())
    })
}

/// An address of this computer that others can reach, if it has one.
fn outside_address() -> Option<IpAddr> {
    // Only chooses a route, nothing is sent.
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_loopback() && !address.is_unspecified()).then_some(address)
}

#[test]
fn the_web_interface_stays_in_the_vpn() -> TestResult {
    let Some(address) = outside_address() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let generated = rcgen::generate_simple_self_signed(vec![address.to_string()])?;
    let certificate = generated.cert.pem();
    let cert = write(dir.path(), "cert.pem", &certificate)?;
    let key = write(dir.path(), "key.pem", &generated.key_pair.serialize_pem())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    for (access, expected) in [
        (None, StatusCode::FORBIDDEN),
        (Some("lan"), StatusCode::OK),
        (Some("off"), StatusCode::NOT_FOUND),
    ] {
        let port = free_port(address)?;
        let mut command = whiterd();
        command
            .env("WHITER_BIND", format!("{address}:{port}"))
            .env("WHITER_DATA_DIR", dir.path().join("data"))
            .env("WHITER_HYPERVISOR", "stub")
            .env("WHITER_TLS_CERT", &cert)
            .env("WHITER_TLS_KEY", &key)
            .env("WHITER_VAULT_PASSPHRASE", "test vault passphrase")
            .env("WHITER_ADMIN_PASSWORD", ADMIN_PASSWORD)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(access) = access {
            command.env("WHITER_WEB_ACCESS", access);
        }
        let _daemon = Daemon(command.spawn()?);
        runtime.block_on(async {
            let client = reqwest::Client::builder()
                .use_rustls_tls()
                .no_proxy()
                .add_root_certificate(reqwest::Certificate::from_pem(certificate.as_bytes())?)
                .build()?;
            let base = format!("https://{address}:{port}");
            // The API answers in any case.
            wait_until_ready(&client, &base).await?;
            let status = client.get(&base).send().await?.status();
            assert_eq!(status, expected, "{access:?}");
            Ok::<_, TestError>(())
        })?;
    }
    Ok(())
}

/// Runs a real VM through the HTTP API. Uses the same variables as the tests of `whiter-kvm`.
#[cfg(target_os = "linux")]
mod kvm {
    use std::path::PathBuf;

    use reqwest::Method;

    use super::*;

    const VM: &str = "/workloads/100";

    fn start_daemon(data_dir: &Path, port: u16) -> Result<Daemon, TestError> {
        let bin = PathBuf::from(std::env::var("WHITER_TEST_BIN_DIR").unwrap_or_default());
        let mut command = whiterd();
        command
            .args(["--dev", "--hypervisor", "kvm", "--disable-jit-destructive"])
            .args(["--bind", &format!("127.0.0.1:{port}")])
            .arg("--data-dir")
            .arg(data_dir)
            .arg("--qemu")
            .arg(bin.join("qemu-system-x86_64"))
            .arg("--qemu-img")
            .arg(bin.join("qemu-img"))
            .arg("--swtpm")
            .arg(bin.join("swtpm"));
        for pool in ["fast", "slow"] {
            command
                .arg("--storage-pool")
                .arg(format!("{pool}={}", data_dir.join(pool).display()));
        }
        if let Some(firmware) = std::env::var_os("WHITER_TEST_FIRMWARE_DIR") {
            command.arg("--firmware-dir").arg(firmware);
        }
        Ok(Daemon(
            command
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        ))
    }

    pub(super) struct Api {
        client: reqwest::Client,
        pub(super) base: String,
        token: String,
    }

    impl Api {
        pub(super) async fn connect(data_dir: &Path, port: u16) -> Result<Self, TestError> {
            let base = format!("http://127.0.0.1:{port}");
            let client = reqwest::Client::new();
            wait_until_ready(&client, &base).await?;
            let password = fs::read_to_string(data_dir.join("dev-admin-password.key"))?;
            let token = login(&client, &base, password.trim()).await?;
            Ok(Self {
                client,
                base,
                token,
            })
        }

        pub(super) async fn call(
            &self,
            method: Method,
            path: &str,
            body: impl Into<reqwest::Body>,
        ) -> Result<Value, TestError> {
            let response = self
                .client
                .request(method, format!("{}/api/v1{path}", self.base))
                .bearer_auth(&self.token)
                .header("content-type", "application/json")
                .body(body)
                .send()
                .await?;
            let status = response.status();
            let body = response.text().await?;
            if !status.is_success() {
                return Err(format!("{path}: {status} {body}").into());
            }
            Ok(serde_json::from_str(&body)?)
        }

        /// Repeats a GET until the field at `pointer` has the `expected` value.
        pub(super) async fn wait_for(
            &self,
            path: &str,
            pointer: &str,
            expected: &str,
        ) -> TestResult {
            let deadline = Instant::now() + Duration::from_secs(40);
            loop {
                let body = self.call(Method::GET, path, "").await?;
                if body.pointer(pointer).and_then(Value::as_str) == Some(expected) {
                    return Ok(());
                }
                if Instant::now() > deadline {
                    return Err(format!("{path} never became {expected}: {body}").into());
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }

    fn qemu_pids(data_dir: &Path) -> Result<Vec<String>, TestError> {
        let mut pids = Vec::new();
        for vm in fs::read_dir(data_dir.join("vms"))? {
            if let Ok(pid) = fs::read_to_string(vm?.path().join("qemu.pid")) {
                pids.push(pid.trim().to_owned());
            }
        }
        Ok(pids)
    }

    fn qemu_pid(data_dir: &Path) -> Result<String, TestError> {
        let first = qemu_pids(data_dir)?.into_iter().next();
        first.ok_or_else(|| "no VM is running".into())
    }

    async fn vm_lifecycle(data_dir: &Path, port: u16) -> TestResult {
        let daemon = start_daemon(data_dir, port)?;
        let api = Api::connect(data_dir, port).await?;
        let health = api.call(Method::GET, "/health", "").await?;
        assert_eq!(
            health.get("hypervisor_backend").and_then(Value::as_str),
            Some("kvm-lxc-oci")
        );
        let secret = api
            .call(
                Method::POST,
                "/vault",
                r#"{"project_id": "prod-core", "name": "root", "kind": "guest_password",
                    "secret_value": "correct horse"}"#,
            )
            .await?;
        let secret_id = secret.get("id").and_then(Value::as_str).unwrap_or_default();
        let spec = format!(
            r#"{{"vmid": 100, "project_id": "prod-core", "name": "cirros", "kind": "kvm_vm",
                "vcpus": 1, "memory": {{"value": 256, "unit": "MB"}}, "auto_start": true,
                "vm": {{"firmware": "bios", "devices": [
                    {{"type": "disk", "size_gib": 1, "pool": "fast", "source_image": "cirros.img"}},
                    {{"type": "nic", "network": {{"mode": "user"}}}}]}},
                "provisioning": {{"admin_user": "ops", "password_secret_id": "{secret_id}"}}}}"#
        );
        api.call(Method::POST, "/workloads", spec).await?;
        let pid = qemu_pid(data_dir)?;

        // Neither the password nor the vault key may be readable in the state store.
        let store = fs::read(data_dir.join("state.redb"))?;
        assert!(!store.windows(13).any(|part| part == b"correct horse"));

        let extra = r#"{"type": "disk", "size_gib": 1, "pool": "fast"}"#;
        api.call(Method::POST, &format!("{VM}/devices"), extra)
            .await?;
        let disk_move = format!("{VM}/disks/disk0/move");
        api.call(Method::POST, &disk_move, r#"{"target_pool": "slow"}"#)
            .await?;
        api.wait_for(&disk_move, "/state", "completed").await?;
        api.wait_for(VM, "/vm/disks/0/pool", "slow").await?;

        // The VM does not notice that the daemon is killed and started again.
        drop(daemon);
        let _daemon = start_daemon(data_dir, port)?;
        let api = Api::connect(data_dir, port).await?;
        assert_eq!(qemu_pid(data_dir)?, pid);
        api.wait_for(VM, "/status", "running").await?;

        // A VM that ends without the API is noticed.
        Command::new("kill").args(["-9", &pid]).status()?;
        api.wait_for(VM, "/status", "stopped").await?;
        api.call(Method::POST, &format!("{VM}/start"), "").await?;
        api.wait_for(VM, "/status", "running").await?;
        api.call(Method::DELETE, VM, "").await?;
        for pool in ["fast", "slow", "vms"] {
            let left: Vec<_> = fs::read_dir(data_dir.join(pool))?.collect();
            assert!(left.is_empty(), "{pool}: {left:?}");
        }
        Ok(())
    }

    const PROXMOX_CONFIG: &str = "name: box\nmemory: 256\ncores: 1\nsata0: \
        local:100/vm-100-disk-0.qcow2\nnet0: e1000=BC:24:11:00:00:01,bridge=vmbr0\n";

    /// Starts a background operation and returns its result.
    pub(super) async fn run_task(
        api: &Api,
        method: Method,
        path: &str,
        body: impl Into<reqwest::Body>,
    ) -> Result<Value, TestError> {
        let task = api.call(method, path, body).await?;
        let id = task.get("id").and_then(Value::as_str).unwrap_or_default();
        let task = format!("/tasks/{id}");
        api.wait_for(&task, "/state", "completed").await?;
        api.call(Method::GET, &task, "").await
    }

    async fn import_and_clone(data_dir: &Path, port: u16, image: Vec<u8>) -> TestResult {
        let _daemon = start_daemon(data_dir, port)?;
        let api = Api::connect(data_dir, port).await?;
        for (name, content) in [
            ("box/vm-100-disk-0.qcow2", image),
            ("box/100.conf", PROXMOX_CONFIG.as_bytes().to_vec()),
        ] {
            let path = format!("/library/import/{name}");
            api.call(Method::PUT, &path, content).await?;
        }
        let import = r#"{"source": "box/100.conf", "vmid": 200, "project_id": "prod-core",
            "pool": "fast", "auto_start": true}"#;
        run_task(&api, Method::POST, "/imports", import).await?;
        let original = "/workloads/200";
        api.wait_for(original, "/status", "running").await?;
        api.wait_for(original, "/vm/disks/0/bus", "sata").await?;
        let force = r#"{"force": true}"#;
        api.call(Method::POST, &format!("{original}/stop"), force)
            .await?;
        for (device, change) in [
            ("disk0", r#"{"bus": "virtio_scsi"}"#),
            ("net0", r#"{"model": "virtio"}"#),
        ] {
            let path = format!("{original}/devices/{device}");
            api.call(Method::PATCH, &path, change).await?;
        }
        api.call(Method::POST, &format!("{original}/template"), "")
            .await?;
        let clone = r#"{"vmid": 201, "name": "copy", "auto_start": true}"#;
        run_task(&api, Method::POST, &format!("{original}/clone"), clone).await?;
        api.wait_for("/workloads/201", "/status", "running").await?;
        assert!(api.call(Method::DELETE, original, "").await.is_err());
        for vm in ["/workloads/201", original] {
            api.call(Method::DELETE, vm, "").await?;
        }
        let pools = api.call(Method::GET, "/storage/pools", "").await?;
        assert_eq!(pools.as_array().map(Vec::len), Some(2));
        for pool in ["fast", "slow", "vms"] {
            let left: Vec<_> = fs::read_dir(data_dir.join(pool))?.collect();
            assert!(left.is_empty(), "{pool}: {left:?}");
        }
        Ok(())
    }

    #[test]
    #[ignore = "needs KVM"]
    fn machines_are_uploaded_imported_and_cloned_through_the_api() -> TestResult {
        let image = std::env::var_os("WHITER_TEST_IMAGE").ok_or("WHITER_TEST_IMAGE is not set")?;
        run_with_daemon(|data_dir, port| {
            let image = fs::read(image)?;
            Ok(async move { import_and_clone(&data_dir, port, image).await })
        })
    }

    #[test]
    #[ignore = "needs KVM"]
    fn vm_is_managed_through_the_api_and_survives_a_daemon_crash() -> TestResult {
        let image = std::env::var_os("WHITER_TEST_IMAGE").ok_or("WHITER_TEST_IMAGE is not set")?;
        run_with_daemon(|data_dir, port| {
            fs::create_dir_all(data_dir.join("images"))?;
            fs::copy(image, data_dir.join("images/cirros.img"))?;
            Ok(async move { vm_lifecycle(&data_dir, port).await })
        })
    }

    /// Runs `test` with a data directory and a port, and kills what it leaves running.
    fn run_with_daemon<F>(test: impl FnOnce(PathBuf, u16) -> Result<F, TestError>) -> TestResult
    where
        F: Future<Output = TestResult>,
    {
        let dir = tempfile::tempdir()?;
        let data_dir = dir.path().join("data");
        let port = free_port(Ipv4Addr::LOCALHOST.into())?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(test(data_dir.clone(), port)?);
        for pid in qemu_pids(&data_dir).unwrap_or_default() {
            Command::new("kill").args(["-9", &pid]).status()?;
        }
        result
    }
}

/// Runs real containers through the HTTP API. Needs root, LXC, Podman, and the directory
/// `WHITER_TEST_CONTAINER_DIR` with the template `alpine.tar.xz` and the image `alpine.tar`.
#[cfg(target_os = "linux")]
mod containers {
    use std::path::PathBuf;
    use std::sync::{Mutex, PoisonError};

    use futures_util::{SinkExt, StreamExt};
    use reqwest::Method;
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message;

    use super::kvm::{Api, run_task};
    use super::*;

    const CONTAINER: &str = r#"{"vmid": 200, "project_id": "prod-core", "name": "box",
        "kind": "lxc_ct", "vcpus": 1, "memory": {"value": 256, "unit": "MB"}, "auto_start": true,
        "container": {"template": "alpine.tar.xz", "disk": {"size_gib": 1, "pool": "local"}}}"#;
    const COMPOSE: &str = "services:\n  app:\n    image: alpine:3.20\n    init: true\n    \
        command: sh -c 'cat /run/secrets/key; echo; exec sleep 1000'\n    secrets: [key]\n\
        secrets: {key: {external: true}}\n";

    fn start_daemon(data_dir: &Path, port: u16, more: &[String]) -> Result<Daemon, TestError> {
        let mut command = whiterd();
        command
            .args(more)
            .args(["--dev", "--hypervisor", "containers"])
            .args(["--air-gapped", "--disable-jit-destructive"])
            .args(["--bind", &format!("127.0.0.1:{port}")])
            .arg("--data-dir")
            .arg(data_dir);
        Ok(Daemon(
            command.stdout(Stdio::null()).stdin(Stdio::null()).spawn()?,
        ))
    }

    /// Runs a command in a terminal and returns everything that is shown.
    async fn run_in(api: &Api, vmid: u32, command: &str) -> Result<String, TestError> {
        let path = format!("/workloads/{vmid}/terminal");
        let ticket = api.call(Method::POST, &path, "{}").await?;
        let ticket = ticket.get("ticket").and_then(Value::as_str);
        let base = api.base.replacen("http", "ws", 1);
        let url = format!(
            "{base}/api/v1/terminal?ticket={}",
            ticket.unwrap_or_default()
        );
        let (mut socket, _) = connect_async(url).await?;
        let mut shown = String::new();
        let mut is_typed = false;
        while let Some(message) =
            tokio::time::timeout(Duration::from_secs(20), socket.next()).await?
        {
            match message? {
                Message::Binary(data) => shown += &String::from_utf8_lossy(&data),
                Message::Close(_) => break,
                _ => {}
            }
            if !is_typed && shown.contains("# ") {
                is_typed = true;
                let line = format!("{command}; exit\n");
                socket.send(Message::binary(line.into_bytes())).await?;
            }
        }
        Ok(shown.replace('\r', ""))
    }

    async fn upload(api: &Api) -> TestResult {
        let files = PathBuf::from(
            std::env::var_os("WHITER_TEST_CONTAINER_DIR")
                .ok_or("WHITER_TEST_CONTAINER_DIR is not set")?,
        );
        for (kind, name) in [
            ("container_template", "alpine.tar.xz"),
            ("container_image", "alpine.tar"),
        ] {
            let path = format!("/library/{kind}/{name}");
            api.call(Method::PUT, &path, fs::read(files.join(name))?)
                .await?;
        }
        Ok(())
    }

    async fn life(data_dir: &Path, port: u16) -> TestResult {
        let daemon = start_daemon(data_dir, port, &[])?;
        let api = Api::connect(data_dir, port).await?;
        upload(&api).await?;

        api.call(Method::POST, "/workloads", CONTAINER).await?;
        let shown = run_in(&api, 200, "hostname").await?;
        assert!(shown.contains("\nbox\n"), "{shown:?}");

        let secret = r#"{"project_id": "prod-core", "name": "key", "kind": "stack_secret",
            "secret_value": "open sesame"}"#;
        let secret = api.call(Method::POST, "/vault", secret).await?;
        let id = secret.get("id").and_then(Value::as_str).unwrap_or_default();
        let settings = |compose: &str, disk: &str| {
            let compose = Value::from(compose);
            format!(
                r#"{{"compose": {compose}, "secrets": {{"key": "{id}"}},
                     "image_archives": ["alpine.tar"]{disk}}}"#
            )
        };
        let disk = r#", "disk": {"size_gib": 2, "pool": "local"}"#;
        let spec = format!(
            r#"{{"vmid": 201, "project_id": "prod-core", "name": "app", "kind": "oci_compose",
                 "vcpus": 1, "memory": {{"value": 256, "unit": "MB"}}, "auto_start": true,
                 "stack": {}}}"#,
            settings(COMPOSE, disk)
        );
        run_task(&api, Method::POST, "/workloads", spec).await?;
        let services = "/workloads/201/services";
        api.wait_for(services, "/0/state", "running").await?;
        let log = api
            .call(Method::GET, "/workloads/201/logs?service=app", "")
            .await?;
        assert!(log.to_string().contains("open sesame"), "{log}");
        let virtual_machine = r#"{"vmid": 202, "project_id": "prod-core", "name": "vm",
            "kind": "kvm_vm", "vcpus": 1, "memory": {"value": 256, "unit": "MB"}}"#;
        let refused = api.call(Method::POST, "/workloads", virtual_machine).await;
        assert!(refused.is_err_and(|err| err.to_string().contains("disabled on this host")));

        // Containers do not notice that the daemon is killed and started again.
        for vmid in [200, 201] {
            run_in(&api, vmid, "echo kept > /tmp/here").await?;
        }
        drop(daemon);
        let _daemon = start_daemon(data_dir, port, &[])?;
        let api = Api::connect(data_dir, port).await?;
        api.wait_for(services, "/0/state", "running").await?;
        for vmid in [200, 201] {
            let path = format!("/workloads/{vmid}");
            api.wait_for(&path, "/status", "running").await?;
            let shown = run_in(&api, vmid, "cat /tmp/here").await?;
            assert!(shown.contains("\nkept\n"), "{shown}");
            let limits = r#"{"vcpus": 2, "memory": {"value": 300, "unit": "MB"}}"#;
            api.call(Method::PUT, &format!("{path}/limits"), limits)
                .await?;
            let group = format!("/sys/fs/cgroup/whiter/{vmid}/memory.max");
            assert_eq!(fs::read_to_string(group)?.trim(), (300 << 20).to_string());
            let usage = api.call(Method::GET, &format!("{path}/usage"), "").await?;
            assert!(usage.get("processes").and_then(Value::as_u64) > Some(0));
        }

        let changed = settings(&COMPOSE.replace("echo;", "echo again;"), "");
        run_task(&api, Method::PUT, "/workloads/201/stack", changed).await?;
        api.wait_for(services, "/0/state", "running").await?;
        let shown = run_in(&api, 201, "cat /tmp/here").await?;
        assert!(shown.contains("No such file"), "{shown}");

        let pools = api.call(Method::GET, "/storage/pools", "").await?;
        assert_eq!(pools.as_array().map(Vec::len), Some(1));
        for vmid in [200, 201] {
            let path = format!("/workloads/{vmid}");
            api.call(Method::DELETE, &path, "").await?;
        }
        for dir in ["disks", "containers", "stacks"].map(|name| data_dir.join(name)) {
            let left: Vec<_> = fs::read_dir(&dir)?.collect();
            assert!(left.is_empty(), "{}: {left:?}", dir.display());
        }
        Ok(())
    }

    /// Answers HTTP requests with the name of the host.
    const SERVER: &str = r#"printf '%s\n' 'while read -r line; do [ ${#line} -gt 1 ] || break; done' 'printf "HTTP/1.0 200 OK\r\n\r\n"; hostname' > /tmp/s; (setsid nc -lk -p 8080 -e sh /tmp/s </dev/null >/dev/null 2>&1 &)"#;

    /// What the proxy answers for a domain, or the status without success.
    async fn fetch(proxy: u16, domain: &str) -> Result<String, TestError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()?;
        let request = client.get(format!("http://127.0.0.1:{proxy}/"));
        let response = request.header("host", domain).send().await?;
        Ok(match response.status().as_u16() {
            200 => response.text().await?.trim().to_owned(),
            status => status.to_string(),
        })
    }

    async fn wait_for_answer(proxy: u16, domain: &str, expected: &str) -> TestResult {
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            let answer = fetch(proxy, domain).await?;
            if answer == expected {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!("{domain} answers {answer} instead of {expected}").into());
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    fn output_of(program: &str, args: &[&str]) -> Result<String, TestError> {
        let output = Command::new(program).args(args).output()?;
        Ok(output_text(&output))
    }

    async fn network(data_dir: &Path, port: u16) -> TestResult {
        let free = || free_port(Ipv4Addr::LOCALHOST.into());
        let (proxy, published) = (free()?, free()?);
        let options = ["--proxy-http".to_owned(), format!("127.0.0.1:{proxy}")];
        let daemon = start_daemon(data_dir, port, &options)?;
        let api = Api::connect(data_dir, port).await?;
        upload(&api).await?;
        let lan = r#"{"project_id": "prod-core", "address": "10.73.0.1/24", "nat": true,
            "mtu": 1400}"#;
        api.call(Method::PUT, "/networks/lan1", lan).await?;

        // A container that only the host may reach.
        let firewall = |remote: &str| {
            format!(
                r#"{{"inbound": "drop", "outbound": "accept", "log": "dropped", "rules": [
                    {{"direction": "in", "action": "accept", "protocol": "tcp",
                      "ports": ["8080"], "remotes": ["{remote}"]}}]}}"#
            )
        };
        let container = format!(
            r#"{{"vmid": 200, "project_id": "prod-core", "name": "box", "kind": "lxc_ct",
                "vcpus": 1, "memory": {{"value": 256, "unit": "MB"}}, "auto_start": true,
                "firewall": {},
                "container": {{"template": "alpine.tar.xz", "disk": {{"size_gib": 1, "pool": "local"}},
                    "nics": [{{"bridge": "lan1", "address":
                        {{"address": "10.73.0.5", "prefix_len": 24, "gateway": "10.73.0.1"}}}}]}}}}"#,
            firewall("10.73.0.1")
        );
        api.call(Method::POST, "/workloads", container).await?;
        run_in(&api, 200, SERVER).await?;
        let shown = run_in(&api, 200, "cat /sys/class/net/eth0/mtu").await?;
        assert!(shown.contains("\n1400\n"), "{shown:?}");
        let route = |vmid: u32, port: u16, domain: &str| {
            format!(r#"{{"vmid": {vmid}, "port": {port}, "domain": "{domain}"}}"#)
        };
        api.call(Method::POST, "/proxy/routes", route(200, 8080, "box.test"))
            .await?;
        wait_for_answer(proxy, "box.test", "box").await?;

        // A stack is reached through the ports it publishes.
        let compose = format!(
            "services:\n  app:\n    image: alpine:3.20\n    init: true\n    hostname: app\n    \
             ports: [\"{published}:8080\"]\n    command: [sleep, '1000']\n"
        );
        let stack = format!(
            r#"{{"vmid": 201, "project_id": "prod-core", "name": "app", "kind": "oci_compose",
                 "vcpus": 1, "memory": {{"value": 256, "unit": "MB"}}, "auto_start": true,
                 "stack": {{"compose": {}, "image_archives": ["alpine.tar"],
                            "disk": {{"size_gib": 2, "pool": "local"}}}}}}"#,
            Value::from(compose)
        );
        run_task(&api, Method::POST, "/workloads", stack).await?;
        api.wait_for("/workloads/201/services", "/0/state", "running")
            .await?;
        run_in(&api, 201, SERVER).await?;
        api.call(
            Method::POST,
            "/proxy/routes",
            route(201, published, "app.test"),
        )
        .await?;
        wait_for_answer(proxy, "app.test", "app").await?;

        // Tightened rules apply at once, for connections of the proxy as well.
        for (vmid, domain) in [(200, "box.test"), (201, "app.test")] {
            let path = format!("/workloads/{vmid}/firewall");
            api.call(Method::PUT, &path, firewall("10.99.0.1")).await?;
            let answer = fetch(proxy, domain).await?;
            assert!(
                ["502", "503", "504"].contains(&answer.as_str()),
                "{domain}: {answer}"
            );
            let flows = format!("/network/flows?vmid={vmid}");
            let flows = api.call(Method::GET, &flows, "").await?;
            assert_eq!(flows.pointer("/0/verdict"), Some(&"drop".into()), "{flows}");
        }
        let path = "/workloads/201/firewall";
        let open = firewall("127.0.0.0/8").replace("8080", &published.to_string());
        api.call(Method::PUT, path, open).await?;
        assert_eq!(fetch(proxy, "app.test").await?, "app");

        // Everything is still there after a crash.
        drop(daemon);
        let _daemon = start_daemon(data_dir, port, &options)?;
        let api = Api::connect(data_dir, port).await?;
        let path = "/workloads/200/firewall";
        assert_ne!(fetch(proxy, "box.test").await?, "box");
        api.call(Method::PUT, path, firewall("10.73.0.1")).await?;
        for (domain, name) in [("box.test", "box"), ("app.test", "app")] {
            wait_for_answer(proxy, domain, name).await?;
        }

        let ping = || output_of("ping", &["-c1", "-W1", "10.73.0.5"]);
        api.call(Method::DELETE, path, "").await?;
        assert!(ping()?.contains(" 0% packet loss"));
        for vmid in [200, 201] {
            let path = format!("/workloads/{vmid}");
            api.call(Method::POST, &format!("{path}/isolate"), "")
                .await?;
            assert!(!ping()?.contains(" 0% packet loss"));
        }
        for domain in ["box.test", "app.test"] {
            wait_for_answer(proxy, domain, "503").await?;
        }
        for vmid in [200, 201] {
            let path = format!("/workloads/{vmid}");
            api.call(Method::DELETE, &path, "").await?;
        }
        api.call(Method::DELETE, "/networks/lan1", "").await?;
        assert_eq!(fetch(proxy, "box.test").await?, "404");
        let rules = output_of("nft", &["list", "ruleset"])?;
        for table in ["whiter_ports", "whiter_routed", "whiter_networks"] {
            assert!(!rules.contains(table), "{rules}");
        }
        assert!(!output_of("ip", &["-br", "link"])?.contains("lan1"));
        Ok(())
    }

    /// Disks need more space than most temporary file systems have.
    fn run_in_data_dir(test: impl AsyncFnOnce(&Path, u16) -> TestResult) -> TestResult {
        // The names of interfaces come from the numbers of the workloads, which are the same.
        static TURN: Mutex<()> = Mutex::new(());
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir_in("/var/tmp")?;
        let port = free_port(Ipv4Addr::LOCALHOST.into())?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        runtime.block_on(test(&dir.path().join("data"), port))
    }

    #[test]
    #[ignore = "needs root, LXC, and Podman"]
    fn containers_are_managed_through_the_api_and_survive_a_daemon_crash() -> TestResult {
        run_in_data_dir(life)
    }

    #[test]
    #[ignore = "needs root, LXC, Podman, and nftables"]
    fn networks_firewalls_and_routes_work_for_containers() -> TestResult {
        run_in_data_dir(network)
    }
}
