//! Virtual machine hardware, first-boot provisioning, and the reports a hypervisor returns.
//!
//! Every string here ends up in a QEMU option, a file name, or a guest configuration file, so
//! [`validate_vm`] and [`GuestProvisioning::validate`] accept small allowlists only.

use std::collections::HashSet;
use std::net::IpAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::network::{validate_auth_key, validate_login_server};
use crate::{CoreError, CoreResult, Workload, WorkloadKind};

/// PCIe slots reserved for network cards and passed-through devices, both present at boot and
/// attached later.
pub const PCI_SLOTS: usize = 12;
const MAX_DISKS: usize = 16;
const MAX_USB_DEVICES: usize = 8;
const MAX_FOLDERS: usize = 4;
/// Ports of the SATA controller that disks can use.
pub const SATA_PORTS: u16 = 6;
pub(crate) const MAX_DISK_GIB: u32 = 65_536;
pub(crate) const MAX_MEMORY_MIB: u64 = 16 * 1024 * 1024;
/// `virtio-mem` hands memory out in blocks of this size.
const MEMORY_BLOCK_MIB: u64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestOs {
    #[default]
    Linux,
    Windows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Firmware {
    Bios,
    Uefi,
    UefiSecureBoot,
}

/// Memory that can grow and shrink while the guest runs (`virtio-mem`). The workload's own memory
/// is the fixed part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DynamicMemory {
    /// Upper limit including the fixed part. This is what counts against the project quota.
    pub max_mib: u64,
    /// Size the guest should currently have, including the fixed part.
    pub target_mib: u64,
}

/// Controller a disk is connected to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskBus {
    #[default]
    VirtioScsi,
    /// For guests without virtio drivers, such as freshly imported ones. Slower, and disks cannot
    /// be attached or detached while the guest runs.
    Sata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NicModel {
    #[default]
    Virtio,
    /// For guests without virtio drivers.
    E1000e,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    Raw,
    Qcow2,
    Vmdk,
    Vhdx,
    Vhd,
    Vdi,
}

/// Part of a file, such as a member of an OVA archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRange {
    pub offset: u64,
    pub length: u64,
}

/// Disk image of another hypervisor in the import directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedImage {
    /// Relative path with `/`, see [`validate_import_path`].
    pub file: String,
    pub format: ImageFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<ByteRange>,
}

/// Where the initial content of a disk came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DiskSource {
    /// Copy of an image from the library.
    Image { name: String },
    /// Converted from another hypervisor.
    Import(ImportedImage),
    /// Disk of another workload.
    Clone {
        vmid: u32,
        workload_id: Uuid,
        disk_id: String,
        /// Pool the other disk was in at the time.
        pool: String,
        /// Shares unchanged blocks with the other disk, which must therefore stay as it is.
        linked: bool,
        /// The content is that of a snapshot instead of the current one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<String>,
    },
}

/// CPU a guest sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuModel {
    /// That of the host. Fastest, but the guest only moves between hosts with the same CPU while
    /// it runs.
    #[default]
    Host,
    /// What all processors of about the last ten years have in common (x86-64-v2 with AES).
    Portable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskSpec {
    /// `disk0`, `disk1`, ...
    pub id: String,
    pub size_gib: u32,
    pub pool: String,
    #[serde(default)]
    pub bus: DiskBus,
    /// `None` for a disk that was created empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<DiskSource>,
}

impl DiskSpec {
    /// Whether the disk shares its blocks with `disk_id` of `workload_id`.
    pub fn is_linked_to(&self, workload_id: Uuid, disk_id: Option<&str>) -> bool {
        matches!(
            &self.source,
            Some(DiskSource::Clone { workload_id: base, disk_id: base_disk, linked: true, .. })
                if *base == workload_id && disk_id.is_none_or(|disk| disk == base_disk)
        )
    }

    /// Records a finished move. The copy in the new pool no longer shares blocks with anything.
    pub fn moved_to(&mut self, new_pool: &str) {
        new_pool.clone_into(&mut self.pool);
        if let Some(DiskSource::Clone { linked, .. }) = &mut self.source {
            *linked = false;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum NicNetwork {
    /// Outbound NAT inside the QEMU process. Needs no host configuration.
    User,
    /// Answers to the guest like `User`, but leads nowhere: neither to the host, nor to other
    /// guests, nor to the outside.
    Isolated,
    /// Port on a host bridge.
    Bridge {
        bridge: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vlan: Option<u16>,
    },
}

impl NicNetwork {
    /// Whether the network is inside of the QEMU process.
    pub fn is_internal(&self) -> bool {
        matches!(self, Self::User | Self::Isolated)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NicSpec {
    /// `net0`, `net1`, ...
    pub id: String,
    /// Lowercase, colon separated.
    pub mac: String,
    #[serde(default)]
    pub model: NicModel,
    pub network: NicNetwork,
}

/// Host PCI device handed to the guest through VFIO: a whole GPU, or one SR-IOV virtual function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PciPassthrough {
    /// `pci0`, `pci1`, ...
    pub id: String,
    /// `0000:01:00.0`
    pub address: String,
    /// Kind of slice, such as `nvidia-63`: the guest gets a part of the device at `address`,
    /// which stays with the host and can serve other guests too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vgpu: Option<String>,
}

impl PciPassthrough {
    /// Name of the slice on the host, which is the same at every start of the workload.
    pub fn slice_id(&self, workload: Uuid) -> Option<Uuid> {
        let number = u128::from(disk_number(&self.id)) + 1;
        self.vgpu
            .as_ref()
            .map(|_| Uuid::from_u128(workload.as_u128() ^ number))
    }
}

/// Kinds of slices are directory names of the host.
pub fn validate_vgpu_kind(kind: &str) -> CoreResult<()> {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
    ensure(
        (1..=64).contains(&kind.len()) && kind.bytes().all(is_plain) && !kind.starts_with('.'),
        "the kind of a shared device has letters, digits, '-', '_', and '.'",
    )
}

/// Kind of slice a host device can be shared in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VgpuKind {
    /// `nvidia-63`
    pub id: String,
    /// What the driver calls it, such as `GRID T4-2Q`.
    pub name: String,
    /// How many more guests can get one.
    pub available: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbPassthrough {
    /// `usb0`, `usb1`, ...
    pub id: String,
    pub vendor_id: u16,
    pub product_id: u16,
}

/// Shared folder of the host that the guest mounts with virtiofs under the name of the share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderDevice {
    /// `fs0`, `fs1`, ...
    pub id: String,
    /// Name of a shared folder of the project on the host of the VM.
    pub share: String,
    /// Where the share is on the host. The server fills this in.
    #[serde(default)]
    pub path: PathBuf,
    /// The guest cannot change anything in it.
    #[serde(default)]
    pub read_only: bool,
}

/// A device that can be attached to and detached from a VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VmDevice {
    Disk(DiskSpec),
    Nic(NicSpec),
    Pci(PciPassthrough),
    Usb(UsbPassthrough),
    Folder(FolderDevice),
}

impl VmDevice {
    pub fn id(&self) -> &str {
        match self {
            Self::Disk(disk) => &disk.id,
            Self::Nic(nic) => &nic.id,
            Self::Pci(pci) => &pci.id,
            Self::Usb(usb) => &usb.id,
            Self::Folder(folder) => &folder.id,
        }
    }

    /// Whether the device belongs to the host, which only administrators may give away.
    pub fn is_host_device(&self) -> bool {
        matches!(self, Self::Pci(_) | Self::Usb(_))
    }
}

/// Hardware of a KVM virtual machine beyond the vCPUs and memory every workload has.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VmConfig {
    #[serde(default)]
    pub guest_os: GuestOs,
    #[serde(default)]
    pub cpu: CpuModel,
    /// `None` picks UEFI, with Secure Boot for shielded workloads.
    #[serde(default)]
    pub firmware: Option<Firmware>,
    /// Encrypts disks with LUKS. Always on for shielded workloads.
    #[serde(default)]
    pub encrypt_disks: bool,
    #[serde(default)]
    pub dynamic_memory: Option<DynamicMemory>,
    #[serde(default)]
    pub disks: Vec<DiskSpec>,
    #[serde(default)]
    pub nics: Vec<NicSpec>,
    #[serde(default)]
    pub pci_devices: Vec<PciPassthrough>,
    #[serde(default)]
    pub usb_devices: Vec<UsbPassthrough>,
    /// Shared folders of the host. They can only be changed while the VM is stopped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<FolderDevice>,
    /// Installation medium, booted while no disk is bootable.
    #[serde(default)]
    pub install_iso: Option<String>,
    /// Second medium, such as the virtio drivers for Windows setup.
    #[serde(default)]
    pub driver_iso: Option<String>,
    /// A golden image: never started or changed, only cloned.
    #[serde(default)]
    pub template: bool,
}

impl VmConfig {
    pub fn device(&self, id: &str) -> Option<VmDevice> {
        self.devices().find(|device| device.id() == id)
    }

    pub fn devices(&self) -> impl Iterator<Item = VmDevice> + '_ {
        let disks = self.disks.iter().cloned().map(VmDevice::Disk);
        let nics = self.nics.iter().cloned().map(VmDevice::Nic);
        let pci = self.pci_devices.iter().cloned().map(VmDevice::Pci);
        let usb = self.usb_devices.iter().cloned().map(VmDevice::Usb);
        let folders = self.folders.iter().cloned().map(VmDevice::Folder);
        disks.chain(nics).chain(pci).chain(usb).chain(folders)
    }

    pub fn add_device(&mut self, device: VmDevice) {
        match device {
            VmDevice::Disk(disk) => self.disks.push(disk),
            VmDevice::Nic(nic) => self.nics.push(nic),
            VmDevice::Pci(pci) => self.pci_devices.push(pci),
            VmDevice::Usb(usb) => self.usb_devices.push(usb),
            VmDevice::Folder(folder) => self.folders.push(folder),
        }
    }

    /// Replaces the device with the same id and type.
    pub fn replace_device(&mut self, device: &VmDevice) {
        fn replace<T: Clone>(items: &mut [T], new: &T, same: impl Fn(&T) -> bool) {
            for item in items.iter_mut().filter(|item| same(item)) {
                new.clone_into(item);
            }
        }
        match device {
            VmDevice::Disk(new) => replace(&mut self.disks, new, |old| old.id == new.id),
            VmDevice::Nic(new) => replace(&mut self.nics, new, |old| old.id == new.id),
            VmDevice::Pci(new) => replace(&mut self.pci_devices, new, |old| old.id == new.id),
            VmDevice::Usb(new) => replace(&mut self.usb_devices, new, |old| old.id == new.id),
            VmDevice::Folder(new) => replace(&mut self.folders, new, |old| old.id == new.id),
        }
    }

    pub fn remove_device(&mut self, id: &str) {
        self.disks.retain(|disk| disk.id != id);
        self.nics.retain(|nic| nic.id != id);
        self.pci_devices.retain(|pci| pci.id != id);
        self.usb_devices.retain(|usb| usb.id != id);
        self.folders.retain(|folder| folder.id != id);
    }

    /// First unused id of the form `<prefix><number>`.
    pub fn free_device_id(&self, prefix: &str) -> String {
        let used: HashSet<String> = self
            .devices()
            .map(|device| device.id().to_owned())
            .collect();
        (0..=used.len())
            .map(|index| format!("{prefix}{index}"))
            .find(|id| !used.contains(id))
            .unwrap_or_else(|| format!("{prefix}{}", used.len()))
    }
}

/// Random locally administered unicast MAC address.
pub fn generate_mac() -> String {
    let [a, b, c, d, e, ..] = *Uuid::new_v4().as_bytes();
    format!("02:{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}")
}

/// What a workload takes from its project quota.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceUsage {
    pub vcpus: u32,
    pub memory_mib: u64,
    pub storage_gib: u64,
}

impl Workload {
    pub fn vm_config(&self) -> VmConfig {
        self.vm.clone().unwrap_or_default()
    }

    pub fn firmware(&self) -> Firmware {
        let configured = self.vm.as_ref().and_then(|vm| vm.firmware);
        configured.unwrap_or(if self.shielded_vtpm {
            Firmware::UefiSecureBoot
        } else {
            Firmware::Uefi
        })
    }

    pub fn encrypts_disks(&self) -> bool {
        self.shielded_vtpm
            || self.vm.as_ref().is_some_and(|vm| vm.encrypt_disks)
            || self.root_disk().is_some_and(|disk| disk.encrypted)
    }

    pub fn resource_usage(&self) -> ResourceUsage {
        let vm = self.vm.as_ref();
        let max_memory = vm.and_then(|vm| vm.dynamic_memory).map(|mem| mem.max_mib);
        // Templates never run.
        let runs = !vm.is_some_and(|vm| vm.template);
        ResourceUsage {
            vcpus: if runs { u32::from(self.vcpus) } else { 0 },
            memory_mib: if runs {
                max_memory.unwrap_or(0).max(self.memory.to_mib())
            } else {
                0
            },
            storage_gib: vm
                .iter()
                .flat_map(|vm| &vm.disks)
                .map(|disk| disk.size_gib)
                .chain(self.root_disk().map(|disk| disk.size_gib))
                .map(u64::from)
                .sum(),
        }
    }
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Validation(message.into())
}

pub(crate) fn ensure(condition: bool, message: impl Into<String>) -> CoreResult<()> {
    if condition {
        Ok(())
    } else {
        Err(invalid(message))
    }
}

/// Validates the VM hardware of `workload`, which must already have valid basic fields.
pub fn validate_vm(workload: &Workload) -> CoreResult<()> {
    let Some(vm) = &workload.vm else {
        return Ok(());
    };
    ensure(
        workload.kind == WorkloadKind::KvmVm,
        "vm settings are only valid for kvm_vm workloads",
    )?;
    ensure(
        !workload.shielded_vtpm || workload.firmware() == Firmware::UefiSecureBoot,
        "shielded workloads require uefi_secure_boot firmware",
    )?;
    ensure(
        vm.disks.len() <= MAX_DISKS,
        format!("a VM can have at most {MAX_DISKS} disks"),
    )?;
    ensure(
        vm.nics.len() + vm.pci_devices.len() <= PCI_SLOTS,
        format!("a VM can have at most {PCI_SLOTS} network cards and PCI devices"),
    )?;
    ensure(
        vm.usb_devices.len() <= MAX_USB_DEVICES,
        format!("a VM can have at most {MAX_USB_DEVICES} USB devices"),
    )?;
    ensure(
        vm.folders.len() <= MAX_FOLDERS,
        format!("a VM can have at most {MAX_FOLDERS} shared folders"),
    )?;
    // The file server of a folder reads the memory of the guest, which it cannot follow while
    // that grows and shrinks.
    ensure(
        vm.folders.is_empty() || vm.dynamic_memory.is_none(),
        "a VM with dynamic memory cannot use shared folders",
    )?;
    let shares: HashSet<&str> = vm.folders.iter().map(|f| f.share.as_str()).collect();
    ensure(
        shares.len() == vm.folders.len(),
        "a shared folder can only be given to a VM once",
    )?;

    let mut ids = HashSet::new();
    for device in vm.devices() {
        validate_device(&device)?;
        ensure(
            ids.insert(device.id().to_owned()),
            format!("device id {} is used twice", device.id()),
        )?;
    }
    let macs: HashSet<&str> = vm.nics.iter().map(|nic| nic.mac.as_str()).collect();
    ensure(
        macs.len() == vm.nics.len(),
        "MAC addresses must be unique within a VM",
    )?;
    let addresses: HashSet<&str> = vm.pci_devices.iter().map(|p| p.address.as_str()).collect();
    ensure(
        addresses.len() == vm.pci_devices.len(),
        "a PCI device can only be attached once",
    )?;

    for iso in [&vm.install_iso, &vm.driver_iso].into_iter().flatten() {
        validate_iso_name(iso)?;
    }
    let base_mib = workload.memory.to_mib();
    ensure(base_mib <= MAX_MEMORY_MIB, "workload memory is too large")?;
    if let Some(memory) = vm.dynamic_memory {
        validate_dynamic_memory(base_mib, memory)?;
    }
    Ok(())
}

fn validate_dynamic_memory(base_mib: u64, memory: DynamicMemory) -> CoreResult<()> {
    ensure(
        [base_mib, memory.max_mib, memory.target_mib]
            .iter()
            .all(|mib| mib.is_multiple_of(MEMORY_BLOCK_MIB)),
        format!("dynamic memory sizes must be multiples of {MEMORY_BLOCK_MIB} MiB"),
    )?;
    ensure(
        memory.max_mib > base_mib && memory.max_mib <= MAX_MEMORY_MIB,
        "dynamic memory max_mib must be larger than the workload memory",
    )?;
    ensure(
        (base_mib..=memory.max_mib).contains(&memory.target_mib),
        format!(
            "memory target must be between {base_mib} and {} MiB",
            memory.max_mib
        ),
    )
}

fn validate_device(device: &VmDevice) -> CoreResult<()> {
    let prefix = match device {
        VmDevice::Disk(disk) => {
            ensure(
                (1..=MAX_DISK_GIB).contains(&disk.size_gib),
                format!("disk size must be between 1 and {MAX_DISK_GIB} GiB"),
            )?;
            validate_pool_name(&disk.pool)?;
            match &disk.source {
                Some(DiskSource::Image { name }) => validate_image_name(name)?,
                Some(DiskSource::Import(image)) => validate_import_path(&image.file)?,
                Some(DiskSource::Clone { pool, .. }) => validate_pool_name(pool)?,
                None => {}
            }
            ensure(
                disk.bus != DiskBus::Sata || disk_number(&disk.id) < SATA_PORTS,
                format!("only disk0 to disk{} can use SATA", SATA_PORTS - 1),
            )?;
            "disk"
        }
        VmDevice::Nic(nic) => {
            validate_mac(&nic.mac)?;
            if let NicNetwork::Bridge { bridge, vlan } = &nic.network {
                validate_interface_name(bridge)?;
                ensure(
                    vlan.is_none_or(|vlan| (1..=4094).contains(&vlan)),
                    "vlan must be between 1 and 4094",
                )?;
            }
            "net"
        }
        VmDevice::Pci(pci) => {
            validate_pci_address(&pci.address)?;
            if let Some(kind) = &pci.vgpu {
                validate_vgpu_kind(kind)?;
            }
            "pci"
        }
        VmDevice::Usb(_) => "usb",
        VmDevice::Folder(folder) => {
            crate::validate_share_name(&folder.share)?;
            if !folder.path.as_os_str().is_empty() {
                crate::share::validate_folder(&folder.path)?;
            }
            "fs"
        }
    };
    let number = device.id().strip_prefix(prefix).unwrap_or_default();
    ensure(
        (1..=2).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit()),
        format!("device id must be '{prefix}' followed by a number below 100"),
    )
}

/// Number at the end of a device id.
pub fn disk_number(id: &str) -> u16 {
    let digits = id.trim_start_matches(|c: char| !c.is_ascii_digit());
    digits.parse().unwrap_or(0)
}

/// Storage pool names are part of QEMU node names, which are limited to 31 characters.
pub fn validate_pool_name(name: &str) -> CoreResult<()> {
    ensure(
        (1..=16).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && name.bytes().next().is_some_and(|b| b != b'-'),
        "storage pool must be 1 to 16 lowercase letters, digits, or '-'",
    )
}

/// Linux interface names are limited to 15 characters.
pub fn validate_interface_name(name: &str) -> CoreResult<()> {
    ensure(
        (1..=15).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            && name
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric()),
        "bridge must be a valid interface name of at most 15 characters",
    )
}

/// Accepts canonical `domain:bus:device.function` addresses in lowercase hex.
pub fn validate_pci_address(address: &str) -> CoreResult<()> {
    let bytes = address.as_bytes();
    let valid = bytes.len() == 12
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b':',
            10 => *byte == b'.',
            11 => (b'0'..=b'7').contains(byte),
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        });
    ensure(valid, "PCI address must look like 0000:01:00.0")
}

pub(crate) fn validate_mac(mac: &str) -> CoreResult<()> {
    let octets: Vec<&str> = mac.split(':').collect();
    let well_formed = octets.len() == 6
        && octets.iter().all(|octet| {
            octet.len() == 2
                && octet
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        });
    // The lowest bit of the first octet marks multicast addresses.
    let unicast = octets
        .first()
        .and_then(|octet| u8::from_str_radix(octet, 16).ok())
        .is_some_and(|first| first & 1 == 0);
    ensure(
        well_formed && unicast && mac != "00:00:00:00:00:00",
        "MAC address must be a lowercase unicast address like 02:00:00:00:00:01",
    )
}

pub fn validate_iso_name(name: &str) -> CoreResult<()> {
    validate_file_name(name, "ISO")?;
    ensure(name.ends_with(".iso"), "ISO name must end with .iso")
}

/// Name of a disk image in the library.
pub fn validate_image_name(name: &str) -> CoreResult<()> {
    validate_file_name(name, "image")
}

/// Relative path in the import directory: a file name, or a directory and a file name. Unlike in
/// the library, names chosen by other hypervisors have to be accepted, so spaces are allowed.
pub fn validate_import_path(path: &str) -> CoreResult<()> {
    let is_name = |name: &str| {
        (1..=200).contains(&name.len())
            && name.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b'.' | b'_' | b'-' | b' ' | b'(' | b')' | b'+')
            })
            && name
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric())
    };
    let names: Vec<&str> = path.split('/').collect();
    ensure(
        names.len() <= 2 && names.iter().all(|name| is_name(name)),
        "import path must be a file name of ASCII letters, digits, spaces, or '._-()+', \
         optionally with one directory in front",
    )
}

/// Plain file name inside a library directory. It cannot contain separators or start with a dot,
/// so it never leaves that directory.
fn validate_file_name(name: &str, label: &str) -> CoreResult<()> {
    ensure(
        (1..=128).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            && name
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric()),
        format!("{label} must be a file name of ASCII letters, digits, '.', '_' or '-'"),
    )
}

/// Fixed address of the first network card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticNetwork {
    pub address: IpAddr,
    pub prefix_len: u8,
    pub gateway: Option<IpAddr>,
    #[serde(default)]
    pub nameservers: Vec<IpAddr>,
}

#[derive(Clone)]
pub struct TailscaleJoin {
    pub auth_key: Zeroizing<String>,
    /// Headscale or another control server. `None` uses Tailscale's own.
    pub login_server: Option<String>,
}

/// Windows Setup answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowsSetup {
    /// Position of the edition on the installation medium, starting at 1.
    #[serde(default = "default_image_index")]
    pub image_index: u32,
    #[serde(default)]
    pub product_key: Option<String>,
    #[serde(default = "default_locale")]
    pub locale: String,
    #[serde(default = "default_time_zone")]
    pub time_zone: String,
}

fn default_image_index() -> u32 {
    1
}

fn default_locale() -> String {
    "en-US".to_owned()
}

fn default_time_zone() -> String {
    "UTC".to_owned()
}

impl Default for WindowsSetup {
    fn default() -> Self {
        Self {
            image_index: default_image_index(),
            product_key: None,
            locale: default_locale(),
            time_zone: default_time_zone(),
        }
    }
}

/// First-boot configuration with its secrets in plain text. Deliberately neither `Debug` nor
/// `Serialize`, so it cannot end up in logs or the state store.
#[derive(Clone)]
pub struct GuestProvisioning {
    pub admin_user: String,
    pub admin_password: Option<Zeroizing<String>>,
    pub ssh_authorized_keys: Vec<String>,
    pub network: Option<StaticNetwork>,
    pub tailscale: Option<TailscaleJoin>,
    pub windows: WindowsSetup,
}

impl GuestProvisioning {
    /// Checks everything that does not depend on the kind of guest.
    pub fn validate_values(&self) -> CoreResult<()> {
        let user = &self.admin_user;
        ensure(
            (1..=20).contains(&user.len())
                && user
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                && user.bytes().next().is_some_and(|b| b.is_ascii_alphabetic()),
            "admin_user must be 1 to 20 letters, digits, '_' or '-', starting with a letter",
        )?;
        if let Some(password) = &self.admin_password {
            ensure(
                (8..=127).contains(&password.chars().count())
                    && !password.chars().any(char::is_control),
                "guest password must be 8 to 127 characters without control characters",
            )?;
        }
        ensure(
            self.ssh_authorized_keys.len() <= 32,
            "at most 32 SSH keys are supported",
        )?;
        for key in &self.ssh_authorized_keys {
            validate_ssh_public_key(key)?;
        }
        if let Some(network) = &self.network {
            validate_static_network(network)?;
        }
        if let Some(tailscale) = &self.tailscale {
            validate_tailscale(tailscale)?;
        }
        Ok(())
    }

    /// Checks the settings for a virtual machine.
    pub fn validate(&self, guest_os: GuestOs) -> CoreResult<()> {
        self.validate_values()?;
        match guest_os {
            GuestOs::Linux => ensure(
                self.admin_password.is_some() || !self.ssh_authorized_keys.is_empty(),
                "provisioning needs an SSH key or a password, or nobody could log in",
            ),
            GuestOs::Windows => {
                ensure(
                    self.admin_password.is_some(),
                    "Windows provisioning needs a password",
                )?;
                // Accepting them would suggest that they work.
                ensure(
                    self.ssh_authorized_keys.is_empty() && self.network.is_none(),
                    "SSH keys and static addresses are not supported for Windows guests",
                )?;
                validate_windows_setup(&self.windows)
            }
        }
    }
}

fn validate_ssh_public_key(key: &str) -> CoreResult<()> {
    let known_type = ["ssh-ed25519 ", "ssh-rsa ", "ecdsa-sha2-", "sk-"]
        .iter()
        .any(|prefix| key.starts_with(prefix));
    ensure(
        known_type && key.len() <= 8192 && !key.chars().any(char::is_control),
        "ssh_authorized_keys must be single-line OpenSSH public keys",
    )
}

pub(crate) fn validate_static_network(network: &StaticNetwork) -> CoreResult<()> {
    let max_prefix = if network.address.is_ipv4() { 32 } else { 128 };
    ensure(
        (1..=max_prefix).contains(&network.prefix_len),
        format!("prefix_len must be between 1 and {max_prefix}"),
    )?;
    ensure(
        network
            .gateway
            .is_none_or(|gateway| gateway.is_ipv4() == network.address.is_ipv4()),
        "gateway and address must be of the same IP version",
    )?;
    ensure(
        network.nameservers.len() <= 8,
        "at most 8 nameservers are supported",
    )
}

fn validate_tailscale(tailscale: &TailscaleJoin) -> CoreResult<()> {
    validate_auth_key(&tailscale.auth_key)?;
    match &tailscale.login_server {
        Some(server) => validate_login_server(server),
        None => Ok(()),
    }
}

fn validate_windows_setup(setup: &WindowsSetup) -> CoreResult<()> {
    ensure(
        (1..=64).contains(&setup.image_index),
        "image_index must be between 1 and 64",
    )?;
    if let Some(key) = &setup.product_key {
        let groups: Vec<&str> = key.split('-').collect();
        ensure(
            groups.len() == 5
                && groups
                    .iter()
                    .all(|g| g.len() == 5 && g.bytes().all(|b| b.is_ascii_alphanumeric())),
            "product_key must have the form XXXXX-XXXXX-XXXXX-XXXXX-XXXXX",
        )?;
    }
    ensure(
        (2..=16).contains(&setup.locale.len())
            && setup
                .locale
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "locale must look like en-US",
    )?;
    ensure(
        (1..=64).contains(&setup.time_zone.len())
            && setup.time_zone.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'-' | b'+' | b'(' | b')')
            }),
        "time_zone must be a Windows time zone name",
    )
}

/// What a disk move did when it was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskMoveStart {
    /// The VM is running and its disk is being mirrored in the background.
    Mirroring,
    /// The VM was stopped and the disk is already at its destination.
    Completed,
}

/// Progress of a disk being mirrored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskMoveProgress {
    pub done_bytes: u64,
    pub total_bytes: u64,
    /// Source and destination are in sync, so the move can be finished.
    pub ready: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageKind {
    Directory,
    Zfs,
    LvmThin,
    CephRbd,
}

/// Storage pool and how full it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoragePoolStatus {
    pub name: String,
    pub kind: StorageKind,
    /// The sizes are zero if the pool cannot be reached.
    pub online: bool,
    pub total_bytes: u64,
    pub available_bytes: u64,
    /// Other hosts with a pool of this name see the same content.
    #[serde(default)]
    pub shared: bool,
    /// Known after a few days, on hosts that keep a history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forecast: Option<crate::StorageForecast>,
}

impl StoragePoolStatus {
    pub fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.available_bytes)
    }
}

/// What a storage pool can do, measured with `fio` past all caches of the host.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PoolBenchmark {
    /// Large blocks one after the other.
    pub sequential_read_mib_per_sec: f64,
    pub sequential_write_mib_per_sec: f64,
    /// Blocks of 4 KiB all over the place.
    pub random_read_iops: f64,
    pub random_write_iops: f64,
    /// 99 percent of the random reads and writes took less time than this.
    pub random_read_p99_ms: f64,
    pub random_write_p99_ms: f64,
}

/// Network interface as reported by the guest agent. The guest controls the content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestInterface {
    pub name: String,
    pub mac: Option<String>,
    pub addresses: Vec<String>,
}

/// Host PCI device as seen by the hypervisor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPciDevice {
    pub address: String,
    pub vendor_id: String,
    pub device_id: String,
    pub class: String,
    pub driver: Option<String>,
    /// Devices of one group can only be passed through together. `None` without an IOMMU.
    pub iommu_group: Option<u32>,
    pub is_virtual_function: bool,
    /// Virtual functions the device supports, `0` without SR-IOV.
    pub sriov_total_vfs: u16,
    pub sriov_active_vfs: u16,
    /// Slices the device can be shared in. Empty for most devices.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vgpu_kinds: Vec<VgpuKind>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemorySpec, MemoryUnit, WorkloadStatus};

    fn workload(vm: VmConfig) -> Workload {
        Workload {
            id: Uuid::new_v4(),
            vmid: 100,
            project_id: "prod".to_owned(),
            name: "vm".to_owned(),
            kind: WorkloadKind::KvmVm,
            status: WorkloadStatus::Stopped,
            node: "node".to_owned(),
            vcpus: 2,
            memory: MemorySpec {
                value: 1,
                unit: MemoryUnit::Gb,
            },
            ip_address: None,
            tailscale_dns: None,
            shielded_vtpm: false,
            vm: Some(vm),
            container: None,
            stack: None,
            network_policy: Default::default(),
            cpu_control: Default::default(),
            migration: None,
            labels: Default::default(),
            revision: 0,
        }
    }

    fn disk(id: &str) -> DiskSpec {
        DiskSpec {
            id: id.to_owned(),
            size_gib: 10,
            pool: "local".to_owned(),
            bus: DiskBus::VirtioScsi,
            source: Some(DiskSource::Image {
                name: "debian-13.qcow2".to_owned(),
            }),
        }
    }

    fn nic(id: &str, network: NicNetwork) -> NicSpec {
        NicSpec {
            id: id.to_owned(),
            mac: generate_mac(),
            model: NicModel::Virtio,
            network,
        }
    }

    fn full_config() -> VmConfig {
        VmConfig {
            dynamic_memory: Some(DynamicMemory {
                max_mib: 4096,
                target_mib: 2048,
            }),
            disks: vec![disk("disk0"), disk("disk1")],
            nics: vec![
                nic("net0", NicNetwork::User),
                nic(
                    "net1",
                    NicNetwork::Bridge {
                        bridge: "vmbr0".to_owned(),
                        vlan: Some(20),
                    },
                ),
            ],
            pci_devices: vec![PciPassthrough {
                id: "pci0".to_owned(),
                address: "0000:01:00.0".to_owned(),
                vgpu: None,
            }],
            usb_devices: vec![UsbPassthrough {
                id: "usb0".to_owned(),
                vendor_id: 0x1050,
                product_id: 0x0407,
            }],
            install_iso: Some("debian.iso".to_owned()),
            ..VmConfig::default()
        }
    }

    #[test]
    fn valid_hardware_is_accepted_and_counted() {
        let workload = workload(full_config());
        assert!(validate_vm(&workload).is_ok());
        assert_eq!(
            workload.resource_usage(),
            ResourceUsage {
                vcpus: 2,
                memory_mib: 4096,
                storage_gib: 20,
            }
        );
    }

    #[test]
    fn untrusted_hardware_fields_are_rejected() {
        let mutations: [fn(&mut VmConfig); 18] = [
            |vm| vm.disks.iter_mut().for_each(|d| d.id = "disk0".to_owned()),
            |vm| {
                vm.disks
                    .iter_mut()
                    .for_each(|d| d.pool = "../etc".to_owned())
            },
            |vm| vm.disks.iter_mut().for_each(|d| d.size_gib = 0),
            |vm| {
                vm.disks.iter_mut().for_each(|d| {
                    d.source = Some(DiskSource::Image {
                        name: "../../etc/shadow".to_owned(),
                    })
                })
            },
            |vm| {
                vm.nics
                    .iter_mut()
                    .for_each(|n| n.mac = "02:00:00:00:00:01".to_owned())
            },
            |vm| {
                vm.nics
                    .iter_mut()
                    .take(1)
                    .for_each(|n| n.mac = "01:00:00:00:00:01".to_owned())
            },
            |vm| {
                vm.nics
                    .iter_mut()
                    .take(1)
                    .for_each(|n| n.mac.push_str(",x=y"))
            },
            |vm| {
                vm.nics
                    .push(nic("net2", bridge_network("br0,script=/tmp/x", None)))
            },
            |vm| {
                vm.nics
                    .push(nic("net2", bridge_network("vmbr0", Some(4095))))
            },
            |vm| vm.nics.push(nic("eth0", NicNetwork::User)),
            |vm| {
                vm.pci_devices
                    .iter_mut()
                    .for_each(|p| p.address = "0000:01:00.8".to_owned())
            },
            |vm| {
                vm.pci_devices.push(PciPassthrough {
                    id: "pci1".to_owned(),
                    address: "0000:01:00.0".to_owned(),
                    vgpu: None,
                })
            },
            |vm| {
                vm.pci_devices
                    .iter_mut()
                    .for_each(|p| p.vgpu = Some("../nvidia".to_owned()))
            },
            |vm| vm.install_iso = Some("/etc/passwd".to_owned()),
            |vm| vm.driver_iso = Some("..iso".to_owned()),
            |vm| {
                vm.dynamic_memory = Some(DynamicMemory {
                    max_mib: 1024,
                    target_mib: 1024,
                })
            },
            |vm| {
                vm.dynamic_memory = Some(DynamicMemory {
                    max_mib: 2048,
                    target_mib: 1025,
                })
            },
            |vm| vm.nics = (0..13).map(|i| user_nic(&format!("net{i}"))).collect(),
        ];
        for (index, mutate) in mutations.iter().enumerate() {
            let mut vm = full_config();
            mutate(&mut vm);
            assert!(validate_vm(&workload(vm)).is_err(), "mutation {index}");
        }
    }

    fn bridge_network(bridge: &str, vlan: Option<u16>) -> NicNetwork {
        NicNetwork::Bridge {
            bridge: bridge.to_owned(),
            vlan,
        }
    }

    fn user_nic(id: &str) -> NicSpec {
        nic(id, NicNetwork::User)
    }

    #[test]
    fn shielding_implies_secure_boot_and_encryption() {
        let mut shielded = workload(VmConfig::default());
        assert_eq!(shielded.firmware(), Firmware::Uefi);
        assert!(!shielded.encrypts_disks());

        shielded.shielded_vtpm = true;
        assert_eq!(shielded.firmware(), Firmware::UefiSecureBoot);
        assert!(shielded.encrypts_disks());
        assert!(validate_vm(&shielded).is_ok());

        shielded.vm = Some(VmConfig {
            firmware: Some(Firmware::Bios),
            ..VmConfig::default()
        });
        assert!(validate_vm(&shielded).is_err());
        shielded.shielded_vtpm = false;
        shielded.kind = WorkloadKind::LxcCt;
        assert!(validate_vm(&shielded).is_err());
    }

    #[test]
    fn device_ids_fill_gaps() {
        let mut vm = full_config();
        assert_eq!(vm.free_device_id("disk"), "disk2");
        vm.remove_device("disk0");
        assert_eq!(vm.free_device_id("disk"), "disk0");
        assert!(vm.device("disk0").is_none());
        assert!(vm.device("usb0").is_some_and(|d| d.is_host_device()));
    }

    #[test]
    fn provisioning_rejects_injection_and_lockout() {
        let valid = || GuestProvisioning {
            admin_user: "ops".to_owned(),
            admin_password: Some(Zeroizing::new("correct horse".to_owned())),
            ssh_authorized_keys: vec!["ssh-ed25519 AAAA ops@host".to_owned()],
            network: None,
            tailscale: Some(TailscaleJoin {
                auth_key: Zeroizing::new("tskey-auth-abc123".to_owned()),
                login_server: Some("https://headscale.example.com".to_owned()),
            }),
            windows: WindowsSetup::default(),
        };
        assert!(valid().validate(GuestOs::Linux).is_ok());
        // SSH keys would silently not work.
        assert!(valid().validate(GuestOs::Windows).is_err());

        let mutations: [fn(&mut GuestProvisioning); 6] = [
            |p| p.admin_user = "ops; reboot".to_owned(),
            |p| p.admin_password = Some(Zeroizing::new("line\nbreak123".to_owned())),
            |p| p.ssh_authorized_keys = vec!["ssh-rsa AAAA\nssh-rsa BBBB".to_owned()],
            |p| {
                p.admin_password = None;
                p.ssh_authorized_keys.clear();
            },
            |p| {
                p.tailscale = Some(TailscaleJoin {
                    auth_key: Zeroizing::new("tskey $(reboot)".to_owned()),
                    login_server: None,
                })
            },
            |p| {
                p.tailscale = Some(TailscaleJoin {
                    auth_key: Zeroizing::new("tskey-auth-abc123".to_owned()),
                    login_server: Some("http://plain.example.com".to_owned()),
                })
            },
        ];
        for (index, mutate) in mutations.iter().enumerate() {
            let mut provisioning = valid();
            mutate(&mut provisioning);
            assert!(
                provisioning.validate(GuestOs::Linux).is_err(),
                "mutation {index}"
            );
        }
    }
}
