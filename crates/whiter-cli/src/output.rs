//! Shows answers as tables or as JSON.

use std::io::{BufRead, IsTerminal, Write};

use anyhow::{Result, bail};
use serde_json::Value;

/// Title of a column and where its content is in a row.
pub type Column = (&'static str, &'static str);

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    Text,
    Json,
}

/// Guests choose names and write logs, and could otherwise control the terminal.
pub fn printable(text: &str) -> String {
    let replace = |c: char| match c {
        '\n' | '\t' => c,
        c if c.is_control() => char::REPLACEMENT_CHARACTER,
        c => c,
    };
    text.chars().map(replace).collect()
}

fn cell(value: Option<&Value>) -> String {
    let text = match value {
        None | Some(Value::Null) => "-".to_owned(),
        Some(Value::Bool(true)) => "yes".to_owned(),
        Some(Value::Bool(false)) => "no".to_owned(),
        Some(Value::String(text)) => printable(text).replace(['\n', '\t'], " "),
        Some(Value::Array(items)) => {
            let items: Vec<String> = items.iter().map(|item| cell(Some(item))).collect();
            items.join(",")
        }
        Some(other) => other.to_string(),
    };
    match text.is_empty() {
        true => "-".to_owned(),
        false => text,
    }
}

pub fn table(columns: &[Column], rows: &[Value]) -> String {
    let mut lines = vec![
        columns
            .iter()
            .map(|(title, _)| (*title).to_owned())
            .collect(),
    ];
    lines.extend(rows.iter().map(|row| {
        let cells = columns
            .iter()
            .map(|(_, pointer)| cell(row.pointer(pointer)));
        cells.collect::<Vec<_>>()
    }));
    let width = |index: usize| {
        let cells = lines.iter().filter_map(|line| line.get(index));
        cells.map(|cell| cell.chars().count()).max().unwrap_or(0)
    };
    let widths: Vec<usize> = (0..columns.len()).map(width).collect();
    let mut text = String::new();
    for line in &lines {
        let cells = line.iter().zip(&widths);
        let padded: Vec<String> = cells
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        text += padded.join("  ").trim_end();
        text.push('\n');
    }
    text
}

impl Format {
    /// Shows a list.
    pub fn list(self, columns: &[Column], answer: &Value) -> Result<()> {
        match (self, answer) {
            (Self::Text, Value::Array(rows)) if rows.is_empty() => say("Nothing."),
            (Self::Text, Value::Array(rows)) => write(&table(columns, rows)),
            _ => self.show(answer),
        }
    }

    /// Shows something without a table for it.
    pub fn show(self, answer: &Value) -> Result<()> {
        write(&format!("{}\n", serde_json::to_string_pretty(answer)?))
    }

    /// Shows a sentence, or all of the answer for programs.
    pub fn done(self, sentence: &str, answer: &Value) -> Result<()> {
        match self {
            Self::Text => say(sentence),
            Self::Json => self.show(answer),
        }
    }
}

pub fn say(line: &str) -> Result<()> {
    write(&format!("{}\n", printable(line)))
}

/// Does not mind if whoever reads this has seen enough, such as `head`.
pub fn write(text: &str) -> Result<()> {
    match std::io::stdout().lock().write_all(text.as_bytes()) {
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => Ok(result?),
    }
}

/// Progress and questions do not belong to the result.
pub fn note(line: &str) {
    eprintln!("{}", printable(line));
}

/// Asks before something is lost. `yes` answers in advance.
pub fn confirm(question: &str, yes: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!("{question} Add --yes if you are sure.");
    }
    eprint!("{} [y/N] ", printable(question));
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    match answer.trim().to_lowercase().as_str() {
        "y" | "yes" => Ok(()),
        _ => bail!("nothing has been changed"),
    }
}

/// Bytes in a unit that is easy to read.
pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = "B";
    for next in ["KiB", "MiB", "GiB", "TiB"] {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    match unit {
        "B" => format!("{bytes} B"),
        _ => format!("{value:.1} {unit}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_aligned_and_harmless() -> Result<()> {
        let rows: Value = serde_json::from_str(
            r#"[{"vmid": 7, "name": "a\u001b[2Jb", "on": true}, {"vmid": 1000, "tags": ["x", "y"]}]"#,
        )?;
        let columns = [
            ("VMID", "/vmid"),
            ("NAME", "/name"),
            ("ON", "/on"),
            ("TAGS", "/tags"),
        ];
        let text = table(
            &columns,
            rows.as_array().map(Vec::as_slice).unwrap_or_default(),
        );
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines,
            [
                "VMID  NAME    ON   TAGS",
                "7     a\u{fffd}[2Jb  yes  -",
                "1000  -       -    x,y",
            ]
        );
        Ok(())
    }

    #[test]
    fn sizes_are_short() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(1536), "1.5 KiB");
        assert_eq!(size(8 << 30), "8.0 GiB");
    }
}
