//! What a person who helps with a problem wants to see of a host: its logs and the state of its
//! disks, network, and services. No keys and no passwords.

use std::io::Write;
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;
use whiter_core::{CoreError, CoreResult};

use crate::command::{output, run};

const TIMEOUT: Duration = Duration::from_secs(30);
/// More would make the file too large to send.
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
const REMOVED: &str = "[line removed, it may hold a secret]";
/// Words before a value that nobody else shall see.
const SECRETS: [&str; 8] = [
    "password",
    "passphrase",
    "secret",
    "token",
    "authorization:",
    "private key",
    "api_key",
    "apikey",
];

/// One file of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupportFile {
    pub name: String,
    pub text: String,
}

/// What is asked, by the names of the files that the answers go to. Every program gets its
/// arguments as a list.
const QUESTIONS: [(&str, &str, &[&str]); 16] = [
    ("system/kernel.txt", "uname", &["-a"]),
    ("system/cpu.txt", "lscpu", &[]),
    ("system/memory.txt", "free", &["-m"]),
    ("system/uptime.txt", "uptime", &[]),
    (
        "system/failed-services.txt",
        "systemctl",
        &["--failed", "--no-pager", "--plain"],
    ),
    (
        "system/packages.txt",
        "dpkg-query",
        &[
            "-W",
            "-f",
            "${Package} ${Version}\n",
            "whiter*",
            "zfs*",
            "linux-image*",
        ],
    ),
    (
        "disks/block-devices.txt",
        "lsblk",
        &["-o", "NAME,SIZE,TYPE,FSTYPE,MOUNTPOINT,MODEL"],
    ),
    ("disks/space.txt", "df", &["-h"]),
    ("disks/pools.txt", "zpool", &["status", "-v"]),
    ("disks/pool-sizes.txt", "zpool", &["list", "-v"]),
    (
        "disks/datasets.txt",
        "zfs",
        &["list", "-o", "name,used,avail,refer,mountpoint"],
    ),
    ("network/addresses.txt", "ip", &["-brief", "address"]),
    ("network/links.txt", "ip", &["-brief", "link"]),
    ("network/routes.txt", "ip", &["route"]),
    (
        "logs/whiterd.txt",
        "journalctl",
        &[
            "-u",
            "whiterd",
            "-n",
            "4000",
            "--no-pager",
            "-o",
            "short-iso",
        ],
    ),
    (
        "logs/kernel.txt",
        "journalctl",
        &["-k", "-b", "-n", "2000", "--no-pager", "-o", "short-iso"],
    ),
];

/// Takes out the lines that may hold a secret, and what is too much.
pub fn without_secrets(text: &str) -> String {
    let mut clean = String::with_capacity(text.len().min(MAX_FILE_BYTES));
    for line in text.lines() {
        if clean.len() + line.len() > MAX_FILE_BYTES {
            clean.push_str("[the rest is left out]\n");
            break;
        }
        let lower = line.to_lowercase();
        if SECRETS.iter().any(|word| lower.contains(word)) {
            clean.push_str(REMOVED);
        } else {
            clean.push_str(line);
        }
        clean.push('\n');
    }
    clean
}

/// Puts the files into one compressed archive, below a directory called `top`.
pub fn pack(top: &str, files: &[SupportFile], made: u64) -> CoreResult<Vec<u8>> {
    let failed =
        |err: std::io::Error| CoreError::Storage(format!("failed to pack a report: {err}"));
    let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    for file in files {
        let content = file.text.as_bytes();
        let mut header = tar::Header::new_gnu();
        header.set_size(u64::try_from(content.len()).unwrap_or(u64::MAX));
        header.set_mode(0o600);
        header.set_mtime(made);
        header.set_cksum();
        let path = format!("{top}/{}", file.name);
        archive
            .append_data(&mut header, path, content)
            .map_err(failed)?;
    }
    let mut packed = archive.into_inner().map_err(failed)?;
    packed.flush().map_err(failed)?;
    packed.finish().map_err(failed)
}

/// Asks the operating system everything. What cannot be answered says why in its file.
pub(crate) async fn collect() -> CoreResult<Vec<SupportFile>> {
    let mut files = Vec::new();
    for (name, program, args) in QUESTIONS {
        let mut command = tokio::process::Command::new(program);
        let text = match output(command.args(args), TIMEOUT).await {
            Ok(answer) if answer.succeeded => answer.stdout,
            Ok(answer) => format!("{}\n{}", answer.stdout, answer.stderr),
            Err(err) => err.to_string(),
        };
        files.push(SupportFile {
            name: name.to_owned(),
            text: without_secrets(&text),
        });
    }
    if let Ok(release) = run("cat", &["/etc/os-release"], TIMEOUT).await {
        files.push(SupportFile {
            name: "system/os-release.txt".to_owned(),
            text: release,
        });
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_with_secrets_are_taken_out() {
        let text = "started\nWHITER_JWT_SECRET=abc\nAuthorization: Bearer x\nlistening on 8443\n";
        let clean = without_secrets(text);
        assert!(!clean.contains("abc"));
        assert!(!clean.contains("Bearer"));
        assert!(clean.contains("started\n"));
        assert!(clean.contains("listening on 8443\n"));
        assert_eq!(clean.matches(REMOVED).count(), 2);
    }

    #[test]
    fn a_report_can_be_unpacked_again() -> CoreResult<()> {
        let files = [SupportFile {
            name: "logs/one.txt".to_owned(),
            text: "hello".to_owned(),
        }];
        let packed = pack("report", &files, 0)?;
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(packed.as_slice()));
        let failed = |err: std::io::Error| CoreError::Storage(err.to_string());
        let mut names = Vec::new();
        for entry in archive.entries().map_err(failed)? {
            let entry = entry.map_err(failed)?;
            names.push(entry.path().map_err(failed)?.to_string_lossy().into_owned());
        }
        assert_eq!(names, ["report/logs/one.txt"]);
        Ok(())
    }

    #[test]
    fn long_answers_are_cut() {
        let line = "x".repeat(1024);
        let text = format!("{line}\n").repeat(MAX_FILE_BYTES / 1024 + 10);
        let clean = without_secrets(&text);
        assert!(clean.len() <= MAX_FILE_BYTES + 64);
        assert!(clean.ends_with("[the rest is left out]\n"));
    }
}
