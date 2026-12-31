//! The wanted state of a workload, and how it differs from the current one.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use whiter_core::{
    ContainerConfig, ContainerNic, CpuModel, DiskBus, DiskSource, DiskSpec, DynamicMemory,
    Firewall, Firmware, GuestOs, Labels, NicModel, NicNetwork, NicSpec, ROOT_DISK, RegistryLogin,
    RootDisk, StackConfig, StaticNetwork, VmConfig, Workload, WorkloadKind, WorkloadStatus,
};

/// A workload as it should be. What is `None` is up to the server for new workloads and stays as
/// it is for existing ones.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadSpec {
    pub vmid: u32,
    #[serde(alias = "project")]
    pub project_id: String,
    pub name: String,
    pub kind: WorkloadKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    pub vcpus: u16,
    pub memory_mib: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_dns: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shielded_vtpm: Option<bool>,
    /// New workloads are started if this is not said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm: Option<VmSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<ContainerSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<StackSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firewall: Option<Firewall>,
    /// Tags and notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Labels>,
    /// First-boot configuration. Only has an effect when the workload is created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisioning: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VmSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_os: Option<GuestOs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<CpuModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<Firmware>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypt_disks: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_memory: Option<DynamicMemory>,
    /// Devices are told apart by their order. Leaving out one that exists detaches it.
    #[serde(default)]
    pub devices: Vec<DeviceSpec>,
    /// Only has an effect when the VM is created, like `driver_iso`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_iso: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_iso: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DeviceSpec {
    Disk {
        size_gib: u32,
        pool: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_image: Option<String>,
        #[serde(default)]
        bus: DiskBus,
    },
    Nic {
        network: NicNetwork,
        #[serde(default)]
        model: NicModel,
    },
    Pci {
        address: String,
    },
    Usb {
        vendor_id: u16,
        product_id: u16,
    },
    /// A shared folder of the project on the host of the VM, which has to be stopped to get it.
    Folder {
        share: String,
        #[serde(default)]
        read_only: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerSpec {
    pub template: String,
    pub disk: RootDisk,
    #[serde(default)]
    pub nics: Vec<ContainerNicSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nesting: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tun: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerNicSpec {
    pub bridge: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vlan: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<StaticNetwork>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StackSpec {
    pub compose: String,
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    #[serde(default)]
    pub secrets: BTreeMap<String, Uuid>,
    #[serde(default)]
    pub registry_logins: Vec<RegistryLogin>,
    #[serde(default)]
    pub image_archives: Vec<String>,
    pub disk: RootDisk,
}

/// One step from the current state of a workload to the wanted one.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// Deletes the workload with everything in it and creates it again, for these reasons.
    Replace(Vec<String>),
    Stop,
    Limits {
        vcpus: u16,
        memory_mib: u64,
    },
    Memory {
        target_mib: u64,
    },
    Firewall(Box<Firewall>),
    Labels(Box<Labels>),
    Stack(Box<StackSpec>),
    DetachDisk(String),
    DetachDevice(String),
    GrowDisk {
        disk: String,
        size_gib: u32,
    },
    MoveDisk {
        disk: String,
        pool: String,
    },
    UpdateDevice {
        device: String,
        settings: Value,
    },
    Attach(DeviceSpec),
    Migrate {
        to: String,
    },
    Start,
}

impl Change {
    /// Whether data is lost.
    pub fn is_destructive(&self) -> bool {
        matches!(self, Self::Replace(_) | Self::DetachDisk(_))
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Replace(reasons) => format!(
                "delete it with all its data and create it again, because of {}",
                reasons.join(", ")
            ),
            Self::Stop => "stop it".to_owned(),
            Self::Limits { vcpus, memory_mib } => {
                format!("limit it to {vcpus} vCPUs and {memory_mib} MiB of memory")
            }
            Self::Memory { target_mib } => format!("change its memory to {target_mib} MiB"),
            Self::Firewall(_) => "replace its firewall".to_owned(),
            Self::Labels(_) => "change its tags and notes".to_owned(),
            Self::Stack(_) => "deploy the new version of its services".to_owned(),
            Self::DetachDisk(disk) => format!("detach {disk} and destroy its content"),
            Self::DetachDevice(device) => format!("detach {device}"),
            Self::GrowDisk { disk, size_gib } => format!("enlarge {disk} to {size_gib} GiB"),
            Self::MoveDisk { disk, pool } => format!("move {disk} to the pool {pool}"),
            Self::UpdateDevice { device, .. } => {
                format!("change {device}, for which it has to be stopped")
            }
            Self::Attach(device) => format!("attach {}", device.describe()),
            Self::Migrate { to } => format!("move it to the host {to}"),
            Self::Start => "start it".to_owned(),
        }
    }
}

impl DeviceSpec {
    fn describe(&self) -> String {
        match self {
            Self::Disk { size_gib, pool, .. } => format!("a disk of {size_gib} GiB in {pool}"),
            Self::Nic { network, .. } => match network {
                NicNetwork::Bridge { bridge, .. } => format!("a network card on {bridge}"),
                _ => "a network card".to_owned(),
            },
            Self::Pci { address } => format!("the PCI device {address}"),
            Self::Usb {
                vendor_id,
                product_id,
            } => format!("the USB device {vendor_id:04x}:{product_id:04x}"),
            Self::Folder { share, .. } => format!("the shared folder {share}"),
        }
    }
}

impl From<&Workload> for WorkloadSpec {
    /// Describes a workload as it is now.
    fn from(current: &Workload) -> Self {
        Self {
            vmid: current.vmid,
            project_id: current.project_id.clone(),
            name: current.name.clone(),
            kind: current.kind,
            node: Some(current.node.clone()),
            vcpus: current.vcpus,
            memory_mib: current.memory.to_mib(),
            ip_address: current.ip_address.clone(),
            tailscale_dns: current.tailscale_dns.clone(),
            shielded_vtpm: Some(current.shielded_vtpm),
            running: Some(is_running(current.status)),
            vm: current.vm.as_ref().map(VmSpec::from),
            container: current.container.as_ref().map(ContainerSpec::from),
            stack: current.stack.as_ref().map(StackSpec::from),
            firewall: current.network_policy.firewall.clone(),
            labels: (!current.labels.is_empty()).then(|| current.labels.clone()),
            provisioning: None,
        }
    }
}

impl From<&VmConfig> for VmSpec {
    fn from(vm: &VmConfig) -> Self {
        let disks = vm.disks.iter().map(|disk| DeviceSpec::Disk {
            size_gib: disk.size_gib,
            pool: disk.pool.clone(),
            source_image: match &disk.source {
                Some(DiskSource::Image { name }) => Some(name.clone()),
                _ => None,
            },
            bus: disk.bus,
        });
        let nics = vm.nics.iter().map(|nic| DeviceSpec::Nic {
            network: nic.network.clone(),
            model: nic.model,
        });
        let hosted = host_devices(vm).into_iter().map(|(_, device)| device);
        Self {
            guest_os: Some(vm.guest_os),
            cpu: Some(vm.cpu),
            firmware: vm.firmware,
            encrypt_disks: Some(vm.encrypt_disks),
            dynamic_memory: vm.dynamic_memory,
            devices: disks.chain(nics).chain(hosted).collect(),
            install_iso: vm.install_iso.clone(),
            driver_iso: vm.driver_iso.clone(),
        }
    }
}

impl From<&ContainerConfig> for ContainerSpec {
    fn from(container: &ContainerConfig) -> Self {
        Self {
            template: container.template.clone(),
            disk: container.disk.clone(),
            nics: container.nics.iter().map(ContainerNicSpec::from).collect(),
            nesting: Some(container.nesting),
            tun: Some(container.tun),
        }
    }
}

impl From<&ContainerNic> for ContainerNicSpec {
    fn from(nic: &ContainerNic) -> Self {
        Self {
            bridge: nic.bridge.clone(),
            vlan: nic.vlan,
            address: nic.address.clone(),
        }
    }
}

impl From<&StackConfig> for StackSpec {
    fn from(stack: &StackConfig) -> Self {
        Self {
            compose: stack.compose.clone(),
            variables: stack.variables.clone(),
            secrets: stack.secrets.clone(),
            registry_logins: stack.registry_logins.clone(),
            image_archives: stack.image_archives.clone(),
            disk: stack.disk.clone(),
        }
    }
}

/// PCI and USB devices and shared folders with their ids.
fn host_devices(vm: &VmConfig) -> Vec<(String, DeviceSpec)> {
    let pci = vm.pci_devices.iter().map(|device| {
        let address = device.address.clone();
        (device.id.clone(), DeviceSpec::Pci { address })
    });
    let usb = vm.usb_devices.iter().map(|device| {
        let (vendor_id, product_id) = (device.vendor_id, device.product_id);
        let spec = DeviceSpec::Usb {
            vendor_id,
            product_id,
        };
        (device.id.clone(), spec)
    });
    let folders = vm.folders.iter().map(|device| {
        let spec = DeviceSpec::Folder {
            share: device.share.clone(),
            read_only: device.read_only,
        };
        (device.id.clone(), spec)
    });
    pci.chain(usb).chain(folders).collect()
}

impl WorkloadSpec {
    /// Checks what can be known without the server.
    pub fn validate(&self) -> Result<(), String> {
        let (needed, given) = match self.kind {
            WorkloadKind::KvmVm => ("vm", [self.container.is_some(), self.stack.is_some()]),
            WorkloadKind::LxcCt => ("container", [self.vm.is_some(), self.stack.is_some()]),
            WorkloadKind::OciCompose => ("stack", [self.vm.is_some(), self.container.is_some()]),
        };
        if given.contains(&true) {
            return Err(format!("only '{needed}' can be set for this kind"));
        }
        let missing = match self.kind {
            WorkloadKind::KvmVm => false,
            WorkloadKind::LxcCt => self.container.is_none(),
            WorkloadKind::OciCompose => self.stack.is_none(),
        };
        if missing {
            return Err(format!("this kind needs '{needed}'"));
        }
        if self.vcpus == 0 || self.memory_mib == 0 {
            return Err("vcpus and memory_mib must be greater than zero".to_owned());
        }
        if let Some(labels) = &self.labels {
            let labels = labels.tidied();
            labels.validate().map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    /// Body of the request that creates it.
    pub(crate) fn creation(&self) -> Result<Value, serde_json::Error> {
        let mut body = serde_json::to_value(self)?;
        if let Value::Object(fields) = &mut body {
            fields.remove("running");
            fields.remove("memory_mib");
            let memory = [
                ("value", Value::from(self.memory_mib)),
                ("unit", Value::from("MB")),
            ];
            fields.insert("memory".to_owned(), Value::from_iter(memory));
            let auto_start = self.running.unwrap_or(true);
            fields.insert("auto_start".to_owned(), Value::from(auto_start));
        }
        Ok(body)
    }

    /// What has to be done to `current`, in this order. Nothing if it is as wanted.
    pub fn changes(&self, current: &Workload) -> Vec<Change> {
        let mut reasons = Vec::new();
        let mut differs = |what: &str, is: bool| {
            if is {
                reasons.push(what.to_owned());
            }
        };
        differs("its project", self.project_id != current.project_id);
        differs("its kind", self.kind != current.kind);
        differs("its name", self.name != current.name);
        differs("its address", unlike(&self.ip_address, &current.ip_address));
        let dns = unlike(&self.tailscale_dns, &current.tailscale_dns);
        differs("its Tailscale name", dns);
        let vtpm = self
            .shielded_vtpm
            .is_some_and(|on| on != current.shielded_vtpm);
        differs("its TPM", vtpm);

        let mut changes = Vec::new();
        let mut larger = None;
        let current_mib = current.memory.to_mib();
        let resized = self.vcpus != current.vcpus || self.memory_mib != current_mib;
        if self.kind == WorkloadKind::KvmVm {
            differs("its CPUs", self.vcpus != current.vcpus);
            differs("its memory", self.memory_mib != current_mib);
        } else if resized {
            changes.push(Change::Limits {
                vcpus: self.vcpus,
                memory_mib: self.memory_mib,
            });
        }
        if let (Some(wanted), Some(vm)) = (&self.vm, &current.vm) {
            differs(
                "its guest system",
                wanted.guest_os.is_some_and(|os| os != vm.guest_os),
            );
            differs("its CPU model", wanted.cpu.is_some_and(|cpu| cpu != vm.cpu));
            let firmware = wanted.firmware.is_some() && wanted.firmware != vm.firmware;
            differs("its firmware", firmware);
            let encryption = wanted
                .encrypt_disks
                .is_some_and(|on| on != vm.encrypt_disks);
            differs("the encryption of its disks", encryption);
            if let Some(memory) = &wanted.dynamic_memory {
                let now = vm.dynamic_memory.as_ref();
                let limit = now.map(|now| now.max_mib);
                differs("the limit of its memory", limit != Some(memory.max_mib));
                if now.is_some_and(|now| now.target_mib != memory.target_mib) {
                    changes.push(Change::Memory {
                        target_mib: memory.target_mib,
                    });
                }
            }
            changes.extend(device_changes(&wanted.devices, vm));
        }
        if let (Some(wanted), Some(now)) = (&self.container, &current.container) {
            differs("its template", wanted.template != now.template);
            larger = growth(&wanted.disk, &now.disk);
            differs("its disk", larger.is_none() && wanted.disk != now.disk);
            let nics = now.nics.iter().map(ContainerNicSpec::from);
            differs("its network cards", !nics.eq(wanted.nics.iter().cloned()));
            let nesting = wanted.nesting.is_some_and(|on| on != now.nesting);
            differs("nesting", nesting);
            differs("tun", wanted.tun.is_some_and(|on| on != now.tun));
        }
        if let (Some(wanted), Some(now)) = (&self.stack, &current.stack) {
            larger = growth(&wanted.disk, &now.disk);
            differs("its disk", larger.is_none() && wanted.disk != now.disk);
            if !wanted.is_deployed_as(now) {
                changes.push(Change::Stack(Box::new(wanted.clone())));
            }
        }
        if !reasons.is_empty() {
            return vec![Change::Replace(reasons)];
        }
        if let Some(growth) = larger {
            // Nothing may use the file system meanwhile.
            let is_running = is_running(current.status);
            if is_running && self.running != Some(false) {
                changes.splice(0..0, [Change::Stop, growth, Change::Start]);
            } else {
                changes.insert(0, growth);
            }
        }

        if let Some(firewall) = &self.firewall
            && current.network_policy.firewall.as_ref() != Some(firewall)
        {
            changes.push(Change::Firewall(Box::new(firewall.clone())));
        }
        if let Some(labels) = self.labels.as_ref().map(Labels::tidied)
            && labels != current.labels
        {
            changes.push(Change::Labels(Box::new(labels)));
        }
        if let Some(node) = &self.node
            && *node != current.node
        {
            changes.push(Change::Migrate { to: node.clone() });
        }
        match self.running {
            Some(false) if is_running(current.status) => changes.insert(0, Change::Stop),
            // Whoever has isolated it had a reason, and templates cannot run.
            Some(true)
                if matches!(
                    current.status,
                    WorkloadStatus::Stopped | WorkloadStatus::Error
                ) && !current.vm.as_ref().is_some_and(|vm| vm.template) =>
            {
                changes.push(Change::Start);
            }
            _ => {}
        }
        changes
    }
}

pub(crate) fn is_running(status: WorkloadStatus) -> bool {
    matches!(
        status,
        WorkloadStatus::Running
            | WorkloadStatus::Starting
            | WorkloadStatus::Paused
            | WorkloadStatus::Migrating
    )
}

/// How the disk of a container or stack becomes as wanted, if it only has to be larger.
fn growth(wanted: &RootDisk, now: &RootDisk) -> Option<Change> {
    let same = RootDisk {
        size_gib: wanted.size_gib,
        ..now.clone()
    };
    (*wanted == same && wanted.size_gib > now.size_gib).then(|| Change::GrowDisk {
        disk: ROOT_DISK.to_owned(),
        size_gib: wanted.size_gib,
    })
}

fn unlike(wanted: &Option<String>, current: &Option<String>) -> bool {
    wanted.is_some() && wanted != current
}

impl StackSpec {
    fn is_deployed_as(&self, now: &StackConfig) -> bool {
        self.compose == now.compose
            && self.variables == now.variables
            && self.secrets == now.secrets
            && self.registry_logins == now.registry_logins
            && self.image_archives == now.image_archives
    }
}

/// Pairs the devices of each type in their order. Exact matches come first, so that taking one
/// away from the middle does not touch those after it.
fn pair<W, C>(
    wanted: impl Iterator<Item = W>,
    current: &[C],
    is_same: impl Fn(&W, &C) -> bool,
) -> (Vec<(W, &C)>, Vec<W>, Vec<&C>) {
    let mut free: Vec<Option<&C>> = current.iter().map(Some).collect();
    let mut open = Vec::new();
    for wanted in wanted {
        let slot = free
            .iter_mut()
            .find(|slot| slot.is_some_and(|current| is_same(&wanted, current)));
        match slot {
            Some(slot) => *slot = None,
            None => open.push(wanted),
        }
    }
    let mut free: Vec<&C> = free.into_iter().flatten().collect();
    let extra = open.split_off(open.len().min(free.len()));
    let surplus = free.split_off(open.len());
    (open.into_iter().zip(free).collect(), extra, surplus)
}

fn device_changes(wanted: &[DeviceSpec], vm: &VmConfig) -> Vec<Change> {
    let of = |is: fn(&&DeviceSpec) -> bool| wanted.iter().filter(is).cloned();
    let mut changes = Vec::new();

    let is_same = |wanted: &DeviceSpec, disk: &DiskSpec| {
        matches!(wanted, DeviceSpec::Disk { size_gib, pool, bus, .. }
            if has_content_of(wanted, disk) && *size_gib == disk.size_gib
                && *pool == disk.pool && *bus == disk.bus)
    };
    let disks = of(|device| matches!(device, DeviceSpec::Disk { .. }));
    let (altered, added, surplus) = pair(disks, &vm.disks, is_same);
    let detach = |disk: &DiskSpec| Change::DetachDisk(disk.id.clone());
    changes.extend(surplus.into_iter().map(detach));
    for (wanted, disk) in altered {
        if !has_content_of(&wanted, disk) {
            changes.extend([detach(disk), Change::Attach(wanted)]);
        } else if let DeviceSpec::Disk {
            size_gib,
            pool,
            bus,
            ..
        } = wanted
        {
            if size_gib != disk.size_gib {
                changes.push(Change::GrowDisk {
                    disk: disk.id.clone(),
                    size_gib,
                });
            }
            if bus != disk.bus {
                changes.push(Change::UpdateDevice {
                    device: disk.id.clone(),
                    settings: settings([("bus", serde_json::to_value(bus))]),
                });
            }
            if pool != disk.pool {
                let disk = disk.id.clone();
                changes.push(Change::MoveDisk { disk, pool });
            }
        }
    }
    changes.extend(added.into_iter().map(Change::Attach));

    let is_same = |wanted: &DeviceSpec, nic: &NicSpec| {
        matches!(wanted, DeviceSpec::Nic { network, model }
            if *network == nic.network && *model == nic.model)
    };
    let nics = of(|device| matches!(device, DeviceSpec::Nic { .. }));
    let (altered, added, surplus) = pair(nics, &vm.nics, is_same);
    let detach = |nic: &NicSpec| Change::DetachDevice(nic.id.clone());
    changes.extend(surplus.into_iter().map(detach));
    for (wanted, nic) in altered {
        if let DeviceSpec::Nic { network, model } = wanted {
            changes.push(Change::UpdateDevice {
                device: nic.id.clone(),
                settings: settings([
                    ("network", serde_json::to_value(network)),
                    ("model", serde_json::to_value(model)),
                ]),
            });
        }
    }
    changes.extend(added.into_iter().map(Change::Attach));

    let hosted = of(|device| {
        matches!(
            device,
            DeviceSpec::Pci { .. } | DeviceSpec::Usb { .. } | DeviceSpec::Folder { .. }
        )
    });
    let current = host_devices(vm);
    let (altered, added, surplus) = pair(hosted, &current, |wanted, (_, now)| wanted == now);
    let detach = |(id, _): &(String, _)| Change::DetachDevice(id.clone());
    changes.extend(surplus.into_iter().map(detach));
    for (wanted, now) in altered {
        changes.extend([detach(now), Change::Attach(wanted)]);
    }
    changes.extend(added.into_iter().map(Change::Attach));
    changes
}

/// Whether the disk only has to be moved, enlarged, or connected in another way.
fn has_content_of(wanted: &DeviceSpec, disk: &DiskSpec) -> bool {
    let DeviceSpec::Disk {
        size_gib,
        source_image,
        ..
    } = wanted
    else {
        return false;
    };
    let same_source = match (source_image, &disk.source) {
        // An imported or cloned disk cannot be described.
        (None, _) => true,
        (Some(wanted), Some(DiskSource::Image { name })) => wanted == name,
        (Some(_), _) => false,
    };
    *size_gib >= disk.size_gib && same_source
}

fn settings<const N: usize>(entries: [(&str, serde_json::Result<Value>); N]) -> Value {
    entries
        .into_iter()
        .filter_map(|(name, value)| Some((name, value.ok()?)))
        .collect()
}
