//! What has to be known before the installation starts. It comes from the questions on the screen
//! or, for many hosts, from a file.

use std::fmt;
use std::net::IpAddr;
use std::path::Path;

use serde::Deserialize;
use zeroize::Zeroizing;

const MIN_PASSWORD_CHARS: usize = 8;
const MAX_LINE: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    En,
    Tr,
}

impl Language {
    pub fn pick<T>(self, en: T, tr: T) -> T {
        match self {
            Self::En => en,
            Self::Tr => tr,
        }
    }

    pub fn locale(self) -> &'static str {
        self.pick("en_US.UTF-8", "tr_TR.UTF-8")
    }
}

/// Something that is wrong with an answer, in both languages.
#[derive(Debug, PartialEq, Eq)]
pub struct Problem {
    pub en: &'static str,
    pub tr: &'static str,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.en)
    }
}

impl std::error::Error for Problem {}

type Checked = Result<(), Problem>;

fn check(is_good: bool, en: &'static str, tr: &'static str) -> Checked {
    if is_good {
        Ok(())
    } else {
        Err(Problem { en, tr })
    }
}

/// Layouts of the keyboard: name, `XKBLAYOUT`, and `XKBVARIANT`.
pub const KEYBOARDS: [(&str, &str, &str); 9] = [
    ("us", "us", ""),
    ("trq", "tr", ""),
    ("trf", "tr", "f"),
    ("gb", "gb", ""),
    ("de", "de", "nodeadkeys"),
    ("fr", "fr", ""),
    ("es", "es", ""),
    ("it", "it", ""),
    ("pt", "pt", ""),
];

/// How the system disks work together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    /// One disk, without protection against its failure.
    #[default]
    Single,
    /// All disks contain the same.
    Mirror,
    /// Pairs of disks.
    Raid10,
    /// One disk may fail.
    Raidz1,
    /// Two disks may fail.
    Raidz2,
}

impl Layout {
    pub const ALL: [Self; 5] = [
        Self::Single,
        Self::Mirror,
        Self::Raid10,
        Self::Raidz1,
        Self::Raidz2,
    ];

    pub fn fits(self, disks: usize) -> bool {
        match self {
            Self::Single => disks == 1,
            Self::Mirror => disks >= 2,
            Self::Raid10 => disks >= 4 && disks.is_multiple_of(2),
            Self::Raidz1 => disks >= 3,
            Self::Raidz2 => disks >= 4,
        }
    }

    /// Arguments of `zpool create` for these partitions.
    pub fn devices(self, partitions: &[String]) -> Vec<String> {
        let group = |kind: &str, members: &[String]| {
            let mut group = vec![kind.to_owned()];
            group.extend_from_slice(members);
            group
        };
        match self {
            Self::Single => partitions.to_vec(),
            Self::Mirror => group("mirror", partitions),
            Self::Raid10 => partitions
                .chunks(2)
                .flat_map(|pair| group("mirror", pair))
                .collect(),
            Self::Raidz1 => group("raidz1", partitions),
            Self::Raidz2 => group("raidz2", partitions),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disks {
    /// Paths such as `/dev/sda` or, better, below `/dev/disk/by-id`. Everything on them is lost.
    pub devices: Vec<String>,
    #[serde(default)]
    pub layout: Layout,
}

/// A fixed address such as `10.0.0.5/24`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixedAddress {
    pub address: String,
    pub gateway: Option<IpAddr>,
    #[serde(default)]
    pub dns: Vec<IpAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    /// Name or hardware address of the network card. The first one with a cable if left out.
    pub interface: Option<String>,
    /// DHCP is used without one.
    pub fixed: Option<FixedAddress>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Finish {
    #[default]
    Reboot,
    PowerOff,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answers {
    #[serde(default)]
    pub language: Language,
    #[serde(default = "default_keyboard")]
    pub keyboard: String,
    #[serde(default = "default_timezone")]
    pub timezone: String,
    pub hostname: String,
    pub root_password: Zeroizing<String>,
    /// First password of `admin`, which has to be changed at the first login. Random if left out.
    pub admin_password: Option<Zeroizing<String>>,
    /// Whether one administrator may approve their own dangerous requests.
    #[serde(default)]
    pub only_administrator: bool,
    #[serde(default)]
    pub ssh_keys: Vec<String>,
    #[serde(default)]
    pub ssh_password_login: bool,
    /// Whether the web interface also answers in the network that the host is in. Otherwise it
    /// needs Tailscale or WireGuard.
    #[serde(default)]
    pub web_on_lan: bool,
    /// All hosts of a cluster need the same. Random if left out.
    pub vault_passphrase: Option<Zeroizing<String>>,
    pub tailscale_auth_key: Option<Zeroizing<String>>,
    pub disks: Disks,
    #[serde(default)]
    pub network: Network,
    #[serde(default)]
    pub finish: Finish,
}

fn default_keyboard() -> String {
    "us".to_owned()
}

fn default_timezone() -> String {
    "Etc/UTC".to_owned()
}

pub fn check_hostname(name: &str) -> Checked {
    let is_edge = |b: Option<u8>| b.is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    check(
        name.len() <= 63
            && is_edge(name.bytes().next())
            && is_edge(name.bytes().last())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && name != "localhost",
        "The name has 1 to 63 lowercase letters, digits, and hyphens in between.",
        "Ad 1-63 küçük harf, rakam ve aralarında tire içerebilir. Türkçe harf kullanmayın.",
    )
}

/// `zones` is `/usr/share/zoneinfo`.
pub fn check_timezone(zone: &str, zones: &Path) -> Checked {
    let is_part = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'))
    };
    check(
        zone.split('/').all(is_part) && zones.join(zone).is_file(),
        "This time zone does not exist. An example is Europe/Istanbul.",
        "Böyle bir saat dilimi yok. Örnek: Europe/Istanbul",
    )
}

pub fn check_password(password: &str) -> Checked {
    check(
        password.chars().count() >= MIN_PASSWORD_CHARS
            && password.len() <= MAX_LINE
            && !password.chars().any(char::is_control),
        "The password needs at least 8 characters.",
        "Parola en az 8 karakter olmalı.",
    )
}

pub fn check_address(text: &str) -> Checked {
    let is_good = text.split_once('/').is_some_and(|(address, prefix)| {
        let longest = match address.parse::<IpAddr>() {
            Ok(address) if address.is_unspecified() || address.is_loopback() => return false,
            Ok(IpAddr::V4(_)) => 32,
            Ok(IpAddr::V6(_)) => 128,
            Err(_) => return false,
        };
        prefix
            .parse()
            .is_ok_and(|prefix| (1..=longest).contains(&prefix))
    });
    check(
        is_good,
        "Enter the address with the length of its network, such as 192.168.1.10/24.",
        "Adresi ağ uzunluğuyla yazın. Örnek: 192.168.1.10/24",
    )
}

pub fn check_vault_passphrase(text: &str) -> Checked {
    check(
        text.chars().count() >= 12 && text.len() <= MAX_LINE && !text.chars().any(char::is_control),
        "The passphrase needs at least 12 characters.",
        "Kasa parolası en az 12 karakter olmalı.",
    )
}

pub fn check_auth_key(key: &str) -> Checked {
    let is_allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    check(
        (8..=MAX_LINE).contains(&key.len()) && key.bytes().all(is_allowed),
        "This is not an auth key of Tailscale. It starts with tskey-auth-.",
        "Bu bir Tailscale anahtarı değil. Anahtar tskey-auth- ile başlar.",
    )
}

fn check_ssh_key(key: &str) -> Checked {
    let mut parts = key.split(' ');
    let kind = parts.next().unwrap_or_default();
    let is_known = ["ssh-", "ecdsa-", "sk-"]
        .iter()
        .any(|prefix| kind.starts_with(prefix));
    check(
        is_known && parts.next().is_some_and(|key| key.len() > 30) && !key.contains(['\n', '\r']),
        "One of the SSH keys is not a public key.",
        "SSH anahtarlarından biri açık anahtar değil.",
    )
}

impl Answers {
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        Ok(toml::from_str(text)?)
    }

    /// What does not depend on the hardware.
    pub fn validate(&self, zones: &Path) -> Checked {
        check(
            KEYBOARDS.iter().any(|(name, ..)| *name == self.keyboard),
            "This keyboard layout is not known.",
            "Bu klavye düzeni bilinmiyor.",
        )?;
        check_timezone(&self.timezone, zones)?;
        check_hostname(&self.hostname)?;
        check_password(&self.root_password)?;
        if let Some(password) = &self.admin_password {
            check_password(password)?;
        }
        if let Some(passphrase) = &self.vault_passphrase {
            check_vault_passphrase(passphrase)?;
        }
        if let Some(key) = &self.tailscale_auth_key {
            check_auth_key(key)?;
        }
        for key in &self.ssh_keys {
            check_ssh_key(key)?;
        }
        if let Some(fixed) = &self.network.fixed {
            check_address(&fixed.address)?;
        }
        check(
            self.disks.layout.fits(self.disks.devices.len()),
            "The layout does not fit the number of disks.",
            "Seçilen düzen disk sayısına uymuyor.",
        )
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const EXAMPLE: &str = r#"
        language = "tr"
        keyboard = "trf"
        timezone = "Europe/Istanbul"
        hostname = "pve-01"
        root_password = "correct horse"
        only_administrator = true
        ssh_keys = ["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleExampleExample me"]
        [disks]
        devices = ["/dev/sda", "/dev/sdb"]
        layout = "mirror"
        [network.fixed]
        address = "10.0.0.5/24"
        gateway = "10.0.0.1"
        dns = ["10.0.0.1", "9.9.9.9"]
    "#;

    #[test]
    fn a_file_is_read_and_checked() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("Europe"))?;
        std::fs::write(dir.path().join("Europe/Istanbul"), "")?;
        let good = Answers::parse(EXAMPLE)?;
        good.validate(dir.path())?;
        assert_eq!(good.finish, Finish::Reboot);

        let is_bad = |change: fn(&mut Answers)| {
            let mut answers = good.clone();
            change(&mut answers);
            answers.validate(dir.path()).is_err()
        };
        assert!(is_bad(|answers| answers.keyboard = "xx".to_owned()));
        assert!(is_bad(|answers| answers.timezone = "../Europe".to_owned()));
        assert!(is_bad(|answers| answers.disks.layout = Layout::Raidz1));
        assert!(is_bad(
            |answers| answers.ssh_keys = vec!["-----BEGIN".to_owned()]
        ));
        assert!(is_bad(|answers| {
            answers.root_password = "a\nroot2:x".to_owned().into();
        }));
        assert!(Answers::parse(&EXAMPLE.replace("hostname", "hostnme")).is_err());
        Ok(())
    }

    #[test]
    fn single_answers_are_checked() {
        for name in ["pve-01", "a", "7"] {
            assert_eq!(check_hostname(name), Ok(()), "{name}");
        }
        for name in ["", "-a", "a-", "A", "a.b", "a b", "localhost", "ı"] {
            assert!(check_hostname(name).is_err(), "{name}");
        }
        for address in ["10.0.0.5/24", "fd00::5/64"] {
            assert_eq!(check_address(address), Ok(()), "{address}");
        }
        for address in [
            "10.0.0.5",
            "10.0.0.5/33",
            "10.0.0/24",
            "0.0.0.0/0",
            "::1/128",
        ] {
            assert!(check_address(address).is_err(), "{address}");
        }
        assert!(check_auth_key("tskey-auth-abc123CNTRL-xyz").is_ok());
        assert!(check_auth_key("tskey auth").is_err());
    }

    #[test]
    fn disks_are_combined() {
        let disks: Vec<_> = ["a", "b", "c", "d"].map(str::to_owned).to_vec();
        let text = |layout: Layout| layout.devices(&disks).join(" ");
        assert_eq!(text(Layout::Mirror), "mirror a b c d");
        assert_eq!(text(Layout::Raid10), "mirror a b mirror c d");
        assert_eq!(text(Layout::Raidz2), "raidz2 a b c d");
        let fitting = |disks| Layout::ALL.map(|layout| layout.fits(disks));
        assert_eq!(fitting(1), [true, false, false, false, false]);
        assert_eq!(fitting(3), [false, true, false, true, false]);
        assert_eq!(fitting(4), [false, true, true, true, true]);
        assert_eq!(fitting(5), [false, true, false, true, true]);
    }
}
