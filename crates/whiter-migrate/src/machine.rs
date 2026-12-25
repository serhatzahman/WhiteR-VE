//! Common description of a virtual machine found in the import directory.

use std::path::Path;

use serde::Serialize;
use whiter_core::vm::validate_import_path;
use whiter_core::{CoreError, CoreResult, Firmware, GuestOs, ImageFormat, ImportedImage};
use whiter_storage::image;

use crate::{Progress, manifest, ovf, proxmox, vma, vmx};

/// What another hypervisor knew about a virtual machine. `None` means that the source does not
/// say, so the operator has to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForeignMachine {
    pub name: String,
    pub vcpus: Option<u16>,
    pub memory_mib: Option<u64>,
    pub firmware: Option<Firmware>,
    pub guest_os: GuestOs,
    /// Whether the guest already runs on virtio devices. Others may not boot from them.
    pub uses_virtio: bool,
    pub disks: Vec<ForeignDisk>,
    pub nics: Vec<ForeignNic>,
    /// What cannot be taken over.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForeignDisk {
    /// Name of the disk in the source.
    pub label: String,
    /// `None` until a backup archive has been extracted.
    pub image: Option<ImportedImage>,
    pub virtual_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForeignNic {
    /// Lowercase and colon separated.
    pub mac: Option<String>,
    /// Name of the network in the source.
    pub network: Option<String>,
}

impl ForeignMachine {
    pub(crate) fn new(name: &str) -> Self {
        Self {
            name: workload_name(name),
            vcpus: None,
            memory_mib: None,
            firmware: None,
            guest_os: GuestOs::Linux,
            uses_virtio: false,
            disks: Vec::new(),
            nics: Vec::new(),
            warnings: Vec::new(),
        }
    }

    pub(crate) fn warn(&mut self, message: &str) {
        if !self.warnings.iter().any(|known| known == message) {
            self.warnings.push(message.to_owned());
        }
    }

    pub(crate) fn add_nic(&mut self, mac: Option<&str>, network: Option<&str>) {
        let mac = mac.map(|mac| mac.trim().replace('-', ":").to_ascii_lowercase());
        self.nics.push(ForeignNic {
            mac: mac.filter(|mac| mac.len() == 17),
            network: network.map(|name| name.chars().take(100).collect()),
        });
    }
}

/// Turns any name into one that a workload can have.
fn workload_name(name: &str) -> String {
    let replaced: String = name
        .chars()
        .take(60)
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => c,
            _ => '-',
        })
        .collect();
    let trimmed = replaced.trim_matches(['-', '_', '.']);
    if trimmed.is_empty() {
        "imported".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub(crate) fn invalid(reason: impl Into<String>) -> CoreError {
    CoreError::Validation(reason.into())
}

/// Kind of a source, which follows from its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceKind {
    Ova,
    Ovf,
    Vmx,
    ProxmoxConfig,
    ProxmoxBackup,
    Disk,
}

fn source_kind(file: &str) -> SourceKind {
    let name = file.to_ascii_lowercase();
    let ends = |suffixes: &[&str]| suffixes.iter().any(|suffix| name.ends_with(suffix));
    if ends(&[".ova"]) {
        SourceKind::Ova
    } else if ends(&[".ovf"]) {
        SourceKind::Ovf
    } else if ends(&[".vmx"]) {
        SourceKind::Vmx
    } else if ends(&[".conf"]) {
        SourceKind::ProxmoxConfig
    } else if ends(&[".vma", ".vma.zst", ".vma.gz", ".vma.lzo"]) {
        SourceKind::ProxmoxBackup
    } else {
        SourceKind::Disk
    }
}

/// Reads the description of a virtual machine: an OVA or OVF export, a VMware `.vmx`, a Proxmox
/// `.conf` or `.vma` backup, or a single disk image such as a Hyper-V `.vhdx`.
///
/// Disks belonging to a description are expected next to it.
pub fn inspect(import_dir: &Path, file: &str) -> CoreResult<ForeignMachine> {
    validate_import_path(file)?;
    let path = image::resolve(import_dir, file)?;
    let source = Source {
        import_dir,
        file,
        path: &path,
    };
    let machine = match source_kind(file) {
        SourceKind::Ova => ovf::inspect_ova(&source),
        SourceKind::Ovf => ovf::inspect_ovf(&source),
        SourceKind::Vmx => vmx::inspect(&source),
        SourceKind::ProxmoxConfig => proxmox::inspect_config(&source),
        SourceKind::ProxmoxBackup => vma::inspect(&source),
        SourceKind::Disk => {
            let mut machine = ForeignMachine::new(source.stem());
            let name = file.rsplit('/').next().unwrap_or(file);
            machine.disks.push(source.sibling_disk("disk", name)?);
            Ok(machine)
        }
    }?;
    if machine.disks.is_empty() {
        return Err(invalid(format!("'{file}' does not contain a disk")));
    }
    Ok(machine)
}

/// Checks the disks of an export against the checksums in its manifest. Returns whether there is
/// a manifest. Reads all disks, so it belongs on a blocking thread.
pub fn verify(import_dir: &Path, file: &str, progress: &Progress) -> CoreResult<bool> {
    validate_import_path(file)?;
    let path = image::resolve(import_dir, file)?;
    match source_kind(file) {
        SourceKind::Ova => manifest::verify_ova(&path, progress),
        SourceKind::Ovf => {
            let machine = inspect(import_dir, file)?;
            let images = machine.disks.iter().filter_map(|disk| disk.image.as_ref());
            let paths = images.map(|image| &*image.file).chain([file]);
            let names: Vec<&str> = paths
                .map(|path| path.rsplit('/').next().unwrap_or(path))
                .collect();
            manifest::verify_ovf(&path, &names, progress)
        }
        _ => Ok(false),
    }
}

/// Unpacks the disks of a Proxmox backup into `directory` below the import directory and fills in
/// where they are. Does nothing for other sources, whose disks can be read in place.
pub fn extract_disks(
    import_dir: &Path,
    file: &str,
    machine: &mut ForeignMachine,
    directory: &str,
    progress: &Progress,
) -> CoreResult<()> {
    if source_kind(file) != SourceKind::ProxmoxBackup {
        return Ok(());
    }
    let path = image::resolve(import_dir, file)?;
    let labels: Vec<&str> = machine.disks.iter().map(|disk| &*disk.label).collect();
    vma::extract(&path, &import_dir.join(directory), &labels, progress)?;
    for disk in &mut machine.disks {
        disk.image = Some(ImportedImage {
            file: format!("{directory}/{}.raw", disk.label),
            format: ImageFormat::Raw,
            range: None,
        });
    }
    Ok(())
}

/// A file being inspected.
pub(crate) struct Source<'a> {
    pub(crate) import_dir: &'a Path,
    pub(crate) file: &'a str,
    pub(crate) path: &'a Path,
}

impl Source<'_> {
    pub(crate) fn stem(&self) -> &str {
        let name = self.file.rsplit('/').next().unwrap_or(self.file);
        name.split('.').next().unwrap_or(name)
    }

    /// Reads a description, which is always small.
    pub(crate) fn read_text(&self) -> CoreResult<String> {
        read_text(self.path)
    }

    /// Path of a file in the same directory, relative to the import directory.
    pub(crate) fn sibling(&self, name: &str) -> String {
        match self.file.rsplit_once('/') {
            Some((directory, _)) => format!("{directory}/{name}"),
            None => name.to_owned(),
        }
    }

    pub(crate) fn sibling_disk(&self, label: &str, name: &str) -> CoreResult<ForeignDisk> {
        let file = self.sibling(name);
        validate_import_path(&file)?;
        let path = image::resolve(self.import_dir, &file)
            .map_err(|_| invalid(format!("disk '{name}' is missing next to '{}'", self.file)))?;
        let found = image::inspect(&path, None)?;
        Ok(ForeignDisk {
            label: label.to_owned(),
            image: Some(ImportedImage {
                file,
                format: found.format,
                range: None,
            }),
            virtual_bytes: found.virtual_bytes,
        })
    }
}

const MAX_TEXT: u64 = 4 * 1024 * 1024;

pub(crate) fn read_text(path: &Path) -> CoreResult<String> {
    let unreadable = |err: std::io::Error| invalid(format!("failed to read description: {err}"));
    if std::fs::metadata(path).map_err(unreadable)?.len() > MAX_TEXT {
        return Err(invalid("the description is too large"));
    }
    let bytes = std::fs::read(path).map_err(unreadable)?;
    // Old exports use local encodings, which only matters for display names.
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_disks_need_the_operator_to_describe_the_rest() -> CoreResult<()> {
        let dir = std::env::temp_dir().join(format!("whiter-{}", uuid::Uuid::new_v4()));
        let failed = |err: std::io::Error| CoreError::Storage(err.to_string());
        std::fs::create_dir_all(dir.join("Old Server")).map_err(failed)?;
        std::fs::write(dir.join("Old Server/Disk (1).raw"), [0u8; 4096]).map_err(failed)?;
        let machine = inspect(&dir, "Old Server/Disk (1).raw")?;
        assert_eq!(machine.name, "Disk--1");
        assert_eq!((machine.vcpus, machine.firmware), (None, None));
        assert_eq!(machine.disks.len(), 1);
        for outside in ["../x.raw", "/etc/passwd", "missing.vmx"] {
            assert!(inspect(&dir, outside).is_err(), "{outside}");
        }
        std::fs::remove_dir_all(&dir).map_err(failed)?;
        Ok(())
    }
}
