//! Minimal ISO 9660 writer with Joliet names, for small files in the root directory.
//!
//! cloud-init and Windows Setup find their configuration on such a volume by its label and by file
//! names that plain ISO 9660 cannot represent.

use thiserror::Error;
use zeroize::Zeroizing;

const SECTOR: usize = 2048;
const PRIMARY_DESCRIPTOR: usize = 16;
const JOLIET_DESCRIPTOR: usize = 17;
const TERMINATOR: usize = 18;
const PRIMARY_PATH_LE: usize = 19;
const PRIMARY_PATH_BE: usize = 20;
const JOLIET_PATH_LE: usize = 21;
const JOLIET_PATH_BE: usize = 22;
const PRIMARY_ROOT: usize = 23;
const JOLIET_ROOT: usize = 24;
const FIRST_FILE: usize = 25;
/// Path table with only the root directory.
const PATH_TABLE_BYTES: u32 = 10;
/// 1980-01-01 00:00 UTC. A fixed date keeps images reproducible.
const RECORD_DATE: [u8; 7] = [80, 1, 1, 0, 0, 0, 0];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum IsoError {
    #[error("invalid ISO volume label")]
    Label,
    #[error("invalid ISO file name '{0}'")]
    Name(String),
    #[error("ISO content is too large")]
    TooLarge,
}

pub struct IsoFile<'a> {
    pub name: &'a str,
    pub content: &'a [u8],
}

/// Builds an image whose root directory contains `files`. The buffer is wiped when dropped,
/// because the files usually contain credentials.
pub fn build(label: &str, files: &[IsoFile<'_>]) -> Result<Zeroizing<Vec<u8>>, IsoError> {
    let valid_label = (1..=16).contains(&label.len())
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid_label {
        return Err(IsoError::Label);
    }
    let mut placed = Vec::with_capacity(files.len());
    let mut next_sector = FIRST_FILE;
    for (index, file) in files.iter().enumerate() {
        let valid_name = (1..=64).contains(&file.name.len())
            && file
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
        if !valid_name {
            return Err(IsoError::Name(file.name.to_owned()));
        }
        placed.push(Placed {
            // Only readers without Joliet support see this name.
            short_name: format!("F{index:07}.;1"),
            sector: to_u32(next_sector)?,
            file,
        });
        next_sector += file.content.len().div_ceil(SECTOR);
    }
    let total = to_u32(next_sector)?;

    // Allocated once, so no unwiped copy is left behind by a growing buffer.
    let mut image = Zeroizing::new(vec![0u8; next_sector * SECTOR]);
    write_at(
        &mut image,
        PRIMARY_DESCRIPTOR,
        &descriptor(1, label, total, PRIMARY_ROOT)?,
    );
    write_at(
        &mut image,
        JOLIET_DESCRIPTOR,
        &descriptor(2, label, total, JOLIET_ROOT)?,
    );
    write_at(&mut image, TERMINATOR, b"\xffCD001\x01");
    for (sector, root, big_endian) in [
        (PRIMARY_PATH_LE, PRIMARY_ROOT, false),
        (PRIMARY_PATH_BE, PRIMARY_ROOT, true),
        (JOLIET_PATH_LE, JOLIET_ROOT, false),
        (JOLIET_PATH_BE, JOLIET_ROOT, true),
    ] {
        write_at(&mut image, sector, &path_table(to_u32(root)?, big_endian));
    }

    let mut by_short_name: Vec<(Vec<u8>, &Placed<'_>)> = placed
        .iter()
        .map(|entry| (entry.short_name.clone().into_bytes(), entry))
        .collect();
    let mut by_long_name: Vec<(Vec<u8>, &Placed<'_>)> = placed
        .iter()
        .map(|entry| (ucs2(&format!("{};1", entry.file.name)), entry))
        .collect();
    for (sector, entries) in [
        (PRIMARY_ROOT, &mut by_short_name),
        (JOLIET_ROOT, &mut by_long_name),
    ] {
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        write_at(&mut image, sector, &directory(sector, entries)?);
    }
    for entry in &placed {
        let sector = usize::try_from(entry.sector).map_err(|_| IsoError::TooLarge)?;
        write_at(&mut image, sector, entry.file.content);
    }
    Ok(image)
}

struct Placed<'a> {
    short_name: String,
    sector: u32,
    file: &'a IsoFile<'a>,
}

fn to_u32(value: usize) -> Result<u32, IsoError> {
    u32::try_from(value).map_err(|_| IsoError::TooLarge)
}

fn write_at(image: &mut [u8], sector: usize, bytes: &[u8]) {
    for (target, byte) in image.iter_mut().skip(sector * SECTOR).zip(bytes) {
        *target = *byte;
    }
}

fn ucs2(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

/// ISO 9660 stores numbers in both byte orders.
fn both_u32(value: u32) -> [u8; 8] {
    let mut bytes = [0; 8];
    let (little, big) = bytes.split_at_mut(4);
    little.copy_from_slice(&value.to_le_bytes());
    big.copy_from_slice(&value.to_be_bytes());
    bytes
}

fn both_u16(value: u16) -> [u8; 4] {
    let ([a, b], [c, d]) = (value.to_le_bytes(), value.to_be_bytes());
    [a, b, c, d]
}

/// Appends `text` padded to `length` bytes.
fn padded(out: &mut Vec<u8>, text: &[u8], length: usize, padding: &[u8]) {
    let fill = padding
        .iter()
        .cycle()
        .take(length.saturating_sub(text.len()));
    out.extend(text.iter().chain(fill));
}

fn descriptor(kind: u8, label: &str, total: u32, root: usize) -> Result<Vec<u8>, IsoError> {
    let joliet = kind == 2;
    let space: &[u8] = if joliet { &[0, b' '] } else { b" " };
    let label = if joliet {
        ucs2(label)
    } else {
        label.as_bytes().to_vec()
    };
    let (path_le, path_be) = if joliet {
        (JOLIET_PATH_LE, JOLIET_PATH_BE)
    } else {
        (PRIMARY_PATH_LE, PRIMARY_PATH_BE)
    };

    let mut out = Vec::with_capacity(SECTOR);
    out.push(kind);
    out.extend(b"CD001\x01\x00");
    padded(&mut out, &[], 32, space);
    padded(&mut out, &label, 32, space);
    out.extend([0; 8]);
    out.extend(both_u32(total));
    // UCS-2 level 3.
    padded(&mut out, if joliet { b"%/E" } else { &[] }, 32, &[0]);
    out.extend(both_u16(1));
    out.extend(both_u16(1));
    out.extend(both_u16(2048));
    out.extend(both_u32(PATH_TABLE_BYTES));
    out.extend(to_u32(path_le)?.to_le_bytes());
    out.extend([0; 4]);
    out.extend(to_u32(path_be)?.to_be_bytes());
    out.extend([0; 4]);
    out.extend(record(&[0], to_u32(root)?, to_u32(SECTOR)?, true)?);
    // Volume set, publisher, preparer, and application identifiers.
    padded(&mut out, &[], 4 * 128, space);
    // Copyright, abstract, and bibliographic file identifiers have an odd length.
    for _ in 0..3 {
        padded(&mut out, &[], 36, space);
        out.push(0);
    }
    out.extend(b"1980010100000000\x00");
    out.extend(b"1980010100000000\x00");
    out.extend(b"0000000000000000\x00");
    out.extend(b"0000000000000000\x00");
    out.push(1);
    Ok(out)
}

fn path_table(root: u32, big_endian: bool) -> Vec<u8> {
    let mut out = vec![1, 0];
    out.extend(if big_endian {
        root.to_be_bytes()
    } else {
        root.to_le_bytes()
    });
    // The parent of the root is the root itself, directory number 1.
    out.extend(if big_endian { [0, 1] } else { [1, 0] });
    out.extend([0, 0]);
    out
}

fn directory(sector: usize, entries: &[(Vec<u8>, &Placed<'_>)]) -> Result<Vec<u8>, IsoError> {
    let mut out = Vec::with_capacity(SECTOR);
    for itself_and_parent in [0u8, 1] {
        out.extend(record(
            &[itself_and_parent],
            to_u32(sector)?,
            to_u32(SECTOR)?,
            true,
        )?);
    }
    for (name, entry) in entries {
        let size = to_u32(entry.file.content.len())?;
        out.extend(record(name, entry.sector, size, false)?);
    }
    if out.len() > SECTOR {
        return Err(IsoError::TooLarge);
    }
    Ok(out)
}

fn record(name: &[u8], sector: u32, size: u32, is_directory: bool) -> Result<Vec<u8>, IsoError> {
    let name_len = u8::try_from(name.len()).map_err(|_| IsoError::TooLarge)?;
    let length = (33 + name.len()).next_multiple_of(2);
    let mut out = Vec::with_capacity(length);
    out.push(u8::try_from(length).map_err(|_| IsoError::TooLarge)?);
    out.push(0);
    out.extend(both_u32(sector));
    out.extend(both_u32(size));
    out.extend(RECORD_DATE);
    out.push(if is_directory { 2 } else { 0 });
    out.extend([0, 0]);
    out.extend(both_u16(1));
    out.push(name_len);
    out.extend(name);
    out.resize(length, 0);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sector(image: &[u8], index: usize) -> &[u8] {
        image.chunks(SECTOR).nth(index).unwrap_or_default()
    }

    #[test]
    fn image_contains_label_names_and_content() -> Result<(), IsoError> {
        let large = vec![b'x'; SECTOR + 1];
        let image = build(
            "cidata",
            &[
                IsoFile {
                    name: "user-data",
                    content: b"#cloud-config\n",
                },
                IsoFile {
                    name: "large.bin",
                    content: &large,
                },
            ],
        )?;
        assert_eq!(image.len(), (FIRST_FILE + 3) * SECTOR);
        for (index, kind) in [(PRIMARY_DESCRIPTOR, 1), (JOLIET_DESCRIPTOR, 2)] {
            let descriptor = sector(&image, index);
            assert_eq!(descriptor.first(), Some(&kind));
            assert_eq!(descriptor.get(1..6), Some(&b"CD001"[..]));
            // Logical block size and the root directory record sit at fixed offsets.
            assert_eq!(descriptor.get(128..132), Some(&[0, 8, 8, 0][..]));
            assert_eq!(descriptor.get(156), Some(&34));
            assert_eq!(descriptor.get(881), Some(&1));
        }
        assert!(
            sector(&image, PRIMARY_DESCRIPTOR)
                .get(40..)
                .is_some_and(|rest| rest.starts_with(b"cidata "))
        );
        let name = ucs2("user-data;1");
        assert!(
            sector(&image, JOLIET_ROOT)
                .windows(name.len())
                .any(|window| window == name)
        );
        assert!(sector(&image, FIRST_FILE).starts_with(b"#cloud-config\n\0"));
        assert!(sector(&image, FIRST_FILE + 2).starts_with(b"x\0"));
        Ok(())
    }

    #[test]
    fn invalid_names_and_labels_are_refused() {
        let file = |name| IsoFile { name, content: b"" };
        assert_eq!(build("", &[]), Err(IsoError::Label));
        assert_eq!(build("a b", &[]), Err(IsoError::Label));
        for name in ["", "a/b", "\u{e4}"] {
            assert!(build("cidata", &[file(name)]).is_err(), "{name:?}");
        }
        let many: Vec<String> = (0..60).map(|i| format!("a-long-file-name-{i}")).collect();
        let files: Vec<_> = many.iter().map(|name| file(name)).collect();
        assert_eq!(build("cidata", &files), Err(IsoError::TooLarge));
    }
}
