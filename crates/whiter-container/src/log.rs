//! Reading log files that containers write.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use whiter_core::CoreResult;
use whiter_storage::process::io_error;

/// More is never read, no matter how many lines are asked for.
const MAX_BYTES: u64 = 1024 * 1024;

/// Last `lines` lines of a file. A missing file counts as empty.
pub fn log_tail(path: &Path, lines: u32) -> CoreResult<String> {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(MAX_BYTES)))?;
        let mut content = Vec::new();
        file.take(MAX_BYTES).read_to_end(&mut content)?;
        Ok(content)
    };
    let content = match read() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        other => other.map_err(io_error("read", path))?,
    };
    Ok(last_lines(&String::from_utf8_lossy(&content), lines))
}

fn last_lines(text: &str, lines: u32) -> String {
    let count = usize::try_from(lines).unwrap_or(usize::MAX);
    let all: Vec<&str> = text.lines().collect();
    let last = all.get(all.len().saturating_sub(count)..);
    last.unwrap_or_default().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_end_is_returned() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("log");
        assert_eq!(log_tail(&path, 5)?, "");
        std::fs::write(&path, "a\nb\nc\n")?;
        assert_eq!(log_tail(&path, 2)?, "b\nc");
        assert_eq!(log_tail(&path, 9)?, "a\nb\nc");
        assert_eq!(log_tail(&path, 0)?, "");
        Ok(())
    }
}
