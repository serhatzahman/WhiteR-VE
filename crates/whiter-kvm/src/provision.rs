//! First-boot configuration: a cloud-init NoCloud volume for Linux and `autounattend.xml` for
//! Windows Setup.

use serde_json::Value;
use whiter_core::{
    CoreError, CoreResult, Firmware, GuestOs, GuestProvisioning, StaticNetwork, TailscaleJoin,
    Workload,
};
use zeroize::Zeroizing;

use crate::iso::{self, IsoFile};
use whiter_core::json::object;

const GUEST_TAILSCALE_KEY: &str = "/run/whiter-tailscale.key";
/// The package has this name in every common distribution, and so has its service.
const GUEST_AGENT: &str = "qemu-guest-agent";

/// Builds the volume the guest reads its configuration from.
pub fn seed_image(
    workload: &Workload,
    provisioning: &GuestProvisioning,
) -> CoreResult<Zeroizing<Vec<u8>>> {
    let guest_os = workload.vm_config().guest_os;
    provisioning.validate(guest_os)?;
    let image = match guest_os {
        GuestOs::Linux => {
            let meta_data = meta_data(workload);
            let user_data = user_data(workload, provisioning);
            let network_config = network_config(workload, provisioning.network.as_ref());
            let mut files = vec![
                IsoFile {
                    name: "meta-data",
                    content: meta_data.as_bytes(),
                },
                IsoFile {
                    name: "user-data",
                    content: user_data.as_bytes(),
                },
            ];
            if let Some(config) = &network_config {
                files.push(IsoFile {
                    name: "network-config",
                    content: config.as_bytes(),
                });
            }
            iso::build("cidata", &files)
        }
        GuestOs::Windows => {
            let answers = autounattend(workload, provisioning);
            iso::build(
                "UNATTEND",
                &[IsoFile {
                    name: "autounattend.xml",
                    content: answers.as_bytes(),
                }],
            )
        }
    };
    image.map_err(|err| CoreError::Hypervisor(format!("failed to build seed volume: {err}")))
}

fn strings<'a>(items: impl IntoIterator<Item = &'a str>) -> Value {
    items.into_iter().map(Value::from).collect()
}

/// JSON is valid YAML, so values never need YAML escaping.
fn meta_data(workload: &Workload) -> String {
    object([
        ("instance-id", Value::from(workload.id.to_string())),
        ("local-hostname", Value::from(dns_label(&workload.name))),
    ])
    .to_string()
}

fn user_data(workload: &Workload, provisioning: &GuestProvisioning) -> Zeroizing<String> {
    let user = provisioning.admin_user.as_str();
    let keys = provisioning.ssh_authorized_keys.iter().map(String::as_str);
    let mut config = vec![
        ("hostname", Value::from(dns_label(&workload.name))),
        (
            "users",
            Value::Array(vec![object([
                ("name", Value::from(user)),
                ("groups", strings(["sudo"])),
                ("shell", Value::from("/bin/bash")),
                ("sudo", Value::from("ALL=(ALL) NOPASSWD:ALL")),
                (
                    "lock_passwd",
                    Value::from(provisioning.admin_password.is_none()),
                ),
                ("ssh_authorized_keys", strings(keys)),
            ])]),
        ),
        ("disable_root", Value::from(true)),
        // SSH accepts keys only; a password is for the console.
        ("ssh_pwauth", Value::from(false)),
        // Through it the host learns the addresses of the guest, shuts it down properly, and
        // lets it finish writing before a backup. A guest without the internet goes without.
        ("packages", strings([GUEST_AGENT])),
    ];
    // Some systems install it without starting it.
    let mut commands = vec![strings(["systemctl", "enable", "--now", GUEST_AGENT])];
    if let Some(password) = &provisioning.admin_password {
        let entry = object([
            ("name", Value::from(user)),
            ("password", Value::from(password.as_str())),
            ("type", Value::from("text")),
        ]);
        config.push((
            "chpasswd",
            object([
                ("expire", Value::from(false)),
                ("users", Value::Array(vec![entry])),
            ]),
        ));
    }
    if let Some(tailscale) = &provisioning.tailscale {
        config.push((
            "write_files",
            Value::Array(vec![object([
                ("path", Value::from(GUEST_TAILSCALE_KEY)),
                ("permissions", Value::from("0600")),
                ("content", Value::from(tailscale.auth_key.as_str())),
            ])]),
        ));
        commands.extend(tailscale_commands(workload, tailscale));
    }
    config.push(("runcmd", Value::Array(commands)));
    let json: serde_json::Map<String, Value> = config
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
    Zeroizing::new(format!("#cloud-config\n{}\n", Value::Object(json)))
}

/// Runs inside the guest. The key is passed as a file, so it does not show up in process lists.
fn tailscale_commands(workload: &Workload, tailscale: &TailscaleJoin) -> Vec<Value> {
    let mut join = vec![
        "tailscale".to_owned(),
        "up".to_owned(),
        format!("--auth-key=file:{GUEST_TAILSCALE_KEY}"),
        format!("--hostname={}", dns_label(&workload.name)),
    ];
    if let Some(server) = &tailscale.login_server {
        join.push(format!("--login-server={server}"));
    }
    vec![
        strings([
            "sh",
            "-c",
            "command -v tailscale >/dev/null || curl -fsSL https://tailscale.com/install.sh | sh",
        ]),
        strings(join.iter().map(String::as_str)),
        strings(["rm", "-f", GUEST_TAILSCALE_KEY]),
    ]
}

/// Workload names may contain `.` and `_`, which host names may not.
fn dns_label(name: &str) -> String {
    name.replace(['.', '_'], "-").to_ascii_lowercase()
}

/// `None` leaves the network to the DHCP default of cloud-init.
fn network_config(workload: &Workload, network: Option<&StaticNetwork>) -> Option<String> {
    let network = network?;
    let vm = workload.vm_config();
    let nic = vm.nics.first()?;
    let mut ethernet = vec![
        (
            "match",
            object([("macaddress", Value::from(nic.mac.as_str()))]),
        ),
        (
            "addresses",
            Value::Array(vec![Value::from(format!(
                "{}/{}",
                network.address, network.prefix_len
            ))]),
        ),
    ];
    if let Some(gateway) = network.gateway {
        ethernet.push((
            "routes",
            Value::Array(vec![object([
                ("to", Value::from("default")),
                ("via", Value::from(gateway.to_string())),
            ])]),
        ));
    }
    if !network.nameservers.is_empty() {
        let servers = network.nameservers.iter().map(ToString::to_string);
        ethernet.push((
            "nameservers",
            object([("addresses", servers.map(Value::from).collect())]),
        ));
    }
    let ethernet: serde_json::Map<String, Value> = ethernet
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
    let config = object([
        ("version", Value::from(2)),
        ("ethernets", object([("net0", Value::Object(ethernet))])),
    ]);
    Some(config.to_string())
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Windows computer names are limited to 15 characters.
fn computer_name(workload: &Workload) -> String {
    let name: String = dns_label(&workload.name).chars().take(15).collect();
    let name = name.trim_end_matches('-');
    // A purely numeric name is not allowed either.
    if name.bytes().all(|b| b.is_ascii_digit()) {
        format!("vm-{name}").chars().take(15).collect()
    } else {
        name.to_owned()
    }
}

fn component(name: &str, content: &str) -> String {
    format!(
        "<component name=\"{name}\" processorArchitecture=\"amd64\" \
         publicKeyToken=\"31bf3856ad364e35\" language=\"neutral\" versionScope=\"nonSxS\">\
         {content}</component>"
    )
}

fn autounattend(workload: &Workload, provisioning: &GuestProvisioning) -> Zeroizing<String> {
    let setup = &provisioning.windows;
    let locale = xml_escape(&setup.locale);
    let languages = |ui_setup: &str| {
        format!(
            "{ui_setup}<InputLocale>{locale}</InputLocale><SystemLocale>{locale}</SystemLocale>\
             <UILanguage>{locale}</UILanguage><UserLocale>{locale}</UserLocale>"
        )
    };
    let bios = workload.firmware() == Firmware::Bios;
    let (partitions, formats, target) = if bios { MBR_LAYOUT } else { GPT_LAYOUT };
    let product_key = setup.product_key.as_deref().map_or_else(
        || "<ProductKey><WillShowUI>OnError</WillShowUI></ProductKey>".to_owned(),
        |key| {
            format!(
                "<ProductKey><Key>{}</Key><WillShowUI>OnError</WillShowUI></ProductKey>",
                xml_escape(key)
            )
        },
    );
    let windows_pe = [
        // The letter of the driver medium is not known, and missing paths are skipped.
        component(
            "Microsoft-Windows-PnpCustomizationsWinPE",
            &format!("<DriverPaths>{}</DriverPaths>", driver_paths()),
        ),
        component(
            "Microsoft-Windows-International-Core-WinPE",
            &languages(&format!(
                "<SetupUILanguage><UILanguage>{locale}</UILanguage></SetupUILanguage>"
            )),
        ),
        component(
            "Microsoft-Windows-Setup",
            &format!(
                "<DiskConfiguration><Disk wcm:action=\"add\"><DiskID>0</DiskID>\
                 <WillWipeDisk>true</WillWipeDisk>\
                 <CreatePartitions>{partitions}</CreatePartitions>\
                 <ModifyPartitions>{formats}</ModifyPartitions></Disk></DiskConfiguration>\
                 <ImageInstall><OSImage><InstallFrom><MetaData wcm:action=\"add\">\
                 <Key>/IMAGE/INDEX</Key><Value>{}</Value></MetaData></InstallFrom>\
                 <InstallTo><DiskID>0</DiskID><PartitionID>{target}</PartitionID></InstallTo>\
                 </OSImage></ImageInstall>\
                 <UserData><AcceptEula>true</AcceptEula>{product_key}</UserData>",
                setup.image_index
            ),
        ),
    ];
    let specialize = component(
        "Microsoft-Windows-Shell-Setup",
        &format!(
            "<ComputerName>{}</ComputerName><TimeZone>{}</TimeZone>",
            xml_escape(&computer_name(workload)),
            xml_escape(&setup.time_zone)
        ),
    );
    let password = provisioning.admin_password.as_ref();
    let password = Zeroizing::new(password.map(|p| xml_escape(p)).unwrap_or_default());
    let commands = provisioning
        .tailscale
        .as_ref()
        .map(|tailscale| windows_commands(workload, tailscale))
        .unwrap_or_default();
    let commands = Zeroizing::new(commands);
    let user = xml_escape(&provisioning.admin_user);
    let first_logon = if commands.is_empty() {
        String::new()
    } else {
        // First-logon commands need one automatic logon.
        format!(
            "<AutoLogon><Enabled>true</Enabled><LogonCount>1</LogonCount>\
             <Username>{user}</Username><Password><Value>{}</Value><PlainText>true</PlainText>\
             </Password></AutoLogon><FirstLogonCommands>{}</FirstLogonCommands>",
            password.as_str(),
            commands.as_str()
        )
    };
    let first_logon = Zeroizing::new(first_logon);
    let shell = Zeroizing::new(component(
        "Microsoft-Windows-Shell-Setup",
        &Zeroizing::new(format!(
            "{}<OOBE><HideEULAPage>true</HideEULAPage>\
             <HideOnlineAccountScreens>true</HideOnlineAccountScreens>\
             <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>\
             <ProtectYourPC>1</ProtectYourPC></OOBE>\
             <UserAccounts><LocalAccounts><LocalAccount wcm:action=\"add\">\
             <Name>{user}</Name><Group>Administrators</Group>\
             <Password><Value>{}</Value><PlainText>true</PlainText></Password>\
             </LocalAccount></LocalAccounts></UserAccounts>",
            first_logon.as_str(),
            password.as_str()
        )),
    ));
    let international = component("Microsoft-Windows-International-Core", &languages(""));
    Zeroizing::new(format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <unattend xmlns=\"urn:schemas-microsoft-com:unattend\" \
         xmlns:wcm=\"http://schemas.microsoft.com/WMIConfig/2002/State\">\
         <settings pass=\"windowsPE\">{}</settings>\
         <settings pass=\"specialize\">{specialize}</settings>\
         <settings pass=\"oobeSystem\">{international}{}</settings></unattend>\n",
        windows_pe.concat(),
        shell.as_str(),
    ))
}

/// Partitions to create, how to format them, and the number of the Windows partition.
const GPT_LAYOUT: (&str, &str, u8) = (
    "<CreatePartition wcm:action=\"add\"><Order>1</Order><Type>EFI</Type><Size>300</Size>\
     </CreatePartition>\
     <CreatePartition wcm:action=\"add\"><Order>2</Order><Type>MSR</Type><Size>16</Size>\
     </CreatePartition>\
     <CreatePartition wcm:action=\"add\"><Order>3</Order><Type>Primary</Type>\
     <Extend>true</Extend></CreatePartition>",
    "<ModifyPartition wcm:action=\"add\"><Order>1</Order><PartitionID>1</PartitionID>\
     <Format>FAT32</Format><Label>System</Label></ModifyPartition>\
     <ModifyPartition wcm:action=\"add\"><Order>2</Order><PartitionID>2</PartitionID>\
     </ModifyPartition>\
     <ModifyPartition wcm:action=\"add\"><Order>3</Order><PartitionID>3</PartitionID>\
     <Format>NTFS</Format><Label>Windows</Label><Letter>C</Letter></ModifyPartition>",
    3,
);
const MBR_LAYOUT: (&str, &str, u8) = (
    "<CreatePartition wcm:action=\"add\"><Order>1</Order><Type>Primary</Type>\
     <Extend>true</Extend></CreatePartition>",
    "<ModifyPartition wcm:action=\"add\"><Order>1</Order><PartitionID>1</PartitionID>\
     <Active>true</Active><Format>NTFS</Format><Label>Windows</Label><Letter>C</Letter>\
     </ModifyPartition>",
    1,
);

fn driver_paths() -> String {
    let mut out = String::new();
    let mut key = 0;
    for letter in ["D", "E", "F", "G"] {
        for driver in ["vioscsi", "NetKVM"] {
            for os in ["w11", "2k25", "2k22"] {
                key += 1;
                out.push_str(&format!(
                    "<PathAndCredentials wcm:action=\"add\" wcm:keyValue=\"{key}\">\
                     <Path>{letter}:\\{driver}\\{os}\\amd64</Path></PathAndCredentials>"
                ));
            }
        }
    }
    out
}

fn windows_commands(workload: &Workload, tailscale: &TailscaleJoin) -> String {
    let login_server = tailscale
        .login_server
        .as_ref()
        .map(|server| format!(" --login-server={server}"))
        .unwrap_or_default();
    // Validation limits keys and URLs to characters without a meaning to cmd or PowerShell.
    let join = Zeroizing::new(format!(
        "\"C:\\Program Files\\Tailscale\\tailscale.exe\" up --unattended --auth-key={} \
         --hostname={}{login_server}",
        tailscale.auth_key.as_str(),
        dns_label(&workload.name)
    ));
    let commands = [
        "powershell -NoProfile -Command \"Invoke-WebRequest -UseBasicParsing \
         https://pkgs.tailscale.com/stable/tailscale-setup-latest-amd64.msi \
         -OutFile $env:TEMP\\tailscale.msi\"",
        "msiexec /i %TEMP%\\tailscale.msi /qn /norestart",
        join.as_str(),
    ];
    (1..)
        .zip(commands)
        .map(|(order, command)| {
            format!(
                "<SynchronousCommand wcm:action=\"add\"><Order>{order}</Order>\
                 <CommandLine>cmd /c {}</CommandLine></SynchronousCommand>",
                xml_escape(command)
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;
    use whiter_core::{
        MemorySpec, MemoryUnit, NicModel, NicNetwork, NicSpec, VmConfig, WindowsSetup,
        WorkloadKind, WorkloadStatus,
    };

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn workload(guest_os: GuestOs) -> Workload {
        Workload {
            id: Uuid::nil(),
            vmid: 100,
            project_id: "prod".to_owned(),
            name: "Web_01.internal".to_owned(),
            kind: WorkloadKind::KvmVm,
            status: WorkloadStatus::Stopped,
            node: "node".to_owned(),
            vcpus: 1,
            memory: MemorySpec {
                value: 1,
                unit: MemoryUnit::Gb,
            },
            ip_address: None,
            tailscale_dns: None,
            shielded_vtpm: false,
            vm: Some(VmConfig {
                guest_os,
                nics: vec![NicSpec {
                    id: "net0".to_owned(),
                    mac: "02:00:00:00:00:01".to_owned(),
                    model: NicModel::default(),
                    network: NicNetwork::User,
                }],
                ..VmConfig::default()
            }),
            container: None,
            stack: None,
            network_policy: Default::default(),
            cpu_control: Default::default(),
            migration: None,
            labels: Default::default(),
            revision: 1,
        }
    }

    fn provisioning() -> GuestProvisioning {
        GuestProvisioning {
            admin_user: "ops".to_owned(),
            admin_password: Some(Zeroizing::new("a: \"<&'#!yaml".to_owned())),
            ssh_authorized_keys: Vec::new(),
            network: None,
            tailscale: Some(TailscaleJoin {
                auth_key: Zeroizing::new("tskey-auth-abc123".to_owned()),
                login_server: None,
            }),
            windows: WindowsSetup::default(),
        }
    }

    #[test]
    fn user_data_round_trips_hostile_values() -> TestResult {
        let mut input = provisioning();
        input.ssh_authorized_keys = vec!["ssh-ed25519 AAAA ops: [x]".to_owned()];
        let text = user_data(&workload(GuestOs::Linux), &input);
        let json = text
            .strip_prefix("#cloud-config\n")
            .ok_or("missing cloud-config header")?;
        let parsed: Value = serde_json::from_str(json)?;
        let string = |pointer: &str| parsed.pointer(pointer).and_then(Value::as_str);
        assert_eq!(string("/hostname"), Some("web-01-internal"));
        assert_eq!(string("/chpasswd/users/0/password"), Some("a: \"<&'#!yaml"));
        assert_eq!(
            string("/users/0/ssh_authorized_keys/0"),
            Some("ssh-ed25519 AAAA ops: [x]")
        );
        // The key only appears in the file, not in a command line.
        assert_eq!(string("/write_files/0/content"), Some("tskey-auth-abc123"));
        let commands = parsed.get("runcmd").map(ToString::to_string);
        assert!(commands.is_some_and(|text| !text.contains("tskey")));
        assert_eq!(string("/packages/0"), Some("qemu-guest-agent"));
        assert_eq!(string("/runcmd/0/3"), Some("qemu-guest-agent"));
        assert_eq!(string("/runcmd/2/0"), Some("tailscale"));
        Ok(())
    }

    #[test]
    fn static_network_matches_the_first_card() -> TestResult {
        let network = StaticNetwork {
            address: "10.0.0.5".parse()?,
            prefix_len: 24,
            gateway: Some("10.0.0.1".parse()?),
            nameservers: vec!["9.9.9.9".parse()?],
        };
        let config =
            network_config(&workload(GuestOs::Linux), Some(&network)).ok_or("missing config")?;
        let parsed: Value = serde_json::from_str(&config)?;
        for (pointer, expected) in [
            ("/ethernets/net0/match/macaddress", "02:00:00:00:00:01"),
            ("/ethernets/net0/addresses/0", "10.0.0.5/24"),
            ("/ethernets/net0/routes/0/via", "10.0.0.1"),
            ("/ethernets/net0/nameservers/addresses/0", "9.9.9.9"),
        ] {
            assert_eq!(
                parsed.pointer(pointer).and_then(Value::as_str),
                Some(expected)
            );
        }
        Ok(())
    }

    #[test]
    fn autounattend_escapes_values_and_balances_tags() -> TestResult {
        let text = autounattend(&workload(GuestOs::Windows), &provisioning());
        assert!(text.contains("<Value>a: &quot;&lt;&amp;&apos;#!yaml</Value>"));
        assert!(text.contains("<ComputerName>web-01-internal</ComputerName>"));
        assert!(text.contains("--auth-key=tskey-auth-abc123"));

        let mut open = Vec::new();
        for tag in text.split('<').skip(1) {
            let tag = tag.split('>').next().unwrap_or_default();
            if let Some(name) = tag.strip_prefix('/') {
                assert_eq!(open.pop(), Some(name.to_owned()));
            } else if !tag.starts_with('?') && !tag.ends_with('/') {
                let name = tag.split(' ').next().unwrap_or_default();
                open.push(name.to_owned());
            }
        }
        assert!(open.is_empty(), "{open:?}");
        Ok(())
    }

    #[test]
    fn computer_names_fit_windows_limits() {
        let mut vm = workload(GuestOs::Windows);
        for (name, expected) in [
            ("a-very-long-server-name", "a-very-long-ser"),
            ("fourteen-chars-x", "fourteen-chars"),
            ("12345", "vm-12345"),
        ] {
            vm.name = name.to_owned();
            assert_eq!(computer_name(&vm), expected);
        }
    }
}
