//! Running helper programs and handling private files.

use std::io;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use whiter_core::{CoreError, CoreResult};

const MAX_ERROR_TEXT: usize = 2000;
const POLL_INTERVAL: Duration = Duration::from_millis(50);

pub fn io_error(action: &str, path: &Path) -> impl FnOnce(io::Error) -> CoreError {
    let context = format!("failed to {action} {}", path.display());
    move |err| CoreError::Hypervisor(format!("{context}: {err}"))
}

/// End of `text`, where programs usually explain why they failed.
pub fn tail(text: &str) -> &str {
    let text = text.trim();
    let mut start = text.len().saturating_sub(MAX_ERROR_TEXT);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text.get(start..).unwrap_or(text)
}

/// Runs `program` to completion and returns its standard output. `secret` is passed on standard
/// input, where other processes cannot see it.
pub async fn run(program: &Path, args: &[&str], secret: Option<&str>) -> CoreResult<String> {
    let mut command = Command::new(program);
    command.args(args);
    run_command(command, secret).await
}

/// Like [`run`] for a command with more settings.
pub async fn run_command(mut command: Command, secret: Option<&str>) -> CoreResult<String> {
    let name = command.as_std().get_program().to_owned();
    let name = Path::new(&name).display();
    let mut child = command
        .stdin(if secret.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => {
                CoreError::Unsupported(format!("{name} is not installed on this host"))
            }
            _ => CoreError::Hypervisor(format!("failed to start {name}: {err}")),
        })?;
    let mut write_error = None;
    if let (Some(secret), Some(mut stdin)) = (secret, child.stdin.take()) {
        // A program that exits early explains itself through its exit status.
        write_error = stdin.write_all(secret.as_bytes()).await.err();
    }
    let output = child
        .wait_with_output()
        .await
        .map_err(|err| CoreError::Hypervisor(format!("failed to wait for {name}: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(CoreError::Hypervisor(format!(
            "{name} failed with {}: {}",
            output.status,
            tail(&stderr)
        )));
    }
    match write_error {
        Some(err) => Err(CoreError::Hypervisor(format!(
            "failed to pass the key to {name}: {err}"
        ))),
        None => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
    }
}

pub fn create_private_dir(path: &Path) -> CoreResult<()> {
    use std::os::unix::fs::DirBuilderExt;

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(io_error("create", path))
}

/// Writes a new file only the current user can read.
pub fn write_private(path: &Path, content: &[u8]) -> CoreResult<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    remove_file(path)?;
    let write = || -> io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(content)?;
        file.sync_all()
    };
    write().map_err(io_error("write", path))
}

/// Removes a file that may already be gone.
pub fn remove_file(path: &Path) -> CoreResult<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(io_error("remove", path)(err)),
        _ => Ok(()),
    }
}

/// Makes the creation, renaming, or removal of files in the directory of `path` durable.
pub fn sync_directory(path: &Path) -> CoreResult<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    std::fs::File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(io_error("sync", parent))
}

/// Process id from `pid_file`, if that process is alive and has `argument` on its command line.
/// The second check keeps a recycled process id from being mistaken for the original process.
pub fn find_process(pid_file: &Path, argument: &str) -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(pid_file)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let command_line = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    command_line
        .split(|byte| *byte == 0)
        .any(|part| part == argument.as_bytes())
        .then_some(pid)
}

/// Waits until the process has ended completely, so that it cannot use any file or device any
/// more. Returns false if it is still there after `timeout`.
pub async fn wait_for_exit(pid_file: &Path, argument: &str, timeout: Duration) -> bool {
    match find_process(pid_file, argument) {
        Some(pid) => wait_for_end(pid, timeout).await,
        None => true,
    }
}

/// Like [`wait_for_exit`] for a process that has already been found. An ending process loses its
/// command line first, so that it can no longer be found while it is still at work.
pub async fn wait_for_end(pid: i32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while !has_ended(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    true
}

fn has_ended(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return true;
    };
    // The state follows the name of the program, which may contain anything.
    let state = stat.rsplit_once(") ").map(|(_, rest)| rest.as_bytes());
    let is_zombie = matches!(state, Some([b'Z' | b'X', ..]));
    let threads = std::fs::read_dir(format!("/proc/{pid}/task")).map_or(0, Iterator::count);
    is_zombie && threads <= 1
}

/// Kills the process, if it is running, and waits for its end.
pub async fn terminate(pid_file: &Path, argument: &str, timeout: Duration) -> CoreResult<()> {
    let Some(pid) = find_process(pid_file, argument) else {
        return Ok(());
    };
    // Failing because the process has just ended is fine; anything else shows up below.
    let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
    if wait_for_end(pid, timeout).await {
        Ok(())
    } else {
        Err(CoreError::Hypervisor(format!(
            "process {pid} did not end after SIGKILL"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn helpers_receive_secrets_and_report_failures() -> TestResult {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let echoed = run(Path::new("cat"), &[], Some("secret")).await?;
            assert_eq!(echoed, "secret");
            let failure = run(Path::new("ls"), &["/does-not-exist"], None).await;
            assert!(matches!(failure, Err(CoreError::Hypervisor(text)) if text.contains("ls")));
            Ok(())
        })
    }

    #[test]
    fn processes_are_matched_by_exact_argument() -> TestResult {
        let dir = tempfile::tempdir()?;
        let pid_file = dir.path().join("pid");
        let mut child = std::process::Command::new("sleep").arg("30").spawn()?;
        std::fs::write(&pid_file, format!("{}\n", child.id()))?;
        // The child shows our command line until it has called exec.
        let deadline = Instant::now() + Duration::from_secs(5);
        while find_process(&pid_file, "30").is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(find_process(&pid_file, "30").is_some());
        assert!(find_process(&pid_file, "3").is_none());

        child.kill()?;
        child.wait()?;
        assert!(find_process(&pid_file, "30").is_none());
        Ok(())
    }
}
