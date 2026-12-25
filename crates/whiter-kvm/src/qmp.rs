//! QEMU Machine Protocol client: newline-delimited JSON over any byte stream.

use std::collections::VecDeque;
use std::time::Duration;

use serde_json::{Map, Value};
use thiserror::Error;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
    ReadHalf, WriteHalf,
};
use whiter_core::CoreError;

/// Longest accepted message. The largest replies are block device listings of a few hundred KiB.
const MAX_MESSAGE_BYTES: u64 = 16 * 1024 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PENDING_EVENTS: usize = 1024;

#[derive(Debug, Error)]
pub enum QmpError {
    #[error("QMP connection failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("QMP connection closed")]
    Closed,
    #[error("QMP did not answer in time")]
    Timeout,
    #[error("QEMU did not answer {0} in time")]
    Unanswered(String),
    #[error("invalid QMP message: {0}")]
    Protocol(String),
    /// QEMU understood the command and refused it.
    #[error("QEMU rejected {command}: {description}")]
    Rejected {
        command: String,
        description: String,
    },
}

impl From<QmpError> for CoreError {
    fn from(err: QmpError) -> Self {
        Self::Hypervisor(err.to_string())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QmpEvent {
    pub name: String,
    pub data: Value,
}

/// Reads one line of at most `limit` bytes, without its line break. `None` at end of stream.
pub(crate) async fn read_line<R>(reader: &mut R, limit: u64) -> std::io::Result<Option<Vec<u8>>>
where
    R: AsyncBufRead + Unpin,
{
    let mut line = Vec::new();
    let read = reader.take(limit).read_until(b'\n', &mut line).await?;
    if read == 0 {
        return Ok(None);
    }
    if line.pop() != Some(b'\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "message is truncated or too long",
        ));
    }
    Ok(Some(line))
}

pub struct QmpClient<S> {
    reader: BufReader<ReadHalf<S>>,
    writer: WriteHalf<S>,
    next_id: u64,
    events: VecDeque<QmpEvent>,
}

impl<S: AsyncRead + AsyncWrite> QmpClient<S> {
    /// Waits for the greeting and enables command mode.
    pub async fn handshake(stream: S) -> Result<Self, QmpError> {
        let (reader, writer) = tokio::io::split(stream);
        let mut client = Self {
            reader: BufReader::new(reader),
            writer,
            next_id: 0,
            events: VecDeque::new(),
        };
        let greeting = tokio::time::timeout(COMMAND_TIMEOUT, client.read_message())
            .await
            .map_err(|_| QmpError::Timeout)??;
        if !greeting.contains_key("QMP") {
            return Err(QmpError::Protocol("missing greeting".to_owned()));
        }
        client.execute("qmp_capabilities", None).await?;
        Ok(client)
    }

    /// Runs one command. After any error except [`QmpError::Rejected`] the connection must be
    /// dropped, because a late reply could still arrive.
    pub async fn execute(
        &mut self,
        command: &str,
        arguments: Option<Value>,
    ) -> Result<Value, QmpError> {
        tokio::time::timeout(COMMAND_TIMEOUT, self.exchange(command, arguments))
            .await
            .map_err(|_| QmpError::Unanswered(command.to_owned()))?
    }

    async fn exchange(
        &mut self,
        command: &str,
        arguments: Option<Value>,
    ) -> Result<Value, QmpError> {
        self.next_id += 1;
        let id = Value::from(self.next_id);
        let mut request = Map::new();
        request.insert("execute".to_owned(), Value::from(command));
        if let Some(arguments) = arguments {
            request.insert("arguments".to_owned(), arguments);
        }
        request.insert("id".to_owned(), id.clone());
        let mut line = Value::Object(request).to_string();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await?;
        self.writer.flush().await?;

        loop {
            let mut message = self.read_message().await?;
            if message.contains_key("event") {
                self.remember_event(message);
                continue;
            }
            if message.get("id") != Some(&id) {
                return Err(QmpError::Protocol(format!(
                    "reply to {command} has an unexpected id"
                )));
            }
            if let Some(error) = message.get("error") {
                let description = error.get("desc").and_then(Value::as_str);
                return Err(QmpError::Rejected {
                    command: command.to_owned(),
                    description: description.unwrap_or("unknown error").to_owned(),
                });
            }
            return message
                .remove("return")
                .ok_or_else(|| QmpError::Protocol(format!("reply to {command} has no result")));
        }
    }

    /// Waits until an event called `name` whose data satisfies `matches` arrives. Events that came
    /// in during earlier commands count too.
    pub async fn wait_event(
        &mut self,
        name: &str,
        timeout: Duration,
        matches: impl Fn(&Value) -> bool,
    ) -> Result<QmpEvent, QmpError> {
        let search = async {
            loop {
                while let Some(event) = self.events.pop_front() {
                    if event.name == name && matches(&event.data) {
                        return Ok(event);
                    }
                }
                let message = self.read_message().await?;
                self.remember_event(message);
            }
        };
        tokio::time::timeout(timeout, search)
            .await
            .map_err(|_| QmpError::Timeout)?
    }

    fn remember_event(&mut self, mut message: Map<String, Value>) {
        let Some(Value::String(name)) = message.remove("event") else {
            return;
        };
        if self.events.len() >= MAX_PENDING_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(QmpEvent {
            name,
            data: message.remove("data").unwrap_or_default(),
        });
    }

    async fn read_message(&mut self) -> Result<Map<String, Value>, QmpError> {
        let line = read_line(&mut self.reader, MAX_MESSAGE_BYTES)
            .await?
            .ok_or(QmpError::Closed)?;
        match serde_json::from_slice(&line) {
            Ok(Value::Object(message)) => Ok(message),
            Ok(_) => Err(QmpError::Protocol("expected an object".to_owned())),
            Err(err) => Err(QmpError::Protocol(err.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::DuplexStream;

    use super::*;
    use whiter_core::json::object;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn run(future: impl Future<Output = TestResult>) -> TestResult {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(future)
    }

    /// Answers each request with the next reply, replacing `$id` by the id of the request.
    fn fake_qemu(replies: &'static [&'static str]) -> DuplexStream {
        let (client, server) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(server);
            let mut reader = BufReader::new(reader);
            writer.write_all(b"{\"QMP\": {}}\r\n").await?;
            for reply in [r#"{"return": {}, "id": $id}"#].iter().chain(replies) {
                let line = read_line(&mut reader, 4096).await?.unwrap_or_default();
                let request: Value = serde_json::from_slice(&line)?;
                let id = request.get("id").cloned().unwrap_or_default().to_string();
                let reply = format!("{}\n", reply.replace("$id", &id));
                writer.write_all(reply.as_bytes()).await?;
            }
            Ok::<_, std::io::Error>(())
        });
        client
    }

    #[test]
    fn events_between_replies_are_kept() -> TestResult {
        run(async {
            let mut qmp = QmpClient::handshake(fake_qemu(&[
                "{\"event\": \"DEVICE_DELETED\", \"data\": {\"device\": \"net0\"}}\n\
                 {\"return\": {\"status\": \"running\"}, \"id\": $id}",
            ]))
            .await?;
            let status = qmp.execute("query-status", None).await?;
            assert_eq!(status, object([("status", Value::from("running"))]));
            let deleted = |id: &'static str| {
                move |data: &Value| data.get("device").and_then(Value::as_str) == Some(id)
            };
            let event = qmp
                .wait_event("DEVICE_DELETED", Duration::from_secs(5), deleted("net0"))
                .await?;
            assert_eq!(event.name, "DEVICE_DELETED");
            assert!(
                qmp.wait_event("DEVICE_DELETED", Duration::from_millis(20), deleted("x"))
                    .await
                    .is_err()
            );
            Ok(())
        })
    }

    #[test]
    fn rejections_and_protocol_errors_are_told_apart() -> TestResult {
        run(async {
            let mut qmp = QmpClient::handshake(fake_qemu(&[
                r#"{"error": {"class": "GenericError", "desc": "no such device"}, "id": $id}"#,
                r#"{"return": {}, "id": 999}"#,
            ]))
            .await?;
            match qmp.execute("device_del", None).await {
                Err(QmpError::Rejected { description, .. }) => {
                    assert_eq!(description, "no such device");
                }
                other => return Err(format!("unexpected {other:?}").into()),
            }
            assert!(matches!(
                qmp.execute("query-status", None).await,
                Err(QmpError::Protocol(_))
            ));
            Ok(())
        })
    }

    #[test]
    fn oversized_lines_are_refused() -> TestResult {
        run(async {
            assert!(read_line(&mut &b"123456\n"[..], 4).await.is_err());
            assert_eq!(
                read_line(&mut &b"123\n"[..], 4).await?.as_deref(),
                Some(&b"123"[..])
            );
            assert_eq!(read_line(&mut &b""[..], 4).await?, None);
            Ok(())
        })
    }
}
