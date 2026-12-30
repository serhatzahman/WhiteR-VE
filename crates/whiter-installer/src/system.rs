//! Settings of the new system, as files below its root.

use std::path::Path;

use anyhow::Context;
use rand::Rng;
use rand::rngs::OsRng;
use rcgen::{CertificateParams, DnType, KeyPair};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::answers::{Answers, KEYBOARDS, Language};

const GIB: u64 = 1024 * 1024 * 1024;
/// Easy to read from a screen: without 0, O, 1, l, and I.
const LETTERS: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";

pub struct File {
    /// Without the slash at the beginning.
    pub path: String,
    pub mode: u32,
    pub content: Zeroizing<String>,
}

fn file(path: &str, content: impl Into<String>) -> File {
    File {
        path: path.to_owned(),
        mode: 0o644,
        content: Zeroizing::new(content.into()),
    }
}

fn secret(path: &str, content: impl Into<String>) -> File {
    File {
        mode: 0o600,
        ..file(path, content)
    }
}

/// Four groups of letters and digits, about 95 bits.
pub fn random_password() -> Zeroizing<String> {
    let mut text = Zeroizing::new(String::new());
    for index in 0..19 {
        if index % 5 == 4 {
            text.push('-');
        } else if let Some(letter) = LETTERS.get(OsRng.gen_range(0..LETTERS.len())) {
            text.push(char::from(*letter));
        }
    }
    text
}

/// Certificate that the apps recognize by its fingerprint.
pub struct Certificate {
    pub pem: String,
    pub key: Zeroizing<String>,
    /// As the apps show it.
    pub fingerprint: String,
}

impl Certificate {
    pub fn generate(answers: &Answers) -> anyhow::Result<Self> {
        let mut names = vec![answers.hostname.clone()];
        if let Some(fixed) = &answers.network.fixed {
            names.extend(fixed.address.split('/').next().map(str::to_owned));
        }
        let mut params = CertificateParams::new(names)?;
        params
            .distinguished_name
            .push(DnType::CommonName, answers.hostname.clone());
        let key = KeyPair::generate()?;
        let certificate = params.self_signed(&key)?;
        Ok(Self {
            pem: certificate.pem(),
            key: Zeroizing::new(key.serialize_pem()),
            fingerprint: hex::encode(Sha256::digest(certificate.der())),
        })
    }
}

/// Everything the files depend on.
pub struct Setup<'a> {
    pub answers: &'a Answers,
    pub mac: &'a str,
    /// Ids of the EFI system partitions, that of the first disk first.
    pub esps: &'a [String],
    pub pool: &'a str,
    pub memory_bytes: u64,
    pub certificate: &'a Certificate,
    pub admin_password: &'a str,
    pub vault_passphrase: &'a str,
}

/// Where the EFI system partition of a disk is mounted. `whiterd` looks for these names.
pub fn esp_directory(index: usize) -> String {
    match index {
        0 => "boot/efi".to_owned(),
        _ => format!("boot/efi-{}", index + 1),
    }
}

impl Setup<'_> {
    pub fn files(&self) -> anyhow::Result<Vec<File>> {
        let answers = self.answers;
        let hostname = &answers.hostname;
        let (_, layout, variant) = KEYBOARDS
            .iter()
            .find(|(name, ..)| *name == answers.keyboard)
            .context("unknown keyboard")?;
        let mut files = vec![
            file("etc/hostname", format!("{hostname}\n")),
            file(
                "etc/hosts",
                format!(
                    "127.0.0.1 localhost\n127.0.1.1 {hostname}\n\n::1 localhost ip6-localhost \
                     ip6-loopback\nff02::1 ip6-allnodes\nff02::2 ip6-allrouters\n"
                ),
            ),
            file("etc/fstab", self.fstab()),
            file(
                "etc/default/locale",
                format!("LANG={}\n", answers.language.locale()),
            ),
            file("etc/default/keyboard", keyboard_file(layout, variant)),
            file("etc/timezone", format!("{}\n", answers.timezone)),
            file(
                "etc/modprobe.d/whiter-zfs.conf",
                format!(
                    "# Memory for caching disks. Workloads need the rest.\n\
                     options zfs zfs_arc_max={}\n",
                    cache_bytes(self.memory_bytes)
                ),
            ),
            file("etc/issue", issue(answers.language)),
            secret("etc/whiter/whiterd.env", self.daemon_options()),
            secret(
                "etc/whiter/vault-passphrase",
                format!("{}\n", self.vault_passphrase),
            ),
            secret(
                "etc/whiter/first-password",
                format!("{}\n", self.admin_password),
            ),
            file("etc/whiter/tls.crt", self.certificate.pem.clone()),
            secret("etc/whiter/tls.key", self.certificate.key.to_string()),
            secret("root/whiter-first-login.txt", self.first_login()),
        ];
        files.extend(self.network_files());
        if answers.ssh_password_login {
            files.push(file(
                "etc/ssh/sshd_config.d/whiter.conf",
                "PermitRootLogin yes\n",
            ));
        }
        if !answers.ssh_keys.is_empty() {
            let keys = answers.ssh_keys.join("\n");
            files.push(secret("root/.ssh/authorized_keys", format!("{keys}\n")));
        }
        if let Some(key) = &answers.tailscale_auth_key {
            files.push(secret(
                "etc/whiter/tailscale-auth-key",
                format!("{}\n", key.as_str()),
            ));
        }
        Ok(files)
    }

    fn fstab(&self) -> String {
        let mut text = "# The other file systems belong to ZFS.\n".to_owned();
        for (index, id) in self.esps.iter().enumerate() {
            // The host also starts when one of its disks is missing.
            text.push_str(&format!(
                "UUID={id} /{} vfat umask=0077,nofail,x-systemd.device-timeout=10s 0 1\n",
                esp_directory(index)
            ));
        }
        text
    }

    fn daemon_options(&self) -> String {
        let mut text = format!(
            "# `whiterd --help` lists all options. They apply after `systemctl restart whiterd`.\n\
             WHITER_BIND=0.0.0.0:8443\n\
             WHITER_TLS_CERT=/etc/whiter/tls.crt\n\
             WHITER_TLS_KEY=/etc/whiter/tls.key\n\
             WHITER_VAULT_PASSPHRASE_FILE=/etc/whiter/vault-passphrase\n\
             WHITER_ADMIN_PASSWORD_FILE=/etc/whiter/first-password\n\
             WHITER_CLUSTER_NAME={}\n\
             WHITER_STORAGE_POOLS=local=zfs:{}/disks\n\
             WHITER_BRIDGES=vmbr0\n",
            self.answers.hostname, self.pool
        );
        if self.answers.web_on_lan {
            text.push_str(
                "# The web interface also answers without Tailscale or WireGuard. `whiterctl web \
                 access` changes this.\nWHITER_WEB_ACCESS=lan\n",
            );
        }
        if self.answers.only_administrator {
            text.push_str(
                "# The only administrator approves dangerous requests alone. Remove this as soon \
                 as there are two.\nWHITER_ALLOW_SELF_APPROVE_BREAKGLASS=true\n",
            );
        }
        text
    }

    /// The network card is part of a bridge, so that workloads can be in the same network.
    fn network_files(&self) -> Vec<File> {
        let mac = self.mac;
        let mut address = String::new();
        match &self.answers.network.fixed {
            None => address.push_str("DHCP=yes\n"),
            Some(fixed) => {
                address.push_str(&format!("Address={}\n", fixed.address));
                if let Some(gateway) = fixed.gateway {
                    address.push_str(&format!("Gateway={gateway}\n"));
                }
                for server in &fixed.dns {
                    address.push_str(&format!("DNS={server}\n"));
                }
            }
        }
        vec![
            file(
                "etc/systemd/network/10-vmbr0.netdev",
                format!(
                    "[NetDev]\nName=vmbr0\nKind=bridge\nMACAddress={mac}\n\n\
                     [Bridge]\nSTP=no\nVLANFiltering=yes\nDefaultPVID=1\n"
                ),
            ),
            file(
                "etc/systemd/network/20-uplink.network",
                format!(
                    "[Match]\nMACAddress={mac}\nType=ether\nKind=!*\n\n\
                     [Network]\nBridge=vmbr0\n\n\
                     # Workloads can use every VLAN that the switch sends here.\n\
                     [BridgeVLAN]\nVLAN=1\nPVID=1\nEgressUntagged=1\n\n\
                     [BridgeVLAN]\nVLAN=2-4094\n"
                ),
            ),
            file(
                "etc/systemd/network/30-vmbr0.network",
                format!("[Match]\nName=vmbr0\n\n[Network]\n{address}"),
            ),
        ]
    }

    /// Only root can read it. The password is worthless after the first login.
    fn first_login(&self) -> String {
        let (en, tr) = (
            [
                "Address",
                "User",
                "First password",
                "Fingerprint of the certificate (SHA-256)",
                "Passphrase of the vault",
                "Keep the passphrase of the vault outside of this host as well. Other hosts need \
                 it to join, and nobody can read the stored secrets without it.",
            ],
            [
                "Adres",
                "Kullanıcı",
                "İlk parola",
                "Sertifikanın parmak izi (SHA-256)",
                "Kasa parolası",
                "Kasa parolasını bu sunucunun dışında da saklayın. Kümeye katılacak sunucular onu \
                 ister ve o olmadan kayıtlı gizli bilgiler okunamaz.",
            ],
        );
        let [address, user, password, fingerprint, vault, note] =
            self.answers.language.pick(en, tr);
        format!(
            "WhiteR VE\n\n{address}: {}\n{user}: admin\n{password}: {}\n{fingerprint}:\n{}\n\
             {vault}: {}\n\n{note}\n",
            self.address(),
            self.admin_password,
            self.certificate.fingerprint,
            self.vault_passphrase
        )
    }

    /// Where the apps find the host. With DHCP it is known only after the next start.
    pub fn address(&self) -> String {
        let host = match &self.answers.network.fixed {
            Some(fixed) => {
                let address = fixed.address.split('/').next().unwrap_or_default();
                if address.contains(':') {
                    format!("[{address}]")
                } else {
                    address.to_owned()
                }
            }
            None => self.answers.hostname.clone(),
        };
        format!("https://{host}:8443")
    }
}

pub fn keyboard_file(layout: &str, variant: &str) -> String {
    format!(
        "XKBMODEL=\"pc105\"\nXKBLAYOUT=\"{layout}\"\nXKBVARIANT=\"{variant}\"\nXKBOPTIONS=\"\"\n\
         BACKSPACE=\"guess\"\n"
    )
}

/// A tenth of the memory, but between 1 and 16 GiB.
fn cache_bytes(memory: u64) -> u64 {
    (memory / 10).clamp(GIB, 16 * GIB)
}

/// Shown above the login on the screen of the host. The program for it fills in the address.
/// People try the account of the apps at the login below it, which is the one of Linux.
fn issue(language: Language) -> String {
    let [connect, user, login, repair] = language.pick(
        [
            "Manage this host with the WhiteR VE app for Windows, Linux, or Android:",
            "User name: admin",
            "The first password is in /root/whiter-first-login.txt",
            "The login below is only for repairs: user name root, with the password of root\n\
             from the installation. The account admin does not work here.",
        ],
        [
            "Bu sunucuyu Windows, Linux veya Android için WhiteR VE uygulamasıyla yönetin:",
            "Kullanıcı adı: admin",
            "İlk parola: /root/whiter-first-login.txt",
            "Aşağıdaki giriş yalnızca onarım içindir: kullanıcı adı root, parolası kurulumda\n\
             belirlediğiniz root parolası. admin hesabı burada çalışmaz.",
        ],
    );
    format!(
        "\nWhiteR VE  \\n\n\n{connect}\nhttps://\\4{{vmbr0}}:8443\n{user}\n{login}\n\n{repair}\n\n"
    )
}

/// Options for the kernel. Serial consoles are used if the installation was started with them.
pub fn kernel_options(live: &str) -> String {
    let consoles = live
        .split_ascii_whitespace()
        .filter(|option| option.starts_with("console="));
    let mut options = vec!["quiet"];
    options.extend(consoles);
    options.join(" ")
}

pub fn write(root: &Path, files: &[File]) -> anyhow::Result<()> {
    for file in files {
        let path = root.join(&file.path);
        let failed = || format!("failed to write {}", path.display());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(failed)?;
            #[cfg(unix)]
            if parent.ends_with(".ssh") {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                    .with_context(failed)?;
            }
        }
        // What was there may be a link to somewhere else.
        match std::fs::remove_file(&path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                return Err(err).with_context(failed);
            }
            _ => {}
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(file.mode);
        }
        #[cfg(not(unix))]
        let _ = file.mode;
        let mut handle = options.open(&path).with_context(failed)?;
        std::io::Write::write_all(&mut handle, file.content.as_bytes()).with_context(failed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::answers::tests::EXAMPLE;

    fn all_files(answers: &Answers) -> anyhow::Result<Vec<File>> {
        let setup = Setup {
            answers,
            mac: "02:00:00:00:00:01",
            esps: &["AAAA-BBBB".to_owned(), "CCCC-DDDD".to_owned()],
            pool: "rpool",
            memory_bytes: 64 * GIB,
            certificate: &Certificate::generate(answers)?,
            admin_password: "first",
            vault_passphrase: "vault",
        };
        setup.files()
    }

    fn content<'a>(files: &'a [File], path: &str) -> &'a str {
        let file = files.iter().find(|file| file.path == path);
        file.map(|file| file.content.as_str()).unwrap_or_default()
    }

    #[test]
    fn answers_become_files() -> anyhow::Result<()> {
        let mut answers = Answers::parse(EXAMPLE)?;
        let files = all_files(&answers)?;
        let network = content(&files, "etc/systemd/network/30-vmbr0.network");
        assert_eq!(
            network,
            "[Match]\nName=vmbr0\n\n[Network]\nAddress=10.0.0.5/24\nGateway=10.0.0.1\n\
             DNS=10.0.0.1\nDNS=9.9.9.9\n"
        );
        assert!(content(&files, "etc/fstab").contains("UUID=CCCC-DDDD /boot/efi-2 vfat"));
        assert!(content(&files, "etc/default/keyboard").contains("XKBVARIANT=\"f\""));
        let options = content(&files, "etc/whiter/whiterd.env");
        assert!(options.contains("WHITER_STORAGE_POOLS=local=zfs:rpool/disks\n"));
        assert!(options.contains("SELF_APPROVE_BREAKGLASS=true"));
        let login = content(&files, "root/whiter-first-login.txt");
        assert!(login.contains("Adres: https://10.0.0.5:8443\nKullanıcı: admin\n"));
        for file in &files {
            let has_secret = ["password", "passphrase", "key", "login.txt", "env", "keys"]
                .iter()
                .any(|end| file.path.ends_with(end));
            assert_eq!(file.mode == 0o600, has_secret, "{}", file.path);
        }

        answers.network.fixed = None;
        answers.only_administrator = false;
        let files = all_files(&answers)?;
        assert!(content(&files, "etc/systemd/network/30-vmbr0.network").contains("DHCP=yes"));
        assert!(!content(&files, "etc/whiter/whiterd.env").contains("SELF_APPROVE"));
        Ok(())
    }

    #[test]
    fn small_values() {
        assert_eq!(cache_bytes(4 * GIB), GIB);
        assert_eq!(cache_bytes(1024 * GIB), 16 * GIB);
        assert_eq!(
            kernel_options("boot=live console=tty0 quiet console=ttyS0,115200"),
            "quiet console=tty0 console=ttyS0,115200"
        );
        let password = random_password();
        assert_eq!(password.len(), 19);
        assert_eq!(password.split('-').count(), 4);
        assert_ne!(password, random_password());
    }

    #[test]
    fn files_replace_what_was_there() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("a"), "old")?;
        write(dir.path(), &[secret("a", "new"), file("b/.ssh/c", "x")])?;
        assert_eq!(std::fs::read_to_string(dir.path().join("a"))?, "new");
        assert_eq!(std::fs::read_to_string(dir.path().join("b/.ssh/c"))?, "x");
        Ok(())
    }
}
