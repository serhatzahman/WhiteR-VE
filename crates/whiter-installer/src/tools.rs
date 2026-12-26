//! Running programs, with everything they say in a log.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, bail};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

pub struct Tools {
    log: PathBuf,
}

impl Tools {
    pub fn new(log: &Path) -> Self {
        Self {
            log: log.to_owned(),
        }
    }

    /// The log helps, but the installation does not depend on it.
    pub fn note(&self, text: &str) {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log);
        if let Ok(mut file) = file {
            let _ = writeln!(file, "{}", text.trim_end());
        }
    }

    pub async fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<String> {
        self.run_with(Command::new(program).args(args), None).await
    }

    /// Runs a program that may fail, because what it undoes is often not there.
    pub async fn attempt(&self, program: &str, args: &[&str]) {
        if let Err(err) = self.run(program, args).await {
            self.note(&format!("ignored: {err:#}"));
        }
    }

    pub async fn run_with(
        &self,
        command: &mut Command,
        input: Option<&[u8]>,
    ) -> anyhow::Result<String> {
        let name = name(command);
        // Input is left out, because it contains passwords.
        self.note(&format!("+ {:?}", command.as_std()));
        let mut child = command
            .stdin(match input {
                Some(_) => Stdio::piped(),
                None => Stdio::null(),
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("failed to start {name}"))?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin
                .write_all(input)
                .await
                .with_context(|| format!("failed to talk to {name}"))?;
        }
        let output = child
            .wait_with_output()
            .await
            .with_context(|| format!("failed to run {name}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr);
        self.note(&stdout);
        self.note(&stderr);
        if !output.status.success() {
            bail!("{name} failed: {}", last_lines(&stderr));
        }
        Ok(stdout)
    }

    /// Runs a program that prints how many percent it has done, one number per line.
    pub async fn run_with_percent(
        &self,
        command: &mut Command,
        mut progress: impl AsyncFnMut(u8),
    ) -> anyhow::Result<()> {
        let name = name(command);
        self.note(&format!("+ {:?}", command.as_std()));
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("failed to start {name}"))?;
        let (Some(stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
            bail!("failed to talk to {name}");
        };
        let mut errors = Vec::new();
        let mut lines = BufReader::new(stdout).lines();
        let follow = async {
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(percent) = line.trim().parse() {
                    progress(percent).await;
                }
            }
        };
        let ((), _) = futures_util::future::join(follow, stderr.read_to_end(&mut errors)).await;
        let status = child.wait().await?;
        let errors = String::from_utf8_lossy(&errors);
        self.note(&errors);
        if !status.success() {
            bail!("{name} failed: {}", last_lines(&errors));
        }
        Ok(())
    }
}

fn name(command: &Command) -> String {
    let program = command.as_std().get_program();
    program.to_string_lossy().into_owned()
}

/// The end usually says what went wrong.
fn last_lines(text: &str) -> String {
    let lines: Vec<_> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let skipped = lines.len().saturating_sub(4);
    lines.get(skipped..).unwrap_or_default().join("\n")
}
