//! Transport-independent command handling.

use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use thiserror::Error;

/// Longest accepted request.
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// A frozen guest stands still, so it thaws by itself if the host never asks for it.
pub const MAX_FREEZE: Duration = Duration::from_secs(600);
/// Precedes synchronization requests and replies; never part of UTF-8 text.
pub const SENTINEL: u8 = 0xff;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("{action} {target} failed: {source}")]
    System {
        action: &'static str,
        target: String,
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    pub mac: Option<String>,
    /// Address and prefix length.
    pub addresses: Vec<(std::net::IpAddr, u8)>,
}

/// Operating system functions behind the protocol.
pub trait GuestSystem {
    /// Flushes and freezes all writable file systems and returns how many. On an error nothing
    /// stays frozen.
    fn freeze(&mut self) -> Result<usize, AgentError>;
    fn thaw(&mut self) -> Result<usize, AgentError>;
    fn interfaces(&self) -> Result<Vec<Interface>, AgentError>;
}

pub struct Agent<S> {
    system: S,
    frozen_since: Option<Instant>,
}

fn object<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::Object(Map::from_iter(
        entries.map(|(key, value)| (key.to_owned(), value)),
    ))
}

fn error(class: &str, description: impl Into<String>) -> Value {
    object([(
        "error",
        object([
            ("class", Value::from(class)),
            ("desc", Value::from(description.into())),
        ]),
    )])
}

impl<S: GuestSystem> Agent<S> {
    pub fn new(system: S) -> Self {
        Self {
            system,
            frozen_since: None,
        }
    }

    pub fn is_frozen(&self) -> bool {
        self.frozen_since.is_some()
    }

    /// Thaws a guest that has been frozen for [`MAX_FREEZE`]. Call this regularly.
    pub fn enforce_freeze_limit(&mut self, now: Instant) -> Result<(), AgentError> {
        match self.frozen_since {
            Some(since) if now.duration_since(since) >= MAX_FREEZE => self.thaw().map(|_| ()),
            _ => Ok(()),
        }
    }

    /// Handles one request line and returns the reply including its line break.
    pub fn handle(&mut self, line: &[u8]) -> Vec<u8> {
        // Everything before the last sentinel is the rest of an abandoned message.
        let line = line
            .rsplit(|byte| *byte == SENTINEL)
            .next()
            .unwrap_or_default();
        let request: Value = match serde_json::from_slice(line) {
            Ok(request) => request,
            Err(_) => return encode(&error("GenericError", "invalid JSON"), false),
        };
        let command = request
            .get("execute")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let delimited = command == "guest-sync-delimited";
        let reply = self
            .execute(command, request.get("arguments"))
            .unwrap_or_else(|err| error("GenericError", err.to_string()));
        encode(&reply, delimited)
    }

    fn execute(&mut self, command: &str, arguments: Option<&Value>) -> Result<Value, AgentError> {
        let allowed_while_frozen = matches!(
            command,
            "guest-sync"
                | "guest-sync-delimited"
                | "guest-ping"
                | "guest-info"
                | "guest-fsfreeze-status"
                | "guest-fsfreeze-thaw"
        );
        if self.is_frozen() && !allowed_while_frozen {
            return Ok(error(
                "GenericError",
                format!("{command} is not available while file systems are frozen"),
            ));
        }
        let result = match command {
            "guest-sync" | "guest-sync-delimited" => {
                match arguments.and_then(|arguments| arguments.get("id")) {
                    Some(id) if id.is_i64() || id.is_u64() => id.clone(),
                    _ => return Ok(error("GenericError", "missing integer argument 'id'")),
                }
            }
            "guest-ping" => object([]),
            "guest-info" => object([("version", Value::from(env!("CARGO_PKG_VERSION")))]),
            "guest-fsfreeze-status" => {
                Value::from(if self.is_frozen() { "frozen" } else { "thawed" })
            }
            "guest-fsfreeze-freeze" => {
                let count = self.system.freeze()?;
                self.frozen_since = Some(Instant::now());
                Value::from(count)
            }
            "guest-fsfreeze-thaw" => Value::from(self.thaw()?),
            "guest-network-get-interfaces" => {
                self.system.interfaces()?.iter().map(describe).collect()
            }
            _ => {
                return Ok(error(
                    "CommandNotFound",
                    format!("the command {command} has not been found"),
                ));
            }
        };
        Ok(object([("return", result)]))
    }

    /// Also thaws when nothing is known to be frozen, in case an earlier agent process died.
    fn thaw(&mut self) -> Result<usize, AgentError> {
        let count = self.system.thaw()?;
        self.frozen_since = None;
        Ok(count)
    }
}

fn describe(interface: &Interface) -> Value {
    let addresses = interface.addresses.iter().map(|(address, prefix)| {
        object([
            ("ip-address", Value::from(address.to_string())),
            (
                "ip-address-type",
                Value::from(if address.is_ipv4() { "ipv4" } else { "ipv6" }),
            ),
            ("prefix", Value::from(*prefix)),
        ])
    });
    let mut entry = Map::new();
    entry.insert("name".to_owned(), Value::from(interface.name.as_str()));
    if let Some(mac) = &interface.mac {
        entry.insert("hardware-address".to_owned(), Value::from(mac.as_str()));
    }
    entry.insert("ip-addresses".to_owned(), addresses.collect());
    Value::Object(entry)
}

fn encode(reply: &Value, delimited: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    if delimited {
        bytes.push(SENTINEL);
    }
    bytes.extend(reply.to_string().into_bytes());
    bytes.push(b'\n');
    bytes
}

/// Splits a byte stream into request lines of at most [`MAX_REQUEST_BYTES`].
#[derive(Default)]
pub struct LineBuffer {
    pending: Vec<u8>,
}

impl LineBuffer {
    /// Adds received bytes and returns the lines they complete.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut lines = Vec::new();
        for byte in bytes {
            if *byte == b'\n' {
                lines.push(std::mem::take(&mut self.pending));
            } else {
                // A new synchronization makes an endless or abandoned message irrelevant.
                if *byte == SENTINEL || self.pending.len() >= MAX_REQUEST_BYTES {
                    self.pending.clear();
                }
                self.pending.push(*byte);
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeSystem {
        frozen: usize,
        broken: bool,
    }

    impl GuestSystem for FakeSystem {
        fn freeze(&mut self) -> Result<usize, AgentError> {
            if self.broken {
                return Err(AgentError::System {
                    action: "freezing",
                    target: "/data".to_owned(),
                    source: std::io::ErrorKind::Other.into(),
                });
            }
            self.frozen = 2;
            Ok(2)
        }

        fn thaw(&mut self) -> Result<usize, AgentError> {
            Ok(std::mem::take(&mut self.frozen))
        }

        fn interfaces(&self) -> Result<Vec<Interface>, AgentError> {
            Ok(vec![Interface {
                name: "eth0".to_owned(),
                mac: Some("02:00:00:00:00:01".to_owned()),
                addresses: vec![([10, 0, 0, 5].into(), 24)],
            }])
        }
    }

    fn ask(agent: &mut Agent<FakeSystem>, command: &str) -> String {
        let reply = agent.handle(format!("{{\"execute\": \"{command}\"}}").as_bytes());
        String::from_utf8_lossy(&reply).trim_end().to_owned()
    }

    #[test]
    fn synchronization_echoes_the_id_after_a_sentinel() {
        let mut agent = Agent::new(FakeSystem::default());
        let reply = agent.handle(
            b"{\"exe\xff{\"execute\": \"guest-sync-delimited\", \"arguments\": {\"id\": 42}}",
        );
        assert_eq!(reply, b"\xff{\"return\":42}\n");
        assert!(ask(&mut agent, "guest-sync").contains("error"));
    }

    #[test]
    fn frozen_guests_only_accept_harmless_commands_and_thaw_by_themselves() -> Result<(), AgentError>
    {
        let mut agent = Agent::new(FakeSystem::default());
        assert_eq!(ask(&mut agent, "guest-fsfreeze-freeze"), r#"{"return":2}"#);
        assert_eq!(
            ask(&mut agent, "guest-fsfreeze-status"),
            r#"{"return":"frozen"}"#
        );
        assert!(ask(&mut agent, "guest-fsfreeze-freeze").contains("error"));
        assert!(ask(&mut agent, "guest-network-get-interfaces").contains("error"));

        let now = Instant::now();
        agent.enforce_freeze_limit(now)?;
        assert!(agent.is_frozen());
        agent.enforce_freeze_limit(now + MAX_FREEZE + Duration::from_secs(1))?;
        assert!(!agent.is_frozen());
        assert_eq!(agent.system.frozen, 0);

        agent.system.broken = true;
        assert!(ask(&mut agent, "guest-fsfreeze-freeze").contains("/data"));
        assert!(!agent.is_frozen());
        Ok(())
    }

    #[test]
    fn unknown_commands_are_refused_and_interfaces_reported() {
        let mut agent = Agent::new(FakeSystem::default());
        assert!(ask(&mut agent, "guest-exec").contains("CommandNotFound"));
        assert!(ask(&mut agent, "guest-network-get-interfaces").contains("10.0.0.5"));
        assert!(agent.handle(b"garbage").starts_with(b"{\"error\""));
    }

    #[test]
    fn oversized_requests_do_not_accumulate() {
        let mut buffer = LineBuffer::default();
        assert!(
            buffer
                .push(&vec![b'x'; 3 * MAX_REQUEST_BYTES + 10])
                .is_empty()
        );
        assert!(buffer.pending.len() <= MAX_REQUEST_BYTES);
        assert_eq!(buffer.push(b"\xffa\nb"), [b"\xffa".to_vec()]);
        assert_eq!(buffer.push(b"c\n"), [b"bc".to_vec()]);
    }
}
