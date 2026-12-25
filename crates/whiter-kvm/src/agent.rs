//! Client for the guest agent protocol of QEMU, spoken by `whiter-guest-agent` and the stock
//! `qemu-ga` (which freezes Windows volumes through VSS).
//!
//! The other end is controlled by the guest: replies are limited in size and time, and their
//! content is only ever reported, never acted upon.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use uuid::Uuid;
use whiter_core::{CoreError, CoreResult, GuestInterface};

use crate::qmp::read_line;
use whiter_core::json::object;

const MAX_REPLY_BYTES: u64 = 1024 * 1024;
const MAX_INTERFACES: usize = 64;
const MAX_ADDRESSES: usize = 64;
const MAX_TEXT: usize = 256;
const SYNC_TIMEOUT: Duration = Duration::from_secs(5);
/// Sent and expected before a synchronization reply. It never occurs in UTF-8 text.
const SENTINEL: u8 = 0xff;

pub(crate) const FAST: Duration = Duration::from_secs(10);
/// Freezing first writes back everything the guest has cached.
pub(crate) const FREEZE: Duration = Duration::from_secs(60);

/// Runs one agent command on a fresh connection.
pub(crate) async fn execute(socket: &Path, command: &str, timeout: Duration) -> CoreResult<Value> {
    let silent = || CoreError::Conflict("the guest agent is not responding".to_owned());
    let mut stream = tokio::time::timeout(SYNC_TIMEOUT, synchronize(socket))
        .await
        .map_err(|_| silent())??;
    let exchange = async {
        send(&mut stream, command, None).await?;
        receive(&mut stream).await
    };
    let reply = tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| silent())??;
    if let Some(error) = reply.get("error") {
        let description = error.get("desc").and_then(Value::as_str);
        return Err(CoreError::Conflict(format!(
            "the guest agent refused {command}: {}",
            limited(description.unwrap_or("unknown error"))
        )));
    }
    reply.get("return").cloned().ok_or_else(invalid_reply)
}

/// Connects and discards replies to earlier, abandoned commands.
async fn synchronize(socket: &Path) -> CoreResult<BufReader<UnixStream>> {
    let stream = UnixStream::connect(socket).await.map_err(connection)?;
    let mut stream = BufReader::new(stream);
    let id = u64::from(Uuid::new_v4().as_fields().0);
    // Resets the parser of the agent in case it is in the middle of a message.
    stream.write_all(&[SENTINEL]).await.map_err(connection)?;
    let arguments = object([("id", Value::from(id))]);
    send(&mut stream, "guest-sync-delimited", Some(arguments)).await?;
    loop {
        let mut skipped = Vec::new();
        let limited = &mut (&mut stream).take(MAX_REPLY_BYTES);
        limited
            .read_until(SENTINEL, &mut skipped)
            .await
            .map_err(connection)?;
        if skipped.last() != Some(&SENTINEL) {
            return Err(invalid_reply());
        }
        if receive(&mut stream).await?.get("return") == Some(&Value::from(id)) {
            return Ok(stream);
        }
    }
}

async fn send(
    stream: &mut BufReader<UnixStream>,
    command: &str,
    arguments: Option<Value>,
) -> CoreResult<()> {
    let request = match arguments {
        Some(arguments) => object([("execute", Value::from(command)), ("arguments", arguments)]),
        None => object([("execute", Value::from(command))]),
    };
    let line = format!("{request}\n");
    stream.write_all(line.as_bytes()).await.map_err(connection)
}

async fn receive(stream: &mut BufReader<UnixStream>) -> CoreResult<Value> {
    let line = read_line(stream, MAX_REPLY_BYTES)
        .await
        .map_err(connection)?
        .ok_or_else(invalid_reply)?;
    serde_json::from_slice(&line).map_err(|_| invalid_reply())
}

fn connection(err: std::io::Error) -> CoreError {
    CoreError::Conflict(format!("the guest agent is not reachable: {err}"))
}

fn invalid_reply() -> CoreError {
    CoreError::Conflict("the guest agent sent an invalid reply".to_owned())
}

fn limited(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control())
        .take(MAX_TEXT)
        .collect()
}

pub(crate) fn count(reply: &Value) -> CoreResult<u32> {
    reply
        .as_u64()
        .and_then(|count| u32::try_from(count).ok())
        .ok_or_else(invalid_reply)
}

pub(crate) fn interfaces(reply: &Value) -> CoreResult<Vec<GuestInterface>> {
    let items = reply.as_array().ok_or_else(invalid_reply)?;
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(limited);
    Ok(items
        .iter()
        .take(MAX_INTERFACES)
        .map(|item| GuestInterface {
            name: text(item, "name").unwrap_or_default(),
            mac: text(item, "hardware-address"),
            addresses: item
                .get("ip-addresses")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .take(MAX_ADDRESSES)
                .filter_map(|address| text(address, "ip-address"))
                .collect(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use tokio::net::UnixListener;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// Serves one connection of an agent that still has a stale reply queued.
    async fn fake_agent(listener: UnixListener, reply: &'static str) -> std::io::Result<()> {
        let (stream, _) = listener.accept().await?;
        let mut stream = BufReader::new(stream);
        let sync = read_line(&mut stream, 4096).await?.unwrap_or_default();
        let sync: Value = serde_json::from_slice(sync.get(1..).unwrap_or_default())?;
        let id = sync.pointer("/arguments/id").cloned().unwrap_or_default();
        let synced = format!("{{\"return\": 7}}\n\u{0}{{\"return\": {id}}}\n");
        let synced = synced
            .bytes()
            .map(|byte| if byte == 0 { SENTINEL } else { byte });
        stream.write_all(&synced.collect::<Vec<_>>()).await?;
        read_line(&mut stream, 4096).await?;
        stream.write_all(reply.as_bytes()).await?;
        stream.write_all(b"\n").await
    }

    fn ask(reply: &'static str) -> Result<CoreResult<Value>, Box<dyn std::error::Error>> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let dir = tempfile::tempdir()?;
            let socket = dir.path().join("agent.sock");
            let server = tokio::spawn(fake_agent(UnixListener::bind(&socket)?, reply));
            let result = execute(&socket, "guest-test", FAST).await;
            server.await??;
            Ok(result)
        })
    }

    #[test]
    fn stale_replies_are_skipped() -> TestResult {
        assert_eq!(ask(r#"{"return": 3}"#)??, Value::from(3));
        match ask(r#"{"error": {"desc": "no\u0007 way"}}"#)? {
            Err(CoreError::Conflict(text)) => assert!(text.ends_with("no way"), "{text}"),
            other => return Err(format!("unexpected {other:?}").into()),
        }
        assert!(ask("garbage")?.is_err());
        Ok(())
    }

    #[test]
    fn interface_reports_are_limited() -> TestResult {
        let reply: Value = serde_json::from_str(
            r#"[{"name": "eth0", "hardware-address": "02:00:00:00:00:01",
                "ip-addresses": [{"ip-address": "10.0.0.5", "prefix": 24}, {}]}, 5]"#,
        )?;
        let parsed = interfaces(&reply)?;
        assert_eq!(parsed.len(), 2);
        assert!(parsed.iter().any(|item| item.addresses == ["10.0.0.5"]));
        let flood: Value = vec![Value::from("x"); 1000].into();
        assert_eq!(interfaces(&flood)?.len(), MAX_INTERFACES);
        assert!(interfaces(&Value::from("x")).is_err());
        Ok(())
    }

    /// The agent used in Windows guests, here in its Linux build.
    #[test]
    #[ignore = "needs qemu-ga"]
    fn stock_agent_is_understood() -> TestResult {
        let program = std::env::var_os("WHITER_TEST_BIN_DIR")
            .map_or_else(|| "qemu-ga".into(), |dir| Path::new(&dir).join("qemu-ga"));
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("agent.sock");
        let mut agent = std::process::Command::new(program)
            .args(["--method", "unix-listen", "--path"])
            .arg(&socket)
            .arg("--statedir")
            .arg(dir.path())
            .spawn()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(async {
            for _ in 0..50 {
                if socket.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let status = execute(&socket, "guest-fsfreeze-status", FAST).await?;
            let interfaces = execute(&socket, "guest-network-get-interfaces", FAST).await?;
            Ok::<_, CoreError>((status, interfaces))
        });
        agent.kill()?;
        agent.wait()?;
        let (status, reply) = result?;
        assert_eq!(status, Value::from("thawed"));
        assert!(interfaces(&reply)?.iter().any(|item| item.name == "lo"));
        Ok(())
    }
}
