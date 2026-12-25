//! Proxmox VE backup archives (`.vma`, `.vma.zst`, `.vma.gz`).
//!
//! An archive is a header with the configuration and the list of disks, followed by extents. Each
//! extent describes up to 59 clusters of 64 KiB from any disk; blocks of 4 KiB that contain only
//! zeros are left out. All numbers are big-endian, except for the sizes inside the blob table.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use md5::{Digest, Md5};
use whiter_core::{CoreError, CoreResult};

use crate::Progress;
use crate::machine::{ForeignDisk, ForeignMachine, Source, invalid};
use crate::proxmox;

const HEADER_SIZE: usize = 12_288;
const MAX_HEADER_SIZE: usize = 16 * 1024 * 1024;
const CHECKSUM_OFFSET: usize = 32;
const CONFIG_NAMES: usize = 2044;
const CONFIG_DATA: usize = 3068;
const MAX_CONFIGS: usize = 256;
const DEVICES: usize = 4096;
const DEVICE_SIZE: usize = 32;
const EXTENT_HEADER: usize = 512;
const EXTENT_CHECKSUM_OFFSET: usize = 24;
const EXTENT_ENTRIES: usize = 40;
const BLOCK: usize = 4096;
const CLUSTER: u64 = 64 * 1024;
const DISK_PREFIX: &str = "drive-";

struct Device {
    name: String,
    size: u64,
}

struct Archive {
    reader: Box<dyn Read>,
    config: String,
    /// By the number used in extents, which starts at one.
    devices: HashMap<u8, Device>,
}

fn damaged(reason: &str) -> CoreError {
    invalid(format!("the backup is damaged: {reason}"))
}

fn unreadable(err: std::io::Error) -> CoreError {
    invalid(format!("failed to read the backup: {err}"))
}

fn field<const N: usize>(bytes: &[u8], offset: usize) -> CoreResult<[u8; N]> {
    bytes
        .get(offset..offset + N)
        .and_then(|part| part.try_into().ok())
        .ok_or_else(|| damaged("it is truncated"))
}

fn be32(bytes: &[u8], offset: usize) -> CoreResult<u32> {
    field(bytes, offset).map(u32::from_be_bytes)
}

fn be64(bytes: &[u8], offset: usize) -> CoreResult<u64> {
    field(bytes, offset).map(u64::from_be_bytes)
}

/// The checksum is calculated as if its own field contained zeros.
fn has_valid_checksum(bytes: &[u8], offset: usize) -> CoreResult<bool> {
    let expected: [u8; 16] = field(bytes, offset)?;
    let mut hash = Md5::new();
    hash.update(bytes.get(..offset).unwrap_or_default());
    hash.update([0u8; 16]);
    hash.update(bytes.get(offset + 16..).unwrap_or_default());
    Ok(hash.finalize().as_slice() == expected)
}

/// Counts compressed bytes, whose total is known in advance.
struct Counted {
    file: File,
    progress: Arc<dyn Fn(u64) + Send + Sync>,
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.file.read(buffer)?;
        (self.progress)(count as u64);
        Ok(count)
    }
}

impl Archive {
    fn open(path: &Path, on_read: Arc<dyn Fn(u64) + Send + Sync>) -> CoreResult<Self> {
        let file = std::io::BufReader::with_capacity(
            256 * 1024,
            Counted {
                file: File::open(path).map_err(unreadable)?,
                progress: on_read,
            },
        );
        let extension = path.extension().and_then(|extension| extension.to_str());
        let mut reader: Box<dyn Read> = match extension {
            Some("zst") => Box::new(
                ruzstd::decoding::StreamingDecoder::new(file)
                    .map_err(|err| damaged(&err.to_string()))?,
            ),
            Some("gz") => Box::new(flate2::read::MultiGzDecoder::new(file)),
            Some("lzo") => {
                return Err(invalid(
                    "LZO backups are not supported, decompress the file with lzop first",
                ));
            }
            _ => Box::new(file),
        };

        let mut header = vec![0u8; HEADER_SIZE];
        reader.read_exact(&mut header).map_err(unreadable)?;
        if !header.starts_with(b"VMA\0") || be32(&header, 4)? != 1 {
            return Err(invalid("the file is not a Proxmox backup of version 1"));
        }
        let size = be32(&header, 56)? as usize;
        if !(HEADER_SIZE..=MAX_HEADER_SIZE).contains(&size) {
            return Err(damaged("its header has an invalid size"));
        }
        header.resize(size, 0);
        let rest = header.get_mut(HEADER_SIZE..).unwrap_or_default();
        reader.read_exact(rest).map_err(unreadable)?;
        if !has_valid_checksum(&header, CHECKSUM_OFFSET)? {
            return Err(damaged("the checksum of its header does not match"));
        }

        let blobs = be32(&header, 48)? as usize;
        let blob = |pointer: usize| -> CoreResult<&[u8]> {
            let start = blobs.saturating_add(pointer);
            let length = usize::from(u16::from_le_bytes(field(&header, start)?));
            header
                .get(start + 2..start + 2 + length)
                .ok_or_else(|| damaged("its header is inconsistent"))
        };
        let text = |pointer: u32| -> CoreResult<String> {
            let bytes = blob(pointer as usize)?;
            let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
            Ok(String::from_utf8_lossy(bytes.get(..end).unwrap_or_default()).into_owned())
        };
        let mut config = String::new();
        for index in 0..MAX_CONFIGS {
            let name = be32(&header, CONFIG_NAMES + index * 4)?;
            if name != 0 && text(name)? == "qemu-server.conf" {
                config = text(be32(&header, CONFIG_DATA + index * 4)?)?;
            }
        }
        let mut devices = HashMap::new();
        for id in 1..=u8::MAX {
            let entry = DEVICES + usize::from(id) * DEVICE_SIZE;
            let (name, size) = (be32(&header, entry)?, be64(&header, entry + 8)?);
            if name != 0 && size != 0 {
                let name = text(name)?;
                devices.insert(id, Device { name, size });
            }
        }
        Ok(Self {
            reader,
            config,
            devices,
        })
    }

    /// Reads the next extent header, or `None` at the end.
    fn next_extent(&mut self) -> CoreResult<Option<Vec<u8>>> {
        let mut header = Vec::with_capacity(EXTENT_HEADER);
        (&mut self.reader)
            .take(EXTENT_HEADER as u64)
            .read_to_end(&mut header)
            .map_err(unreadable)?;
        if header.is_empty() {
            return Ok(None);
        }
        if header.len() < EXTENT_HEADER || !header.starts_with(b"VMAE") {
            return Err(damaged("it is truncated"));
        }
        if !has_valid_checksum(&header, EXTENT_CHECKSUM_OFFSET)? {
            return Err(damaged("a checksum does not match"));
        }
        Ok(Some(header))
    }
}

pub(crate) fn inspect(source: &Source) -> CoreResult<ForeignMachine> {
    let archive = Archive::open(source.path, Arc::new(|_| ()))?;
    proxmox::parse(&archive.config, source.stem(), |slot, _| {
        let label = format!("{DISK_PREFIX}{slot}");
        let device = archive.devices.values().find(|device| device.name == label);
        Ok(device.map(|device| ForeignDisk {
            label,
            image: None,
            virtual_bytes: device.size,
        }))
    })
}

struct Output {
    file: File,
    size: u64,
    clusters: u64,
}

/// Writes the disks named in `labels` to `<dir>/<label>.raw`. Blocks of zeros become holes.
pub(crate) fn extract(
    path: &Path,
    dir: &Path,
    labels: &[&str],
    progress: &Progress,
) -> CoreResult<()> {
    progress.restart(std::fs::metadata(path).map_err(unreadable)?.len());
    let read = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counter = Arc::clone(&read);
    let mut archive = Archive::open(
        path,
        Arc::new(move |bytes| {
            counter.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        }),
    )?;
    let failed = |err: std::io::Error| CoreError::Storage(format!("failed to extract: {err}"));
    let mut outputs = HashMap::new();
    for (id, device) in &archive.devices {
        if labels.contains(&device.name.as_str()) {
            let file = File::create_new(dir.join(format!("{}.raw", device.name)));
            let file = file.map_err(failed)?;
            file.set_len(device.size).map_err(failed)?;
            let output = Output {
                file,
                size: device.size,
                clusters: 0,
            };
            outputs.insert(*id, output);
        }
    }

    let mut block = [0u8; BLOCK];
    while let Some(header) = archive.next_extent()? {
        let entries = header.get(EXTENT_ENTRIES..).unwrap_or_default();
        for entry in entries.as_chunks::<8>().0 {
            let entry = u64::from_be_bytes(*entry);
            let (mask, id) = ((entry >> 48) as u16, (entry >> 32) as u8);
            let cluster = (entry & u64::from(u32::MAX)) * CLUSTER;
            if id == 0 {
                continue;
            }
            let mut output = outputs.get_mut(&id);
            if let Some(output) = &mut output {
                if cluster >= output.size {
                    return Err(damaged("it writes behind the end of a disk"));
                }
                output.clusters += 1;
            }
            for index in 0..16u64 {
                if mask & (1 << index) == 0 {
                    continue;
                }
                archive.reader.read_exact(&mut block).map_err(unreadable)?;
                let Some(output) = &mut output else {
                    continue;
                };
                let offset = cluster + index * BLOCK as u64;
                // The size of a disk does not have to be a multiple of the block size.
                let length = output.size.saturating_sub(offset).min(BLOCK as u64);
                let content = block.get(..length as usize).unwrap_or_default();
                output
                    .file
                    .seek(SeekFrom::Start(offset))
                    .and_then(|_| output.file.write_all(content))
                    .map_err(failed)?;
            }
        }
        progress.advance(read.swap(0, std::sync::atomic::Ordering::Relaxed));
    }
    for output in outputs.values() {
        if output.clusters != output.size.div_ceil(CLUSTER) {
            return Err(damaged("parts of a disk are missing"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn seal(bytes: &mut [u8], offset: usize) {
        let checksum = Md5::digest(&bytes);
        for (target, byte) in bytes.iter_mut().skip(offset).zip(checksum) {
            *target = byte;
        }
    }

    fn put(bytes: &mut Vec<u8>, offset: usize, value: &[u8]) {
        bytes.splice(offset..offset + value.len(), value.iter().copied());
    }

    /// Archive with one disk of 64 KiB + 512 bytes, whose second block contains `7`.
    fn archive() -> Vec<u8> {
        let mut blobs = vec![0u8];
        let mut add = |content: &[u8]| {
            let pointer = blobs.len() as u32;
            blobs.extend((content.len() as u16).to_le_bytes());
            blobs.extend(content);
            pointer.to_be_bytes()
        };
        let config = b"name: web\nscsi0: local:x,size=1G\nvirtio1: local:y,backup=0\n\0";
        let (name, data) = (add(b"qemu-server.conf\0"), add(config));
        let device = add(b"drive-scsi0\0");
        let size = HEADER_SIZE + 512;
        let mut header = vec![0u8; size];
        put(&mut header, 0, b"VMA\0\0\0\0\x01");
        put(&mut header, 48, &(HEADER_SIZE as u32).to_be_bytes());
        put(&mut header, 52, &(blobs.len() as u32).to_be_bytes());
        put(&mut header, 56, &(size as u32).to_be_bytes());
        put(&mut header, CONFIG_NAMES, &name);
        put(&mut header, CONFIG_DATA, &data);
        put(&mut header, DEVICES + DEVICE_SIZE, &device);
        put(
            &mut header,
            DEVICES + DEVICE_SIZE + 8,
            &(CLUSTER + 512).to_be_bytes(),
        );
        put(&mut header, HEADER_SIZE, &blobs);
        seal(&mut header, CHECKSUM_OFFSET);

        let mut extent = vec![0u8; EXTENT_HEADER];
        put(&mut extent, 0, b"VMAE");
        let entry = |mask: u64, cluster: u64| (mask << 48 | 1 << 32 | cluster).to_be_bytes();
        put(&mut extent, EXTENT_ENTRIES, &entry(1, 1));
        put(&mut extent, EXTENT_ENTRIES + 8, &entry(2, 0));
        seal(&mut extent, EXTENT_CHECKSUM_OFFSET);
        [header, extent, vec![9; BLOCK], vec![7; BLOCK]].concat()
    }

    #[test]
    fn backups_are_unpacked_and_checked() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("vzdump.vma");
        let good = archive();
        let extract_bytes = |bytes: &[u8]| {
            std::fs::write(&path, bytes)?;
            let _ = std::fs::remove_file(dir.path().join("drive-scsi0.raw"));
            let progress = Progress::default();
            let result = extract(&path, dir.path(), &["drive-scsi0"], &progress);
            if result.is_ok() {
                assert_eq!(progress.done(), progress.total());
            }
            Ok::<_, std::io::Error>(result)
        };
        extract_bytes(&good)??;
        let disk = std::fs::read(dir.path().join("drive-scsi0.raw"))?;
        assert_eq!(disk.len() as u64, CLUSTER + 512);
        let expected = [vec![0; BLOCK], vec![7; BLOCK]].concat();
        assert!(disk.starts_with(&expected));
        assert!(disk.ends_with(&[&[0u8; 512][..], &[9u8; 512]].concat()));

        let machine = crate::inspect(dir.path(), "vzdump.vma")?;
        assert_eq!(machine.name, "web");
        assert_eq!(machine.disks.len(), 1);
        assert_eq!(machine.warnings.len(), 1);

        let mut flipped_header = good.clone();
        put(&mut flipped_header, 5000, &[1]);
        let mut flipped_extent = good.clone();
        put(&mut flipped_extent, HEADER_SIZE + 512 + 100, &[1]);
        let without_extents = good.get(..HEADER_SIZE + 512).unwrap_or_default();
        let truncated = good.get(..good.len() - 1).unwrap_or_default();
        for bad in [&flipped_header, &flipped_extent, without_extents, truncated] {
            assert!(extract_bytes(bad)?.is_err());
        }

        let packed = dir.path().join("packed.vma.gz");
        let mut encoder =
            flate2::write::GzEncoder::new(File::create(&packed)?, flate2::Compression::fast());
        encoder.write_all(&good)?;
        encoder.finish()?;
        assert_eq!(crate::inspect(dir.path(), "packed.vma.gz")?.name, "web");
        Ok(())
    }
}
