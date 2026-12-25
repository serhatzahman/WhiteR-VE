//! VMware `.vmx` files as found next to the disks on an ESXi datastore.

use std::collections::BTreeMap;

use whiter_core::{CoreResult, Firmware, GuestOs};

use crate::machine::{ForeignMachine, Source, invalid};

/// Settings of a `.vmx` file. Keys are compared in lowercase.
pub(crate) struct Vmx(BTreeMap<String, String>);

impl Vmx {
    pub(crate) fn parse(text: &str) -> Self {
        let settings = text.lines().filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let value = value.trim().trim_matches('"');
            Some((key.trim().to_ascii_lowercase(), value.to_owned()))
        });
        Self(settings.collect())
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    fn is_true(&self, key: &str) -> bool {
        self.get(key)
            .is_some_and(|value| value.eq_ignore_ascii_case("true"))
    }

    /// Label and file of every connected hard disk, such as `scsi0:0` and `web.vmdk`.
    pub(crate) fn disks(&self) -> Vec<(&str, &str)> {
        let files = self.0.iter().filter_map(|(key, file)| {
            let slot = key.strip_suffix(".filename")?;
            let has_controller = ["scsi", "sata", "ide", "nvme"]
                .iter()
                .any(|bus| slot.starts_with(bus));
            let is_present = self
                .get(&format!("{slot}.present"))
                .is_none_or(|value| value.eq_ignore_ascii_case("true"));
            let kind = self.get(&format!("{slot}.devicetype")).unwrap_or_default();
            let is_disk = file.to_ascii_lowercase().ends_with(".vmdk") && !kind.contains("cdrom");
            (has_controller && is_present && is_disk).then_some((slot, file.as_str()))
        });
        files.collect()
    }

    pub(crate) fn ensure_readable(&self) -> CoreResult<()> {
        if self.get("encryption.keysafe").is_some() {
            return Err(invalid(
                "the virtual machine is encrypted, decrypt it first",
            ));
        }
        Ok(())
    }
}

pub(crate) fn inspect(source: &Source) -> CoreResult<ForeignMachine> {
    let vmx = Vmx::parse(&source.read_text()?);
    vmx.ensure_readable()?;
    let mut machine = ForeignMachine::new(vmx.get("displayname").unwrap_or(source.stem()));
    // VMware leaves out settings that have their default.
    machine.vcpus = Some(
        vmx.get("numvcpus")
            .and_then(|count| count.parse().ok())
            .unwrap_or(1),
    );
    machine.memory_mib = vmx.get("memsize").and_then(|size| size.parse().ok());
    let is_efi = vmx
        .get("firmware")
        .is_some_and(|kind| kind.eq_ignore_ascii_case("efi"));
    machine.firmware = Some(match (is_efi, vmx.is_true("uefi.secureboot.enabled")) {
        (false, _) => Firmware::Bios,
        (true, false) => Firmware::Uefi,
        (true, true) => Firmware::UefiSecureBoot,
    });
    let guest = vmx.get("guestos").unwrap_or_default().to_ascii_lowercase();
    if guest.starts_with("win") {
        machine.guest_os = GuestOs::Windows;
    }
    if vmx.is_true("vtpm.present") {
        machine.warn(TPM_LOST);
    }
    for (label, file) in vmx.disks() {
        // Disks on other datastores have absolute paths, and are expected here as well.
        let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
        machine.disks.push(source.sibling_disk(label, name)?);
    }
    for index in 0..10 {
        let key = |name: &str| format!("ethernet{index}.{name}");
        if vmx.is_true(&key("present")) {
            let mac = vmx
                .get(&key("address"))
                .or(vmx.get(&key("generatedaddress")));
            machine.add_nic(mac, vmx.get(&key("networkname")));
        }
    }
    Ok(machine)
}

pub(crate) const TPM_LOST: &str =
    "the content of the TPM is lost, so have the BitLocker recovery key ready";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_connected_hard_disks_count() {
        let vmx = Vmx::parse(
            r#"
.encoding = "UTF-8"
displayName = "Web = 1"
scsi0:0.present = "TRUE"
scsi0:0.fileName = "web.vmdk"
scsi0:0.deviceType = "scsi-hardDisk"
scsi0:1.present = "FALSE"
scsi0:1.fileName = "old.vmdk"
nvme0:0.fileName = "/vmfs/volumes/other/data.vmdk"
sata0:0.fileName = "/usr/lib/tools.iso"
sata0:0.deviceType = "cdrom-image"
"#,
        );
        assert_eq!(vmx.get("displayname"), Some("Web = 1"));
        assert_eq!(
            vmx.disks(),
            [
                ("nvme0:0", "/vmfs/volumes/other/data.vmdk"),
                ("scsi0:0", "web.vmdk")
            ]
        );
    }
}
