//! Finds the volumes on a disk: partitions, and logical volumes of LVM.

use whiter_core::{CoreError, CoreResult};

use super::FileSystem;
use crate::reader::Section;

const SECTOR: u64 = 512;
const MAX_PARTITIONS: u32 = 1024;
const MAX_LVM_TEXT: u64 = 16 * 1024 * 1024;
const MAX_NESTING: usize = 8;

/// Reads the beginning of something that may be shorter.
fn read<const N: usize>(section: &Section, offset: u64) -> Option<[u8; N]> {
    let mut data = [0; N];
    section.read_exact_at(offset, &mut data).ok()?;
    Some(data)
}

fn le_u32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn le_u64(data: &[u8], at: usize) -> Option<u64> {
    let bytes = data.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// Recognizes a file system by its beginning.
pub(super) fn file_system(section: &Section) -> FileSystem {
    let has = |offset: u64, magic: &[u8]| {
        let mut found = vec![0; magic.len()];
        section.read_exact_at(offset, &mut found).is_ok() && found == magic
    };
    if has(1024 + 56, &[0x53, 0xef]) {
        FileSystem::Ext4
    } else if has(3, b"NTFS    ") {
        FileSystem::Ntfs
    } else if has(82, b"FAT32   ") || has(54, b"FAT12   ") || has(54, b"FAT16   ") {
        FileSystem::Fat
    } else if has(0, b"XFSB") {
        FileSystem::Xfs
    } else if has(0x1_0040, b"_BHRfS_M") {
        FileSystem::Btrfs
    } else if has(0, b"LUKS\xba\xbe") || has(3, b"-FVE-FS-") {
        FileSystem::Encrypted
    } else if has(4096 - 10, b"SWAPSPACE2") {
        FileSystem::Swap
    } else {
        FileSystem::Unknown
    }
}

/// Everything that can hold a file system, with its name.
pub(super) fn volumes(disk: &Section) -> CoreResult<Vec<(String, Section)>> {
    let whole = || vec![("disk".to_owned(), disk.clone())];
    if file_system(disk) != FileSystem::Unknown {
        return Ok(whole());
    }
    let mut found = Vec::new();
    let partitions = match guid_partitions(disk) {
        Some(partitions) => partitions,
        None => mbr_partitions(disk),
    };
    let is_plain = partitions.is_empty();
    let partitions = partitions.into_iter().filter_map(|(number, start, count)| {
        let bytes = count.checked_mul(SECTOR)?;
        let part = disk.part(start.checked_mul(SECTOR)?, bytes)?;
        Some((format!("part{number}"), part))
    });
    let candidates = if is_plain {
        whole()
    } else {
        partitions.collect()
    };
    for (name, section) in candidates {
        match logical_volumes(&section)? {
            Some(volumes) => found.extend(volumes),
            None => found.push((name, section)),
        }
    }
    Ok(found)
}

/// Number, first sector, and count of sectors of every partition.
type Partitions = Vec<(u32, u64, u64)>;

fn guid_partitions(disk: &Section) -> Option<Partitions> {
    // Some disks have larger sectors, but no virtual ones.
    let header = read::<92>(disk, SECTOR)?;
    if &header[..8] != b"EFI PART" {
        return None;
    }
    let table = le_u64(&header, 72)?.checked_mul(SECTOR)?;
    let count = le_u32(&header, 80)?.min(MAX_PARTITIONS);
    let entry_bytes = u64::from(le_u32(&header, 84)?);
    let mut partitions = Vec::new();
    for index in 0..count {
        let offset = entry_bytes.checked_mul(index.into())?.checked_add(table)?;
        let Some(entry) = read::<48>(disk, offset) else {
            break;
        };
        let (first, last) = (le_u64(&entry, 32)?, le_u64(&entry, 40)?);
        if entry[..16] != [0; 16] && first > 0 && last >= first {
            partitions.push((index + 1, first, last - first + 1));
        }
    }
    Some(partitions)
}

fn mbr_partitions(disk: &Section) -> Partitions {
    let mut partitions = Vec::new();
    let Some(entries) = mbr_entries(disk, 0) else {
        return partitions;
    };
    let mut extended = None;
    for (number, (kind, start, count)) in (1..).zip(entries) {
        if is_extended(kind) {
            extended = Some(start);
        } else if kind != 0 && count > 0 {
            partitions.push((number, start, count));
        }
    }
    // Each logical partition points to the next one.
    let mut next = extended;
    for number in 5..60 {
        let (Some(base), Some(at)) = (extended, next) else {
            break;
        };
        let Some([own, link, ..]) = mbr_entries(disk, at) else {
            break;
        };
        if own.0 != 0 && own.2 > 0 {
            partitions.push((number, at + own.1, own.2));
        }
        next = is_extended(link.0).then_some(base + link.1);
    }
    partitions
}

fn is_extended(kind: u8) -> bool {
    matches!(kind, 0x05 | 0x0f | 0x85)
}

/// Type, first sector, and count of sectors.
fn mbr_entries(disk: &Section, sector: u64) -> Option<[(u8, u64, u64); 4]> {
    let data = read::<512>(disk, sector.checked_mul(SECTOR)?)?;
    if data[510..] != [0x55, 0xaa] {
        return None;
    }
    let mut entries = [(0, 0, 0); 4];
    for (index, entry) in entries.iter_mut().enumerate() {
        let at = 446 + 16 * index;
        let (start, count) = (le_u32(&data, at + 8)?, le_u32(&data, at + 12)?);
        *entry = (*data.get(at + 4)?, start.into(), count.into());
    }
    Some(entries)
}

/// Logical volumes if `section` is a physical volume of LVM.
fn logical_volumes(section: &Section) -> CoreResult<Option<Vec<(String, Section)>>> {
    let Some(text) = lvm_metadata(section) else {
        return Ok(None);
    };
    let volumes = lvm_volumes(section, &text);
    volumes.map(Some).ok_or_else(|| {
        CoreError::Unsupported("the logical volumes on this disk cannot be understood".to_owned())
    })
}

/// The description LVM keeps of a group of volumes.
fn lvm_metadata(section: &Section) -> Option<String> {
    let label = (0..4).find_map(|sector| {
        let label = read::<512>(section, sector * SECTOR)?;
        (&label[..8] == b"LABELONE" && &label[24..32] == b"LVM2 001").then_some(label)
    })?;
    let header = usize::try_from(le_u32(&label, 20)?).ok()?;
    // Skips the id and the size, and then the list of areas with data.
    let mut at = header.checked_add(40)?;
    while le_u64(&label, at)? != 0 {
        at += 16;
    }
    let area = le_u64(&label, at + 16)?;
    let area_header = read::<512>(section, area)?;
    if &area_header[4..20] != b" LVM2 x[5A%r0N*>" {
        return None;
    }
    let area_bytes = le_u64(&area_header, 32)?;
    let (offset, length) = (le_u64(&area_header, 40)?, le_u64(&area_header, 48)?);
    if length > MAX_LVM_TEXT || offset >= area_bytes || length > area_bytes {
        return None;
    }
    // The area is written around in circles, after its header.
    let first = length.min(area_bytes - offset);
    let mut text = vec![0; usize::try_from(length).ok()?];
    let (start, rest) = text.split_at_mut(usize::try_from(first).ok()?);
    section.read_exact_at(area + offset, start).ok()?;
    section.read_exact_at(area + SECTOR, rest).ok()?;
    let text = String::from_utf8(text).ok()?;
    Some(text.trim_end_matches('\0').to_owned())
}

/// Something in the language LVM describes its volumes with.
#[derive(Debug, PartialEq)]
enum Item {
    Text(String),
    Number(u64),
    List(Vec<Item>),
    Group(Vec<(String, Item)>),
}

impl Item {
    fn get(&self, name: &str) -> Option<&Self> {
        match self {
            Self::Group(items) => items.iter().find(|(key, _)| key == name).map(|(_, i)| i),
            _ => None,
        }
    }

    fn number(&self, name: &str) -> Option<u64> {
        match self.get(name)? {
            Self::Number(number) => Some(*number),
            _ => None,
        }
    }

    fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    fn groups(&self) -> impl Iterator<Item = (&str, &Self)> {
        let items = match self {
            Self::Group(items) => items.as_slice(),
            _ => &[],
        };
        let is_group = |(_, item): &&(String, Self)| matches!(item, Self::Group(_));
        items
            .iter()
            .filter(is_group)
            .map(|(name, item)| (name.as_str(), item))
    }
}

struct Parser<'a>(&'a str);

impl<'a> Parser<'a> {
    fn skip_blank(&mut self) {
        loop {
            self.0 = self.0.trim_start();
            match self.0.strip_prefix('#') {
                Some(comment) => self.0 = comment.split_once('\n').map_or("", |(_, rest)| rest),
                None => return,
            }
        }
    }

    fn eat(&mut self, symbol: char) -> bool {
        self.skip_blank();
        match self.0.strip_prefix(symbol) {
            Some(rest) => {
                self.0 = rest;
                true
            }
            None => false,
        }
    }

    fn word(&mut self) -> Option<&'a str> {
        self.skip_blank();
        let is_part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.');
        let end = self.0.find(|c| !is_part(c)).unwrap_or(self.0.len());
        let (word, rest) = self.0.split_at(end);
        self.0 = rest;
        (!word.is_empty()).then_some(word)
    }

    fn value(&mut self) -> Option<Item> {
        if self.eat('"') {
            let mut text = String::new();
            let mut chars = self.0.char_indices();
            loop {
                match chars.next()? {
                    (at, '"') => {
                        self.0 = self.0.get(at + 1..)?;
                        return Some(Item::Text(text));
                    }
                    (_, '\\') => text.push(chars.next()?.1),
                    (_, c) => text.push(c),
                }
            }
        }
        if self.eat('[') {
            let mut items = Vec::new();
            while !self.eat(']') {
                items.push(self.value()?);
                self.eat(',');
            }
            return Some(Item::List(items));
        }
        // Negative numbers and fractions do not matter here.
        let word = self.word()?;
        Some(
            word.parse()
                .map_or_else(|_| Item::Text(word.to_owned()), Item::Number),
        )
    }

    /// Everything until the closing bracket, or until the end at the top.
    fn group(&mut self, depth: usize) -> Option<Item> {
        if depth > MAX_NESTING {
            return None;
        }
        let mut items = Vec::new();
        loop {
            if depth > 0 && self.eat('}') {
                return Some(Item::Group(items));
            }
            self.skip_blank();
            if self.0.is_empty() {
                return (depth == 0).then_some(Item::Group(items));
            }
            let name = self.word()?.to_owned();
            let item = if self.eat('=') {
                self.value()?
            } else if self.eat('{') {
                self.group(depth + 1)?
            } else {
                return None;
            };
            items.push((name, item));
        }
    }
}

fn lvm_volumes(section: &Section, text: &str) -> Option<Vec<(String, Section)>> {
    let content = Parser(text).group(0)?;
    let (group_name, group) = content.groups().next()?;
    let extent = group.number("extent_size")?.checked_mul(SECTOR)?;
    let mut physical = group.get("physical_volumes")?.groups();
    let (own_name, own) = physical.next()?;
    // Parts of the volumes are on other disks otherwise.
    let is_alone = physical.next().is_none();
    let first = own.number("pe_start")?.checked_mul(SECTOR)?;
    let mut volumes = Vec::new();
    let Some(logical) = group.get("logical_volumes") else {
        return Some(volumes);
    };
    for (name, volume) in logical.groups().filter(|_| is_alone) {
        let mut segments = Vec::new();
        for (_, segment) in volume.groups() {
            let Some(Item::List(stripes)) = segment.get("stripes") else {
                // Thin volumes, caches, and the like.
                segments.clear();
                break;
            };
            let [on, Item::Number(at)] = stripes.as_slice() else {
                segments.clear();
                break;
            };
            if on.text() != Some(own_name) {
                return None;
            }
            let count = segment.number("extent_count")?;
            segments.push((
                segment.number("start_extent")?,
                at.checked_mul(extent)?.checked_add(first)?,
                count.checked_mul(extent)?,
            ));
        }
        segments.sort_unstable();
        let parts: Vec<_> = segments
            .iter()
            .map(|(_, at, length)| (*at, *length))
            .collect();
        if !parts.is_empty() {
            volumes.push((format!("lvm/{group_name}/{name}"), section.joined(&parts)?));
        }
    }
    Some(volumes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lvm_descriptions_are_understood() {
        let text = r#"
# Generated by LVM2
contents = "Text Format \"Volume\" Group"
ubuntu-vg {
	extent_size = 8192		# 4 Megabytes
	status = ["RESIZEABLE", "READ", "WRITE"]
	physical_volumes { pv0 { pe_start = 2048 } }
	empty = []
}
offset = -3
"#;
        let content = Parser(text).group(0);
        let group = content
            .as_ref()
            .and_then(|content| content.get("ubuntu-vg"));
        let extent = group.and_then(|group| group.number("extent_size"));
        assert_eq!(extent, Some(8192));
        let volume = group.and_then(|group| group.get("physical_volumes")?.groups().next());
        assert_eq!(volume.map(|(name, _)| name), Some("pv0"));
        assert_eq!(
            content
                .as_ref()
                .and_then(|content| content.get("contents")?.text()),
            Some("Text Format \"Volume\" Group")
        );
        for damaged in ["a {", "a = ", "a = [1", "= 3", "a = \"x", &"a {".repeat(50)] {
            assert_eq!(Parser(damaged).group(0), None, "{damaged}");
        }
    }
}
