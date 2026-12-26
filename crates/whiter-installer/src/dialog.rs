//! Questions on a text screen, drawn by `whiptail`.

use std::process::Stdio;

use anyhow::{Context, bail};
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, ChildStdin, Command};

use crate::answers::Language;

const WIDTH: &str = "76";
/// Black and silver, like the apps.
const COLORS: &str = "root=white,black window=white,black border=lightgray,black \
    title=white,black shadow=black,black textbox=white,black acttextbox=black,lightgray \
    button=black,lightgray compactbutton=white,black actbutton=black,white \
    checkbox=lightgray,black actcheckbox=black,lightgray entry=black,lightgray \
    listbox=lightgray,black actlistbox=black,lightgray sellistbox=white,black \
    actsellistbox=black,lightgray label=white,black emptyscale=white,gray \
    fullscale=black,white helpline=white,black roottext=lightgray,black";

pub struct Dialog {
    pub language: Language,
}

/// What somebody did with a question.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply<T> {
    Given(T),
    Back,
}

impl Dialog {
    fn command(&self, title: &str, buttons: [&str; 2]) -> Command {
        let mut command = Command::new("whiptail");
        command
            .env("NEWT_COLORS", COLORS)
            .args(["--backtitle", "WhiteR VE - Virtual Environment"])
            .args(["--title", title, "--notags"])
            .args(["--ok-button", buttons[0], "--cancel-button", buttons[1]])
            .args(["--yes-button", buttons[0], "--no-button", buttons[1]]);
        command
    }

    fn buttons(&self) -> [&'static str; 2] {
        self.language.pick(["Next", "Back"], ["İleri", "Geri"])
    }

    /// Returns what was entered, or nothing after the second button.
    async fn ask(&self, command: &mut Command, args: &[&str]) -> anyhow::Result<Reply<String>> {
        let output = command
            .args(args)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::piped())
            .spawn()
            .context("failed to start whiptail")?
            .wait_with_output()
            .await?;
        match output.status.code() {
            Some(0) => Ok(Reply::Given(
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )),
            // The second button and the escape key.
            Some(1 | 255) if output.stderr.is_empty() => Ok(Reply::Back),
            _ => bail!(
                "whiptail failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        }
    }

    pub async fn message(&self, title: &str, text: &str) -> anyhow::Result<()> {
        let height = height(text, 0);
        let mut command = self.command(title, self.buttons());
        self.ask(&mut command, &["--msgbox", "--", text, &height, WIDTH])
            .await
            .map(|_| ())
    }

    /// The second button is chosen unless somebody changes it.
    pub async fn is_sure(
        &self,
        title: &str,
        text: &str,
        buttons: [&str; 2],
    ) -> anyhow::Result<bool> {
        let height = height(text, 0);
        let mut command = self.command(title, buttons);
        command.arg("--defaultno");
        let reply = self
            .ask(&mut command, &["--yesno", "--", text, &height, WIDTH])
            .await?;
        Ok(reply != Reply::Back)
    }

    /// Lets somebody choose one of `(value, text)`.
    pub async fn choose(
        &self,
        title: &str,
        text: &str,
        choices: &[(String, String)],
        current: &str,
    ) -> anyhow::Result<Reply<String>> {
        let rows = choices.len().min(10);
        let (height, rows) = (height(text, rows), rows.to_string());
        let mut args = vec!["--default-item", current];
        args.extend(["--menu", "--", text, &height, WIDTH, &rows]);
        args.extend(
            choices
                .iter()
                .flat_map(|(value, text)| [value.as_str(), text.as_str()]),
        );
        self.ask(&mut self.command(title, self.buttons()), &args)
            .await
    }

    /// Lets somebody choose several of `(value, text)`.
    pub async fn choose_several(
        &self,
        title: &str,
        text: &str,
        choices: &[(String, String)],
        current: &[String],
    ) -> anyhow::Result<Reply<Vec<String>>> {
        let rows = choices.len().min(10);
        let (height, rows) = (height(text, rows), rows.to_string());
        let mut args = vec!["--separate-output"];
        args.extend(["--checklist", "--", text, &height, WIDTH, &rows]);
        for (value, text) in choices {
            let is_chosen = current.contains(value);
            args.extend([
                value.as_str(),
                text.as_str(),
                if is_chosen { "ON" } else { "OFF" },
            ]);
        }
        let reply = self
            .ask(&mut self.command(title, self.buttons()), &args)
            .await?;
        Ok(match reply {
            Reply::Given(lines) => Reply::Given(lines.lines().map(str::to_owned).collect()),
            Reply::Back => Reply::Back,
        })
    }

    pub async fn input(
        &self,
        title: &str,
        text: &str,
        current: &str,
    ) -> anyhow::Result<Reply<String>> {
        let height = height(text, 1);
        let mut command = self.command(title, self.buttons());
        let args = ["--inputbox", "--", text, &height, WIDTH, current];
        Ok(match self.ask(&mut command, &args).await? {
            Reply::Given(text) => Reply::Given(text.trim().to_owned()),
            Reply::Back => Reply::Back,
        })
    }

    pub async fn password(&self, title: &str, text: &str) -> anyhow::Result<Reply<String>> {
        let height = height(text, 1);
        let mut command = self.command(title, self.buttons());
        self.ask(&mut command, &["--passwordbox", "--", text, &height, WIDTH])
            .await
    }

    pub fn progress(&self, title: &str) -> anyhow::Result<Progress> {
        let mut command = self.command(title, self.buttons());
        let mut child = command
            .args(["--gauge", " ", "8", WIDTH, "0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("failed to start whiptail")?;
        let stdin = child.stdin.take();
        Ok(Progress {
            screen: Some((child, stdin)),
        })
    }
}

/// Lines for a text, the frame, the buttons, and `rows` of something to choose from.
fn height(text: &str, rows: usize) -> String {
    let columns = 72;
    let lines: usize = text
        .lines()
        .map(|line| line.chars().count().div_ceil(columns).max(1))
        .sum();
    (lines + rows + 7).min(23).to_string()
}

/// Shows how far something is, on the screen or line by line.
pub struct Progress {
    screen: Option<(Child, Option<ChildStdin>)>,
}

impl Progress {
    pub fn lines() -> Self {
        Self { screen: None }
    }

    pub async fn show(&mut self, percent: u8, text: &str) {
        match &mut self.screen {
            Some((_, Some(stdin))) => {
                let update = format!("XXX\n{percent}\n{text}\nXXX\n");
                // The installation goes on without its picture.
                let _ = stdin.write_all(update.as_bytes()).await;
            }
            Some((_, None)) => {}
            None => println!("[{percent:3}%] {text}"),
        }
    }

    pub async fn close(self) {
        if let Some((mut child, stdin)) = self.screen {
            drop(stdin);
            let _ = child.wait().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_need_more_room() {
        assert_eq!(height("a", 0), "8");
        assert_eq!(height(&"a".repeat(73), 2), "11");
        assert_eq!(height(&"a\n".repeat(50), 0), "23");
    }
}
