//! One message per line over the standard streams.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};

use crate::protocol::{Message, Server, response};

/// How long calls may go on after the client has closed the input.
const GRACE: Duration = Duration::from_secs(5);

pub async fn serve(server: Arc<Server>) -> Result<()> {
    let (out, mut messages) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(message) = messages.recv().await {
            // Contains no line breaks, because JSON escapes them.
            let mut line = message.to_string();
            line.push('\n');
            stdout.write_all(line.as_bytes()).await?;
            stdout.flush().await?;
        }
        std::io::Result::Ok(())
    });
    let mut input = BufReader::new(tokio::io::stdin());
    let mut running: JoinSet<String> = JoinSet::new();
    // By the text of the id, which tells 1 from "1".
    let mut calls: HashMap<String, AbortHandle> = HashMap::new();
    let mut line = Vec::new();
    loop {
        // Keeps what it has read if a call ends in the meantime.
        let bytes = tokio::select! {
            bytes = input.read_until(b'\n', &mut line) => bytes?,
            Some(ended) = running.join_next() => {
                if let Ok(id) = ended {
                    calls.remove(&id);
                }
                continue;
            }
        };
        if bytes == 0 && line.is_empty() {
            break;
        }
        let text = std::mem::take(&mut line);
        let text = text.trim_ascii();
        if text.is_empty() {
            continue;
        }
        match Message::parse(text) {
            Err(answer) => out.send(answer)?,
            Ok(Message::Request(request)) => {
                let (server, out) = (server.clone(), out.clone());
                let id = request.id.to_string();
                let key = id.clone();
                let call = running.spawn(async move {
                    let send = |message| {
                        // Nobody listens any more if it fails.
                        let _ = out.send(message);
                    };
                    let result = server.answer(&request, &send).await;
                    send(response(request.id.clone(), result));
                    key
                });
                calls.insert(id, call);
            }
            Ok(Message::Notification { method, params }) => {
                let id = params.get("requestId").map(Value::to_string);
                if method == "notifications/cancelled"
                    && let Some(call) = id.and_then(|id| calls.remove(&id))
                {
                    call.abort();
                }
            }
            Ok(Message::Response) => {}
        }
    }
    let rest = async { while running.join_next().await.is_some() {} };
    let _ = tokio::time::timeout(GRACE, rest).await;
    running.shutdown().await;
    drop(out);
    Ok(writer.await??)
}
