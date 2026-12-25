//! Proxmox VE configurations from `/etc/pve/qemu-server`, alone or inside a backup.

use std::collections::BTreeMap;

use whiter_core::{CoreResult, Firmware, GuestOs};

use crate::machine::{ForeignDisk, ForeignMachine, Source, invalid};
use crate::vmx::TPM_LOST;

const IMAGE_EXTENSIONS: [&str; 3] = ["qcow2", "raw", "vmdk"];

/// Reads a configuration. `open` turns the slot of a disk, such as `scsi0`, and the name of its
/// volume into the disk.
pub(crate) fn parse(
    text: &str,
    fallback_name: &str,
    mut open: impl FnMut(&str, &str) -> CoreResult<Option<ForeignDisk>>,
) -> CoreResult<ForeignMachine> {
    let settings: BTreeMap<&str, &str> = text
        .lines()
        .map(str::trim)
        // Snapshots follow in sections of their own.
        .take_while(|line| !line.starts_with('['))
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim(), value.trim()))
        .collect();
    let get = |key: &str| settings.get(key).copied();
    let number = |key: &str| get(key).and_then(|value| value.parse::<u16>().ok());

    let mut machine = ForeignMachine::new(get("name").unwrap_or(fallback_name));
    let cores = number("cores").unwrap_or(1);
    machine.vcpus = Some(cores.saturating_mul(number("sockets").unwrap_or(1)));
    // Either a plain number or `current=2048`.
    let memory = get("memory").map(|value| value.trim_start_matches("current="));
    machine.memory_mib = Some(memory.and_then(|size| size.parse().ok()).unwrap_or(512));
    // The generic type "wvista" and the versions, such as "win10", all begin with "w".
    if get("ostype").is_some_and(|kind| kind.starts_with('w')) {
        machine.guest_os = GuestOs::Windows;
    }
    let keys_enrolled = get("efidisk0").is_some_and(|disk| disk.contains("pre-enrolled-keys=1"));
    machine.firmware = Some(match get("bios") {
        Some("ovmf") if keys_enrolled => Firmware::UefiSecureBoot,
        Some("ovmf") => Firmware::Uefi,
        _ => Firmware::Bios,
    });
    if get("tpmstate0").is_some() {
        machine.warn(TPM_LOST);
    }

    let mut uses_virtio = true;
    for (slot, value) in disks_in_boot_order(&settings) {
        let volume = value.split(',').next().unwrap_or_default();
        let volume = volume.strip_prefix("file=").unwrap_or(volume);
        let Some(disk) = open(slot, volume)? else {
            machine.warn("disks excluded from the backup are missing");
            continue;
        };
        machine.disks.push(disk);
        uses_virtio &= slot.starts_with("virtio")
            || slot.starts_with("scsi")
                && get("scsihw").is_some_and(|kind| kind.starts_with("virtio"));
    }
    for index in 0..32 {
        let Some(value) = get(&format!("net{index}")) else {
            continue;
        };
        // `virtio=BC:24:11:00:00:01,bridge=vmbr0,tag=5`
        let mut options = value.split(',').filter_map(|option| option.split_once('='));
        let model = options.next();
        let bridge = options
            .find(|(key, _)| *key == "bridge")
            .map(|(_, name)| name);
        machine.add_nic(model.map(|(_, mac)| mac), bridge);
        uses_virtio &= model.is_some_and(|(model, _)| model == "virtio");
    }
    machine.uses_virtio = uses_virtio;
    Ok(machine)
}

/// The first disk becomes the one that is booted.
fn disks_in_boot_order<'a>(settings: &BTreeMap<&'a str, &'a str>) -> Vec<(&'a str, &'a str)> {
    let is_disk = |key: &str| {
        ["scsi", "virtio", "sata", "ide"].iter().any(|bus| {
            key.strip_prefix(bus).is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
            })
        })
    };
    let mut disks: Vec<(&str, &str)> = settings
        .iter()
        .filter(|(key, value)| is_disk(key) && !value.contains("media=cdrom"))
        .filter(|(_, value)| !value.starts_with("none"))
        .map(|(key, value)| (*key, *value))
        .collect();
    let boot = settings.get("boot").copied().unwrap_or_default();
    let order = boot.split("order=").nth(1).unwrap_or_default();
    let first = settings
        .get("bootdisk")
        .copied()
        .or_else(|| {
            order
                .split([';', ','])
                .find(|slot| disks.iter().any(|(key, _)| key == slot))
        })
        .unwrap_or_default();
    disks.sort_by_key(|(key, _)| *key != first);
    disks
}

/// A configuration copied together with its disk images. An image is named after its volume, such
/// as `vm-100-disk-0.raw` for `local-lvm:vm-100-disk-0`.
pub(crate) fn inspect_config(source: &Source) -> CoreResult<ForeignMachine> {
    let text = source.read_text()?;
    parse(&text, source.stem(), |slot, volume| {
        let name = volume.rsplit([':', '/']).next().unwrap_or(volume);
        let has_extension = IMAGE_EXTENSIONS
            .iter()
            .any(|extension| name.ends_with(&format!(".{extension}")));
        if has_extension {
            return source.sibling_disk(slot, name).map(Some);
        }
        let candidates = IMAGE_EXTENSIONS.map(|extension| format!("{name}.{extension}"));
        let dir = source.path.parent();
        let found = candidates
            .iter()
            .find(|name| dir.is_some_and(|dir| dir.join(name).is_file()))
            .ok_or_else(|| {
                invalid(format!(
                    "disk {slot} is missing: copy its volume to '{name}.raw' next to the \
                     configuration"
                ))
            })?;
        source.sibling_disk(slot, found).map(Some)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "#A note: with a colon
boot: order=ide2;scsi1;net0
cores: 2
sockets: 2
memory: 4096
name: db.example
ostype: win11
bios: ovmf
efidisk0: local-lvm:vm-100-disk-0,efitype=4m,pre-enrolled-keys=1,size=4M
tpmstate0: local-lvm:vm-100-disk-1,size=4M,version=v2.0
ide2: local:iso/virtio-win.iso,media=cdrom
scsi0: local-lvm:vm-100-disk-2,discard=on,size=32G
scsi1: local-lvm:vm-100-disk-3,size=8G
scsihw: virtio-scsi-single
net0: virtio=BC:24:11:AA:BB:CC,bridge=vmbr0,firewall=1,tag=5
unused0: local-lvm:vm-100-disk-9

[snapshot1]
cores: 64
";

    fn read(text: &str) -> CoreResult<ForeignMachine> {
        parse(text, "vm", |slot, volume| {
            Ok(Some(ForeignDisk {
                label: format!("{slot} {volume}"),
                image: None,
                virtual_bytes: 1,
            }))
        })
    }

    #[test]
    fn configurations_are_understood() -> CoreResult<()> {
        let machine = read(CONFIG)?;
        assert_eq!(machine.name, "db.example");
        assert_eq!((machine.vcpus, machine.memory_mib), (Some(4), Some(4096)));
        assert_eq!(machine.guest_os, GuestOs::Windows);
        assert_eq!(machine.firmware, Some(Firmware::UefiSecureBoot));
        assert!(machine.uses_virtio);
        assert_eq!(machine.warnings, [TPM_LOST]);
        let disks: Vec<&str> = machine.disks.iter().map(|disk| &*disk.label).collect();
        assert_eq!(
            disks,
            [
                "scsi1 local-lvm:vm-100-disk-3",
                "scsi0 local-lvm:vm-100-disk-2"
            ]
        );
        let nic = machine.nics.first();
        assert_eq!(nic.and_then(|nic| nic.network.as_deref()), Some("vmbr0"));
        assert_eq!(
            nic.and_then(|nic| nic.mac.as_deref()),
            Some("bc:24:11:aa:bb:cc")
        );

        let legacy = read("scsi0: local:x\nscsihw: lsi\nnet0: e1000=BC:24:11:AA:BB:CC")?;
        assert!(!legacy.uses_virtio);
        assert_eq!(legacy.firmware, Some(Firmware::Bios));
        Ok(())
    }
}
