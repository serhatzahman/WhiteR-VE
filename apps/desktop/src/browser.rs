//! Opens pages in the browser of the system.

use std::io::{Error, ErrorKind, Result};
use std::process::{Command, Stdio};

/// Only pages: other addresses could start programs. No shell is involved.
pub fn open(address: &str) -> Result<()> {
    if !is_page(address) {
        return Err(Error::new(ErrorKind::InvalidInput, "this is not a page"));
    }
    let mut command = if cfg!(windows) {
        let mut command = Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else {
        Command::new("xdg-open")
    };
    let mut child = command
        .arg(address)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // Nobody else would collect it when it ends.
    std::thread::spawn(move || child.wait());
    Ok(())
}

fn is_page(address: &str) -> bool {
    let rest = address
        .strip_prefix("https://")
        .or_else(|| address.strip_prefix("http://"));
    let is_plain = |c: char| c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '<' | '>' | '`');
    rest.is_some_and(|rest| !rest.is_empty() && rest.chars().all(is_plain))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pages_are_opened() {
        assert!(is_page("https://nextcloud.com/"));
        assert!(is_page("http://[fd00::1]:8096/web"));
        for other in [
            "",
            "https://",
            "file:///etc/passwd",
            "C:\\Windows\\System32\\calc.exe",
            "https://a b",
            "http://a\" --x",
        ] {
            assert!(!is_page(other), "{other}");
        }
    }
}
