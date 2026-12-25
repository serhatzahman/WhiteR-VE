//! Interactive programs on a pseudo terminal.

use std::path::Path;

use pty_process::{Command, Size};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tracing::debug;
use whiter_core::{CoreError, CoreResult, TerminalInput, TerminalSession};

const READ_SIZE: usize = 16 * 1024;
/// Chunks waiting for a slow reader. The program is paused while the queue is full.
const QUEUE: usize = 32;
const SEARCH_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Runs inside the container and picks the best shell that exists there.
pub const SHELL: [&str; 3] = [
    "/bin/sh",
    "-c",
    "export TERM=\"${TERM:-xterm-256color}\"; cd ~ 2>/dev/null; \
     if command -v bash >/dev/null; then exec bash -l; else exec sh -l; fi",
];

/// Starts `program` with nothing from the environment of the daemon.
pub fn spawn(program: &Path, args: &[&str], cols: u16, rows: u16) -> CoreResult<TerminalSession> {
    let failed = |err: pty_process::Error| {
        CoreError::Hypervisor(format!("failed to start {}: {err}", program.display()))
    };
    let (mut terminal, side) = pty_process::open().map_err(failed)?;
    terminal.resize(Size::new(rows, cols)).map_err(failed)?;
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", SEARCH_PATH)
        .env("TERM", "xterm-256color")
        .kill_on_drop(true)
        .spawn(side)
        .map_err(failed)?;
    let (input, mut typed) = mpsc::channel(QUEUE);
    let (shown, output) = mpsc::channel(QUEUE);
    tokio::spawn(async move {
        let mut buffer = vec![0; READ_SIZE];
        loop {
            tokio::select! {
                // Reading fails once the last process has closed the terminal.
                read = terminal.read(&mut buffer) => {
                    let Ok(count @ 1..) = read else { break };
                    let data = buffer.get(..count).unwrap_or_default().to_vec();
                    if shown.send(data).await.is_err() {
                        break;
                    }
                }
                input = typed.recv() => {
                    let done = match input {
                        Some(TerminalInput::Data(data)) => {
                            terminal.write_all(&data).await.is_err()
                        }
                        Some(TerminalInput::Resize { cols, rows }) => {
                            terminal.resize(Size::new(rows, cols)).is_err()
                        }
                        None => true,
                    };
                    if done {
                        break;
                    }
                }
                () = shown.closed() => break,
            }
        }
        // Closing the terminal hangs up the shell inside the container.
        drop(terminal);
        if let Err(err) = child.kill().await {
            debug!(error = %err, "terminal program had already ended");
        }
    });
    Ok(TerminalSession { input, output })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    async fn read_until(session: &mut TerminalSession, text: &str) -> Result<String, String> {
        let mut seen = String::new();
        while !seen.contains(text) {
            let chunk = tokio::time::timeout(Duration::from_secs(10), session.output.recv());
            match chunk.await {
                Ok(Some(chunk)) => seen.push_str(&String::from_utf8_lossy(&chunk)),
                Ok(None) => return Err(format!("ended after {seen:?}")),
                Err(_) => return Err(format!("only {seen:?}")),
            }
        }
        Ok(seen)
    }

    #[test]
    fn programs_see_a_real_terminal() -> TestResult {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let mut session = spawn(Path::new("/bin/sh"), &[], 90, 33)?;
            let line = |text: &str| TerminalInput::Data(format!("{text}\n").into_bytes());
            session.input.send(line("stty size; echo e$HOME.")).await?;
            read_until(&mut session, "33 90").await?;
            read_until(&mut session, "e.").await?;
            session
                .input
                .send(TerminalInput::Resize { cols: 70, rows: 20 })
                .await?;
            session.input.send(line("stty size")).await?;
            read_until(&mut session, "20 70").await?;
            session.input.send(line("exit")).await?;
            while session.output.recv().await.is_some() {}
            Ok(())
        })
    }
}
