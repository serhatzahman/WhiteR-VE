//! Host PCI devices for passthrough: IOMMU groups, VFIO binding, and SR-IOV virtual functions.

use std::path::{Path, PathBuf};

use uuid::Uuid;
use whiter_core::vm::validate_pci_address;
use whiter_core::{CoreError, CoreResult, HostPciDevice, VgpuKind, validate_vgpu_kind};

use whiter_storage::process::io_error;

const VFIO_DRIVER: &str = "vfio-pci";
/// Class prefix of PCI bridges, which stay with the host even if they share an IOMMU group.
const BRIDGE_CLASS: &str = "0x06";
/// Directory of a device whose driver can share it between guests.
const KINDS: &str = "mdev_supported_types";

/// View of `/sys/bus/pci`. The root is configurable for tests.
#[derive(Debug, Clone)]
pub struct PciBus {
    root: PathBuf,
}

impl Default for PciBus {
    fn default() -> Self {
        Self::new("/sys/bus/pci")
    }
}

impl PciBus {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn device_dir(&self, address: &str) -> CoreResult<PathBuf> {
        validate_pci_address(address)?;
        let dir = self.root.join("devices").join(address);
        if dir.exists() {
            Ok(dir)
        } else {
            Err(CoreError::NotFound(format!(
                "PCI device {address} does not exist on this host"
            )))
        }
    }

    pub fn list(&self) -> CoreResult<Vec<HostPciDevice>> {
        let dir = self.root.join("devices");
        let mut devices = Vec::new();
        for entry in std::fs::read_dir(&dir).map_err(io_error("list", &dir))? {
            let entry = entry.map_err(io_error("list", &dir))?;
            if let Some(address) = entry.file_name().to_str()
                && validate_pci_address(address).is_ok()
            {
                devices.push(self.device(address)?);
            }
        }
        devices.sort_by(|a, b| a.address.cmp(&b.address));
        Ok(devices)
    }

    pub fn device(&self, address: &str) -> CoreResult<HostPciDevice> {
        let dir = self.device_dir(address)?;
        let number = |name: &str| attribute(&dir, name).and_then(|text| text.parse().ok());
        Ok(HostPciDevice {
            address: address.to_owned(),
            vendor_id: attribute(&dir, "vendor").unwrap_or_default(),
            device_id: attribute(&dir, "device").unwrap_or_default(),
            class: attribute(&dir, "class").unwrap_or_default(),
            driver: link_name(&dir.join("driver")),
            iommu_group: link_name(&dir.join("iommu_group")).and_then(|name| name.parse().ok()),
            is_virtual_function: dir.join("physfn").exists(),
            sriov_total_vfs: number("sriov_totalvfs").unwrap_or(0),
            sriov_active_vfs: number("sriov_numvfs").unwrap_or(0),
            vgpu_kinds: vgpu_kinds(&dir),
        })
    }

    /// Creates the slice of a guest, unless it is still there from the last start. The device
    /// itself stays with the driver of the host.
    pub fn create_slice(&self, address: &str, kind: &str, slice: Uuid) -> CoreResult<()> {
        validate_vgpu_kind(kind)?;
        let dir = self.device_dir(address)?;
        if dir.join(slice.to_string()).exists() {
            return Ok(());
        }
        let kinds = vgpu_kinds(&dir);
        let Some(found) = kinds.iter().find(|found| found.id == kind) else {
            return Err(CoreError::Validation(format!(
                "{address} cannot be shared as {kind}"
            )));
        };
        if found.available == 0 {
            return Err(CoreError::Conflict(format!(
                "all {kind} slices of {address} are in use"
            )));
        }
        let create = dir.join(KINDS).join(kind).join("create");
        write(&create, &slice.to_string())
    }

    /// Gives the slice of a guest back to the device.
    pub fn remove_slice(&self, address: &str, slice: Uuid) -> CoreResult<()> {
        let dir = self.device_dir(address)?.join(slice.to_string());
        if dir.exists() {
            write(&dir.join("remove"), "1")?;
        }
        Ok(())
    }

    /// Hands `address` to VFIO so that it can be passed through. `assigned` are all devices of the
    /// VM: a group can be split between host and guest only at the cost of isolation.
    pub fn prepare(&self, address: &str, assigned: &[&str]) -> CoreResult<()> {
        let device = self.device(address)?;
        let dir = self.device_dir(address)?;
        if device.class.starts_with(BRIDGE_CLASS) {
            return Err(CoreError::Validation(format!(
                "{address} is a PCI bridge and cannot be passed through"
            )));
        }
        if device.iommu_group.is_none() {
            return Err(CoreError::Conflict(format!(
                "{address} has no IOMMU group: enable VT-d or AMD-Vi in the firmware and kernel"
            )));
        }
        let members = dir.join("iommu_group").join("devices");
        for entry in std::fs::read_dir(&members).map_err(io_error("list", &members))? {
            let entry = entry.map_err(io_error("list", &members))?;
            let member = entry.file_name().to_string_lossy().into_owned();
            let other = self.device(&member)?;
            let harmless = other.class.starts_with(BRIDGE_CLASS)
                || other.driver.is_none()
                || other.driver.as_deref() == Some(VFIO_DRIVER)
                || assigned.contains(&member.as_str());
            if !harmless {
                return Err(CoreError::Conflict(format!(
                    "{address} shares its IOMMU group with {member}, which the host is using"
                )));
            }
        }
        if device.driver.as_deref() == Some(VFIO_DRIVER) {
            return Ok(());
        }
        if let Some(interface) = active_interface(&dir) {
            return Err(CoreError::Conflict(format!(
                "{address} is the active host network interface {interface}"
            )));
        }

        write(&dir.join("driver_override"), VFIO_DRIVER)?;
        if device.driver.is_some() {
            write(&dir.join("driver").join("unbind"), address)?;
        }
        write(&self.root.join("drivers_probe"), address)?;
        if self.device(address)?.driver.as_deref() == Some(VFIO_DRIVER) {
            Ok(())
        } else {
            Err(CoreError::Conflict(format!(
                "{VFIO_DRIVER} did not take over {address}, is the module loaded?"
            )))
        }
    }

    /// Sets the number of virtual functions of a physical function.
    pub fn set_virtual_functions(&self, address: &str, count: u16) -> CoreResult<()> {
        let device = self.device(address)?;
        let dir = self.device_dir(address)?;
        if device.sriov_total_vfs == 0 {
            return Err(CoreError::Validation(format!(
                "{address} does not support SR-IOV"
            )));
        }
        if count > device.sriov_total_vfs {
            return Err(CoreError::Validation(format!(
                "{address} supports at most {} virtual functions",
                device.sriov_total_vfs
            )));
        }
        if count == device.sriov_active_vfs {
            return Ok(());
        }
        // Changing the number removes all existing functions first.
        for index in 0..device.sriov_active_vfs {
            let function = dir.join(format!("virtfn{index}"));
            if link_name(&function.join("driver")).as_deref() == Some(VFIO_DRIVER) {
                return Err(CoreError::Conflict(format!(
                    "virtual functions of {address} are assigned to VMs"
                )));
            }
        }
        let control = dir.join("sriov_numvfs");
        if device.sriov_active_vfs != 0 {
            write(&control, "0")?;
        }
        if count != 0 {
            write(&control, &count.to_string())?;
        }
        Ok(())
    }
}

/// Kinds of slices a device offers, which only drivers of shared devices do.
fn vgpu_kinds(device: &Path) -> Vec<VgpuKind> {
    let Ok(entries) = std::fs::read_dir(device.join(KINDS)) else {
        return Vec::new();
    };
    let mut kinds: Vec<VgpuKind> = entries
        .flatten()
        .filter_map(|entry| {
            let id = entry.file_name().to_str()?.to_owned();
            validate_vgpu_kind(&id).ok()?;
            let available = attribute(&entry.path(), "available_instances");
            Some(VgpuKind {
                name: attribute(&entry.path(), "name").unwrap_or_else(|| id.clone()),
                available: available.and_then(|text| text.parse().ok()).unwrap_or(0),
                id,
            })
        })
        .collect();
    kinds.sort_by(|a, b| a.id.cmp(&b.id));
    kinds
}

fn attribute(dir: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(name))
        .ok()
        .map(|text| text.trim().to_owned())
}

fn link_name(link: &Path) -> Option<String> {
    let target = std::fs::read_link(link).ok()?;
    Some(target.file_name()?.to_string_lossy().into_owned())
}

fn active_interface(dir: &Path) -> Option<String> {
    std::fs::read_dir(dir.join("net"))
        .ok()?
        .flatten()
        .find(|entry| attribute(&entry.path(), "operstate").as_deref() == Some("up"))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
}

fn write(path: &Path, value: &str) -> CoreResult<()> {
    std::fs::write(path, value).map_err(io_error("write", path))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const GPU: &str = "0000:01:00.0";
    const AUDIO: &str = "0000:01:00.1";
    const PORT: &str = "0000:00:01.0";

    /// Fake sysfs with a GPU, its audio function, and their root port in IOMMU group 7.
    fn fake_bus(root: &Path) -> Result<PciBus, std::io::Error> {
        let group = root.join("groups/7");
        std::fs::create_dir_all(group.join("devices"))?;
        for (address, class, driver) in [
            (GPU, "0x030000", "amdgpu"),
            (AUDIO, "0x040300", "snd_hda_intel"),
            (PORT, "0x060400", "pcieport"),
        ] {
            let dir = root.join("devices").join(address);
            let driver_dir = root.join("drivers").join(driver);
            std::fs::create_dir_all(&dir)?;
            std::fs::create_dir_all(&driver_dir)?;
            std::fs::write(dir.join("vendor"), "0x1002\n")?;
            std::fs::write(dir.join("class"), format!("{class}\n"))?;
            symlink(&driver_dir, dir.join("driver"))?;
            symlink(&group, dir.join("iommu_group"))?;
            symlink(&dir, group.join("devices").join(address))?;
        }
        Ok(PciBus::new(root))
    }

    #[test]
    fn shared_devices_are_handed_out_in_slices() -> TestResult {
        let dir = tempfile::tempdir()?;
        let bus = fake_bus(dir.path())?;
        assert!(bus.device(GPU)?.vgpu_kinds.is_empty());
        let slice = Uuid::from_u128(7);
        assert!(message(bus.create_slice(GPU, "nvidia-63", slice)).contains("cannot be shared"));

        let kinds = dir.path().join("devices").join(GPU).join(KINDS);
        for (kind, name, free) in [
            ("nvidia-63", "GRID T4-2Q", "4"),
            ("nvidia-64", "GRID T4-4Q", "0"),
        ] {
            std::fs::create_dir_all(kinds.join(kind))?;
            std::fs::write(kinds.join(kind).join("name"), format!("{name}\n"))?;
            std::fs::write(
                kinds.join(kind).join("available_instances"),
                format!("{free}\n"),
            )?;
        }
        let found = bus.device(GPU)?.vgpu_kinds;
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found[0].id.as_str(), found[0].name.as_str()),
            ("nvidia-63", "GRID T4-2Q")
        );
        assert_eq!((found[0].available, found[1].available), (4, 0));

        assert!(message(bus.create_slice(GPU, "nvidia-64", slice)).contains("in use"));
        assert!(bus.create_slice(GPU, "../nvidia-63", slice).is_err());
        bus.create_slice(GPU, "nvidia-63", slice)?;
        let written = std::fs::read_to_string(kinds.join("nvidia-63").join("create"))?;
        assert_eq!(written, slice.to_string());

        // The kernel shows the slice below its device.
        let made = dir.path().join("devices").join(GPU).join(slice.to_string());
        std::fs::create_dir_all(&made)?;
        std::fs::remove_file(kinds.join("nvidia-63").join("create"))?;
        bus.create_slice(GPU, "nvidia-63", slice)?;
        assert!(!kinds.join("nvidia-63").join("create").exists());
        bus.remove_slice(GPU, slice)?;
        assert_eq!(std::fs::read_to_string(made.join("remove"))?, "1");
        Ok(())
    }

    fn message<T: std::fmt::Debug>(result: CoreResult<T>) -> String {
        result.err().map(|err| err.to_string()).unwrap_or_default()
    }

    #[test]
    fn devices_are_listed_with_driver_and_group() -> TestResult {
        let dir = tempfile::tempdir()?;
        let devices = fake_bus(dir.path())?.list()?;
        let addresses: Vec<&str> = devices.iter().map(|d| d.address.as_str()).collect();
        assert_eq!(addresses, [PORT, GPU, AUDIO]);
        assert!(devices.iter().all(|d| d.iommu_group == Some(7)));
        assert!(
            devices
                .iter()
                .any(|d| d.driver.as_deref() == Some("amdgpu"))
        );
        Ok(())
    }

    #[test]
    fn a_group_is_only_passed_through_as_a_whole() -> TestResult {
        let dir = tempfile::tempdir()?;
        let bus = fake_bus(dir.path())?;
        assert!(message(bus.prepare(GPU, &[GPU])).contains(AUDIO));
        assert!(message(bus.prepare(PORT, &[PORT])).contains("bridge"));
        assert!(message(bus.prepare("0000:09:00.0", &[])).contains("does not exist"));
        assert!(message(bus.prepare("../../etc", &[])).contains("PCI address"));

        // A plain directory tree has no kernel that would rebind the driver, but the requests
        // must have been made.
        assert!(message(bus.prepare(GPU, &[GPU, AUDIO])).contains("vfio-pci"));
        let device = dir.path().join("devices").join(GPU);
        assert_eq!(
            attribute(&device, "driver_override").as_deref(),
            Some(VFIO_DRIVER)
        );
        assert_eq!(attribute(&device, "driver/unbind").as_deref(), Some(GPU));
        assert_eq!(attribute(dir.path(), "drivers_probe").as_deref(), Some(GPU));
        Ok(())
    }

    #[test]
    fn active_network_interfaces_stay_with_the_host() -> TestResult {
        let dir = tempfile::tempdir()?;
        let bus = fake_bus(dir.path())?;
        let interface = dir.path().join("devices").join(GPU).join("net/eth0");
        std::fs::create_dir_all(&interface)?;
        std::fs::write(interface.join("operstate"), "up\n")?;
        assert!(message(bus.prepare(GPU, &[GPU, AUDIO])).contains("eth0"));
        Ok(())
    }

    #[test]
    fn virtual_functions_in_use_are_protected() -> TestResult {
        let dir = tempfile::tempdir()?;
        let bus = fake_bus(dir.path())?;
        let device = dir.path().join("devices").join(GPU);
        assert!(message(bus.set_virtual_functions(GPU, 1)).contains("SR-IOV"));
        std::fs::write(device.join("sriov_totalvfs"), "8\n")?;
        std::fs::write(device.join("sriov_numvfs"), "0\n")?;
        assert!(message(bus.set_virtual_functions(GPU, 9)).contains("at most 8"));
        bus.set_virtual_functions(GPU, 2)?;
        assert_eq!(bus.device(GPU)?.sriov_active_vfs, 2);

        let vfio = dir.path().join("drivers").join(VFIO_DRIVER);
        std::fs::create_dir_all(&vfio)?;
        std::fs::create_dir_all(device.join("virtfn1"))?;
        symlink(&vfio, device.join("virtfn1/driver"))?;
        assert!(message(bus.set_virtual_functions(GPU, 4)).contains("assigned"));
        assert_eq!(bus.device(GPU)?.sriov_active_vfs, 2);
        Ok(())
    }
}
