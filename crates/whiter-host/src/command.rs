//! Running the tools of the operating system.

use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use whiter_core::{CoreError, CoreResult};

const MAX_ERROR_CHARS: usize = 1000;

pub(crate) struct Output {
    pub(crate) succeeded: bool,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

/// Runs a command to its end, whatever that is.
pub(crate) async fn output(command: &mut Command, timeout: Duration) -> CoreResult<Output> {
    let program = command
        .as_std()
        .get_program()
        .to_string_lossy()
        .into_owned();
    let child = command.stdin(Stdio::null()).kill_on_drop(true).output();
    let output = tokio::time::timeout(timeout, child)
        .await
        .map_err(|_| CoreError::Hypervisor(format!("{program} did not finish in time")))?
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => {
                CoreError::Unsupported(format!("{program} is not installed on this host"))
            }
            _ => CoreError::Hypervisor(format!("failed to start {program}: {err}")),
        })?;
    Ok(Output {
        succeeded: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Runs a command that has to succeed and returns what it prints.
pub(crate) async fn run(program: &str, args: &[&str], timeout: Duration) -> CoreResult<String> {
    run_command(Command::new(program).args(args), timeout).await
}

pub(crate) async fn run_command(command: &mut Command, timeout: Duration) -> CoreResult<String> {
    let program = command
        .as_std()
        .get_program()
        .to_string_lossy()
        .into_owned();
    let output = output(command, timeout).await?;
    if output.succeeded {
        return Ok(output.stdout);
    }
    let text = output.stderr.trim();
    // The end usually says what went wrong.
    let skipped = text.chars().count().saturating_sub(MAX_ERROR_CHARS);
    let reason: String = text.chars().skip(skipped).collect();
    Err(CoreError::Hypervisor(format!("{program} failed: {reason}")))
}
