//! The archive of a host, and going on with it on another one.

use super::*;

const PASSPHRASE: &str = "passphrase of the vault";
const ARCHIVE_PASSPHRASE: &str = "passphrase of the archive";

/// `whiterd` with its data in `dir`.
fn host(dir: &Path) -> Command {
    let mut command = whiterd();
    command
        .arg("--dev")
        .arg("--data-dir")
        .arg(dir)
        .env("WHITER_VAULT_PASSPHRASE", PASSPHRASE)
        .env("WHITER_ARCHIVE_PASSPHRASE", ARCHIVE_PASSPHRASE)
        .env("WHITER_ADMIN_PASSWORD", ADMIN_PASSWORD);
    command
}

async fn start(dir: &Path, client: &reqwest::Client) -> Result<(Daemon, String), TestError> {
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let child = host(dir)
        .args(["--bind", &format!("127.0.0.1:{port}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let daemon = Daemon(child);
    let base = format!("http://127.0.0.1:{port}");
    wait_until_ready(client, &base).await?;
    Ok((daemon, format!("{base}/api/v1")))
}

#[test]
fn a_host_goes_on_with_its_archive() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (old, new) = (dir.path().join("old"), dir.path().join("new"));
    let archive = dir.path().join("host.wrc");
    let config = |data: &Path, command: &str| {
        let mut config = host(data);
        config.args(["config", command, "--archive"]).arg(&archive);
        config
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let client = reqwest::Client::new();
        let (daemon, api) = start(&old, &client).await?;
        let login = login(&client, api.trim_end_matches("/api/v1"), ADMIN_PASSWORD).await?;
        let post = |path: &str, body: String| {
            let request = client.post(format!("{api}/{path}")).bearer_auth(&login);
            let request = request.header("content-type", "application/json");
            request.body(body).send()
        };
        let quota = r#"{"project_id":"web","display_name":"Web","max_vcpus":4,"max_memory_mib":4096,"max_storage_gib":10,"allowed_vlans":[]}"#;
        post("quotas", quota.to_owned()).await?.error_for_status()?;
        let token = r#"{"name":"monitoring","scope":"read_only","days":30}"#;
        let created = post("auth/tokens", token.to_owned()).await?;
        let created: Value = created.error_for_status()?.json().await?;
        let token = created.get("token").and_then(Value::as_str).ok_or("no token")?;
        let body = json_obj([("passphrase", ARCHIVE_PASSPHRASE)]).to_string();
        let exported = post("host/config-backup", body).await?.error_for_status()?;
        fs::write(&archive, exported.bytes().await?)?;
        drop(daemon);

        let shown = config(&old, "show").output()?;
        assert!(shown.status.success(), "{}", output_text(&shown));
        assert!(output_text(&shown).contains("Records:"));
        let wrong = config(&old, "show")
            .env("WHITER_ARCHIVE_PASSPHRASE", "something else")
            .output()?;
        assert!(!wrong.status.success());

        // Never replaces a state without being told to.
        let refused = config(&old, "restore").output()?;
        assert!(output_text(&refused).contains("--replace"), "{}", output_text(&refused));
        let restored = config(&new, "restore").output()?;
        assert!(restored.status.success(), "{}", output_text(&restored));

        let (_daemon, api) = start(&new, &client).await?;
        let get = |path: &str| client.get(format!("{api}/{path}")).bearer_auth(token).send();
        let quotas = get("quotas").await?.error_for_status()?.text().await?;
        assert!(quotas.contains("\"web\""), "{quotas}");
        let write = client.post(format!("{api}/quotas")).bearer_auth(token);
        let write = write.header("content-type", "application/json").body(quota).send().await?;
        assert_eq!(write.status(), StatusCode::FORBIDDEN);
        TestResult::Ok(())
    })
}
