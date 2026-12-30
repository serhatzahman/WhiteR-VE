//! The questions of an installation at the screen of the host.

use std::net::IpAddr;
use std::path::Path;

use anyhow::Context;
use zeroize::Zeroizing;

use crate::answers::{
    self, Answers, Disks, Finish, FixedAddress, KEYBOARDS, Language, Layout, Network, Problem,
};
use crate::dialog::{Dialog, Reply};
use crate::hardware::{self, Disk, NetworkCard};
use crate::system::keyboard_file;
use crate::tools::Tools;

const ZONES: &str = "/usr/share/zoneinfo";

/// Whether to go on or to ask the question before again.
enum Step {
    Next,
    Back,
}

/// Leaves the question if somebody went back.
macro_rules! given {
    ($reply:expr) => {
        match $reply {
            Reply::Given(value) => value,
            Reply::Back => return Ok(Step::Back),
        }
    };
}

pub struct Questions<'a> {
    dialog: Dialog,
    tools: &'a Tools,
    answers: Answers,
    /// Until then the answer about the web interface follows the one about Tailscale.
    web_was_asked: bool,
}

impl<'a> Questions<'a> {
    pub fn new(tools: &'a Tools) -> Self {
        Self {
            dialog: Dialog {
                language: Language::En,
            },
            tools,
            web_was_asked: false,
            answers: Answers {
                language: Language::En,
                keyboard: "us".to_owned(),
                timezone: "Etc/UTC".to_owned(),
                hostname: "whiter-01".to_owned(),
                root_password: Zeroizing::default(),
                admin_password: None,
                only_administrator: false,
                ssh_keys: Vec::new(),
                ssh_password_login: false,
                web_on_lan: false,
                vault_passphrase: None,
                tailscale_auth_key: None,
                disks: Disks::default(),
                network: Network::default(),
                finish: Finish::Reboot,
            },
        }
    }

    fn say(&self, en: &'static str, tr: &'static str) -> &'static str {
        self.dialog.language.pick(en, tr)
    }

    async fn complain(&self, problem: &Problem) -> anyhow::Result<()> {
        let title = self.say("Please check", "Lütfen kontrol edin");
        let text = self.say(problem.en, problem.tr);
        self.dialog.message(title, text).await
    }

    /// Asks everything. Returns nothing if somebody left at the first question.
    pub async fn ask(mut self) -> anyhow::Result<Option<(Dialog, Answers)>> {
        let mut number = 0;
        loop {
            let step = match number {
                0 => self.language().await?,
                1 => self.keyboard().await?,
                2 => self.timezone().await?,
                3 => self.disks().await?,
                4 => self.layout().await?,
                5 => self.hostname().await?,
                6 => self.network().await?,
                7 => self.password().await?,
                8 => self.administrators().await?,
                9 => self.vault().await?,
                10 => self.tailscale().await?,
                11 => self.web().await?,
                12 => self.confirm().await?,
                _ => return Ok(Some((self.dialog, self.answers))),
            };
            number = match step {
                Step::Next => number + 1,
                Step::Back if number == 0 => return Ok(None),
                // With one disk there was nothing to choose.
                Step::Back if number == 5 && self.answers.disks.devices.len() == 1 => 3,
                Step::Back => number - 1,
            };
        }
    }

    async fn language(&mut self) -> anyhow::Result<Step> {
        let choices = [("en", "English"), ("tr", "Türkçe")].map(owned);
        let current = self.dialog.language.pick("en", "tr");
        let reply = self
            .dialog
            .choose("WhiteR VE", "Language / Dil", &choices, current)
            .await?;
        let language = match given!(reply).as_str() {
            "tr" => Language::Tr,
            _ => Language::En,
        };
        if language != self.dialog.language || self.answers.language != language {
            // What most people with this language use.
            self.answers.keyboard = language.pick("us", "trq").to_owned();
            self.answers.timezone = language.pick("Etc/UTC", "Europe/Istanbul").to_owned();
        }
        self.dialog.language = language;
        self.answers.language = language;
        if !hardware::can_virtualize() {
            let title = self.say(
                "Virtual machines are switched off",
                "Sanal makineler kapalı",
            );
            let text = self.say(
                "This computer cannot run virtual machines now: hardware virtualization (Intel \
                 VT-x or AMD-V) is switched off in its firmware, or its processor has none.\n\n\
                 You can go on. Containers and applications work without it. For virtual \
                 machines, switch it on in the BIOS setup, often under Advanced, CPU \
                 Configuration, as Intel Virtualization Technology or SVM Mode. That can also be \
                 done after the installation.",
                "Bu bilgisayar şu anda sanal makine çalıştıramıyor: donanım sanallaştırması \
                 (Intel VT-x veya AMD-V) BIOS'ta kapalı ya da işlemcide yok.\n\n\
                 Devam edebilirsiniz. Konteynerler ve uygulamalar onsuz da çalışır. Sanal \
                 makineler için BIOS ayarlarından açın; çoğunlukla Advanced, CPU Configuration \
                 altında Intel Virtualization Technology veya SVM Mode adıyla bulunur. Bu, \
                 kurulumdan sonra da yapılabilir.",
            );
            self.dialog.message(title, text).await?;
        }
        Ok(Step::Next)
    }

    async fn keyboard(&mut self) -> anyhow::Result<Step> {
        let names = self.dialog.language.pick(
            [
                "English (US)",
                "Turkish Q",
                "Turkish F",
                "English (UK)",
                "German",
                "French",
                "Spanish",
                "Italian",
                "Portuguese",
            ],
            [
                "İngilizce (ABD)",
                "Türkçe Q",
                "Türkçe F",
                "İngilizce (Birleşik Krallık)",
                "Almanca",
                "Fransızca",
                "İspanyolca",
                "İtalyanca",
                "Portekizce",
            ],
        );
        let choices: Vec<_> = KEYBOARDS
            .iter()
            .zip(names)
            .map(|((name, ..), text)| owned((name, text)))
            .collect();
        let title = self.say("Keyboard", "Klavye");
        let text = self.say(
            "Layout of the keyboard at this host:",
            "Bu sunucudaki klavyenin düzeni:",
        );
        let reply = self
            .dialog
            .choose(title, text, &choices, &self.answers.keyboard)
            .await?;
        self.answers.keyboard = given!(reply);
        // The passwords that follow should be what somebody thinks they are.
        let layout = KEYBOARDS
            .iter()
            .find(|(name, ..)| *name == self.answers.keyboard);
        if let Some((_, layout, variant)) = layout {
            std::fs::write("/etc/default/keyboard", keyboard_file(layout, variant))?;
            let args = ["--keyboard-only", "--force"];
            self.tools.attempt("setupcon", &args).await;
        }
        Ok(Step::Next)
    }

    async fn timezone(&mut self) -> anyhow::Result<Step> {
        let title = self.say("Time zone", "Saat dilimi");
        let text = self.say(
            "Time zone, such as Europe/Istanbul, Europe/Berlin, or Etc/UTC:",
            "Saat dilimi. Örnek: Europe/Istanbul, Europe/Berlin, Etc/UTC",
        );
        loop {
            let reply = self
                .dialog
                .input(title, text, &self.answers.timezone)
                .await?;
            let zone = given!(reply);
            match answers::check_timezone(&zone, Path::new(ZONES)) {
                Ok(()) => {
                    self.answers.timezone = zone;
                    return Ok(Step::Next);
                }
                Err(problem) => self.complain(&problem).await?,
            }
        }
    }

    async fn disks(&mut self) -> anyhow::Result<Step> {
        let title = self.say("System disks", "Sistem diskleri");
        let text = self.say(
            "Choose the disks for the system and the workloads with the space bar. Several disks \
             protect against the failure of one, but are only as fast and as large as the \
             slowest and smallest of them.\n\nEVERYTHING on the chosen disks will be erased.\n\n\
             Is a disk missing here? Then the firmware hides it: in the BIOS setup, choose AHCI \
             instead of RAID or Intel RST, switch VMD off, and switch the M.2 slot on.",
            "Sistem ve iş yükleri için diskleri boşluk tuşuyla seçin. Birden çok disk seçerseniz \
             biri bozulduğunda veri kaybolmaz; ancak hız ve alan, en yavaş ve en küçük diske \
             göre olur.\n\nSeçilen disklerdeki HER ŞEY silinecek.\n\n\
             Bir disk burada görünmüyorsa BIOS onu gizliyordur: BIOS ayarlarında RAID veya Intel \
             RST yerine AHCI seçin, VMD'yi kapatın ve M.2 yuvasını açın.",
        );
        loop {
            let known = hardware::disks(self.tools).await?;
            if known.is_empty() {
                let text = self.say(
                    "There is no disk with at least 16 GB. Connect one and try again. If there \
                     is one, the firmware hides it: in the BIOS setup, choose AHCI instead of \
                     RAID or Intel RST, and switch VMD off.",
                    "En az 16 GB'lık bir disk bulunamadı. Disk takıp yeniden deneyin. Disk \
                     takılıysa BIOS onu gizliyordur: BIOS ayarlarında RAID veya Intel RST yerine \
                     AHCI seçin ve VMD'yi kapatın.",
                );
                self.dialog.message(title, text).await?;
                return Ok(Step::Back);
            }
            let choices: Vec<_> = known.iter().map(disk_choice).collect();
            let current = &self.answers.disks.devices;
            let reply = self
                .dialog
                .choose_several(title, text, &choices, current)
                .await?;
            let chosen = given!(reply);
            if chosen.is_empty() {
                let text = self.say(
                    "Choose at least one disk. The space bar marks it.",
                    "En az bir disk seçin. Boşluk tuşu diski işaretler.",
                );
                self.dialog.message(title, text).await?;
                continue;
            }
            self.answers.disks.devices = chosen;
            return Ok(Step::Next);
        }
    }

    async fn layout(&mut self) -> anyhow::Result<Step> {
        let count = self.answers.disks.devices.len();
        let fitting: Vec<_> = Layout::ALL
            .into_iter()
            .filter(|layout| layout.fits(count))
            .collect();
        let [first, _, ..] = fitting.as_slice() else {
            self.answers.disks.layout = fitting.first().copied().unwrap_or_default();
            return Ok(Step::Next);
        };
        if !fitting.contains(&self.answers.disks.layout) {
            self.answers.disks.layout = *first;
        }
        let choices: Vec<_> = fitting
            .iter()
            .map(|layout| (layout_id(*layout), self.layout_name(*layout).to_owned()))
            .collect();
        let title = self.say("Layout of the disks", "Disklerin düzeni");
        let text = self.say(
            "How the disks should work together:",
            "Disklerin birlikte nasıl çalışacağı:",
        );
        let current = layout_id(self.answers.disks.layout);
        let reply = self.dialog.choose(title, text, &choices, &current).await?;
        let chosen = given!(reply);
        let layout = fitting
            .into_iter()
            .find(|layout| layout_id(*layout) == chosen);
        self.answers.disks.layout = layout.context("unknown layout")?;
        Ok(Step::Next)
    }

    fn layout_name(&self, layout: Layout) -> &'static str {
        match layout {
            Layout::Single => self.say("One disk, no protection", "Tek disk, koruma yok"),
            Layout::Mirror => self.say(
                "Mirror: all disks contain the same",
                "Ayna: bütün diskler aynı veriyi tutar",
            ),
            Layout::Raid10 => self.say(
                "RAID 10: mirrored pairs, fast",
                "RAID 10: aynalı çiftler, hızlı",
            ),
            Layout::Raidz1 => self.say(
                "RAID-Z1: one disk may fail",
                "RAID-Z1: bir disk bozulabilir",
            ),
            Layout::Raidz2 => self.say(
                "RAID-Z2: two disks may fail",
                "RAID-Z2: iki disk bozulabilir",
            ),
        }
    }

    async fn hostname(&mut self) -> anyhow::Result<Step> {
        let title = self.say("Name of the host", "Sunucunun adı");
        let text = self.say(
            "Name of this host. Every host of a cluster needs its own:",
            "Bu sunucunun adı. Kümedeki her sunucunun adı farklı olmalı:",
        );
        loop {
            let reply = self
                .dialog
                .input(title, text, &self.answers.hostname)
                .await?;
            let name = given!(reply);
            match answers::check_hostname(&name) {
                Ok(()) => {
                    self.answers.hostname = name;
                    return Ok(Step::Next);
                }
                Err(problem) => self.complain(&problem).await?,
            }
        }
    }

    async fn network(&mut self) -> anyhow::Result<Step> {
        let title = self.say("Network", "Ağ");
        let cards = hardware::network_cards(Path::new("/sys/class/net"));
        if cards.is_empty() {
            let text = self.say(
                "There is no wired network card that this system knows. WhiteR VE needs one.",
                "Sistemin tanıdığı kablolu bir ağ kartı bulunamadı. WhiteR VE için gereklidir.",
            );
            self.dialog.message(title, text).await?;
            return Ok(Step::Back);
        }
        let choices: Vec<_> = cards
            .iter()
            .map(|card| (card.name.clone(), self.describe_card(card)))
            .collect();
        let text = self.say(
            "Network card for the administration and the workloads:",
            "Yönetim ve iş yükleri için kullanılacak ağ kartı:",
        );
        let current = self.answers.network.interface.clone().unwrap_or_default();
        let reply = self.dialog.choose(title, text, &choices, &current).await?;
        let card = given!(reply);
        let current = hardware::current_address(self.tools, &card).await;
        self.answers.network.interface = Some(card);

        let choices = [
            (
                "dhcp",
                self.say("Automatic (DHCP)", "Otomatik (DHCP, adresi modem verir)"),
            ),
            (
                "fixed",
                self.say("Fixed address (recommended)", "Sabit adres (önerilir)"),
            ),
        ]
        .map(owned);
        let text = self.say("Address of this host:", "Bu sunucunun adresi:");
        let reply = self.dialog.choose(title, text, &choices, "fixed").await?;
        if given!(reply) == "dhcp" {
            self.answers.network.fixed = None;
            return Ok(Step::Next);
        }
        self.fixed_address(title, current).await
    }

    /// Suggests what the network has given to the card for now.
    async fn fixed_address(
        &mut self,
        title: &str,
        current: Option<(String, Option<IpAddr>)>,
    ) -> anyhow::Result<Step> {
        let known = self.answers.network.fixed.clone();
        let (current_address, current_gateway) = current.unwrap_or_default();
        let mut address = known
            .as_ref()
            .map_or(current_address, |fixed| fixed.address.clone());
        let text = self.say(
            "Address with the length of the network, such as 192.168.1.10/24:",
            "Ağ uzunluğuyla birlikte adres. Örnek: 192.168.1.10/24",
        );
        loop {
            address = given!(self.dialog.input(title, text, &address).await?);
            match answers::check_address(&address) {
                Ok(()) => break,
                Err(problem) => self.complain(&problem).await?,
            }
        }
        let known_gateway = match &known {
            Some(fixed) => fixed.gateway,
            None => current_gateway,
        };
        let mut gateway = match known_gateway {
            Some(gateway) => gateway.to_string(),
            None => likely_gateway(&address),
        };
        let text = self.say(
            "Gateway, usually the address of the router:",
            "Ağ geçidi, genellikle modemin adresi:",
        );
        let gateway_address = loop {
            gateway = given!(self.dialog.input(title, text, &gateway).await?);
            match gateway.parse::<IpAddr>() {
                Ok(address) => break address,
                Err(_) => self.complain(&NOT_AN_ADDRESS).await?,
            }
        };
        let mut dns = match &known {
            Some(fixed) => join(&fixed.dns),
            None => gateway,
        };
        let text = self.say(
            "DNS servers, separated by spaces:",
            "DNS sunucuları, aralarında boşlukla:",
        );
        let servers = loop {
            dns = given!(self.dialog.input(title, text, &dns).await?);
            let servers: Result<Vec<IpAddr>, _> =
                dns.split_ascii_whitespace().map(str::parse).collect();
            match servers {
                Ok(servers) => break servers,
                Err(_) => self.complain(&NOT_AN_ADDRESS).await?,
            }
        };
        self.answers.network.fixed = Some(FixedAddress {
            address,
            gateway: Some(gateway_address),
            dns: servers,
        });
        Ok(Step::Next)
    }

    fn describe_card(&self, card: &NetworkCard) -> String {
        let cable = if card.has_cable {
            self.say("connected", "kablo takılı")
        } else {
            self.say("no cable", "kablo yok")
        };
        format!("{}  {}  {}  ({cable})", card.name, card.mac, card.driver)
    }

    async fn password(&mut self) -> anyhow::Result<Step> {
        let title = self.say("Password of root", "root parolası");
        let first = self.say(
            "Password of the user root, for the screen of this host. The apps use another one, \
             which is shown at the end.",
            "Bu sunucunun kendi ekranında kullanılan root kullanıcısının parolası. Uygulamaların \
             parolası ayrıdır ve en sonda gösterilir.",
        );
        let again = self.say("The same password again:", "Aynı parola bir kez daha:");
        loop {
            let password = Zeroizing::new(given!(self.dialog.password(title, first).await?));
            if let Err(problem) = answers::check_password(&password) {
                self.complain(&problem).await?;
                continue;
            }
            let repeated = Zeroizing::new(given!(self.dialog.password(title, again).await?));
            if password != repeated {
                self.complain(&Problem {
                    en: "The passwords are different.",
                    tr: "Parolalar birbirinden farklı.",
                })
                .await?;
                continue;
            }
            self.answers.root_password = password;
            break;
        }
        let text = self.say(
            "Should root be able to log in over the network (SSH) with this password? Without it, \
             root needs the screen of this host or a key.",
            "root bu parolayla ağ üzerinden (SSH) de girebilsin mi? Hayır derseniz root için bu \
             sunucunun ekranı veya bir anahtar gerekir.",
        );
        self.answers.ssh_password_login = self.dialog.is_sure("SSH", text, self.yes_no()).await?;
        Ok(Step::Next)
    }

    fn yes_no(&self) -> [&'static str; 2] {
        self.dialog.language.pick(["Yes", "No"], ["Evet", "Hayır"])
    }

    async fn administrators(&mut self) -> anyhow::Result<Step> {
        let title = self.say("Administrators", "Yöneticiler");
        let choices = [
            (
                "one",
                self.say(
                    "Only me: I approve my own requests",
                    "Yalnızca ben: kendi isteklerimi kendim onaylarım",
                ),
            ),
            (
                "several",
                self.say(
                    "Several: another administrator approves",
                    "Birden çok kişi: başka bir yönetici onaylar",
                ),
            ),
        ]
        .map(owned);
        let text = self.say(
            "Stopping, isolating, and deleting need an approval. Who manages this host?",
            "Durdurma, yalıtma ve silme işlemleri onay ister. Bu sunucuyu kim yönetecek?",
        );
        let current = if self.answers.only_administrator {
            "one"
        } else {
            "several"
        };
        let reply = self.dialog.choose(title, text, &choices, current).await?;
        self.answers.only_administrator = given!(reply) == "one";
        Ok(Step::Next)
    }

    async fn vault(&mut self) -> anyhow::Result<Step> {
        let title = self.say("Passphrase of the vault", "Kasa parolası");
        let text = self.say(
            "The vault encrypts stored secrets. If this host should join an existing cluster, \
             enter the passphrase of that cluster. Otherwise leave this empty: a new one is made \
             and shown at the end.",
            "Kasa, kayıtlı gizli bilgileri şifreler. Bu sunucu var olan bir kümeye katılacaksa o \
             kümenin kasa parolasını yazın. Katılmayacaksa boş bırakın: yeni bir parola \
             oluşturulur ve en sonda gösterilir.",
        );
        loop {
            let passphrase = Zeroizing::new(given!(self.dialog.password(title, text).await?));
            if passphrase.is_empty() {
                self.answers.vault_passphrase = None;
                return Ok(Step::Next);
            }
            match answers::check_vault_passphrase(&passphrase) {
                Ok(()) => {
                    self.answers.vault_passphrase = Some(passphrase);
                    return Ok(Step::Next);
                }
                Err(problem) => self.complain(&problem).await?,
            }
        }
    }

    async fn tailscale(&mut self) -> anyhow::Result<Step> {
        let text = self.say(
            "To reach this host through Tailscale, enter an auth key (tskey-auth-...). Leave this \
             empty if you do not use Tailscale. The apps can set it up later as well.",
            "Bu sunucuya Tailscale ile de ulaşmak için bir giriş anahtarı (tskey-auth-...) yazın. \
             Tailscale kullanmıyorsanız boş bırakın. Sonradan uygulamalardan da kurulabilir.",
        );
        let mut key = String::new();
        loop {
            key = given!(self.dialog.input("Tailscale", text, &key).await?);
            if key.is_empty() {
                self.answers.tailscale_auth_key = None;
                return Ok(Step::Next);
            }
            match answers::check_auth_key(&key) {
                Ok(()) => {
                    self.answers.tailscale_auth_key = Some(Zeroizing::new(key));
                    return Ok(Step::Next);
                }
                Err(problem) => self.complain(&problem).await?,
            }
        }
    }

    async fn web(&mut self) -> anyhow::Result<Step> {
        let title = self.say("Web interface", "Web arayüzü");
        let text = self.say(
            "The web interface opens in a browser at the address of this host, port 8443. From \
             where may it be opened? The apps for Windows, Linux, and Android work in both \
             cases. `whiterctl web access` changes this later.",
            "Web arayüzü, tarayıcıda bu sunucunun adresinin 8443 numaralı kapısından açılır. \
             Nereden açılabilsin? Windows, Linux ve Android uygulamaları iki durumda da çalışır. \
             Bu ayar sonradan `whiterctl web access` ile değiştirilir.",
        );
        let choices = [
            (
                "lan",
                self.say(
                    "From the network that this host is in, such as the one at home",
                    "Sunucunun bulunduğu ağdan, örneğin evdeki ağdan",
                ),
            ),
            (
                "vpn",
                self.say(
                    "Only through Tailscale or WireGuard",
                    "Yalnızca Tailscale veya WireGuard üzerinden",
                ),
            ),
        ]
        .map(owned);
        if !self.web_was_asked {
            // Without a VPN the pages could not be opened from anywhere but the host itself.
            self.answers.web_on_lan = self.answers.tailscale_auth_key.is_none();
        }
        let current = if self.answers.web_on_lan {
            "lan"
        } else {
            "vpn"
        };
        let reply = self.dialog.choose(title, text, &choices, current).await?;
        self.answers.web_on_lan = given!(reply) == "lan";
        self.web_was_asked = true;
        Ok(Step::Next)
    }

    async fn confirm(&mut self) -> anyhow::Result<Step> {
        let known = hardware::disks(self.tools).await?;
        let chosen = hardware::select(&known, &self.answers.disks.devices)?;
        let mut disks = String::new();
        for disk in &chosen {
            disks.push_str(&format!("  {}  {}\n", disk.path, disk.describe()));
        }
        let address = match &self.answers.network.fixed {
            Some(fixed) => fixed.address.as_str(),
            None => "DHCP",
        };
        let summary = format!(
            "{}: {}\n{}: {} ({address})\n{}: {}\n\n{}\n{disks}",
            self.say("Host", "Sunucu"),
            self.answers.hostname,
            self.say("Network", "Ağ"),
            self.answers.network.interface.as_deref().unwrap_or("-"),
            self.say("Layout", "Düzen"),
            self.layout_name(self.answers.disks.layout),
            self.say(
                "EVERYTHING on these disks will be erased, and this cannot be undone:",
                "Bu disklerdeki HER ŞEY silinecek ve bu geri alınamaz:",
            ),
        );
        let title = self.say("Install now?", "Şimdi kurulsun mu?");
        let buttons = self
            .dialog
            .language
            .pick(["Erase and install", "Back"], ["Sil ve kur", "Geri"]);
        if self.dialog.is_sure(title, &summary, buttons).await? {
            Ok(Step::Next)
        } else {
            Ok(Step::Back)
        }
    }
}

const NOT_AN_ADDRESS: Problem = Problem {
    en: "This is not an address. An example is 192.168.1.1.",
    tr: "Bu bir adres değil. Örnek: 192.168.1.1",
};

fn owned((value, text): (&str, &str)) -> (String, String) {
    (value.to_owned(), text.to_owned())
}

fn disk_choice(disk: &Disk) -> (String, String) {
    let text = format!("{}  {}", disk.path, disk.describe());
    // Longer lines would destroy the frame.
    (disk.path.clone(), text.chars().take(62).collect())
}

fn layout_id(layout: Layout) -> String {
    format!("{layout:?}")
}

fn join(addresses: &[IpAddr]) -> String {
    let texts: Vec<_> = addresses.iter().map(ToString::to_string).collect();
    texts.join(" ")
}

/// The first address of most home networks belongs to the router.
fn likely_gateway(address: &str) -> String {
    let address = address.split('/').next().unwrap_or_default();
    match address.rsplit_once('.') {
        Some((network, _)) => format!("{network}.1"),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateways_are_guessed() {
        assert_eq!(likely_gateway("192.168.7.20/24"), "192.168.7.1");
        assert_eq!(likely_gateway("fd00::1/64"), "");
    }
}
