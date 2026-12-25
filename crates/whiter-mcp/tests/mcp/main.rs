//! The real program against a real API with a simulated hypervisor.

#[path = "../../../whiter-iac/tests/iac/common.rs"]
mod common;
mod http;
mod stdio;

use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::process::{Child, Command};

use common::{Server, TestError};

pub const PATIENCE: Duration = Duration::from_secs(30);
/// What clients of the current revision put in every request.
pub const META: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"test","version":"1"},"io.modelcontextprotocol/clientCapabilities":{}}"#;

pub const SHOP: &str = "\
project: web
workloads:
  - vmid: 210
    name: shop
    kind: lxc_ct
    vcpus: 2
    memory_mib: 1024
    container:
      template: debian-12.tar.zst
      disk: { size_gib: 8, pool: local }
      nics: [{ bridge: vmbr0 }]
";

/// Starts the program with the rights of the administrator.
pub fn start(server: &Server, arguments: &[&str]) -> Result<Child, TestError> {
    // Not the clusters of whoever runs the tests.
    let config = std::env::temp_dir().join("whiter-mcp-test-has-no-clusters.json");
    let child = Command::new(env!("CARGO_BIN_EXE_whiter-mcp"))
        .args(arguments)
        .env("WHITER_CONFIG", config)
        .env("WHITER_ENDPOINT", &server.endpoint)
        .env("WHITER_TOKEN", &server.token)
        .env("WHITER_MCP_TOKEN", "a-token-for-the-tests")
        .env_remove("WHITER_CLUSTER")
        .env_remove("WHITER_TLS_SHA256_PIN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    Ok(child)
}

pub fn text_at<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Actions of the audit log with their targets, oldest first.
pub async fn audited(server: &Server) -> Result<Vec<(String, String)>, TestError> {
    let request = whiter_client::ApiRequest::get(&["audit"]).query("limit", "200");
    let answer = server.client.call(&request).await?;
    let records = answer.pointer("/records").and_then(Value::as_array);
    let mut found = Vec::new();
    for record in records.into_iter().flatten().rev() {
        if record.get("via_mcp") == Some(&Value::Bool(true)) {
            let part = |name| text_at(record, name).to_owned();
            found.push((part("/action"), part("/target")));
        }
    }
    Ok(found)
}
