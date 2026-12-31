//! QEMU command line, block device, and hot-plug argument construction.
//!
//! Everything here is a pure function of validated input, so the exact arguments are testable
//! without QEMU.

use std::path::{Path, PathBuf};

use serde_json::Value;
use uuid::Uuid;
use whiter_core::vm::{PCI_SLOTS, disk_number};
use whiter_core::{
    CoreError, CoreResult, CpuModel, DiskBus, DiskSpec, DynamicMemory, Firmware, FolderDevice,
    GuestOs, MachineLayout, NicModel, NicSpec, PciPassthrough, UsbPassthrough, Workload,
};
use whiter_storage::{KEY_SECRET, path_text};

use whiter_core::json::object;

pub const VIRTIO_MEM_ID: &str = "vmem0";
/// Passes the clipboard on to the agent for desktops in the guest.
pub const CLIPBOARD_ID: &str = "clipboard-chr";
const SOUND_ID: &str = "sound0";
/// Memory of a guest with shared folders, which their file servers read and write.
const SHARED_MEMORY_ID: &str = "mem0";
const MIB: u64 = 1024 * 1024;
/// x86-64-v2 with AES. Fails to start on hosts that lack a part of it.
const PORTABLE_CPU: &str =
    "qemu64,+cx16,+lahf-lm,+popcnt,+pni,+sse4.1,+sse4.2,+ssse3,+aes,-svm,enforce";
const WINDOWS_CPU_HINTS: &str = ",hv-relaxed,hv-vapic,hv-spinlocks=0x1fff,hv-time";

/// Files and sockets of one VM.
#[derive(Debug, Clone)]
pub struct VmPaths {
    pub dir: PathBuf,
}

impl VmPaths {
    pub fn qmp_socket(&self) -> PathBuf {
        self.dir.join("qmp.sock")
    }
    pub fn agent_socket(&self) -> PathBuf {
        self.dir.join("agent.sock")
    }
    /// Serial console. It accepts one connection at a time.
    pub fn serial_socket(&self) -> PathBuf {
        self.dir.join("serial.sock")
    }
    pub fn vnc_socket(&self) -> PathBuf {
        self.dir.join("vnc.sock")
    }
    pub fn tpm_socket(&self) -> PathBuf {
        self.dir.join("tpm.sock")
    }
    pub fn tpm_state(&self) -> PathBuf {
        self.dir.join("tpm")
    }
    pub fn tpm_pid(&self) -> PathBuf {
        self.dir.join("tpm.pid")
    }
    /// Where the file server of a shared folder waits for QEMU.
    pub fn folder_socket(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.sock"))
    }
    pub fn folder_pid(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.pid"))
    }
    pub fn folder_log(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.log"))
    }
    pub fn pid_file(&self) -> PathBuf {
        self.dir.join("qemu.pid")
    }
    pub fn log_file(&self) -> PathBuf {
        self.dir.join("qemu.log")
    }
    /// UEFI variables of this VM.
    pub fn firmware_vars(&self) -> PathBuf {
        self.dir.join("firmware-vars.fd")
    }
    /// First-boot configuration with secrets.
    pub fn seed_image(&self) -> PathBuf {
        self.dir.join("seed.iso")
    }
    pub fn incoming_memory(&self) -> PathBuf {
        self.dir.join("memory.in")
    }
    pub fn incoming_disks(&self) -> PathBuf {
        self.dir.join("disks.in")
    }
    /// Leads to the other host while a VM moves.
    pub fn outgoing(&self, channel: &str) -> PathBuf {
        self.dir.join(format!("{channel}.out"))
    }
    /// Serves the disks as they were when an export began.
    pub fn export_socket(&self) -> PathBuf {
        self.dir.join("disks.then")
    }
    /// Keeps what the guest overwrites during an export.
    pub fn scratch(&self, disk: &str) -> PathBuf {
        self.dir.join(format!("{disk}.scratch"))
    }
    /// Lists the network cards with NAT of the running VM in the order they were added.
    pub fn nats(&self) -> PathBuf {
        self.dir.join("nats")
    }
    /// Exists while the guest pauses for a snapshot.
    pub fn pause_marker(&self) -> PathBuf {
        self.dir.join("paused")
    }
    /// Exists while the workload is isolated.
    pub fn isolation_marker(&self) -> PathBuf {
        self.dir.join("isolated")
    }
}

/// How a network card reaches the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NicBackend {
    User,
    /// Name of an existing tap interface.
    Tap {
        interface: String,
        vhost: bool,
        /// Largest packet of the network, if it is not the usual one.
        mtu: Option<u16>,
    },
}

/// Host-side resources the caller has already resolved and prepared.
#[derive(Debug, Clone, Default)]
pub struct LaunchPlan {
    /// Firmware image. `None` boots with the SeaBIOS built into QEMU.
    pub firmware_code: Option<PathBuf>,
    /// Disks with the description of their volume, whose node has the name from [`node_name`].
    pub disks: Vec<(DiskSpec, Value)>,
    pub nics: Vec<(NicSpec, Option<NicBackend>)>,
    /// Cards with NAT in the order QEMU has to know them, see [`MachineLayout::nats`].
    pub nats: Vec<String>,
    pub install_iso: Option<PathBuf>,
    pub driver_iso: Option<PathBuf>,
    pub rescue_iso: Option<PathBuf>,
    pub seed_image: Option<PathBuf>,
    /// The QEMU process reads the workload key from its standard input.
    pub key_on_stdin: bool,
    /// See [`MachineLayout::has_media`].
    pub has_media: bool,
    /// The guest arrives from another host, whose virtual hardware has to be the same.
    pub incoming: Option<MachineLayout>,
}

/// QEMU splits option strings at commas and reads a doubled comma as a literal one.
fn option_path(path: &Path) -> CoreResult<String> {
    Ok(path_text(path)?.replace(',', ",,"))
}

/// Node names identify the image, so source and destination of a move can coexist.
pub fn node_name(disk_id: &str, pool: &str) -> String {
    format!("{disk_id}.{pool}")
}

/// `device_add` arguments of a disk. Its place on the controller follows from its id, so it stays
/// the same across restarts.
pub fn disk_device(disk: &DiskSpec) -> Value {
    let number = disk_number(&disk.id);
    let (driver, bus, lun) = match disk.bus {
        DiskBus::VirtioScsi => ("scsi-hd", "scsi0.0".to_owned(), Some(number)),
        DiskBus::Sata => ("ide-hd", format!("sata0.{number}"), None),
    };
    let mut device = object([
        ("driver", Value::from(driver)),
        ("id", Value::from(disk.id.as_str())),
        ("bus", Value::from(bus)),
        ("drive", Value::from(node_name(&disk.id, &disk.pool))),
        ("bootindex", Value::from(number.saturating_add(10))),
    ]);
    if let (Some(lun), Some(entries)) = (lun, device.as_object_mut()) {
        entries.insert("lun".to_owned(), Value::from(lun));
    }
    device
}

/// Name of a hot-plug port.
pub fn pci_port(slot: usize) -> String {
    format!("hp{slot}")
}

pub fn nic_backend(nic: &NicSpec, backend: &NicBackend) -> Value {
    let id = Value::from(host_net_id(nic));
    match backend {
        NicBackend::User => object([
            ("type", Value::from("user")),
            ("id", id),
            (
                "restrict",
                Value::from(nic.network == whiter_core::NicNetwork::Isolated),
            ),
        ]),
        NicBackend::Tap {
            interface, vhost, ..
        } => object([
            ("type", Value::from("tap")),
            ("id", id),
            ("ifname", Value::from(interface.as_str())),
            ("script", Value::from("no")),
            ("downscript", Value::from("no")),
            ("vhost", Value::from(*vhost)),
        ]),
    }
}

/// Stands in for a card with NAT that the VM had once, until QEMU has numbered the others.
pub fn nat_gap(number: usize) -> String {
    format!("gap-{number}")
}

pub fn host_net_id(nic: &NicSpec) -> String {
    format!("host-{}", nic.id)
}

pub fn nic_device(nic: &NicSpec, backend: &NicBackend, port: &str) -> Value {
    let driver = match nic.model {
        NicModel::Virtio => "virtio-net-pci",
        NicModel::E1000e => "e1000e",
    };
    let mut device = object([
        ("driver", Value::from(driver)),
        ("id", Value::from(nic.id.as_str())),
        ("netdev", Value::from(host_net_id(nic))),
        ("mac", Value::from(nic.mac.as_str())),
        ("bus", Value::from(port)),
    ]);
    // Others have no way to tell the guest.
    if let (NicBackend::Tap { mtu: Some(mtu), .. }, NicModel::Virtio) = (backend, nic.model)
        && let Some(entries) = device.as_object_mut()
    {
        entries.insert("host_mtu".to_owned(), Value::from(*mtu));
    }
    device
}

/// Where the kernel shows the slices of shared devices.
pub const SLICES: &str = "/sys/bus/mdev/devices";

/// A whole host device, or the slice of one that `workload` has.
pub fn pci_device(pci: &PciPassthrough, port: &str, workload: Uuid) -> Value {
    let source = match pci.slice_id(workload) {
        Some(slice) => ("sysfsdev", Value::from(format!("{SLICES}/{slice}"))),
        None => ("host", Value::from(pci.address.as_str())),
    };
    object([
        ("driver", Value::from("vfio-pci")),
        ("id", Value::from(pci.id.as_str())),
        source,
        ("bus", Value::from(port)),
    ])
}

pub fn usb_device(usb: &UsbPassthrough) -> Value {
    object([
        ("driver", Value::from("usb-host")),
        ("id", Value::from(usb.id.as_str())),
        ("bus", Value::from("xhci.0")),
        ("vendorid", Value::from(usb.vendor_id)),
        ("productid", Value::from(usb.product_id)),
    ])
}

/// Arguments (without the program name) of the file server that offers a shared folder to the
/// guest. It serves one guest and ends with it.
pub fn folder_server_arguments(folder: &FolderDevice, paths: &VmPaths) -> CoreResult<Vec<String>> {
    if folder.path.as_os_str().is_empty() {
        return Err(CoreError::Validation(format!(
            "the shared folder {} has no place on this host",
            folder.share
        )));
    }
    let mut args = vec![
        "--socket-path".to_owned(),
        path_text(&paths.folder_socket(&folder.id))?.to_owned(),
        "--shared-dir".to_owned(),
        path_text(&folder.path)?.to_owned(),
        // Its own view of the files, in which only the folder exists.
        "--sandbox".to_owned(),
        "namespace".to_owned(),
    ];
    if folder.read_only {
        args.push("--readonly".to_owned());
    }
    Ok(args)
}

/// Bytes `virtio-mem` should currently provide on top of the fixed memory.
pub fn requested_memory(base_mib: u64, memory: DynamicMemory) -> u64 {
    memory
        .target_mib
        .saturating_sub(base_mib)
        .saturating_mul(MIB)
}

struct Arguments(Vec<String>);

impl Arguments {
    fn flag(&mut self, name: &str) {
        self.0.push(name.to_owned());
    }

    fn option(&mut self, name: &str, value: impl Into<String>) {
        self.0.push(name.to_owned());
        self.0.push(value.into());
    }

    fn socket(&mut self, id: &str, path: &Path) -> CoreResult<()> {
        self.option(
            "-chardev",
            format!(
                "socket,id={id},path={},server=on,wait=off",
                option_path(path)?
            ),
        );
        Ok(())
    }

    /// Read-only optical drive on SATA port `port`, which every installer can read.
    fn cdrom(&mut self, id: &str, port: u8, iso: &Path, boot_index: Option<u8>) -> CoreResult<()> {
        let node = format!("{id}-medium");
        let blockdev = object([
            ("driver", Value::from("raw")),
            ("node-name", Value::from(node.as_str())),
            ("read-only", Value::from(true)),
            (
                "file",
                object([
                    ("driver", Value::from("file")),
                    ("filename", Value::from(path_text(iso)?)),
                    ("read-only", Value::from(true)),
                ]),
            ),
        ]);
        self.option("-blockdev", blockdev.to_string());
        let boot = boot_index.map_or_else(String::new, |index| format!(",bootindex={index}"));
        self.option(
            "-device",
            format!("ide-cd,id={id},bus=ide.{port},drive={node}{boot}"),
        );
        Ok(())
    }
}

/// Name of the virtual hardware. It comes from another host if the guest does.
fn machine_type(plan: &LaunchPlan) -> CoreResult<&str> {
    let Some(layout) = &plan.incoming else {
        return Ok("q35");
    };
    let name = layout.machine.as_str();
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_');
    if name.starts_with("pc-q35-") && name.len() <= 64 && name.bytes().all(is_plain) {
        return Ok(name);
    }
    Err(CoreError::Validation(
        "the other host uses unknown virtual hardware".to_owned(),
    ))
}

/// Complete argument list (without the program name) for starting `workload`.
pub fn qemu_arguments(
    workload: &Workload,
    plan: &LaunchPlan,
    paths: &VmPaths,
) -> CoreResult<Vec<String>> {
    let vm = workload.vm_config();
    let secure_boot = workload.firmware() == Firmware::UefiSecureBoot;
    let windows = vm.guest_os == GuestOs::Windows;
    let base_mib = workload.memory.to_mib();
    let mut args = Arguments(Vec::new());

    args.option(
        "-name",
        format!(
            "guest={},process=whiter-vm-{}",
            workload.name, workload.vmid
        ),
    );
    args.option("-uuid", workload.id.to_string());
    args.flag("-nodefaults");
    args.flag("-no-user-config");
    // Limits what a guest that breaks out into the QEMU process can do.
    args.option(
        "-sandbox",
        "on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny",
    );
    let shares_memory = !vm.folders.is_empty();
    let memory_backend = if shares_memory {
        format!(",memory-backend={SHARED_MEMORY_ID}")
    } else {
        String::new()
    };
    args.option(
        "-machine",
        format!(
            "{},accel=kvm,vmport=off,smm={}{memory_backend}",
            machine_type(plan)?,
            if secure_boot { "on" } else { "off" }
        ),
    );
    if shares_memory {
        args.option(
            "-object",
            format!("memory-backend-memfd,id={SHARED_MEMORY_ID},size={base_mib}M,share=on"),
        );
    }
    let cpu = match vm.cpu {
        CpuModel::Host => "host",
        CpuModel::Portable => PORTABLE_CPU,
    };
    let hints = if windows { WINDOWS_CPU_HINTS } else { "" };
    args.option("-cpu", format!("{cpu}{hints}"));
    args.option("-smp", format!("{},sockets=1", workload.vcpus));
    match vm.dynamic_memory {
        Some(memory) => {
            args.option("-m", format!("size={base_mib}M,maxmem={}M", memory.max_mib));
            args.option(
                "-object",
                format!(
                    "memory-backend-ram,id=vmem0-ram,size={}M,reserve=off",
                    memory.max_mib.saturating_sub(base_mib)
                ),
            );
            args.option(
                "-device",
                format!(
                    "virtio-mem-pci,id={VIRTIO_MEM_ID},memdev=vmem0-ram,block-size=2M,\
                     requested-size={}",
                    requested_memory(base_mib, memory)
                ),
            );
        }
        None => args.option("-m", format!("size={base_mib}M")),
    }
    args.option(
        "-rtc",
        if windows {
            "base=localtime,driftfix=slew"
        } else {
            "base=utc,driftfix=slew"
        },
    );
    if plan.key_on_stdin {
        args.option("-object", format!("secret,id={KEY_SECRET},file=/dev/stdin"));
    }
    if let Some(code) = &plan.firmware_code {
        if secure_boot {
            // Only System Management Mode may change UEFI variables.
            args.option("-global", "driver=cfi.pflash01,property=secure,value=on");
        }
        args.option(
            "-drive",
            format!(
                "if=pflash,unit=0,format=raw,readonly=on,file={}",
                option_path(code)?
            ),
        );
        args.option(
            "-drive",
            format!(
                "if=pflash,unit=1,format=raw,file={}",
                option_path(&paths.firmware_vars())?
            ),
        );
    }
    if workload.shielded_vtpm {
        args.option(
            "-chardev",
            format!(
                "socket,id=tpm-chr,path={}",
                option_path(&paths.tpm_socket())?
            ),
        );
        args.option("-tpmdev", "emulator,id=tpm-dev,chardev=tpm-chr");
        args.option("-device", "tpm-crb,id=tpm0,tpmdev=tpm-dev");
    }

    for slot in 0..PCI_SLOTS {
        args.option(
            "-device",
            format!(
                "pcie-root-port,id={},bus=pcie.0,chassis={},addr={:#x}.{:#x},multifunction=on",
                pci_port(slot),
                slot + 1,
                0x10 + slot / 8,
                slot % 8
            ),
        );
    }
    args.option("-device", "virtio-scsi-pci,id=scsi0");
    if plan.disks.iter().any(|(disk, _)| disk.bus == DiskBus::Sata) {
        // The built-in controller is reserved for optical drives.
        args.option("-device", "ahci,id=sata0");
    }
    args.option("-device", "qemu-xhci,id=xhci");
    args.option("-device", "usb-tablet,bus=xhci.0");
    args.option("-device", "virtio-rng-pci,id=rng0");

    for (disk, blockdev) in &plan.disks {
        args.option("-blockdev", blockdev.to_string());
        args.option("-device", disk_device(disk).to_string());
    }
    let known_ports = plan.incoming.as_ref().map(|layout| &layout.ports);
    let mut ports = (0..PCI_SLOTS).map(pci_port);
    let mut port_of = |device: &str| match known_ports {
        Some(known) => known
            .get(device)
            .filter(|port| ports.clone().any(|name| name == **port))
            .cloned()
            .ok_or_else(|| CoreError::Validation(format!("{device} has no known PCI slot"))),
        None => ports
            .next()
            .ok_or_else(|| CoreError::Hypervisor("no free PCI slot".to_owned())),
    };
    // QEMU counts these, and the numbers have to be the same after a move.
    for (number, id) in plan.nats.iter().enumerate() {
        if id.is_empty() {
            // Written like the others, because QEMU goes through each notation separately.
            let gap = object([
                ("type", Value::from("user")),
                ("id", Value::from(nat_gap(number))),
            ]);
            args.option("-netdev", gap.to_string());
        } else if let Some((nic, _)) = plan.nics.iter().find(|(nic, _)| nic.id == *id) {
            args.option("-netdev", nic_backend(nic, &NicBackend::User).to_string());
        }
    }
    for (nic, backend) in &plan.nics {
        let backend = backend.as_ref().unwrap_or(&NicBackend::User);
        if !(*backend == NicBackend::User && plan.nats.contains(&nic.id)) {
            args.option("-netdev", nic_backend(nic, backend).to_string());
        }
        args.option(
            "-device",
            nic_device(nic, backend, &port_of(&nic.id)?).to_string(),
        );
    }
    for pci in &vm.pci_devices {
        let device = pci_device(pci, &port_of(&pci.id)?, workload.id);
        args.option("-device", device.to_string());
    }
    for usb in &vm.usb_devices {
        args.option("-device", usb_device(usb).to_string());
    }
    for folder in &vm.folders {
        let id = &folder.id;
        args.option(
            "-chardev",
            format!(
                "socket,id={id}-chr,path={}",
                option_path(&paths.folder_socket(id))?
            ),
        );
        // The guest mounts it under the name of the share.
        args.option(
            "-device",
            format!(
                "vhost-user-fs-pci,id={id},chardev={id}-chr,tag={}",
                folder.share
            ),
        );
    }

    if let Some(iso) = &plan.rescue_iso {
        args.cdrom("rescue", 0, iso, Some(0))?;
    }
    if let Some(iso) = &plan.install_iso {
        // After the disks, so an installed system boots without removing the medium.
        args.cdrom("install", 1, iso, Some(200))?;
    }
    if let Some(iso) = &plan.driver_iso {
        args.cdrom("drivers", 2, iso, None)?;
    }
    if let Some(iso) = &plan.seed_image {
        args.cdrom("seed", 3, iso, None)?;
    }

    args.option("-device", "virtio-serial-pci,id=vserial0");
    args.socket("agent-chr", &paths.agent_socket())?;
    // The name qemu-ga looks for, so stock agents work as well as `whiter-guest-agent`.
    args.option(
        "-device",
        "virtserialport,chardev=agent-chr,name=org.qemu.guest_agent.0",
    );
    args.socket("serial-chr", &paths.serial_socket())?;
    args.option("-serial", "chardev:serial-chr");
    args.option("-device", "VGA,id=vga0");
    let mut display = format!("unix:{}", option_path(&paths.vnc_socket())?);
    if plan.has_media {
        args.option(
            "-chardev",
            format!("qemu-vdagent,id={CLIPBOARD_ID},mouse=off,clipboard=on"),
        );
        // The name that the agents of the SPICE project look for.
        args.option(
            "-device",
            format!("virtserialport,chardev={CLIPBOARD_ID},name=com.redhat.spice.0"),
        );
        // Nothing is played on the host. Only those who look at the screen hear it.
        args.option("-audiodev", format!("none,id={SOUND_ID}"));
        // Where such machines have it, which is out of the way of everything else.
        args.option("-device", "ich9-intel-hda,id=hda0,bus=pcie.0,addr=0x1b");
        args.option(
            "-device",
            format!("hda-output,bus=hda0.0,audiodev={SOUND_ID}"),
        );
        display += &format!(",audiodev={SOUND_ID}");
    }
    args.option("-vnc", display);
    args.socket("qmp-chr", &paths.qmp_socket())?;
    args.option("-mon", "chardev=qmp-chr,mode=control");
    args.option("-pidfile", path_text(&paths.pid_file())?);
    if plan.incoming.is_some() {
        // The guest does not run before this host is told that it is responsible for it.
        args.flag("-S");
        args.option("-incoming", "defer");
    }
    Ok(args.0)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use uuid::Uuid;
    use whiter_core::{MemorySpec, MemoryUnit, NicNetwork, VmConfig, WorkloadKind, WorkloadStatus};

    use whiter_storage::Volume;

    use super::*;

    fn workload(vm: VmConfig, shielded: bool) -> Workload {
        Workload {
            id: Uuid::nil(),
            vmid: 100,
            project_id: "prod".to_owned(),
            name: "vm-100".to_owned(),
            kind: WorkloadKind::KvmVm,
            status: WorkloadStatus::Stopped,
            node: "node".to_owned(),
            vcpus: 4,
            memory: MemorySpec {
                value: 1024,
                unit: MemoryUnit::Mb,
            },
            ip_address: None,
            tailscale_dns: None,
            shielded_vtpm: shielded,
            vm: Some(vm),
            container: None,
            stack: None,
            network_policy: Default::default(),
            cpu_control: Default::default(),
            migration: None,
            labels: Default::default(),
            revision: 1,
        }
    }

    fn paths() -> VmPaths {
        VmPaths {
            dir: PathBuf::from("/vms/a,b"),
        }
    }

    fn has(args: &[String], option: &str, part: &str) -> bool {
        args.windows(2)
            .any(|pair| matches!(pair, [name, value] if name == option && value.contains(part)))
    }

    #[test]
    fn plain_vm_has_no_trace_of_optional_features() -> CoreResult<()> {
        let args = qemu_arguments(
            &workload(VmConfig::default(), false),
            &LaunchPlan::default(),
            &paths(),
        )?;
        let text = args.join(" ");
        for absent in [
            "tpm",
            "secret",
            "virtio-mem",
            "ide-cd",
            "luks",
            "smm=on",
            "audiodev",
            "vdagent",
        ] {
            assert!(!text.contains(absent), "{absent}");
        }
        assert!(has(&args, "-m", "size=1024M"));
        assert!(has(&args, "-sandbox", "spawn=deny"));
        // Commas in paths must not start a new QEMU option.
        assert!(has(&args, "-chardev", "path=/vms/a,,b"));
        Ok(())
    }

    #[test]
    fn sound_and_clipboard_go_to_the_screen() -> CoreResult<()> {
        let plan = LaunchPlan {
            has_media: true,
            ..LaunchPlan::default()
        };
        let args = qemu_arguments(&workload(VmConfig::default(), false), &plan, &paths())?;
        assert!(has(&args, "-vnc", "vnc.sock,audiodev=sound0"));
        assert!(has(&args, "-audiodev", "none,id=sound0"));
        assert!(has(&args, "-device", "com.redhat.spice.0"));
        Ok(())
    }

    #[test]
    fn shared_folders_need_memory_their_servers_can_reach() -> CoreResult<()> {
        let folder = |id: &str, share: &str, read_only| FolderDevice {
            id: id.to_owned(),
            share: share.to_owned(),
            path: PathBuf::from(format!("/srv/{share}")),
            read_only,
        };
        let vm = VmConfig {
            folders: vec![folder("fs0", "films", false), folder("fs1", "papers", true)],
            ..VmConfig::default()
        };
        let args = qemu_arguments(
            &workload(vm.clone(), false),
            &LaunchPlan::default(),
            &paths(),
        )?;
        assert!(has(&args, "-machine", ",memory-backend=mem0"));
        assert!(has(
            &args,
            "-object",
            "memory-backend-memfd,id=mem0,size=1024M,share=on"
        ));
        assert!(has(&args, "-chardev", "socket,id=fs0-chr,path=/vms/a,,b"));
        assert!(has(
            &args,
            "-device",
            "vhost-user-fs-pci,id=fs1,chardev=fs1-chr,tag=papers"
        ));

        let server = folder_server_arguments(&vm.folders[0], &paths())?;
        assert_eq!(server[0], "--socket-path");
        assert!(server[1].ends_with("fs0.sock"));
        assert_eq!(server[2..4], ["--shared-dir", "/srv/films"]);
        assert!(!server.contains(&"--readonly".to_owned()));
        let server = folder_server_arguments(&vm.folders[1], &paths())?;
        assert!(server.contains(&"--readonly".to_owned()));

        // A folder whose place was never filled in must not become the whole host.
        let nowhere = FolderDevice {
            path: PathBuf::new(),
            ..folder("fs2", "lost", false)
        };
        assert!(folder_server_arguments(&nowhere, &paths()).is_err());
        Ok(())
    }

    #[test]
    fn shielded_vm_uses_secure_boot_vtpm_and_encryption() -> CoreResult<()> {
        let disk = DiskSpec {
            id: "disk3".to_owned(),
            size_gib: 10,
            pool: "fast".to_owned(),
            bus: DiskBus::VirtioScsi,
            source: None,
        };
        let sata = DiskSpec {
            id: "disk1".to_owned(),
            bus: DiskBus::Sata,
            ..disk.clone()
        };
        let volume = Volume::File(PathBuf::from("/pool/disk3.qcow2"));
        let blockdev = volume.blockdev(&node_name(&disk.id, &disk.pool), 10, true)?;
        let vm = VmConfig {
            disks: vec![disk.clone()],
            dynamic_memory: Some(DynamicMemory {
                max_mib: 4096,
                target_mib: 1536,
            }),
            ..VmConfig::default()
        };
        let plan = LaunchPlan {
            firmware_code: Some(PathBuf::from("/fw/code.fd")),
            disks: vec![(disk, blockdev.clone()), (sata, blockdev)],
            key_on_stdin: true,
            ..LaunchPlan::default()
        };
        let args = qemu_arguments(&workload(vm, true), &plan, &paths())?;
        assert!(has(&args, "-machine", "smm=on"));
        assert!(has(&args, "-global", "property=secure,value=on"));
        assert!(has(&args, "-tpmdev", "emulator"));
        assert!(has(&args, "-blockdev", r#""key-secret":"key0""#));
        assert!(has(&args, "-blockdev", r#""node-name":"disk3.fast""#));
        assert!(has(&args, "-device", r#""lun":3"#));
        assert!(has(&args, "-device", r#""bus":"sata0.1""#));
        assert!(has(&args, "-m", "size=1024M,maxmem=4096M"));
        assert!(has(&args, "-device", "requested-size=536870912"));
        // The key itself must never be an argument.
        assert!(has(&args, "-object", "file=/dev/stdin"));
        assert!(!args.iter().any(|arg| arg.contains("data=")));
        Ok(())
    }

    #[test]
    fn devices_get_distinct_ports_and_media_boot_in_order() -> CoreResult<()> {
        let nic = |id: &str| NicSpec {
            id: id.to_owned(),
            mac: "02:00:00:00:00:01".to_owned(),
            model: NicModel::E1000e,
            network: NicNetwork::User,
        };
        let vm = VmConfig {
            pci_devices: vec![PciPassthrough {
                id: "pci0".to_owned(),
                address: "0000:01:00.0".to_owned(),
                vgpu: None,
            }],
            ..VmConfig::default()
        };
        let tap = NicBackend::Tap {
            interface: "wt64n1".to_owned(),
            vhost: true,
            mtu: Some(1450),
        };
        let virtio = NicSpec {
            model: NicModel::Virtio,
            ..nic("net2")
        };
        let device = nic_device(&virtio, &tap, "hp5");
        assert_eq!(device["host_mtu"], 1450);
        let plan = LaunchPlan {
            nics: vec![(nic("net0"), None), (nic("net1"), Some(tap))],
            install_iso: Some(PathBuf::from("/iso/install.iso")),
            rescue_iso: Some(PathBuf::from("/iso/rescue.iso")),
            ..LaunchPlan::default()
        };
        let args = qemu_arguments(&workload(vm, false), &plan, &paths())?;
        assert!(has(&args, "-device", r#""driver":"e1000e""#));
        assert!(has(&args, "-netdev", r#""type":"user""#));
        assert!(has(&args, "-netdev", r#""ifname":"wt64n1""#));
        for (device, port) in [("net0", "hp0"), ("net1", "hp1"), ("pci0", "hp2")] {
            assert!(
                args.iter().any(|arg| {
                    arg.contains(&format!(r#""id":"{device}""#))
                        && arg.contains(&format!(r#""bus":"{port}""#))
                }),
                "{device}"
            );
        }
        assert!(has(
            &args,
            "-device",
            "id=rescue,bus=ide.0,drive=rescue-medium,bootindex=0"
        ));
        assert!(has(
            &args,
            "-device",
            "id=install,bus=ide.1,drive=install-medium,bootindex=200"
        ));
        Ok(())
    }

    #[test]
    fn arriving_guests_get_the_hardware_they_had() -> CoreResult<()> {
        let nic = |id: &str| NicSpec {
            id: id.to_owned(),
            mac: "52:54:00:00:00:01".to_owned(),
            model: NicModel::Virtio,
            network: NicNetwork::User,
        };
        let vm = VmConfig {
            cpu: CpuModel::Portable,
            ..VmConfig::default()
        };
        let layout = |machine: &str, port: &str| MachineLayout {
            machine: machine.to_owned(),
            ports: BTreeMap::from([("net1".to_owned(), port.to_owned())]),
            nats: vec![String::new(), "net1".to_owned()],
            has_media: false,
        };
        let start = |layout: MachineLayout| {
            let plan = LaunchPlan {
                nics: vec![(nic("net1"), None)],
                nats: layout.nats.clone(),
                incoming: Some(layout),
                ..LaunchPlan::default()
            };
            let paths = VmPaths {
                dir: "/vms/1".into(),
            };
            qemu_arguments(&workload(vm.clone(), false), &plan, &paths)
        };
        let args = start(layout("pc-q35-8.2", "hp5"))?.join(" ");
        assert!(args.contains("-machine pc-q35-8.2,accel=kvm"), "{args}");
        assert!(args.contains("-S -incoming defer"), "{args}");
        assert!(args.contains("-cpu qemu64,"), "{args}");
        assert!(args.contains(r#""bus":"hp5""#), "{args}");
        let nats = args.split_once("gap-0").map(|(_, rest)| rest);
        assert_eq!(nats.map(|rest| rest.matches("host-net1").count()), Some(2));
        assert!(start(layout("pc-q35-8.2,accel=tcg", "hp5")).is_err());
        assert!(start(layout("pc-q35-8.2", "pcie.0")).is_err());
        Ok(())
    }
}
