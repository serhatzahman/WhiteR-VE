//! Installs WhiteR VE from its ISO.
//!
//! It asks what it has to know on the screen. If a drive with the label `WHITERSETUP` contains
//! `answers.toml`, it asks nothing and starts after a few seconds.

mod answers;
mod dialog;
mod hardware;
mod install;
mod questions;
mod system;
mod tools;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use clap::Parser;

use crate::answers::{Answers, Finish};
use crate::dialog::{Dialog, Progress};
use crate::hardware::NetworkCard;
use crate::install::{Done, Installation};
use crate::questions::Questions;
use crate::tools::Tools;

const ANSWERS_DEVICE: &str = "/dev/disk/by-label/WHITERSETUP";
const ANSWERS_DIR: &str = "/run/whiter-setup";
const LOG: &str = "/run/whiter-installer.log";
const COUNTDOWN: u64 = 15;
/// Set for the program that runs with mounts of its own.
const OWN_MOUNTS: &str = "WHITER_INSTALLER_OWN_MOUNTS";

/// Installs WhiteR VE on this computer. Everything on the chosen disks is lost.
#[derive(Parser)]
#[command(name = "whiter-installer", version)]
struct Args {
    /// Read the answers from this file instead of asking.
    #[arg(long)]
    answers: Option<PathBuf>,
    /// Only check the file with the answers.
    #[arg(long, requires = "answers")]
    check: bool,
    /// Compressed system to install.
    #[arg(long, default_value = "/run/live/medium/live/filesystem.squashfs")]
    image: PathBuf,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if !args.check {
        use_own_mounts()?;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to initialize Tokio runtime")?;
    runtime.block_on(run(args))
}

/// Starts this program again where other services do not see what it mounts. They would otherwise
/// keep copies of these mounts, and the new pool could not be exported.
#[cfg(target_os = "linux")]
fn use_own_mounts() -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;

    if std::env::var_os(OWN_MOUNTS).is_some() {
        return Ok(());
    }
    let program = std::env::current_exe().context("failed to find this program")?;
    let error = std::process::Command::new("unshare")
        .args(["--mount", "--propagation", "slave"])
        .arg(program)
        .args(std::env::args_os().skip(1))
        .env(OWN_MOUNTS, "1")
        .exec();
    Err(error).context("failed to run unshare")
}

#[cfg(not(target_os = "linux"))]
fn use_own_mounts() -> anyhow::Result<()> {
    bail!("this needs Linux ({OWN_MOUNTS})")
}

async fn run(args: Args) -> anyhow::Result<()> {
    let tools = Tools::new(Path::new(LOG));
    let file = match args.answers {
        Some(file) => Some(file),
        None => find_answers(&tools).await,
    };
    if let Some(file) = file {
        let answers = read_answers(&file)?;
        if args.check {
            println!("{} is complete.", file.display());
            return Ok(());
        }
        return unattended(&tools, answers, &args.image).await;
    }
    loop {
        if let Err(err) = attended(&tools, &args.image).await {
            tools.note(&format!("{err:#}"));
            let dialog = Dialog {
                language: answers::Language::En,
            };
            let text = format!(
                "The installation failed. / Kurulum başarısız oldu.\n\n{err:#}\n\n{LOG}\n\
                 Alt+F2: shell / kabuk"
            );
            dialog.message("WhiteR VE", &text).await?;
        }
    }
}

/// Another way to install many hosts. The drive was made for this and nothing else.
async fn find_answers(tools: &Tools) -> Option<PathBuf> {
    tools.attempt("udevadm", &["settle"]).await;
    if !Path::new(ANSWERS_DEVICE).exists() {
        return None;
    }
    std::fs::create_dir_all(ANSWERS_DIR).ok()?;
    let args = ["-o", "ro", ANSWERS_DEVICE, ANSWERS_DIR];
    tools.attempt("mount", &args).await;
    let file = Path::new(ANSWERS_DIR).join("answers.toml");
    file.exists().then_some(file)
}

fn read_answers(file: &Path) -> anyhow::Result<Answers> {
    let failed = || format!("{} cannot be used", file.display());
    let text = std::fs::read_to_string(file).with_context(failed)?;
    let answers = Answers::parse(&text).with_context(failed)?;
    answers
        .validate(Path::new("/usr/share/zoneinfo"))
        .with_context(failed)?;
    Ok(answers)
}

/// What no answer can change.
fn check_firmware() -> Result<(), answers::Problem> {
    if !hardware::has_uefi() {
        return Err(answers::Problem {
            en: "This computer was started in the old BIOS mode. Choose UEFI in the settings of \
                 the firmware and start from the installation medium again.",
            tr: "Bilgisayar eski BIOS kipinde açılmış. BIOS ayarlarından UEFI kipini seçip kurulum \
                 ortamını yeniden başlatın.",
        });
    }
    if hardware::has_secure_boot() {
        return Err(answers::Problem {
            en: "Secure Boot is on. Turn it off in the settings of the firmware, because it would \
                 not let the system use ZFS, and start from the installation medium again.",
            tr: "Secure Boot açık. ZFS bu ayar açıkken çalışmaz. BIOS ayarlarından Secure Boot'u \
                 kapatıp kurulum ortamını yeniden başlatın.",
        });
    }
    Ok(())
}

fn find_card(wanted: Option<&str>) -> anyhow::Result<NetworkCard> {
    let mut cards = hardware::network_cards(Path::new("/sys/class/net")).into_iter();
    let card = match wanted {
        None => cards.next(),
        Some(wanted) => {
            cards.find(|card| card.name == wanted || card.mac.eq_ignore_ascii_case(wanted))
        }
    };
    card.context("the network card does not exist")
}

async fn install(
    tools: &Tools,
    answers: &Answers,
    image: &Path,
    progress: &mut Progress,
) -> anyhow::Result<Done> {
    if !image.exists() {
        bail!("{} does not exist", image.display());
    }
    let known = hardware::disks(tools).await?;
    let disks = hardware::select(&known, &answers.disks.devices)?;
    let card = find_card(answers.network.interface.as_deref())?;
    let installation = Installation {
        tools,
        answers,
        disks: &disks,
        card: &card,
        image,
    };
    installation.run(progress).await
}

async fn unattended(tools: &Tools, answers: Answers, image: &Path) -> anyhow::Result<()> {
    check_firmware()?;
    hardware::switch_on_network_cards(tools).await;
    println!(
        "WhiteR VE will be installed on {}. Everything there is erased.",
        answers.disks.devices.join(", ")
    );
    for left in (1..=COUNTDOWN).rev() {
        print!("\rSwitch the computer off within {left} seconds to stop this. ");
        std::io::stdout().flush()?;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    println!();
    let mut progress = Progress::lines();
    let done = install(tools, &answers, image, &mut progress).await?;
    println!("{}  SHA-256 {}", done.address, done.fingerprint);
    println!("The first login is in /root/whiter-first-login.txt of the new system.");
    finish(tools, answers.finish).await
}

async fn attended(tools: &Tools, image: &Path) -> anyhow::Result<()> {
    if let Err(problem) = check_firmware() {
        let dialog = Dialog {
            language: answers::Language::En,
        };
        let text = format!("{}\n\n{}", problem.en, problem.tr);
        dialog.message("WhiteR VE", &text).await?;
        return finish(tools, Finish::Reboot).await;
    }
    hardware::switch_on_network_cards(tools).await;
    let Some((dialog, answers)) = Questions::new(tools).ask().await? else {
        return Ok(());
    };
    let language = dialog.language;
    let title = language.pick("Installing WhiteR VE", "WhiteR VE kuruluyor");
    let mut progress = dialog.progress(title)?;
    let done = install(tools, &answers, image, &mut progress).await;
    progress.close().await;
    let done = done?;
    let text = language.pick(
        [
            "WhiteR VE is installed. Write this down or take a picture:",
            "Address",
            "User",
            "First password",
            "Passphrase of the vault",
            "Fingerprint of the certificate",
            "Root also finds all of this in /root/whiter-first-login.txt. Remove the installation \
             medium. The host restarts after this message.",
        ],
        [
            "WhiteR VE kuruldu. Bunları not alın veya fotoğrafını çekin:",
            "Adres",
            "Kullanıcı",
            "İlk parola",
            "Kasa parolası",
            "Sertifikanın parmak izi",
            "root bunların hepsini /root/whiter-first-login.txt dosyasında da bulur. Kurulum \
             ortamını çıkarın. Bu iletiden sonra sunucu yeniden başlar.",
        ],
    );
    let [intro, address, user, password, vault, fingerprint, note] = text;
    let text = format!(
        "{intro}\n\n{address}: {}\n{user}: admin\n{password}: {}\n{vault}: {}\n{fingerprint}:\n{}\n\n\
         {note}",
        done.address,
        done.admin_password.as_str(),
        done.vault_passphrase.as_str(),
        done.fingerprint
    );
    dialog
        .message(language.pick("Done", "Tamamlandı"), &text)
        .await?;
    finish(tools, answers.finish).await
}

async fn finish(tools: &Tools, finish: Finish) -> anyhow::Result<()> {
    let action = match finish {
        Finish::Reboot => "reboot",
        Finish::PowerOff => "poweroff",
    };
    tools.run("systemctl", &[action]).await?;
    // Systemd ends this program.
    std::future::pending().await
}
