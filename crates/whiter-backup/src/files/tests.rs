use std::io::{Cursor, Read};

use super::*;
use crate::reader::tests::stored;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const MIB: usize = 1024 * 1024;

fn content(disk: &Arc<StoredDisk>, volume: &str, path: &str) -> CoreResult<Vec<u8>> {
    let mut content = Vec::new();
    read(disk, volume, path, &mut content)?;
    Ok(content)
}

/// Names and contents of an archive.
fn unpacked(archive: &[u8]) -> io::Result<Vec<(String, String)>> {
    let mut files = Vec::new();
    for entry in ::tar::Archive::new(archive).entries()? {
        let mut entry = entry?;
        let name = entry.path()?.to_string_lossy().replace('\\', "/");
        let mut text = String::new();
        entry.read_to_string(&mut text)?;
        if let Some(target) = entry.link_name()? {
            text = format!("-> {}", target.to_string_lossy());
        }
        files.push((name, text));
    }
    Ok(files)
}

fn fat_volume(long_name: &str) -> io::Result<Vec<u8>> {
    let mut volume = Cursor::new(vec![0; 2 * MIB]);
    fatfs::format_volume(&mut volume, fatfs::FormatVolumeOptions::new())?;
    {
        let system = fatfs::FileSystem::new(&mut volume, fatfs::FsOptions::new())?;
        let root = system.root_dir();
        let dir = root.create_dir("EFI")?;
        dir.create_file("Boot Entry.cfg")?.write_all(b"timeout 5")?;
        dir.create_dir("empty")?;
        root.create_file("big.bin")?.write_all(&vec![7; 300_000])?;
        dir.create_file(long_name)?.write_all(b"long")?;
    }
    Ok(volume.into_inner())
}

/// A disk with an MBR whose second and fifth partition contain `volume`.
fn partitioned(volume: &[u8]) -> Vec<u8> {
    let sectors = (volume.len() / 512) as u32;
    let mut disk = vec![0; 8 * MIB];
    let mut entry = |table: usize, slot: usize, kind: u8, start: u32, count: u32| {
        let at = table * 512 + 446 + 16 * slot;
        disk[at + 4] = kind;
        disk[at + 8..at + 12].copy_from_slice(&start.to_le_bytes());
        disk[at + 12..at + 16].copy_from_slice(&count.to_le_bytes());
        disk[table * 512 + 510..table * 512 + 512].copy_from_slice(&[0x55, 0xaa]);
    };
    entry(0, 1, 0x0c, 2048, sectors);
    entry(0, 2, 0x05, 8192, 8192);
    entry(8192, 0, 0x0c, 64, sectors);
    // Beyond the end of the disk.
    entry(0, 3, 0x83, 1_000_000, 10);
    for start in [2048, 8192 + 64] {
        disk[start * 512..start * 512 + volume.len()].copy_from_slice(volume);
    }
    disk
}

#[test]
fn files_come_out_of_fat() -> TestResult {
    let dir = tempfile::tempdir()?;
    let long_name = format!("{}.txt", "a very long name ".repeat(9).trim_end());
    let disk = stored(dir.path(), &partitioned(&fat_volume(&long_name)?))?;
    let found = volumes(&disk)?;
    let ids: Vec<&str> = found.iter().map(|volume| volume.id.as_str()).collect();
    assert_eq!(ids, ["part2", "part5"]);
    assert!(
        found
            .iter()
            .all(|v| v.file_system == FileSystem::Fat && v.readable)
    );

    let files = list(&disk, "part5", "/")?;
    let names: Vec<_> = files.iter().map(|f| (f.name.as_str(), f.bytes)).collect();
    assert_eq!(names, [("EFI", 0), ("big.bin", 300_000)]);
    assert_eq!(content(&disk, "part2", "big.bin")?, vec![7; 300_000]);
    assert_eq!(
        content(&disk, "part2", "/efi/boot entry.cfg")?,
        b"timeout 5"
    );
    assert_eq!(info(&disk, "part2", "/EFI")?.kind, FileKind::Directory);

    let archive = content(&disk, "part5", "/EFI")?;
    let expected = [
        ("Boot Entry.cfg".to_owned(), "timeout 5".to_owned()),
        (long_name, "long".to_owned()),
        ("empty/".to_owned(), String::new()),
    ];
    assert_eq!(unpacked(&archive)?, expected);
    for path in ["../x", "EFI/../../x", "a\0b"] {
        assert!(matches!(
            content(&disk, "part2", path),
            Err(CoreError::Validation(_))
        ));
    }
    assert!(matches!(
        content(&disk, "part2", "/missing"),
        Err(CoreError::NotFound(_))
    ));
    assert!(content(&disk, "part1", "/EFI").is_err());
    Ok(())
}

#[test]
fn a_disk_without_anything_is_no_error() -> TestResult {
    let dir = tempfile::tempdir()?;
    let disk = stored(dir.path(), &vec![0; MIB])?;
    let found = volumes(&disk)?;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].file_system, FileSystem::Unknown);
    assert!(matches!(
        list(&disk, "disk", "/"),
        Err(CoreError::Unsupported(_))
    ));
    Ok(())
}

/// Needs `mkfs.ext4`, which can fill a file system without mounting it.
#[cfg(target_os = "linux")]
#[test]
fn files_come_out_of_ext4_in_a_logical_volume() -> TestResult {
    use std::process::Command;

    let dir = tempfile::tempdir()?;
    let tree = dir.path().join("tree");
    std::fs::create_dir_all(tree.join("etc/ssh"))?;
    std::fs::write(tree.join("etc/hostname"), "web\n")?;
    std::fs::write(tree.join("etc/ssh/key"), vec![b'k'; 2 * MIB])?;
    std::os::unix::fs::symlink("../etc/hostname", tree.join("etc/link"))?;
    let image = dir.path().join("volume");
    let made = Command::new("mkfs.ext4")
        .args(["-q", "-d"])
        .arg(&tree)
        .arg(&image)
        .arg("16M")
        .output()?;
    if !made.status.success() {
        return Err(String::from_utf8_lossy(&made.stderr).into_owned().into());
    }
    let volume = std::fs::read(&image)?;

    // Two extents of 8 MiB that are not in order, as after making a volume larger.
    let mut disk = vec![0; 32 * MIB];
    let text = r#"vg0 {
        extent_size = 16384
        physical_volumes { pv0 { pe_start = 2048 } }
        logical_volumes {
            root {
                segment1 { start_extent = 0 extent_count = 1 type = "striped" stripes = ["pv0", 2] }
                segment2 { start_extent = 1 extent_count = 1 type = "striped" stripes = ["pv0", 0] }
            }
            pool { segment1 { start_extent = 0 extent_count = 1 type = "thin-pool" } }
        }
    }"#;
    disk[512..520].copy_from_slice(b"LABELONE");
    disk[512 + 20..512 + 24].copy_from_slice(&32u32.to_le_bytes());
    disk[512 + 24..512 + 32].copy_from_slice(b"LVM2 001");
    // One area with data, the end of the list, and one area with the description.
    for (at, number) in [(72, MIB), (88, 0), (104, 4096), (112, MIB - 4096)] {
        disk[512 + at..512 + at + 8].copy_from_slice(&(number as u64).to_le_bytes());
    }
    disk[4096 + 4..4096 + 20].copy_from_slice(b" LVM2 x[5A%r0N*>");
    // The description goes on at the beginning of the area.
    let first = 100;
    let offset = MIB - 4096 - first;
    for (at, number) in [(32, MIB - 4096), (40, offset), (48, text.len())] {
        disk[4096 + at..4096 + at + 8].copy_from_slice(&(number as u64).to_le_bytes());
    }
    disk[4096 + offset..MIB].copy_from_slice(&text.as_bytes()[..first]);
    let rest = &text.as_bytes()[first..];
    disk[4096 + 512..4096 + 512 + rest.len()].copy_from_slice(rest);
    disk[17 * MIB..25 * MIB].copy_from_slice(&volume[..8 * MIB]);
    disk[MIB..9 * MIB].copy_from_slice(&volume[8 * MIB..]);

    let disk = stored(&dir.path().join("store"), &disk)?;
    let found = volumes(&disk)?;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, "lvm/vg0/root");
    assert_eq!(found[0].file_system, FileSystem::Ext4);
    let id = found[0].id.as_str();
    assert_eq!(content(&disk, id, "/etc/hostname")?, b"web\n");
    assert_eq!(content(&disk, id, "/etc/ssh/key")?, vec![b'k'; 2 * MIB]);
    let files = list(&disk, id, "/etc")?;
    let names: Vec<_> = files.iter().map(|f| (f.name.as_str(), f.kind)).collect();
    let expected = [
        ("hostname", FileKind::File),
        ("link", FileKind::Link),
        ("ssh", FileKind::Directory),
    ];
    assert_eq!(names, expected);
    assert_eq!(files[1].link.as_deref(), Some("../etc/hostname"));
    assert!(content(&disk, id, "/etc/link").is_err());
    let archive = content(&disk, id, "/etc")?;
    let names: Vec<String> = unpacked(&archive)?.into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["hostname", "link", "ssh/", "ssh/key"]);
    Ok(())
}

/// Set `WHITER_TEST_NTFS` to an image with an NTFS file system.
#[test]
fn files_come_out_of_ntfs() -> TestResult {
    let Some(image) = std::env::var_os("WHITER_TEST_NTFS") else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let disk = stored(dir.path(), &std::fs::read(image)?)?;
    assert_eq!(volumes(&disk)?[0].file_system, FileSystem::Ntfs);
    let files = list(&disk, "disk", "/")?;
    for file in &files {
        assert!(!file.name.starts_with('$'));
        if file.kind == FileKind::File {
            let found = content(&disk, "disk", &file.name)?;
            assert_eq!(found.len() as u64, file.bytes, "{file:?}");
        }
    }
    let archive = content(&disk, "disk", "/")?;
    assert!(unpacked(&archive)?.len() >= files.len());
    Ok(())
}
