//! Disks that the host starts from. Besides the partition of the pool, each has a small one that
//! the firmware reads (the EFI system partition) with the boot loader and the kernels, mounted
//! at `/boot/efi`, `/boot/efi-2` and so on, as the installer sets them up.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::process::Command;
use tracing::warn;
use whiter_core::{CoreError, CoreResult};

use crate::command::{output, run};

const QUICK: Duration = Duration::from_secs(60);
const FSTAB: &str = "/etc/fstab";
const USUAL: &str = "/boot/efi";
/// The host also starts when one of its disks is missing.
const OPTIONS: &str = "umask=0077,nofail,x-systemd.device-timeout=10s";
const BY_ID: &str = "/dev/disk/by-uuid";
const LOADER: &str = "\\EFI\\systemd\\systemd-bootx64.efi";

/// A partition for the firmware as the table of file systems knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Esp {
    /// Of its file system.
    id: String,
    dir: String,
}

fn is_esp_dir(dir: &str) -> bool {
    let number = dir
        .strip_prefix(USUAL)
        .and_then(|rest| rest.strip_prefix('-'));
    dir == USUAL || number.is_some_and(|number| number.parse::<u32>().is_ok())
}

fn esp_of(line: &str) -> Option<Esp> {
    let mut words = line.split_whitespace();
    let (source, dir, kind) = (words.next()?, words.next()?, words.next()?);
    let id = source.strip_prefix("UUID=")?;
    (kind == "vfat" && is_esp_dir(dir)).then(|| Esp {
        id: id.to_owned(),
        dir: dir.to_owned(),
    })
}

fn esps(fstab: &str) -> Vec<Esp> {
    fstab.lines().filter_map(esp_of).collect()
}

/// Where the next one is mounted.
fn free_dir(known: &[Esp]) -> String {
    let is_free = |dir: &str| known.iter().all(|esp| esp.dir != dir);
    if is_free(USUAL) {
        return USUAL.to_owned();
    }
    let mut number = 2;
    loop {
        let dir = format!("{USUAL}-{number}");
        if is_free(&dir) {
            return dir;
        }
        number += 1;
    }
}

fn with_esp(fstab: &str, id: &str, dir: &str) -> String {
    let mut text = fstab.to_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!("UUID={id} {dir} vfat {OPTIONS} 0 1\n"));
    text
}

fn without(fstab: &str, dir: &str) -> String {
    let kept = fstab
        .lines()
        .filter(|line| esp_of(line).is_none_or(|esp| esp.dir != dir));
    kept.map(|line| format!("{line}\n")).collect()
}

fn moved(fstab: &str, from: &str, to: &str) -> String {
    let lines = fstab.lines().map(|line| match esp_of(line) {
        Some(esp) if esp.dir == from => with_esp("", &esp.id, to),
        _ => format!("{line}\n"),
    });
    lines.collect()
}

/// Path of a partition of a disk, whatever kind of name the disk has.
fn partition(disk: &str, number: u8) -> String {
    if disk.starts_with("/dev/disk/") {
        format!("{disk}-part{number}")
    } else if disk.ends_with(|c: char| c.is_ascii_digit()) {
        format!("{disk}p{number}")
    } else {
        format!("{disk}{number}")
    }
}

/// The partition for the firmware on the disk whose second partition belongs to the pool.
fn sibling(member: &str) -> Option<String> {
    let whole = member.strip_suffix('2')?;
    Some(format!("{whole}1"))
}

/// Entries of the firmware that start from a partition, in what `efibootmgr` prints.
fn entries_of(listed: &str, partition_id: &str) -> Vec<String> {
    let wanted = partition_id.to_ascii_lowercase();
    let numbers = listed.lines().filter_map(|line| {
        let number = line.strip_prefix("Boot")?.get(..4)?;
        let is_number = number.bytes().all(|b| b.is_ascii_hexdigit());
        let is_ours = !wanted.is_empty() && line.to_ascii_lowercase().contains(&wanted);
        (is_number && is_ours).then(|| number.to_owned())
    });
    numbers.collect()
}

fn failed(path: &Path) -> impl FnOnce(std::io::Error) -> CoreError {
    let path = path.display().to_string();
    move |err| CoreError::Hypervisor(format!("{path}: {err}"))
}

async fn attempt(program: &str, args: &[&str]) {
    if let Err(err) = run(program, args, QUICK).await {
        warn!(program, error = %err, "a step that is not needed everywhere did not work");
    }
}

async fn is_mounted(dir: &str) -> bool {
    let mut asked = Command::new("findmnt");
    asked.args(["--noheadings", "--output", "TARGET", "--mountpoint", dir]);
    output(&mut asked, QUICK)
        .await
        .is_ok_and(|answer| answer.succeeded)
}

async fn tag(name: &str, partition: &str) -> CoreResult<String> {
    let args = ["--match-tag", name, "--output", "value", partition];
    let value = run("blkid", &args, QUICK).await?;
    Ok(value.trim().to_owned())
}

/// Writes the table so that it is whole at every moment.
async fn write_table(text: String) -> CoreResult<()> {
    let new = PathBuf::from(format!("{FSTAB}.whiter-new"));
    tokio::fs::write(&new, text).await.map_err(failed(&new))?;
    let table = Path::new(FSTAB);
    tokio::fs::rename(&new, table)
        .await
        .map_err(failed(table))?;
    // Units for the mount points are made from the table.
    attempt("systemctl", &["daemon-reload"]).await;
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Gives a blank disk the partitions of a system disk and everything the firmware needs to start
/// from it, and returns the partition that the pool gets.
pub(crate) async fn prepare(disk: &str) -> CoreResult<String> {
    let table = Path::new(FSTAB);
    let fstab = tokio::fs::read_to_string(table)
        .await
        .map_err(failed(table))?;
    let known = esps(&fstab);
    let mut source = None;
    for esp in &known {
        if is_mounted(&esp.dir).await && Path::new(&esp.dir).join("EFI/whiter").is_dir() {
            source = Some(PathBuf::from(&esp.dir));
            break;
        }
    }
    let source = source.ok_or_else(|| {
        CoreError::Unsupported(
            "this host does not start from disks that WhiteR VE has set up, so another disk \
             cannot be made one of them"
                .to_owned(),
        )
    })?;
    run("sgdisk", &["--zap-all", disk], QUICK).await?;
    let args = [
        "--new=1:1M:+1G",
        "--typecode=1:EF00",
        "--change-name=1:EFI",
        "--new=2:0:0",
        "--typecode=2:BF00",
        "--change-name=2:WhiteR",
        disk,
    ];
    run("sgdisk", &args, QUICK).await?;
    attempt("partprobe", &[disk]).await;
    run("udevadm", &["settle"], QUICK).await?;
    let (esp, member) = (partition(disk, 1), partition(disk, 2));
    let mut waited = 0;
    while !(Path::new(&esp).exists() && Path::new(&member).exists()) {
        if waited == 50 {
            return Err(CoreError::Hypervisor(format!("{member} did not appear")));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        waited += 1;
    }
    run("mkfs.vfat", &["-F", "32", "-n", "EFI", &esp], QUICK).await?;
    run("udevadm", &["settle"], QUICK).await?;
    let id = tag("UUID", &esp).await?;
    if id.is_empty() {
        return Err(CoreError::Hypervisor(format!("{esp} has no id")));
    }
    let dir = free_dir(&known);
    let place = PathBuf::from(&dir);
    tokio::fs::create_dir_all(&place)
        .await
        .map_err(failed(&place))?;
    write_table(with_esp(&fstab, &id, &dir)).await?;
    run("mount", &[&esp, &dir], QUICK).await?;
    let copied = tokio::task::spawn_blocking({
        let place = place.clone();
        move || copy_tree(&source, &place)
    });
    copied
        .await
        .map_err(|err| CoreError::Hypervisor(format!("copying did not end: {err}")))?
        .map_err(failed(&place))?;
    run("sync", &["--file-system", &dir], QUICK).await?;
    let label = match dir.rsplit_once('-') {
        Some((_, number)) if dir != USUAL => format!("WhiteR VE ({number})"),
        _ => "WhiteR VE".to_owned(),
    };
    let real = tokio::fs::canonicalize(disk)
        .await
        .map_err(failed(Path::new(disk)))?;
    let real = real.to_string_lossy();
    let args = [
        "--create", "--disk", &real, "--part", "1", "--label", &label, "--loader", LOADER,
    ];
    // Some firmware does not allow this and finds the loader by itself.
    attempt("efibootmgr", &args).await;
    Ok(member)
}

/// Forgets the partition for the firmware of a disk that has left the pool of the system, and
/// those of disks that are not there any more. `member` is what the pool had of the disk.
pub(crate) async fn release(member: &str) -> CoreResult<()> {
    let table = Path::new(FSTAB);
    let mut fstab = tokio::fs::read_to_string(table)
        .await
        .map_err(failed(table))?;
    let known = esps(&fstab);
    let esp = sibling(member).filter(|esp| Path::new(esp).exists());
    let id = match &esp {
        Some(esp) => tag("UUID", esp).await.ok(),
        None => None,
    };
    let is_gone = |known: &Esp| {
        id.as_deref() == Some(known.id.as_str()) || !Path::new(BY_ID).join(&known.id).exists()
    };
    let (gone, kept): (Vec<_>, Vec<_>) = known.iter().partition(|known| is_gone(known));
    if gone.is_empty() {
        return Ok(());
    }
    if kept.is_empty() {
        warn!("no partition for the firmware would be left, so all of them stay");
        return Ok(());
    }
    if let Some(esp) = &esp {
        let partition_id = tag("PARTUUID", esp).await.unwrap_or_default();
        let listed = run("efibootmgr", &["-v"], QUICK).await.unwrap_or_default();
        for number in entries_of(&listed, &partition_id) {
            attempt("efibootmgr", &["--bootnum", &number, "--delete-bootnum"]).await;
        }
    }
    for esp in &gone {
        if is_mounted(&esp.dir).await {
            run("umount", &[&esp.dir], QUICK).await?;
        }
        fstab = without(&fstab, &esp.dir);
    }
    // Tools of the system look for the first place.
    let first = kept.iter().find(|esp| esp.dir == USUAL);
    let promoted = match (first, kept.first()) {
        (None, Some(other)) => Some(other.dir.clone()),
        _ => None,
    };
    if let Some(from) = &promoted {
        if is_mounted(from).await {
            run("umount", &[from], QUICK).await?;
        }
        fstab = moved(&fstab, from, USUAL);
    }
    write_table(fstab).await?;
    if promoted.is_some() {
        run("mount", &[USUAL], QUICK).await?;
    }
    for dir in gone.iter().map(|esp| &esp.dir).chain(&promoted) {
        if dir != USUAL {
            // Only empty directories go away like this.
            let _ = tokio::fs::remove_dir(dir).await;
        }
    }
    if let Some(esp) = &esp {
        // The firmware must not find an old loader on a disk that is used for something else.
        attempt("wipefs", &["--all", "--force", "--quiet", esp]).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "# The other file systems belong to ZFS.\n\
        UUID=AAAA-BBBB /boot/efi vfat umask=0077,nofail,x-systemd.device-timeout=10s 0 1\n\
        UUID=CCCC-DDDD /boot/efi-2 vfat umask=0077,nofail,x-systemd.device-timeout=10s 0 1\n\
        UUID=1234 /mnt/data ext4 defaults 0 2\n";

    #[test]
    fn the_table_of_file_systems_is_changed_line_by_line() {
        let known = esps(TABLE);
        let dirs: Vec<_> = known.iter().map(|esp| esp.dir.as_str()).collect();
        assert_eq!(dirs, ["/boot/efi", "/boot/efi-2"]);
        assert_eq!(free_dir(&known), "/boot/efi-3");
        assert_eq!(free_dir(&known[1..]), "/boot/efi");
        assert_eq!(free_dir(&[]), "/boot/efi");

        let added = with_esp(TABLE, "EEEE-FFFF", "/boot/efi-3");
        assert!(added.starts_with(TABLE));
        assert!(added.ends_with(
            "UUID=EEEE-FFFF /boot/efi-3 vfat umask=0077,nofail,x-systemd.device-timeout=10s 0 1\n"
        ));
        assert_eq!(esps(&added).len(), 3);

        // The first disk leaves, and the second one takes its place.
        let left = without(TABLE, "/boot/efi");
        assert!(
            !left.contains("AAAA-BBBB") && left.contains("/mnt/data") && left.contains("# The")
        );
        let promoted = moved(&left, "/boot/efi-2", "/boot/efi");
        assert_eq!(
            esps(&promoted),
            [Esp {
                id: "CCCC-DDDD".to_owned(),
                dir: "/boot/efi".to_owned()
            }]
        );
        assert!(promoted.contains("UUID=1234 /mnt/data ext4 defaults 0 2\n"));
    }

    #[test]
    fn partitions_and_entries_are_named() {
        assert_eq!(partition("/dev/sdb", 2), "/dev/sdb2");
        assert_eq!(partition("/dev/nvme0n1", 1), "/dev/nvme0n1p1");
        assert_eq!(
            partition("/dev/disk/by-id/ata-ST2000", 2),
            "/dev/disk/by-id/ata-ST2000-part2"
        );
        assert_eq!(sibling("/dev/sdb2").as_deref(), Some("/dev/sdb1"));
        assert_eq!(sibling("/dev/nvme0n1p2").as_deref(), Some("/dev/nvme0n1p1"));
        assert_eq!(
            sibling("/dev/disk/by-id/ata-ST2000-part2").as_deref(),
            Some("/dev/disk/by-id/ata-ST2000-part1")
        );
        assert_eq!(sibling("/dev/sdb1"), None);
        for dir in ["/boot/efi", "/boot/efi-2", "/boot/efi-11"] {
            assert!(is_esp_dir(dir), "{dir}");
        }
        for dir in ["/boot", "/boot/efi2", "/boot/efi-x", "/boot/efi-2/EFI"] {
            assert!(!is_esp_dir(dir), "{dir}");
        }

        let listed = "BootCurrent: 0004\nTimeout: 1 seconds\nBootOrder: 0004,0005,0000\n\
            Boot0000* Windows Boot Manager\tHD(1,GPT,11111111-2222-3333-4444-555555555555,0x800,0x32000)/File(\\EFI\\MICROSOFT\\BOOT\\BOOTMGFW.EFI)\n\
            Boot0004* WhiteR VE (2)\tHD(1,GPT,34e56459-aaaa-bbbb-cccc-dddddddddddd,0x800,0x200000)/File(\\EFI\\systemd\\systemd-bootx64.efi)\n\
            Boot0005* WhiteR VE\tHD(1,GPT,9f000000-aaaa-bbbb-cccc-dddddddddddd,0x800,0x200000)/File(\\EFI\\systemd\\systemd-bootx64.efi)\n";
        assert_eq!(
            entries_of(listed, "34E56459-AAAA-BBBB-CCCC-DDDDDDDDDDDD"),
            ["0004"]
        );
        assert!(entries_of(listed, "").is_empty());
        assert!(entries_of(listed, "00000000-0000-0000-0000-000000000000").is_empty());
    }

    #[test]
    fn a_tree_is_copied_with_everything_in_it() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let from = dir.path().join("from");
        std::fs::create_dir_all(from.join("EFI/whiter/first"))?;
        std::fs::write(from.join("EFI/whiter/first/linux"), b"kernel")?;
        std::fs::write(from.join("loader.conf"), b"timeout 3\n")?;
        let to = dir.path().join("to");
        copy_tree(&from, &to)?;
        assert_eq!(std::fs::read(to.join("EFI/whiter/first/linux"))?, b"kernel");
        assert_eq!(std::fs::read(to.join("loader.conf"))?, b"timeout 3\n");
        Ok(())
    }
}
