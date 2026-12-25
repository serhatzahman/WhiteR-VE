//! OVF descriptions, alone or inside an OVA archive.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use roxmltree::{Document, Node, ParsingOptions};
use whiter_core::{ByteRange, CoreResult, Firmware, GuestOs, ImageFormat, ImportedImage};
use whiter_storage::image;

use crate::machine::{ForeignDisk, ForeignMachine, Source, invalid};

const MAX_DESCRIPTION: u64 = 4 * 1024 * 1024;
/// Resource types of the CIM schema used by OVF.
const CPU: &str = "3";
const MEMORY: &str = "4";
const ETHERNET: &str = "10";
const DISK: &str = "17";

/// Position of a file inside an OVA.
#[derive(Debug, Clone)]
pub(crate) struct Member {
    pub(crate) name: String,
    pub(crate) range: ByteRange,
}

/// Lists the files of an OVA, which is an uncompressed tar archive.
pub(crate) fn members(path: &Path) -> CoreResult<Vec<Member>> {
    let damaged = |err: std::io::Error| invalid(format!("the OVA is damaged: {err}"));
    let file = File::open(path).map_err(damaged)?;
    let mut archive = tar::Archive::new(file);
    let mut members = Vec::new();
    for entry in archive.entries_with_seek().map_err(damaged)? {
        let entry = entry.map_err(damaged)?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        members.push(Member {
            name: name.trim_start_matches("./").to_owned(),
            range: ByteRange {
                offset: entry.raw_file_position(),
                length: entry.size(),
            },
        });
    }
    Ok(members)
}

pub(crate) fn read_member(path: &Path, member: &Member) -> CoreResult<String> {
    use std::io::{Seek, SeekFrom};

    if member.range.length > MAX_DESCRIPTION {
        return Err(invalid(format!("'{}' is too large", member.name)));
    }
    let mut bytes = Vec::new();
    let mut read = || -> std::io::Result<()> {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(member.range.offset))?;
        file.take(member.range.length).read_to_end(&mut bytes)?;
        Ok(())
    };
    read().map_err(|err| invalid(format!("failed to read '{}': {err}", member.name)))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(crate) fn inspect_ova(source: &Source) -> CoreResult<ForeignMachine> {
    let members = members(source.path)?;
    let description = members
        .iter()
        .find(|member| member.name.to_ascii_lowercase().ends_with(".ovf"))
        .ok_or_else(|| invalid("the OVA contains no OVF description"))?;
    let text = read_member(source.path, description)?;
    let has_manifest = members.iter().any(|member| member.name.ends_with(".mf"));
    let mut machine = parse(&text, source.stem(), |label, name| {
        let member = members
            .iter()
            .find(|member| member.name == name)
            .ok_or_else(|| invalid(format!("disk '{name}' is missing from the OVA")))?;
        let found = image::inspect(source.path, Some(member.range))?;
        Ok(ForeignDisk {
            label: label.to_owned(),
            image: Some(ImportedImage {
                file: source.file.to_owned(),
                format: found.format,
                range: Some(member.range),
            }),
            virtual_bytes: found.virtual_bytes,
        })
    })?;
    if !has_manifest {
        machine.warn(NO_MANIFEST);
    }
    Ok(machine)
}

const NO_MANIFEST: &str = "there is no manifest, so damage to the disks cannot be detected";

pub(crate) fn inspect_ovf(source: &Source) -> CoreResult<ForeignMachine> {
    let text = source.read_text()?;
    let mut machine = parse(&text, source.stem(), |label, name| {
        source.sibling_disk(label, name)
    })?;
    if !source.path.with_extension("mf").exists() {
        machine.warn(NO_MANIFEST);
    }
    Ok(machine)
}

/// Attributes and elements are matched without their namespace, which differs between versions.
fn attribute<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.name() == name)
        .map(|attribute| attribute.value())
}

fn child_text<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.children()
        .find(|child| child.tag_name().name() == name)
        .and_then(|child| child.text())
        .map(str::trim)
}

fn elements<'a, 'input>(
    root: Node<'a, 'input>,
    name: &'static str,
) -> impl Iterator<Item = Node<'a, 'input>> {
    root.descendants()
        .filter(move |node| node.tag_name().name() == name)
}

/// `open` finds a disk by its label and file name.
fn parse(
    text: &str,
    fallback_name: &str,
    open: impl Fn(&str, &str) -> CoreResult<ForeignDisk>,
) -> CoreResult<ForeignMachine> {
    // DTDs are refused, and with them entity expansion.
    let options = ParsingOptions {
        allow_dtd: false,
        nodes_limit: 100_000,
    };
    let document = Document::parse_with_options(text, options)
        .map_err(|err| invalid(format!("the OVF description is not valid: {err}")))?;
    let mut systems = elements(document.root(), "VirtualSystem");
    let system = systems
        .next()
        .ok_or_else(|| invalid("the OVF describes no virtual machine"))?;
    if systems.next().is_some() {
        return Err(invalid(
            "the OVF describes several virtual machines, export them one by one",
        ));
    }

    let mut files = HashMap::new();
    for file in elements(document.root(), "File") {
        if let (Some(id), Some(href)) = (attribute(file, "id"), attribute(file, "href")) {
            let packed = attribute(file, "compression").is_some_and(|kind| kind != "identity");
            files.insert(id, (href, packed || attribute(file, "chunkSize").is_some()));
        }
    }
    let mut disk_files = HashMap::new();
    for disk in elements(document.root(), "Disk") {
        if attribute(disk, "parentRef").is_some() {
            return Err(invalid("the export contains snapshots, remove them first"));
        }
        if let Some(id) = attribute(disk, "diskId") {
            disk_files.insert(id, attribute(disk, "fileRef"));
        }
    }

    let name = child_text(system, "Name")
        .or_else(|| attribute(system, "id"))
        .unwrap_or(fallback_name);
    let mut machine = ForeignMachine::new(name);
    for item in system.descendants().filter(|node| {
        matches!(
            node.tag_name().name(),
            "Item" | "StorageItem" | "EthernetPortItem"
        )
    }) {
        let quantity = || child_text(item, "VirtualQuantity")?.parse::<u64>().ok();
        match child_text(item, "ResourceType") {
            Some(CPU) => {
                machine.vcpus = quantity().and_then(|count| u16::try_from(count).ok());
            }
            Some(MEMORY) => {
                let unit = child_text(item, "AllocationUnits").unwrap_or("byte * 2^20");
                machine.memory_mib = quantity().and_then(|size| to_mib(size, unit));
            }
            Some(ETHERNET) => {
                machine.add_nic(child_text(item, "Address"), child_text(item, "Connection"));
            }
            Some(DISK) => {
                let label = child_text(item, "ElementName").unwrap_or("disk");
                let resource = child_text(item, "HostResource").unwrap_or_default();
                // `ovf:/disk/vmdisk1` or, for a file without a disk entry, `ovf:/file/file1`.
                let id = resource.rsplit('/').next().unwrap_or_default();
                let file = if resource.contains("/file/") {
                    Some(id)
                } else {
                    let file = disk_files
                        .get(id)
                        .ok_or_else(|| invalid(format!("the OVF does not define disk '{id}'")))?;
                    *file
                };
                let Some(file) = file else {
                    machine.warn("an empty disk without a file was left out");
                    continue;
                };
                let (href, packed) = files
                    .get(file)
                    .ok_or_else(|| invalid(format!("the OVF does not define file '{file}'")))?;
                if *packed {
                    return Err(invalid(format!(
                        "disk '{href}' is compressed or split, export it without that option"
                    )));
                }
                let disk = open(label, href)?;
                if disk.image.as_ref().map(|image| image.format) == Some(ImageFormat::Raw) {
                    return Err(invalid(format!("disk '{href}' has an unknown format")));
                }
                machine.disks.push(disk);
            }
            _ => {}
        }
    }
    machine.guest_os = guest_os(system);
    machine.firmware = Some(firmware(system));
    Ok(machine)
}

/// Understands `byte * 2^20` as well as the older `MegaBytes`.
fn to_mib(size: u64, unit: &str) -> Option<u64> {
    let unit = unit.to_ascii_lowercase();
    let shift = match unit.rsplit_once("2^") {
        Some((_, exponent)) => exponent.trim().parse::<u32>().ok()?,
        None if unit.starts_with("giga") || unit == "gb" => 30,
        None if unit.starts_with("mega") || unit == "mb" => 20,
        None if unit.starts_with("kilo") || unit == "kb" => 10,
        None if unit.starts_with("byte") => 0,
        None => return None,
    };
    let bytes = u128::from(size).checked_shl(shift)?;
    u64::try_from(bytes >> 20).ok()
}

fn guest_os(system: Node) -> GuestOs {
    let section = elements(system, "OperatingSystemSection").next();
    let is_windows = section.is_some_and(|section| {
        let vmware_type = attribute(section, "osType").unwrap_or_default();
        let texts = section.descendants().filter_map(|node| node.text());
        texts
            .chain([vmware_type])
            .any(|text| text.to_ascii_lowercase().contains("windows"))
    });
    if is_windows {
        GuestOs::Windows
    } else {
        GuestOs::Linux
    }
}

fn firmware(system: Node) -> Firmware {
    let config = |wanted: &str| {
        elements(system, "Config")
            .find(|node| {
                attribute(*node, "key").is_some_and(|key| key.eq_ignore_ascii_case(wanted))
            })
            .and_then(|node| attribute(node, "value"))
    };
    // VirtualBox has its own extension.
    let virtual_box = elements(system, "Firmware").filter_map(|node| attribute(node, "type"));
    let is_efi = config("firmware")
        .into_iter()
        .chain(virtual_box)
        .any(|kind| kind.to_ascii_lowercase().starts_with("efi"));
    let secure_boot = config("bootOptions.efiSecureBootEnabled")
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    match (is_efi, secure_boot) {
        (false, _) => Firmware::Bios,
        (true, false) => Firmware::Uefi,
        (true, true) => Firmware::UefiSecureBoot,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VMWARE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Envelope xmlns="http://schemas.dmtf.org/ovf/envelope/1"
 xmlns:ovf="http://schemas.dmtf.org/ovf/envelope/1"
 xmlns:rasd="http://schemas.dmtf.org/wbem/wscim/1/cim-schema/2/CIM_ResourceAllocationSettingData"
 xmlns:vmw="http://www.vmware.com/schema/ovf">
 <References><File ovf:href="web-1.vmdk" ovf:id="file1" ovf:size="10"/></References>
 <DiskSection><Disk ovf:capacity="40" ovf:capacityAllocationUnits="byte * 2^30"
   ovf:diskId="vmdisk1" ovf:fileRef="file1"/></DiskSection>
 <VirtualSystem ovf:id="Web Server 1"><Name>Web Server 1</Name>
  <OperatingSystemSection ovf:id="112" vmw:osType="windows2019srv_64Guest"/>
  <VirtualHardwareSection>
   <Item><rasd:ResourceType>3</rasd:ResourceType>
    <rasd:VirtualQuantity>4</rasd:VirtualQuantity></Item>
   <Item><rasd:AllocationUnits>byte * 2^20</rasd:AllocationUnits>
    <rasd:ResourceType>4</rasd:ResourceType>
    <rasd:VirtualQuantity>8192</rasd:VirtualQuantity></Item>
   <Item><rasd:ElementName>Hard disk 1</rasd:ElementName>
    <rasd:HostResource>ovf:/disk/vmdisk1</rasd:HostResource>
    <rasd:ResourceType>17</rasd:ResourceType></Item>
   <Item><rasd:Address>00:50:56:AB:CD:EF</rasd:Address>
    <rasd:Connection>VM Network</rasd:Connection>
    <rasd:ResourceType>10</rasd:ResourceType></Item>
   <vmw:Config vmw:key="firmware" vmw:value="efi"/>
   <vmw:Config vmw:key="bootOptions.efiSecureBootEnabled" vmw:value="true"/>
  </VirtualHardwareSection></VirtualSystem></Envelope>"#;

    fn parse_with(text: &str) -> CoreResult<ForeignMachine> {
        parse(text, "fallback", |label, name| {
            assert_eq!(name, "web-1.vmdk");
            Ok(ForeignDisk {
                label: label.to_owned(),
                image: None,
                virtual_bytes: 1,
            })
        })
    }

    #[test]
    fn vmware_exports_are_understood() -> CoreResult<()> {
        let machine = parse_with(VMWARE)?;
        assert_eq!(machine.name, "Web-Server-1");
        assert_eq!(machine.vcpus, Some(4));
        assert_eq!(machine.memory_mib, Some(8192));
        assert_eq!(machine.guest_os, GuestOs::Windows);
        assert_eq!(machine.firmware, Some(Firmware::UefiSecureBoot));
        assert_eq!(machine.disks.len(), 1);
        let nic = machine.nics.first();
        assert_eq!(
            nic.and_then(|nic| nic.mac.as_deref()),
            Some("00:50:56:ab:cd:ef")
        );
        assert_eq!(
            nic.and_then(|nic| nic.network.as_deref()),
            Some("VM Network")
        );
        assert_eq!(to_mib(2, "GigaBytes"), Some(2048));
        assert_eq!(to_mib(u64::MAX, "byte * 2^90"), None);
        Ok(())
    }

    #[test]
    fn exports_that_cannot_be_read_are_refused() {
        for (from, to) in [
            ("ovf:size=\"10\"", "ovf:compression=\"gzip\""),
            ("ovf:size=\"10\"", "ovf:chunkSize=\"5\""),
            ("ovf:fileRef=\"file1\"", "ovf:parentRef=\"base\""),
            ("ovf:/disk/vmdisk1", "ovf:/disk/other"),
            ("</VirtualSystem>", "</VirtualSystem><VirtualSystem/>"),
            ("<Envelope", "<!DOCTYPE x [<!ENTITY a \"b\">]><Envelope"),
        ] {
            assert!(parse_with(&VMWARE.replace(from, to)).is_err(), "{to}");
        }
    }
}
