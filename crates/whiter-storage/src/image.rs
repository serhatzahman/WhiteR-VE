//! Inspection of disk images from outside, without trusting them.
//!
//! Several formats can name other files as a parent or as part of the image. An image prepared
//! with such a name would make QEMU copy that file of the host into a guest, so every reference
//! is checked here before QEMU sees the image.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;
use whiter_core::json::object;
use whiter_core::{ByteRange, CoreError, CoreResult, ImageFormat, ImportedImage};

use crate::path_text;

const SECTOR: u64 = 512;
const MAX_DESCRIPTOR: u64 = 64 * 1024;
const DESCRIPTOR_START: &[u8] = b"# Disk DescriptorFile";
const SNAPSHOT: &str = "it is a snapshot, consolidate the snapshots first";
const VHDX_REGION_TABLE: u64 = 192 * 1024;
/// On-disk GUIDs of the VHDX metadata region and of the virtual disk size inside it.
const VHDX_METADATA: [u8; 16] = [
    0x06, 0xa2, 0x7c, 0x8b, 0x90, 0x47, 0x9a, 0x4b, 0xb8, 0xfe, 0x57, 0x5f, 0x05, 0x0f, 0x88, 0x6e,
];
const VHDX_DISK_SIZE: [u8; 16] = [
    0x24, 0x42, 0xa5, 0x2f, 0x1b, 0xcd, 0x76, 0x48, 0xb2, 0x11, 0x5d, 0xbe, 0xd8, 0x3b, 0xf4, 0xb8,
];

/// An image that is safe to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub format: ImageFormat,
    /// Size of the disk inside the image.
    pub virtual_bytes: u64,
}

fn refused(path: &Path, reason: &str) -> CoreError {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    CoreError::Validation(format!("disk image '{name}' cannot be used: {reason}"))
}

/// Finds `relative` below `dir`, also when symbolic links are involved.
pub fn resolve(dir: &Path, relative: &str) -> CoreResult<PathBuf> {
    let missing = || CoreError::NotFound(format!("'{relative}' does not exist"));
    let root = dir.canonicalize().map_err(|_| missing())?;
    let path = root.join(relative).canonicalize().map_err(|_| missing())?;
    if path.starts_with(&root) && path.is_file() {
        Ok(path)
    } else {
        Err(missing())
    }
}

/// The part of a file that holds an image.
struct Section<'a> {
    path: &'a Path,
    file: File,
    start: u64,
    length: u64,
}

impl<'a> Section<'a> {
    fn open(path: &'a Path, range: Option<ByteRange>) -> CoreResult<Self> {
        let failed = |err: std::io::Error| refused(path, &err.to_string());
        let file = File::open(path).map_err(failed)?;
        let size = file.metadata().map_err(failed)?.len();
        let range = range.unwrap_or(ByteRange {
            offset: 0,
            length: size,
        });
        let end = range.offset.checked_add(range.length);
        if end.is_none_or(|end| end > size) {
            return Err(refused(path, "it is truncated"));
        }
        Ok(Self {
            path,
            file,
            start: range.offset,
            length: range.length,
        })
    }

    fn refuse(&self, reason: &str) -> CoreError {
        refused(self.path, reason)
    }

    /// Up to `length` bytes, fewer at the end.
    fn read(&mut self, offset: u64, length: u64) -> CoreResult<Vec<u8>> {
        let mut bytes = Vec::new();
        let length = length.min(self.length.saturating_sub(offset));
        self.file
            .seek(SeekFrom::Start(self.start.saturating_add(offset)))
            .and_then(|_| (&mut self.file).take(length).read_to_end(&mut bytes))
            .map_err(|err| refused(self.path, &err.to_string()))?;
        Ok(bytes)
    }

    fn array<const N: usize>(&mut self, offset: u64) -> CoreResult<[u8; N]> {
        self.read(offset, N as u64)?
            .try_into()
            .map_err(|_| self.refuse("it is truncated"))
    }

    fn le32(&mut self, offset: u64) -> CoreResult<u32> {
        self.array(offset).map(u32::from_le_bytes)
    }

    fn le64(&mut self, offset: u64) -> CoreResult<u64> {
        self.array(offset).map(u64::from_le_bytes)
    }

    fn be32(&mut self, offset: u64) -> CoreResult<u32> {
        self.array(offset).map(u32::from_be_bytes)
    }

    fn be64(&mut self, offset: u64) -> CoreResult<u64> {
        self.array(offset).map(u64::from_be_bytes)
    }
}

/// Detects the format of an image and checks that it stands on its own.
pub fn inspect(path: &Path, range: Option<ByteRange>) -> CoreResult<Image> {
    let extension = path.extension().and_then(|extension| extension.to_str());
    let has_extension = |name: &str| extension.is_some_and(|e| e.eq_ignore_ascii_case(name));
    let mut section = Section::open(path, range)?;
    let raw = Image {
        format: ImageFormat::Raw,
        virtual_bytes: section.length,
    };
    // The guest decides what the start of a raw image looks like.
    if range.is_none() && has_extension("raw") {
        return Ok(raw);
    }
    let start = section.read(0, SECTOR)?;
    let (format, virtual_bytes) = if start.starts_with(b"QFI\xfb") {
        (ImageFormat::Qcow2, qcow2_size(&mut section)?)
    } else if start.starts_with(b"KDMV") {
        (ImageFormat::Vmdk, sparse_vmdk_size(&mut section)?)
    } else if start.starts_with(DESCRIPTOR_START) && has_extension("vmdk") {
        if range.is_some() {
            return Err(section.refuse("its content is in another file"));
        }
        (ImageFormat::Vmdk, vmdk_descriptor_size(&mut section)?)
    } else if start.starts_with(b"COWD") {
        return Err(section.refuse("it is a snapshot"));
    } else if start.starts_with(b"vhdxfile") {
        (ImageFormat::Vhdx, vhdx_size(&mut section)?)
    } else if start.get(0x40..0x44) == Some(&0xbeda_107f_u32.to_le_bytes()) {
        // 1 grows on demand, 2 is preallocated, everything else has a parent.
        if !matches!(section.le32(0x4c)?, 1 | 2) {
            return Err(section.refuse("it is a snapshot"));
        }
        (ImageFormat::Vdi, section.le64(0x170)?)
    } else if let Some(size) = vhd_size(&mut section)? {
        (ImageFormat::Vhd, size)
    } else if has_extension("vmdk") || has_extension("vhdx") || has_extension("qcow2") {
        return Err(section.refuse("its content does not match its name"));
    } else {
        return Ok(raw);
    };
    if virtual_bytes == 0 {
        return Err(section.refuse("it is empty"));
    }
    Ok(Image {
        format,
        virtual_bytes,
    })
}

/// Checks an image again and describes it for `qemu-img`.
pub fn node(dir: &Path, image: &ImportedImage) -> CoreResult<Value> {
    let path = resolve(dir, &image.file)?;
    if inspect(&path, image.range)?.format != image.format {
        return Err(refused(&path, "its format has changed"));
    }
    let mut storage = object([
        ("driver", Value::from("file")),
        ("filename", Value::from(path_text(&path)?)),
        ("read-only", Value::from(true)),
    ]);
    if let Some(range) = image.range {
        storage = object([
            ("driver", Value::from("raw")),
            ("offset", Value::from(range.offset)),
            ("size", Value::from(range.length)),
            ("file", storage),
        ]);
    }
    let driver = match image.format {
        ImageFormat::Raw if image.range.is_some() => return Ok(storage),
        ImageFormat::Raw => "raw",
        ImageFormat::Qcow2 => "qcow2",
        ImageFormat::Vmdk => "vmdk",
        ImageFormat::Vhdx => "vhdx",
        ImageFormat::Vhd => "vpc",
        ImageFormat::Vdi => "vdi",
    };
    let mut node = object([("driver", Value::from(driver)), ("file", storage)]);
    if let Some(entries) = node.as_object_mut() {
        match image.format {
            // Checked above, but QEMU must not come to a different conclusion.
            ImageFormat::Qcow2 | ImageFormat::Vmdk => {
                entries.insert("backing".to_owned(), Value::Null);
            }
            // Otherwise the size is derived from a rounded disk geometry.
            ImageFormat::Vhd => {
                entries.insert("force_size_calc".to_owned(), Value::from("current_size"));
            }
            _ => {}
        }
    }
    Ok(node)
}

fn qcow2_size(section: &mut Section) -> CoreResult<u64> {
    let version = section.be32(4)?;
    let has_backing_file = section.be64(8)? != 0;
    // Bit 2 of the incompatible features of version 3 marks an external data file.
    let has_data_file = version != 2 && section.be64(72)? & 4 != 0;
    if has_backing_file || has_data_file {
        return Err(section.refuse("it refers to other files"));
    }
    if section.be32(32)? != 0 {
        return Err(section.refuse("it is encrypted"));
    }
    section.be64(24)
}

fn sparse_vmdk_size(section: &mut Section) -> CoreResult<u64> {
    let capacity = section.le64(12)?;
    if capacity == 0 {
        // QEMU would treat the embedded text as a list of further files.
        return Err(section.refuse("it refers to other files"));
    }
    let offset = section.le64(28)?.saturating_mul(SECTOR);
    let length = section.le64(36)?.saturating_mul(SECTOR);
    if offset != 0 {
        let text = section.read(offset, length.min(MAX_DESCRIPTOR))?;
        check_vmdk_parent(section, &text)?;
    }
    Ok(capacity.saturating_mul(SECTOR))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|part| part == needle)
}

fn has_vmdk_parent(descriptor: &[u8]) -> bool {
    // Like for QEMU, the text ends at the first zero byte.
    let descriptor = descriptor
        .split(|byte| *byte == 0)
        .next()
        .unwrap_or_default();
    let mut lines = descriptor.split(|byte| *byte == b'\n');
    let has_parent_id = lines.any(|line| {
        line.trim_ascii()
            .strip_prefix(b"parentCID=")
            .is_some_and(|cid| !cid.eq_ignore_ascii_case(b"ffffffff"))
    });
    has_parent_id || contains(descriptor, b"parentFileNameHint")
}

fn check_vmdk_parent(section: &Section, descriptor: &[u8]) -> CoreResult<()> {
    if has_vmdk_parent(descriptor) {
        return Err(section.refuse(SNAPSHOT));
    }
    Ok(())
}

/// Extent of a VMDK whose content is in other files.
struct Extent<'a> {
    sectors: u64,
    kind: &'a str,
    name: &'a str,
}

/// Lists the extents of a VMDK descriptor. The error is a reason to refuse it.
fn extents(text: &str) -> Result<Vec<Extent<'_>>, &'static str> {
    // Padding at the end is common.
    let text = text.trim_end_matches('\0');
    let is_harmless = |c: char| !c.is_control() || matches!(c, '\n' | '\r' | '\t');
    if !text.chars().all(is_harmless) {
        return Err("its descriptor is not valid");
    }
    let mut extents = Vec::new();
    for line in text.lines().map(str::trim_ascii) {
        if line.starts_with("RDONLY") || line.starts_with("NOACCESS") {
            return Err("it has parts that are not writable");
        }
        // Everything QEMU could take for an extent has to be understood here.
        if !line.starts_with("RW") {
            continue;
        }
        let extent = parse_extent(line).ok_or("its descriptor is not valid")?;
        match extent.kind {
            "ZERO" | "FLAT" | "VMFS" | "SPARSE" => extents.push(extent),
            "VMFSSPARSE" | "SESPARSE" => return Err(SNAPSHOT),
            _ => return Err("it uses an unsupported kind of storage"),
        }
    }
    Ok(extents)
}

/// Files that a VMDK descriptor refers to, all of them next to it.
pub fn extent_names(descriptor: &str) -> CoreResult<Vec<String>> {
    let refuse = |reason| CoreError::Validation(format!("disk image cannot be used: {reason}"));
    if !descriptor.as_bytes().starts_with(DESCRIPTOR_START) {
        return Err(refuse("it is not a VMDK descriptor"));
    }
    if has_vmdk_parent(descriptor.as_bytes()) {
        return Err(refuse(SNAPSHOT));
    }
    let extents = extents(descriptor).map_err(refuse)?;
    let files = extents.iter().filter(|extent| extent.kind != "ZERO");
    Ok(files.map(|extent| extent.name.to_owned()).collect())
}

/// Reads a VMDK that only lists the files with the content, which have to be next to it.
fn vmdk_descriptor_size(section: &mut Section) -> CoreResult<u64> {
    if section.length > MAX_DESCRIPTOR {
        return Err(section.refuse("its descriptor is too large"));
    }
    let bytes = section.read(0, MAX_DESCRIPTOR)?;
    check_vmdk_parent(section, &bytes)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| section.refuse("its descriptor is not valid UTF-8"))?;
    let mut sectors = 0u64;
    for extent in extents(text).map_err(|reason| section.refuse(reason))? {
        sectors = sectors.saturating_add(extent.sectors);
        if extent.kind == "ZERO" {
            continue;
        }
        let dir = section.path.parent().unwrap_or(Path::new("."));
        let name = extent.name;
        let path = resolve(dir, name)
            .map_err(|_| section.refuse(&format!("its data file '{name}' is missing")))?;
        if extent.kind == "SPARSE" {
            let mut content = Section::open(&path, None)?;
            if content.read(0, 4)? != b"KDMV" {
                return Err(content.refuse("it is not a sparse extent"));
            }
            sparse_vmdk_size(&mut content)?;
        }
    }
    Ok(sectors.saturating_mul(SECTOR))
}

/// Splits `RW 4192256 SPARSE "disk-s001.vmdk" 0`. The name cannot leave the directory or select
/// one of QEMU's network protocols.
fn parse_extent(line: &str) -> Option<Extent<'_>> {
    let mut parts = line.splitn(2, '"');
    let mut head = parts.next()?.split_ascii_whitespace();
    if head.next()? != "RW" {
        return None;
    }
    let sectors = head.next()?.parse().ok()?;
    let kind = head.next()?;
    if head.next().is_some() {
        return None;
    }
    let name = match parts.next() {
        Some(rest) => rest.split_once('"')?.0,
        None if kind == "ZERO" => "",
        None => return None,
    };
    let harmless = !name.contains(['/', '\\', ':', '%']) && !name.starts_with('.');
    harmless.then_some(Extent {
        sectors,
        kind,
        name,
    })
}

/// `None` if the section is not a VHD. Its footer is the last sector.
fn vhd_size(section: &mut Section) -> CoreResult<Option<u64>> {
    let Some(footer) = section.length.checked_sub(SECTOR) else {
        return Ok(None);
    };
    if section.read(footer, 8)? != b"conectix" {
        return Ok(None);
    }
    // 2 is fixed, 3 is dynamic, 4 has a parent.
    if !matches!(section.be32(footer + 60)?, 2 | 3) {
        return Err(section.refuse("it is a snapshot"));
    }
    section.be64(footer + 48).map(Some)
}

fn vhdx_size(section: &mut Section) -> CoreResult<u64> {
    // Both tables start with a signature, a count, and entries of 32 bytes led by a GUID.
    let regions = u64::from(section.le32(VHDX_REGION_TABLE + 8)?).min(2047);
    for index in 0..regions {
        let region = VHDX_REGION_TABLE + 16 + index * 32;
        if section.array::<16>(region)? != VHDX_METADATA {
            continue;
        }
        let table = section.le64(region + 16)?;
        let items = u64::from(u16::from_le_bytes(section.array(table.saturating_add(10))?));
        for index in 0..items {
            let item = table.saturating_add(32 + index * 32);
            if section.array::<16>(item)? == VHDX_DISK_SIZE {
                let offset = u64::from(section.le32(item.saturating_add(16))?);
                return section.le64(table.saturating_add(offset));
            }
        }
    }
    Err(section.refuse("its metadata is damaged"))
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn is_refused(result: &CoreResult<Image>) -> bool {
        matches!(result, Err(CoreError::Validation(_)))
    }

    #[test]
    fn qcow2_images_referring_to_other_files_are_refused() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("image");
        let check = |changes: &[(usize, u8)], length: usize| {
            let mut header = vec![0u8; 104];
            header.splice(0..8, *b"QFI\xfb\0\0\0\x03");
            // One GiB.
            for (index, value) in [(28, 0x40)].iter().chain(changes) {
                header.splice(*index..=*index, [*value]);
            }
            header.truncate(length);
            std::fs::write(&path, &header)?;
            Ok::<_, std::io::Error>(inspect(&path, None))
        };
        let good = check(&[], 104)??;
        assert_eq!(good.format, ImageFormat::Qcow2);
        assert_eq!(good.virtual_bytes, 1 << 30);
        assert!(is_refused(&check(&[(15, 104)], 104)?), "backing file");
        assert!(is_refused(&check(&[(79, 4)], 104)?), "data file");
        assert!(is_refused(&check(&[(35, 2)], 104)?), "encryption");
        assert!(is_refused(&check(&[], 20)?), "truncated");

        std::fs::write(&path, b"boot sector")?;
        assert_eq!(inspect(&path, None)?.format, ImageFormat::Raw);
        // What a guest wrote to its raw disk is not a format.
        let raw = dir.path().join("disk.raw");
        std::fs::write(&raw, b"QFI\xfb")?;
        assert_eq!(inspect(&raw, None)?.format, ImageFormat::Raw);
        Ok(())
    }

    #[test]
    fn vmdk_descriptors_only_reach_files_next_to_them() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("vm.vmdk");
        std::fs::write(dir.path().join("vm-flat.vmdk"), [0u8; 1024])?;
        let check = |body: &str| {
            let text = format!("# Disk DescriptorFile\nversion=1\nparentCID=ffffffff\n{body}\n");
            std::fs::write(&path, text)?;
            Ok::<_, std::io::Error>(inspect(&path, None))
        };
        let good = check("RW 2 VMFS \"vm-flat.vmdk\"\nRW 2 ZERO\nddb.x = \"1\"")??;
        assert_eq!(good.format, ImageFormat::Vmdk);
        assert_eq!(good.virtual_bytes, 2048);
        for hostile in [
            "RW 2 FLAT \"/etc/shadow\" 0",
            "RW 2 FLAT \"../secret\" 0",
            "RW 2 FLAT \"nbd:host:1\" 0",
            "RW 2 FLAT \"missing.vmdk\" 0",
            "RW 2 SPARSE \"vm-flat.vmdk\"",
            "RW\n2 FLAT \"/etc/shadow\" 0",
            "\u{b}RW 2 FLAT \"/etc/shadow\" 0",
            "RW 2 VMFSSPARSE \"vm-flat.vmdk\"",
            "RW 2 VMFS \"vm-flat.vmdk\"\nparentFileNameHint=\"/x\"",
            "parentCID=12345678\nRW 2 VMFS \"vm-flat.vmdk\"",
            "ddb.x = \"1\"",
        ] {
            assert!(is_refused(&check(hostile)?), "{hostile}");
        }
        // Inside an archive there is nothing next to it.
        check("RW 2 VMFS \"vm-flat.vmdk\"")??;
        let range = ByteRange {
            offset: 0,
            length: 60,
        };
        assert!(is_refused(&inspect(&path, Some(range))));
        Ok(())
    }

    #[test]
    fn embedded_vmdk_descriptors_are_checked() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("vm.vmdk");
        let check = |capacity: u8, descriptor: &str| {
            let mut content = vec![0u8; 1024];
            content.splice(0..4, *b"KDMV");
            content.splice(12..13, [capacity]);
            content.splice(28..29, [1]);
            content.splice(36..37, [1]);
            content.splice(512..512 + descriptor.len(), descriptor.bytes());
            std::fs::write(&path, &content)?;
            Ok::<_, std::io::Error>(inspect(&path, None))
        };
        assert_eq!(check(8, "parentCID=FFFFFFFF")??.virtual_bytes, 4096);
        assert!(is_refused(&check(0, "RW 2 FLAT \"/etc/shadow\"")?));
        assert!(is_refused(&check(8, "parentCID=00000001")?));
        assert!(is_refused(&check(8, "parentFileNameHint=\"x\"")?));
        Ok(())
    }

    #[test]
    fn names_stay_inside_the_directory() -> TestResult {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("library"))?;
        std::fs::write(dir.path().join("secret"), b"x")?;
        std::fs::write(dir.path().join("library/image"), b"x")?;
        let library = dir.path().join("library");
        assert!(resolve(&library, "image").is_ok());
        assert!(resolve(&library, "../secret").is_err());
        assert!(resolve(&library, "missing").is_err());
        Ok(())
    }
}
