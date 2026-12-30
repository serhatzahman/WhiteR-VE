//! The real program against a real API with a simulated hypervisor.

#[path = "../../../whiter-iac/tests/iac/common.rs"]
mod common;

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use common::{Server, TestError, TestResult, approve_everything, run};

const PATIENCE: Duration = Duration::from_secs(60);
const PASSWORD: &str = "admin-secret-password\n";

const SHOP: &str = "\
project: web
workloads:
  - vmid: 211
    name: shop
    kind: kvm_vm
    vcpus: 2
    memory_mib: 2048
    state: stopped
    vm:
      devices:
        - { type: disk, size_gib: 1, pool: local }
";

/// A computer on which somebody uses the program.
struct Desk {
    dir: TempDir,
}

struct Output {
    success: bool,
    /// The result.
    text: String,
    /// Progress and errors.
    notes: String,
}

impl Desk {
    fn new() -> Result<Self, TestError> {
        Ok(Self {
            dir: TempDir::new()?,
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Runs the program to its end, whatever that is.
    async fn try_run(&self, arguments: &[&str], input: &str) -> Result<Output, TestError> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_whiterctl"));
        for name in ["CLUSTER", "ENDPOINT", "TOKEN", "TLS_SHA256_PIN"] {
            command.env_remove(format!("WHITER_{name}"));
        }
        let mut child = command
            .args(arguments)
            .current_dir(self.dir.path())
            .env("WHITER_CONFIG", self.path("clusters.json"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            // Most commands do not read it.
            let _ = stdin.write_all(input.as_bytes()).await;
        }
        let output = tokio::time::timeout(PATIENCE, child.wait_with_output()).await??;
        Ok(Output {
            success: output.status.success(),
            text: String::from_utf8(output.stdout)?,
            notes: String::from_utf8(output.stderr)?,
        })
    }

    async fn run(&self, arguments: &[&str]) -> Result<String, TestError> {
        let output = self.try_run(arguments, "").await?;
        if !output.success {
            return Err(format!("{arguments:?}: {}{}", output.text, output.notes).into());
        }
        Ok(output.text)
    }

    /// Why it does not work.
    async fn fail(&self, arguments: &[&str]) -> Result<String, TestError> {
        let output = self.try_run(arguments, "").await?;
        if output.success {
            return Err(format!("{arguments:?} works: {}", output.text).into());
        }
        Ok(output.notes)
    }

    async fn json(&self, arguments: &[&str]) -> Result<Value, TestError> {
        let mut arguments = arguments.to_vec();
        arguments.extend(["-o", "json"]);
        Ok(serde_json::from_str(&self.run(&arguments).await?)?)
    }

    async fn login(&self, server: &Server) -> TestResult {
        let arguments = [
            "login",
            "home",
            "--endpoint",
            &server.endpoint,
            "-u",
            "admin",
            "--password-stdin",
        ];
        let output = self.try_run(&arguments, PASSWORD).await?;
        assert!(output.success, "{}", output.notes);
        assert!(output.text.contains("Logged in to home"), "{}", output.text);
        Ok(())
    }
}

fn text_at<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

#[test]
fn workloads_are_found_and_used_by_their_tags() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let desk = Desk::new()?;
        desk.login(&server).await?;
        tokio::fs::write(desk.path("shop.yaml"), SHOP).await?;
        desk.run(&["apply", "-f", "shop.yaml", "--yes"]).await?;
        let label = ["vm", "label", "211", "--add", "home", "--add", "x"];
        desk.run(&label).await?;
        let label = ["vm", "label", "211", "--remove", "x", "--notes", "Mine"];
        desk.run(&label).await?;
        let shown = desk.json(&["vm", "show", "211"]).await?;
        assert_eq!(text_at(&shown, "/labels/tags/0"), "home");
        assert_eq!(shown.pointer("/labels/tags/1"), None);
        assert_eq!(text_at(&shown, "/labels/notes"), "Mine");
        let of_home = desk.json(&["vm", "list", "--tag", "home"]).await?;
        assert_eq!(of_home.as_array().map(Vec::len), Some(1));
        let of_x = desk.json(&["vm", "list", "--tag", "x"]).await?;
        assert_eq!(of_x.as_array().map(Vec::len), Some(0));

        let started = desk.run(&["vm", "start", "--tag", "home"]).await?;
        assert_eq!(started.trim(), "1 workload started.");
        let started = desk.run(&["vm", "start", "--tag", "home"]).await?;
        assert_eq!(started.trim(), "0 workloads started.");
        let stopped = desk.run(&["vm", "stop", "211"]).await?;
        assert_eq!(stopped.trim(), "1 workload stopped.");
        let problem = desk.fail(&["vm", "start", "--tag", "x"]).await?;
        assert!(problem.contains("no workload has the tag x"), "{problem}");
        let pools = desk.run(&["storage"]).await?;
        assert!(pools.contains("512.0 GiB"), "{pools}");
        Ok(())
    })
}

#[test]
fn a_login_is_remembered_until_the_logout() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let desk = Desk::new()?;
        assert!(
            desk.fail(&["status"])
                .await?
                .contains("log in to one first")
        );
        let wrong = [
            "login",
            "home",
            "--endpoint",
            &server.endpoint,
            "-u",
            "admin",
            "--password-stdin",
        ];
        assert!(!desk.try_run(&wrong, "not-the-password\n").await?.success);
        desk.login(&server).await?;
        let clusters = desk.run(&["clusters", "list"]).await?;
        assert!(
            clusters.contains("home") && clusters.contains(&server.endpoint),
            "{clusters}"
        );
        assert!(!clusters.contains(&server.token));
        desk.run(&["status"]).await?;
        assert_eq!(desk.run(&["vm", "list"]).await?.trim(), "Nothing.");

        // A token with fewer rights, as for a language model.
        let create = [
            "tokens",
            "create",
            "assistant",
            "--scope",
            "read_only",
            "--mcp",
        ];
        let output = desk.try_run(&create, "").await?;
        assert!(
            output.success && output.notes.contains("only once"),
            "{}",
            output.notes
        );
        let token = output.text.trim();
        assert_eq!(output.text.lines().count(), 1);
        let maintenance = ["api", "POST", "quotas", "-d", "{}", "--token", token];
        assert!(!desk.fail(&maintenance).await?.is_empty());
        let listed = desk.json(&["tokens", "list"]).await?;
        assert_eq!(text_at(&listed, "/0/name"), "assistant");
        let id = text_at(&listed, "/0/id");
        // Without somebody to ask, it does not guess.
        assert!(
            desk.fail(&["tokens", "delete", id])
                .await?
                .contains("--yes")
        );
        desk.run(&["tokens", "delete", id, "--yes"]).await?;
        assert!(
            desk.fail(&["vm", "list", "--token", token])
                .await?
                .contains("log in again")
        );

        let audit = desk.run(&["audit", "--limit", "20"]).await?;
        assert!(
            audit.starts_with("TIME (UTC)") && audit.contains("admin"),
            "{audit}"
        );
        assert_eq!(desk.run(&["notices"]).await?, "Nothing.\n");
        // The old login ends with the old password.
        let passwords = format!("{PASSWORD}another-secret-password\n");
        let output = desk
            .try_run(&["password", "--password-stdin"], &passwords)
            .await?;
        assert!(output.success, "{}", output.notes);
        assert!(!desk.try_run(&["vm", "list"], "").await?.success);
        desk.run(&["logout"]).await?;
        assert!(desk.fail(&["vm", "list"]).await?.contains("log in again"));
        Ok(())
    })
}

#[test]
fn a_description_is_applied_and_exported() -> TestResult {
    run(async {
        let server = Server::start(true).await?;
        let desk = Desk::new()?;
        desk.login(&server).await?;
        std::fs::write(desk.path("shop.yaml"), SHOP)?;
        let plan = desk.run(&["plan", "-f", "shop.yaml"]).await?;
        assert!(plan.contains("create   workload 211 (shop)"), "{plan}");
        assert!(
            desk.fail(&["apply", "-f", "shop.yaml"])
                .await?
                .contains("--yes")
        );
        desk.run(&["apply", "-f", "shop.yaml", "--yes"]).await?;
        let list = desk.run(&["vm", "list"]).await?;
        assert!(list.contains("shop") && list.contains("stopped"), "{list}");

        // What was exported describes the same.
        std::fs::create_dir(desk.path("all"))?;
        std::fs::write(desk.path("all/one.yaml"), desk.run(&["export"]).await?)?;
        let plan = desk.json(&["plan", "-f", "all"]).await?;
        assert_eq!(
            plan.pointer("/steps"),
            Some(&Value::Array(Vec::new())),
            "{plan}"
        );
        assert_eq!(plan.pointer("/unchanged"), Some(&Value::from(1)));

        desk.run(&["vm", "start", "211"]).await?;
        let refused = desk
            .fail(&["vm", "stop", "211", "--approval-wait", "0"])
            .await?;
        assert!(refused.contains("428"), "{refused}");
        let approving = tokio::spawn(approve_everything(server.colleague().await?, 2));
        desk.run(&["vm", "stop", "211", "--force"]).await?;
        assert!(desk.fail(&["vm", "delete", "211"]).await?.contains("--yes"));
        let deleted = desk.run(&["vm", "delete", "211", "--yes"]).await?;
        assert!(
            deleted.contains("Workload 211 (shop) is deleted."),
            "{deleted}"
        );
        assert_eq!(approving.await??, ["workload.stop", "workload.delete"]);
        assert!(server.client.list_workloads().await?.is_empty());
        Ok(())
    })
}

#[test]
fn a_workload_goes_back_to_a_snapshot() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let desk = Desk::new()?;
        desk.login(&server).await?;
        std::fs::write(desk.path("shop.yaml"), SHOP)?;
        desk.run(&["apply", "-f", "shop.yaml", "--yes"]).await?;
        let list = ["snapshots", "list", "211"];
        assert_eq!(desk.run(&list).await?.trim(), "Nothing.");

        let about = ["--description", "before the update"];
        let take = [&["snapshots", "take", "211", "first"], &about[..]].concat();
        assert!(desk.run(&take).await?.contains("first of 211 is ready"));
        let known = desk.run(&list).await?;
        assert!(
            known.contains("before the update") && known.contains("stopped"),
            "{known}"
        );
        let clone = ["vm", "clone", "211", "212", "copy", "--snapshot", "first"];
        let cloned = desk.run(&clone).await?;
        assert!(cloned.contains("212 is a copy of 211"), "{cloned}");
        let grow = ["vm", "grow", "212", "--size", "70"];
        let grown = desk.run(&grow).await?;
        assert!(grown.contains("of 212 has 70 GiB"), "{grown}");
        assert!(
            desk.fail(&["vm", "grow", "212", "--size", "1"])
                .await?
                .contains("smaller")
        );
        desk.run(&["vm", "delete", "212", "--yes"]).await?;
        let restore = ["snapshots", "restore", "211", "first"];
        // Nobody can be asked here.
        assert!(desk.fail(&restore).await?.contains("--yes"));
        desk.run(&[&restore[..], &["--yes"]].concat()).await?;
        desk.run(&["snapshots", "delete", "211", "first", "--yes"])
            .await?;
        assert_eq!(desk.run(&list).await?.trim(), "Nothing.");

        // Nothing has been recorded yet, which is no error.
        let past = desk.run(&["history", "211", "--range", "week"]).await?;
        assert_eq!(past.trim(), "Nothing.");
        desk.run(&["history"]).await?;
        assert_eq!(
            desk.run(&["networks", "--addresses"]).await?.trim(),
            "Nothing."
        );
        Ok(())
    })
}

#[test]
fn an_application_is_installed_with_a_password() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let desk = Desk::new()?;
        desk.login(&server).await?;
        let list = desk.run(&["apps", "list"]).await?;
        assert!(
            list.contains("jellyfin") && list.contains("media"),
            "{list}"
        );
        let shown = desk.run(&["apps", "show", "grafana"]).await?;
        assert!(shown.contains("PORT=3000") && shown.contains("asked for"));
        assert!(!shown.contains("database_password"));
        assert_eq!(desk.run(&["apps", "installed"]).await?.trim(), "Nothing.");

        let place = ["--project", "web", "--pool", "local"];
        let install = [&["apps", "install", "grafana"], &place[..]].concat();
        let own = ["--set", "PORT=3456", "--disk-gib", "3", "--passwords-stdin"];
        let install = [&install[..], &own].concat();
        let short = desk.try_run(&install, "short\n").await?;
        assert!(!short.success && short.notes.contains("10 characters"));
        let output = desk.try_run(&install, "correct horse\n").await?;
        assert!(output.success, "{}", output.notes);
        assert!(output.text.contains("Grafana runs as workload 100."));
        assert!(output.notes.contains("http://127.0.0.1:3456"));
        let installed = desk.run(&["apps", "installed"]).await?;
        assert!(installed.contains("http://127.0.0.1:3456"), "{installed}");
        let updated = desk.run(&["apps", "update", "100"]).await?;
        assert!(updated.contains("up to date"));

        // Nobody accepts a licence by accident.
        let game = [&["apps", "install", "minecraft"], &place[..]].concat();
        assert!(desk.fail(&game).await?.contains("--accept"));
        desk.run(&[&game[..], &["--accept"]].concat()).await?;
        assert!(!desk.fail(&["apps", "show", "nothing"]).await?.is_empty());
        Ok(())
    })
}

#[test]
fn a_workload_comes_back_from_its_backup() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let desk = Desk::new()?;
        desk.login(&server).await?;
        let settings = Value::from_iter([
            ("path", Value::from(desk.path("vault").to_string_lossy())),
            ("retention", Value::from_iter([("last", 3)])),
        ]);
        let repositories = Value::from_iter([("vault", settings)]);
        let settings = Value::from_iter([("backup_repositories", repositories)]);
        let vault = Value::from_iter([("settings", settings)]);
        std::fs::write(desk.path("shop.yaml"), SHOP)?;
        std::fs::write(desk.path("vault.json"), vault.to_string())?;
        let apply = ["apply", "-f", "shop.yaml", "-f", "vault.json", "--yes"];
        let output = desk.try_run(&apply, "").await?;
        assert!(
            output.success && output.notes.contains("recovery key"),
            "{}",
            output.notes
        );

        let second = desk.path("second").to_string_lossy().into_owned();
        let add = ["backup", "add", "second", "--path", &second, "--last", "1"];
        let output = desk.try_run(&add, "").await?;
        assert!(
            output.success && output.notes.contains("recovery key"),
            "{}",
            output.notes
        );
        let cloud = [
            "backup",
            "add",
            "cloud",
            "--s3",
            "http://127.0.0.1:1",
            "--bucket",
            "backups",
            "--access-key",
            "k",
            "--secret-stdin",
        ];
        // The server asks the storage, and nobody answers there.
        let output = desk.try_run(&cloud, "secret\n").await?;
        assert!(
            !output.success && output.notes.contains("cannot be reached"),
            "{}",
            output.notes
        );

        desk.run(&["backup", "run", "211", "vault"]).await?;
        let points = desk.run(&["backup", "list", "vault"]).await?;
        assert!(
            points.contains("shop") && points.contains("MiB"),
            "{points}"
        );
        desk.run(&["backup", "check", "vault", "shop"]).await?;
        let taken = desk
            .fail(&["backup", "restore", "vault", "shop", "--vmid", "211"])
            .await?;
        assert!(!taken.is_empty());
        let restore = [
            "backup",
            "restore",
            "vault",
            "211",
            "--vmid",
            "311",
            "--as-copy",
        ];
        assert!(
            desk.run(&restore)
                .await?
                .contains("Workload 311 is restored.")
        );
        assert_eq!(server.client.list_workloads().await?.len(), 2);
        desk.run(&["backup", "delete", "vault", "shop", "--yes"])
            .await?;
        assert_eq!(
            desk.run(&["backup", "list", "vault"])
                .await?
                .lines()
                .count(),
            1
        );

        // A failed download leaves nothing behind. This server has no settings to export.
        std::fs::write(desk.path("passphrase"), "correct horse battery staple\n")?;
        let export = [
            "config-backup",
            "host.wrc",
            "--passphrase-file",
            "passphrase",
        ];
        assert!(desk.fail(&export).await?.contains("cannot be exported"));
        assert!(!desk.path("host.wrc").exists());
        Ok(())
    })
}

#[test]
fn the_files_of_a_computer_are_backed_up_and_come_back() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let desk = Desk::new()?;
        desk.login(&server).await?;
        let store = desk.path("store").to_string_lossy().into_owned();
        let settings = ["pc", "settings", "--dir", &store, "--keep", "5"];
        desk.run(&settings).await?;

        let documents = desk.path("Documents");
        let plan = documents.join("plan.txt");
        std::fs::create_dir_all(documents.join("letters"))?;
        std::fs::write(documents.join("letters").join("one.txt"), b"Dear all")?;
        std::fs::write(&plan, b"the plan")?;
        std::fs::write(documents.join("scratch.tmp"), b"temporary")?;
        // Longer than one chunk.
        let big: Vec<u8> = (0..5_000_000u32).map(|n| (n % 251) as u8).collect();
        std::fs::write(documents.join("big.bin"), &big)?;
        let changed = std::fs::metadata(&plan)?.modified()?;

        let back_up = [
            "pc",
            "backup",
            "Documents",
            "--name",
            "desk",
            "--exclude",
            "*.tmp",
        ];
        let number =
            |answer: &Value, pointer: &str| answer.pointer(pointer).and_then(Value::as_u64);
        let first = desk.json(&back_up).await?;
        assert_eq!(number(&first, "/snapshot/files"), Some(3), "{first}");
        assert_eq!(number(&first, "/sent_chunks"), Some(4), "{first}");
        assert_eq!(number(&first, "/skipped"), Some(0), "{first}");
        let first_id = text_at(&first, "/snapshot/id").to_owned();

        // Nothing has changed, so nothing is read or sent.
        let second = desk.json(&back_up).await?;
        assert_eq!(number(&second, "/unchanged"), Some(3), "{second}");
        assert_eq!(number(&second, "/sent_chunks"), Some(0), "{second}");
        std::fs::write(&plan, b"another plan, which is longer")?;
        let third = desk.json(&back_up).await?;
        assert_eq!(number(&third, "/unchanged"), Some(2), "{third}");
        assert_eq!(number(&third, "/sent_chunks"), Some(1), "{third}");

        let computers = desk.run(&["pc", "list"]).await?;
        assert!(computers.contains("desk"), "{computers}");
        let under = ["pc", "files", "desk", "--under", "Documents/letters"];
        let files = desk.run(&under).await?;
        assert!(files.contains("Documents/letters/one.txt"), "{files}");
        assert!(!files.contains("plan.txt"), "{files}");

        // The first backup still has the old plan.
        let restore = [
            "pc",
            "restore",
            "desk",
            "--snapshot",
            &first_id,
            "--to",
            "back",
        ];
        desk.run(&restore).await?;
        let back = desk.path("back").join("Documents");
        assert_eq!(std::fs::read(back.join("big.bin"))?, big);
        assert_eq!(std::fs::read(back.join("plan.txt"))?, b"the plan");
        assert_eq!(
            std::fs::read(back.join("letters").join("one.txt"))?,
            b"Dear all"
        );
        assert!(!back.join("scratch.tmp").exists());
        let seconds = |time: std::time::SystemTime| {
            let since = time.duration_since(std::time::UNIX_EPOCH);
            since.map(|since| since.as_secs()).unwrap_or_default()
        };
        let restored = std::fs::metadata(back.join("plan.txt"))?.modified()?;
        assert_eq!(seconds(restored), seconds(changed));

        // What is there already stays, unless somebody says otherwise.
        let newest = ["pc", "restore", "desk", "--to", "back"];
        let kept = desk.json(&newest).await?;
        assert_eq!(number(&kept, "/written"), Some(0), "{kept}");
        assert_eq!(number(&kept, "/kept"), Some(3), "{kept}");
        let replace = ["pc", "restore", "desk", "--to", "back", "--overwrite"];
        desk.run(&replace).await?;
        assert_eq!(
            std::fs::read(back.join("plan.txt"))?,
            b"another plan, which is longer"
        );

        let delete = ["pc", "delete", "desk", "--snapshot", &first_id, "--yes"];
        desk.run(&delete).await?;
        let unsure = desk.fail(&["pc", "delete", "desk"]).await?;
        assert!(unsure.contains("--yes"), "{unsure}");
        desk.run(&["pc", "delete", "desk", "--yes"]).await?;
        let computers = desk.json(&["pc", "list"]).await?;
        assert_eq!(computers, Value::Array(Vec::new()));
        Ok(())
    })
}

#[test]
fn a_workload_is_limited_and_waits_in_the_recycle_bin() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let desk = Desk::new()?;
        desk.login(&server).await?;
        std::fs::write(desk.path("shop.yaml"), SHOP)?;
        desk.run(&["apply", "-f", "shop.yaml", "--yes"]).await?;
        let number =
            |answer: &Value, pointer: &str| answer.pointer(pointer).and_then(Value::as_u64);

        let policy = [
            "workloads",
            "policy",
            "211",
            "--autostart",
            "on",
            "--start-order",
            "3",
            "--start-delay",
            "20",
        ];
        desk.run(&policy).await?;
        let policy = desk.json(&["workloads", "policy", "211"]).await?;
        assert_eq!(
            policy.get("autostart"),
            Some(&Value::Bool(true)),
            "{policy}"
        );
        assert_eq!(number(&policy, "/start_order"), Some(3), "{policy}");
        assert_eq!(number(&policy, "/start_delay_secs"), Some(20), "{policy}");

        let limit = [
            "workloads",
            "cpu",
            "211",
            "--limit",
            "150",
            "--weight",
            "200",
        ];
        desk.run(&limit).await?;
        let cpu = desk.json(&["workloads", "cpu", "211"]).await?;
        assert_eq!(number(&cpu, "/limit_percent"), Some(150), "{cpu}");
        assert_eq!(number(&cpu, "/weight"), Some(200), "{cpu}");
        // One of them changes, the other one stays.
        desk.run(&["workloads", "cpu", "211", "--limit", "100"])
            .await?;
        let cpu = desk.json(&["workloads", "cpu", "211"]).await?;
        assert_eq!(number(&cpu, "/limit_percent"), Some(100), "{cpu}");
        assert_eq!(number(&cpu, "/weight"), Some(200), "{cpu}");
        desk.run(&["workloads", "cpu", "211", "--clear"]).await?;
        let cpu = desk.json(&["workloads", "cpu", "211"]).await?;
        assert_eq!(number(&cpu, "/limit_percent"), None, "{cpu}");

        let protection = desk.json(&["backup", "protection"]).await?;
        assert_eq!(text_at(&protection, "/workloads/0/level"), "none");
        let protection = desk.run(&["backup", "protection"]).await?;
        assert!(protection.contains("shop"), "{protection}");

        let delete = ["workloads", "delete", "211", "--keep-days", "7", "--yes"];
        desk.run(&delete).await?;
        let workloads = desk.run(&["workloads", "list"]).await?;
        assert!(!workloads.contains("shop"), "{workloads}");
        let bin = desk.json(&["bin", "list"]).await?;
        assert_eq!(text_at(&bin, "/0/name"), "shop");
        desk.run(&["bin", "restore", "211"]).await?;
        let workloads = desk.run(&["workloads", "list"]).await?;
        assert!(workloads.contains("shop"), "{workloads}");
        desk.run(&delete).await?;
        let unsure = desk.fail(&["bin", "empty", "211"]).await?;
        assert!(unsure.contains("--yes"), "{unsure}");
        desk.run(&["bin", "empty", "211", "--yes"]).await?;
        let bin = desk.json(&["bin", "list"]).await?;
        assert_eq!(bin, Value::Array(Vec::new()));

        let syslog = ["syslog", "set", "127.0.0.1", "--port", "5514", "--no-audit"];
        desk.run(&syslog).await?;
        let syslog = desk.json(&["syslog", "show"]).await?;
        assert_eq!(text_at(&syslog, "/settings/server"), "127.0.0.1");
        assert_eq!(syslog.pointer("/settings/audit"), Some(&Value::Bool(false)));
        desk.run(&["syslog", "remove"]).await?;
        let syslog = desk.json(&["syslog", "show"]).await?;
        assert_eq!(syslog.pointer("/settings"), Some(&Value::Null), "{syslog}");

        let hosts = desk.json(&["update-all", "status"]).await?;
        assert!(hosts.get("nodes").is_some_and(Value::is_array), "{hosts}");
        Ok(())
    })
}
