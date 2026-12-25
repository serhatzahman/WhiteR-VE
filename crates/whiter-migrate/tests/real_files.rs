//! Checks imports against files written by the original programs.
//!
//! `WHITER_TEST_IMPORT_DIR` holds the files. For every backup `NAME.vma[.zst]` made with the `vma`
//! tool of Proxmox VE, `NAME.scsi0.raw` has to contain the original disk.

use std::io::Read;
use std::path::{Path, PathBuf};

use whiter_migrate::{Progress, extract_disks, inspect, verify};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn import_dir() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let dir = std::env::var_os("WHITER_TEST_IMPORT_DIR");
    Ok(dir.ok_or("WHITER_TEST_IMPORT_DIR is not set")?.into())
}

fn files_with(dir: &Path, part: &str) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.contains(part) {
            names.push(name);
        }
    }
    Ok(names)
}

fn same_content(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut a, mut b) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (Vec::new(), Vec::new());
    loop {
        left.clear();
        right.clear();
        (&mut a).take(1 << 20).read_to_end(&mut left)?;
        (&mut b).take(1 << 20).read_to_end(&mut right)?;
        if left != right {
            return Ok(false);
        }
        if left.is_empty() {
            return Ok(true);
        }
    }
}

#[test]
#[ignore = "needs files from Proxmox VE"]
fn proxmox_backups_are_extracted_exactly() -> TestResult {
    let dir = import_dir()?;
    let backups = files_with(&dir, ".vma")?;
    assert!(!backups.is_empty());
    for backup in backups {
        let mut machine = inspect(&dir, &backup)?;
        println!("{backup}: {machine:?}");
        let target = format!("{backup}.extracted");
        std::fs::create_dir(dir.join(&target))?;
        let progress = Progress::default();
        let result = extract_disks(&dir, &backup, &mut machine, &target, &progress);
        let name = backup.split('.').next().unwrap_or_default();
        let is_same = result.is_ok()
            && same_content(
                &dir.join(format!("{name}.scsi0.raw")),
                &dir.join(&target).join("drive-scsi0.raw"),
            )?;
        std::fs::remove_dir_all(dir.join(&target))?;
        result?;
        assert!(is_same, "{backup}");
    }
    Ok(())
}

#[test]
#[ignore = "needs an OVA file"]
fn ova_archives_are_verified() -> TestResult {
    let dir = import_dir()?;
    let archives = files_with(&dir, ".ova")?;
    assert!(!archives.is_empty());
    for archive in archives {
        let machine = inspect(&dir, &archive)?;
        println!("{archive}: {machine:?}");
        assert!(verify(&dir, &archive, &Progress::default())?, "{archive}");
    }
    Ok(())
}
