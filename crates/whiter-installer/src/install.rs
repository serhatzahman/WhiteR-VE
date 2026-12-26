//! Puts the system on the disks.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::process::Command;
use zeroize::Zeroizing;

use crate::answers::Answers;
use crate::dialog::Progress;
use crate::hardware::{self, Disk, NetworkCard};
use crate::system::{self, Certificate, Setup};
use crate::tools::Tools;

const TARGET: &str = "/run/whiter-target";
/// Name of the first boot environment.
const ENVIRONMENT: &str = "initial";
/// Packages that only a system on a stick needs.
const LIVE_PACKAGES: [&str; 5] = [
    "live-boot",
    "live-boot-initramfs-tools",
    "live-tools",
    // The new system has systemd-networkd.
    "ifupdown",
    "dhcpcd-base",
];
const LIVE_SERVICES: [&str; 2] = [
    "whiter-installer.service",
    "whiter-installer-serial.service",
];
/// Files that `scripts/build-whiter-iso.sh` adds only for the installation medium.
const LIVE_FILES: [&str; 7] = [
    "usr/local/sbin/whiter-installer",
    "etc/systemd/system/whiter-installer.service",
    "etc/systemd/system/whiter-installer-serial.service",
    "etc/systemd/system/getty@.service.d",
    "etc/systemd/system/serial-getty@.service.d",
    "etc/systemd/system/getty@tty1.service.d",
    "etc/systemd/system/serial-getty@ttyS0.service.d",
];
const SERVICES: [&str; 7] = [
    "systemd-networkd.service",
    "systemd-resolved.service",
    "ssh.service",
    "tailscaled.service",
    "whiterd.service",
    "whiter-boot-check.timer",
    "whiter-tailscale-join.service",
];

/// What somebody needs to know afterwards.
pub struct Done {
    pub address: String,
    pub admin_password: Zeroizing<String>,
    pub vault_passphrase: Zeroizing<String>,
    pub fingerprint: String,
}

pub struct Installation<'a> {
    pub tools: &'a Tools,
    pub answers: &'a Answers,
    pub disks: &'a [Disk],
    pub card: &'a NetworkCard,
    /// The compressed system of the installation medium.
    pub image: &'a Path,
}

impl Installation<'_> {
    pub async fn run(&self, progress: &mut Progress) -> anyhow::Result<Done> {
        let done = self.install(progress).await;
        if done.is_err() {
            self.release().await;
        }
        done
    }

    fn say(&self, en: &'static str, tr: &'static str) -> &'static str {
        self.answers.language.pick(en, tr)
    }

    async fn install(&self, progress: &mut Progress) -> anyhow::Result<Done> {
        let tools = self.tools;
        let text = self.say("Preparing the disks", "Diskler hazırlanıyor");
        progress.show(1, text).await;
        self.release().await;
        for disk in self.disks {
            self.partition(disk)
                .await
                .with_context(|| format!("failed to prepare {}", disk.path))?;
        }
        tools.run("udevadm", &["settle"]).await?;
        let pool = self.create_pool().await?;
        let mut esps = Vec::new();
        for (index, disk) in self.disks.iter().enumerate() {
            esps.push(self.create_esp(index, disk).await?);
        }

        let text = self.say("Copying the system", "Sistem kopyalanıyor");
        let image = self.image.to_str().context("unexpected path")?;
        let mut unpack = Command::new("unsquashfs");
        unpack.args(["-force", "-percentage", "-dest", TARGET, image]);
        tools
            .run_with_percent(&mut unpack, async |percent| {
                // From 5 to 75.
                let percent = 5 + (u16::from(percent.min(100)) * 70 / 100) as u8;
                progress.show(percent, text).await;
            })
            .await?;

        let text = self.say("Writing the settings", "Ayarlar yazılıyor");
        progress.show(76, text).await;
        let done = self.configure(&pool, &esps).await?;

        let text = self.say(
            "Preparing the start of the system",
            "Sistemin açılışı hazırlanıyor",
        );
        progress.show(82, text).await;
        self.prepare_start(&pool).await?;

        let text = self.say("Finishing", "Tamamlanıyor");
        progress.show(97, text).await;
        self.unmount().await?;
        tools.run("zpool", &["export", &pool]).await?;
        progress.show(100, text).await;
        Ok(done)
    }

    async fn partition(&self, disk: &Disk) -> anyhow::Result<()> {
        let tools = self.tools;
        // Old ZFS pools and RAIDs would be found again, because their marks are at the end.
        for old in self.old_partitions(&disk.path).await? {
            tools.attempt("zpool", &["labelclear", "-f", &old]).await;
            tools.run("wipefs", &["--all", "--force", &old]).await?;
        }
        let path = disk.path.as_str();
        tools.attempt("zpool", &["labelclear", "-f", path]).await;
        tools.run("wipefs", &["--all", "--force", path]).await?;
        tools.run("sgdisk", &["--zap-all", path]).await?;
        let args = [
            "--new=1:1M:+1G",
            "--typecode=1:EF00",
            "--change-name=1:EFI",
            "--new=2:0:0",
            "--typecode=2:BF00",
            "--change-name=2:WhiteR",
            path,
        ];
        tools.run("sgdisk", &args).await?;
        tools.attempt("partprobe", &[path]).await;
        tools.run("udevadm", &["settle"]).await?;
        let last = hardware::partition(path, 2);
        for _ in 0..50 {
            if Path::new(&last).exists() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        bail!("{last} did not appear")
    }

    async fn old_partitions(&self, disk: &str) -> anyhow::Result<Vec<String>> {
        let args = ["--noheadings", "--list", "--output", "PATH,TYPE", disk];
        let list = self.tools.run("lsblk", &args).await?;
        Ok(list
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(_, kind)| kind.trim() == "part")
            .map(|(path, _)| path.to_owned())
            .collect())
    }

    /// Another pool with the same name on a disk that stays would confuse the start.
    async fn free_pool_name(&self) -> anyhow::Result<String> {
        // Without any pool this is an error.
        let found = self
            .tools
            .run("zpool", &["import"])
            .await
            .unwrap_or_default();
        let taken: Vec<_> = found
            .lines()
            .filter_map(|line| line.trim().strip_prefix("pool: "))
            .collect();
        let names =
            std::iter::once("rpool".to_owned()).chain((2..100).map(|n| format!("rpool{n}")));
        let mut free = names.filter(|name| !taken.contains(&name.as_str()));
        free.next().context("too many pools")
    }

    async fn create_pool(&self) -> anyhow::Result<String> {
        let pool = self.free_pool_name().await?;
        let partitions: Vec<_> = self
            .disks
            .iter()
            .map(|disk| hardware::stable_path(&hardware::partition(&disk.path, 2)))
            .collect();
        let devices = self.answers.disks.layout.devices(&partitions);
        let mut args = vec!["create", "-f", "-o", "ashift=12", "-o", "autotrim=on"];
        for option in [
            "compression=lz4",
            "acltype=posixacl",
            "xattr=sa",
            "dnodesize=auto",
            "relatime=on",
            "mountpoint=none",
        ] {
            args.extend(["-O", option]);
        }
        args.extend(["-R", TARGET, &pool]);
        args.extend(devices.iter().map(String::as_str));
        self.tools.run("zpool", &args).await?;

        let root = format!("{pool}/ROOT/{ENVIRONMENT}");
        for (name, options) in [
            ("ROOT", ["mountpoint=none", "canmount=off"].as_slice()),
            ("ROOT/initial", &["mountpoint=/", "canmount=noauto"]),
        ] {
            self.create_dataset(&pool, name, options).await?;
        }
        self.tools.run("zfs", &["mount", &root]).await?;
        let bootfs = format!("bootfs={root}");
        self.tools.run("zpool", &["set", &bootfs, &pool]).await?;
        for (name, options) in [
            // Both must not go back in time together with the system.
            ("data", ["mountpoint=/var/lib/whiter"].as_slice()),
            ("log", &["mountpoint=/var/log"]),
            // Every disk of a workload becomes a volume in here.
            ("disks", &["mountpoint=none", "canmount=off"]),
        ] {
            self.create_dataset(&pool, name, options).await?;
        }
        Ok(pool)
    }

    async fn create_dataset(&self, pool: &str, name: &str, options: &[&str]) -> anyhow::Result<()> {
        let mut args = vec!["create"];
        for option in options {
            args.extend(["-o", option]);
        }
        let dataset = format!("{pool}/{name}");
        args.push(&dataset);
        self.tools.run("zfs", &args).await.map(|_| ())
    }

    /// Returns the id of the file system.
    async fn create_esp(&self, index: usize, disk: &Disk) -> anyhow::Result<String> {
        let tools = self.tools;
        let partition = hardware::partition(&disk.path, 1);
        let args = ["-F", "32", "-n", "EFI", &partition];
        tools.run("mkfs.vfat", &args).await?;
        let dir = target(&system::esp_directory(index));
        std::fs::create_dir_all(&dir)?;
        let dir = dir.to_str().context("unexpected path")?;
        tools.run("mount", &[&partition, dir]).await?;
        let args = ["--match-tag", "UUID", "--output", "value", &partition];
        let id = tools.run("blkid", &args).await?;
        if id.trim().is_empty() {
            bail!("{partition} has no id");
        }
        Ok(id.trim().to_owned())
    }

    async fn configure(&self, pool: &str, esps: &[String]) -> anyhow::Result<Done> {
        let answers = self.answers;
        let certificate = Certificate::generate(answers)?;
        let or_random = |given: &Option<Zeroizing<String>>| {
            given.clone().unwrap_or_else(system::random_password)
        };
        let admin_password = or_random(&answers.admin_password);
        let vault_passphrase = or_random(&answers.vault_passphrase);
        let setup = Setup {
            answers,
            mac: &self.card.mac,
            esps,
            pool,
            memory_bytes: hardware::memory_bytes(),
            certificate: &certificate,
            admin_password: &admin_password,
            vault_passphrase: &vault_passphrase,
        };
        let root = Path::new(TARGET);
        system::write(root, &setup.files()?)?;
        let zone = format!("/usr/share/zoneinfo/{}", answers.timezone);
        for (link, to) in [
            ("etc/localtime", zone.as_str()),
            ("etc/resolv.conf", "/run/systemd/resolve/stub-resolv.conf"),
        ] {
            replace_with_link(&root.join(link), to)?;
        }

        for (kind, from, to) in [
            ("--rbind", "/dev", "dev"),
            ("--bind", "/proc", "proc"),
            ("--rbind", "/sys", "sys"),
        ] {
            let to = format!("{TARGET}/{to}");
            self.tools.run("mount", &[kind, from, &to]).await?;
            self.tools.run("mount", &["--make-rslave", &to]).await?;
        }
        let password = Zeroizing::new(format!("root:{}\n", answers.root_password.as_str()));
        self.tools
            .run_with(&mut in_target("chpasswd", &[]), Some(password.as_bytes()))
            .await?;
        // Every host needs an id of its own, by which ZFS knows whose pool it is.
        self.in_target("zgenhostid", &["-f"]).await?;
        self.in_target("ssh-keygen", &["-A"]).await?;
        let address = setup.address();
        Ok(Done {
            address,
            admin_password,
            vault_passphrase,
            fingerprint: certificate.fingerprint,
        })
    }

    async fn prepare_start(&self, pool: &str) -> anyhow::Result<()> {
        let tools = self.tools;
        let mut args = vec!["--assume-yes", "purge"];
        args.extend(LIVE_PACKAGES);
        self.in_target("apt-get", &args).await?;
        let mut args = vec!["disable"];
        args.extend(LIVE_SERVICES);
        self.in_target("systemctl", &args).await?;
        for path in LIVE_FILES {
            let path = target(path);
            if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            }
            .with_context(|| format!("failed to remove {}", path.display()))?;
        }
        let mut args = vec!["enable"];
        args.extend(SERVICES);
        self.in_target("systemctl", &args).await?;
        // Finds data that a disk has changed on its own.
        let scrub = format!("zfs-scrub-monthly@{pool}.timer");
        self.in_target("systemctl", &["enable", &scrub]).await?;
        self.in_target("update-initramfs", &["-c", "-k", "all"])
            .await?;

        let esps: Vec<PathBuf> = (0..self.disks.len())
            .map(|index| target(&system::esp_directory(index)))
            .collect();
        let live = std::fs::read_to_string("/proc/cmdline")?;
        whiter_host::install_kernel(
            &esps,
            &format!("{pool}/ROOT/{ENVIRONMENT}"),
            Path::new(TARGET),
            &system::kernel_options(&live),
        )
        .await?;
        let loader = target("usr/lib/systemd/boot/efi/systemd-bootx64.efi");
        for esp in &esps {
            for file in [
                "EFI/systemd/systemd-bootx64.efi",
                // Where firmware looks that has forgotten everything.
                "EFI/BOOT/BOOTX64.EFI",
            ] {
                let file = esp.join(file);
                if let Some(dir) = file.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::copy(&loader, &file)
                    .with_context(|| format!("failed to write {}", file.display()))?;
            }
            std::fs::write(
                esp.join("loader/loader.conf"),
                format!("timeout 3\ndefault whiter-{ENVIRONMENT}.conf\neditor no\n"),
            )?;
        }
        // The last one that is created is started first.
        for (index, disk) in self.disks.iter().enumerate().rev() {
            let label = match index {
                0 => "WhiteR VE".to_owned(),
                _ => format!("WhiteR VE ({})", index + 1),
            };
            let args = [
                "--create",
                "--disk",
                &disk.path,
                "--part",
                "1",
                "--label",
                &label,
                "--loader",
                "\\EFI\\systemd\\systemd-bootx64.efi",
            ];
            // Some firmware does not allow this and finds the other file by itself.
            tools.attempt("efibootmgr", &args).await;
        }
        Ok(())
    }

    async fn in_target(&self, program: &str, args: &[&str]) -> anyhow::Result<String> {
        self.tools
            .run_with(&mut in_target(program, args), None)
            .await
    }

    async fn unmount(&self) -> anyhow::Result<()> {
        for dir in ["dev", "proc", "sys"] {
            let dir = format!("{TARGET}/{dir}");
            let args = ["--recursive", "--lazy", &dir];
            self.tools.run("umount", &args).await?;
        }
        self.tools.run("sync", &[]).await?;
        for index in 0..self.disks.len() {
            let dir = format!("{TARGET}/{}", system::esp_directory(index));
            self.tools.run("umount", &[&dir]).await?;
        }
        Ok(())
    }

    /// Lets go of the disks after something went wrong before, also of what was on them.
    async fn release(&self) {
        if Path::new(TARGET).exists() {
            let args = ["--recursive", "--lazy", TARGET];
            self.tools.attempt("umount", &args).await;
        }
        self.tools.attempt("zpool", &["export", "-a"]).await;
        self.tools.attempt("swapoff", &["--all"]).await;
        self.tools.attempt("vgchange", &["--activate", "n"]).await;
    }
}

fn target(path: &str) -> PathBuf {
    Path::new(TARGET).join(path)
}

fn in_target(program: &str, args: &[&str]) -> Command {
    let mut command = Command::new("chroot");
    command
        .args([TARGET, program])
        .args(args)
        .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin")
        .env("LC_ALL", "C.UTF-8")
        .env("DEBIAN_FRONTEND", "noninteractive");
    command
}

fn replace_with_link(link: &Path, to: &str) -> anyhow::Result<()> {
    match std::fs::remove_file(link) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
        _ => {}
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, link)?;
    #[cfg(not(unix))]
    let _ = to;
    Ok(())
}
