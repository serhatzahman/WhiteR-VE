//! The provider with a real OpenTofu or Terraform. Set `WHITER_TEST_TOFU` to its path.

use std::path::Path;
use std::process::Output;

use crate::common::{Server, TestError, TestResult, approve_everything, run};
use serde_json::Value;

const PROVIDER: &str = env!("CARGO_BIN_EXE_terraform-provider-whiter");

const MAIN: &str = r#"
terraform {
  required_providers {
    whiter = { source = "whiter/whiter" }
  }
}

provider "whiter" {
  approval_wait_minutes = 1
}

resource "whiter_setting" "quota" {
  kind     = "quotas"
  name     = "shared"
  settings = jsonencode({
    display_name    = "Shared"
    max_vcpus       = 2
    max_memory_mib  = 2048
    max_storage_gib = 10
    allowed_vlans   = []
  })
}

resource "whiter_workload" "shop" {
  vmid       = 210
  project_id = "web"
  name       = "shop"
  kind       = "lxc_ct"
  vcpus      = 2
  memory_mib = MEMORY
  running    = true
  container = jsonencode({
    template = "TEMPLATE.tar.zst"
    disk     = { size_gib = 8, pool = "local" }
    nics     = [{ bridge = "vmbr0" }]
  })
  depends_on = [whiter_setting.quota]
}

data "whiter_query" "shop" {
  path = "workloads/${whiter_workload.shop.vmid}"
}

output "status" {
  value = jsondecode(data.whiter_query.shop.result).status
}
"#;

struct Tofu<'a> {
    program: String,
    dir: &'a Path,
    server: &'a Server,
}

impl Tofu<'_> {
    fn write(&self, memory: u32, template: &str) -> TestResult {
        let main = MAIN
            .replace("MEMORY", &memory.to_string())
            .replace("TEMPLATE", template);
        Ok(std::fs::write(self.dir.join("main.tf"), main)?)
    }

    async fn run(&self, args: &[&str]) -> Result<Output, TestError> {
        let command = tokio::process::Command::new(&self.program)
            .args(args)
            .current_dir(self.dir)
            .env("TF_CLI_CONFIG_FILE", self.dir.join("cli.tfrc"))
            .env("CHECKPOINT_DISABLE", "1")
            .env("WHITER_ENDPOINT", &self.server.endpoint)
            .env("WHITER_TOKEN", &self.server.token)
            .env("WHITER_CONFIG", self.dir.join("none.json"))
            .kill_on_drop(true)
            .output()
            .await?;
        Ok(command)
    }

    async fn succeed(&self, args: &[&str]) -> Result<String, TestError> {
        let output = self.run(args).await?;
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        if !output.status.success() {
            return Err(format!(
                "{args:?}\n{}\n{}",
                text(&output.stdout),
                text(&output.stderr)
            )
            .into());
        }
        Ok(text(&output.stdout))
    }

    /// Whether a new plan would change anything.
    async fn is_settled(&self) -> Result<bool, TestError> {
        let output = self
            .run(&["plan", "-no-color", "-detailed-exitcode"])
            .await?;
        Ok(output.status.code() == Some(0))
    }
}

const APPLY: &[&str] = &["apply", "-no-color", "-auto-approve"];

#[test]
fn opentofu_creates_changes_imports_and_destroys() -> TestResult {
    let Ok(program) = std::env::var("WHITER_TEST_TOFU") else {
        eprintln!("skipped: WHITER_TEST_TOFU is not set");
        return Ok(());
    };
    run(async {
        let server = Server::start(true).await?;
        let client = &server.client;
        let dir = tempfile::tempdir()?;
        let tofu = Tofu {
            program,
            dir: dir.path(),
            server: &server,
        };
        let provider = Path::new(PROVIDER).parent().ok_or("no directory")?;
        let config = format!(
            "provider_installation {{\n  dev_overrides {{\n    \"whiter/whiter\" = {}\n  }}\n  \
             direct {{}}\n}}\n",
            Value::from(provider.to_string_lossy())
        );
        std::fs::write(dir.path().join("cli.tfrc"), config)?;

        tofu.write(1024, "debian-12")?;
        tofu.succeed(&["validate", "-no-color"]).await?;
        let output = tofu.succeed(APPLY).await?;
        assert!(output.contains("2 added"), "{output}");
        assert!(output.contains("status = \"running\""), "{output}");
        let created = client.workload(210).await?;
        assert_eq!(created.memory.to_mib(), 1024);
        assert!(tofu.is_settled().await?);

        // In place.
        tofu.write(1536, "debian-12")?;
        let output = tofu.succeed(APPLY).await?;
        assert!(output.contains("1 changed"), "{output}");
        let changed = client.workload(210).await?;
        assert_eq!((changed.id, changed.memory.to_mib()), (created.id, 1536));

        // Somebody else has changed something meanwhile.
        let stop = whiter_client::Guarded::stop(&changed, false);
        let colleague = server.colleague().await?;
        let approving = tokio::spawn(approve_everything(colleague.clone(), 1));
        let consent = whiter_client::Consent {
            wait: std::time::Duration::from_secs(20),
            always: false,
        };
        client.call_guarded(&stop, consent, |_| {}).await?;
        approving.await??;
        assert!(!tofu.is_settled().await?);
        tofu.succeed(APPLY).await?;
        assert!(tofu.is_settled().await?);

        // Another template needs another container, which has to be approved.
        tofu.write(1536, "debian-13")?;
        let approving = tokio::spawn(approve_everything(colleague.clone(), 1));
        let output = tofu.succeed(APPLY).await?;
        assert!(
            output.contains("1 added, 0 changed, 1 destroyed"),
            "{output}"
        );
        assert_eq!(approving.await??, ["workload.delete"]);
        assert_ne!(client.workload(210).await?.id, created.id);

        // Forgotten and found again.
        tofu.succeed(&["state", "rm", "whiter_workload.shop"])
            .await?;
        assert!(!tofu.is_settled().await?);
        tofu.succeed(&["import", "-no-color", "whiter_workload.shop", "210"])
            .await?;
        tofu.succeed(APPLY).await?;
        assert!(tofu.is_settled().await?);
        assert_eq!(client.list_workloads().await?.len(), 1);

        let approving = tokio::spawn(approve_everything(colleague, 1));
        // Quotas cannot be deleted, only the workload can.
        let target = "-target=whiter_workload.shop";
        let output = tofu
            .succeed(&["destroy", "-no-color", "-auto-approve", target])
            .await?;
        assert!(output.contains("1 destroyed"), "{output}");
        approving.await??;
        assert!(client.list_workloads().await?.is_empty());
        Ok(())
    })
}
