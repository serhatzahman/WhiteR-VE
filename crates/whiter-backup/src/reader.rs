//! Reads any part of a stored disk without restoring it.

use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, PoisonError};

use uuid::Uuid;
use whiter_core::{CoreError, CoreResult};

use crate::chunk::CHUNK_BYTES;
use crate::point::DiskImage;
use crate::store::PointStore;

/// Chunks kept in memory. Readers mostly stay close to where they were.
const CACHED: usize = 24;

type Content = Arc<Vec<u8>>;
/// Locked while the chunk is being loaded, so that others wait instead of loading it again.
type Slot = Arc<Mutex<Option<Content>>>;

pub struct StoredDisk {
    store: Arc<PointStore>,
    source: String,
    workload: Uuid,
    image: DiskImage,
    /// Most recently used last.
    cache: Mutex<VecDeque<(usize, Slot)>>,
}

/// Part of a disk that is either empty or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    pub length: u64,
    pub is_empty: bool,
}

impl StoredDisk {
    pub fn new(store: Arc<PointStore>, source: &str, workload: Uuid, image: DiskImage) -> Self {
        Self {
            store,
            source: source.to_owned(),
            workload,
            image,
            cache: Mutex::new(VecDeque::new()),
        }
    }

    pub fn size(&self) -> u64 {
        self.image.bytes
    }

    fn slot(&self, index: usize) -> Slot {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let known = cache.iter().position(|(known, _)| *known == index);
        let entry = known.and_then(|position| cache.remove(position));
        let entry = entry.unwrap_or_else(|| (index, Slot::default()));
        let slot = Arc::clone(&entry.1);
        cache.push_back(entry);
        if cache.len() > CACHED {
            cache.pop_front();
        }
        slot
    }

    /// `None` stands for zeros.
    fn chunk(&self, index: usize) -> CoreResult<Option<Content>> {
        let Some(digest) = self.image.chunks.get(index).copied().flatten() else {
            return Ok(None);
        };
        let slot = self.slot(index);
        let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(content) = slot.as_ref() {
            return Ok(Some(Arc::clone(content)));
        }
        let content = self.store.chunk(&self.source, self.workload, digest)?;
        let content = Arc::new(content);
        *slot = Some(Arc::clone(&content));
        Ok(Some(content))
    }

    /// Fails unless everything asked for is on the disk.
    pub fn read_at(&self, mut offset: u64, mut buffer: &mut [u8]) -> CoreResult<()> {
        let end = offset.checked_add(buffer.len() as u64);
        if end.is_none_or(|end| end > self.size()) {
            return Err(CoreError::Validation(
                "the request goes beyond the end of the disk".to_owned(),
            ));
        }
        while !buffer.is_empty() {
            let (index, start) = position(offset);
            let length = buffer.len().min(CHUNK_BYTES - start);
            let (part, rest) = buffer.split_at_mut(length);
            match self.chunk(index)? {
                None => part.fill(0),
                Some(content) => {
                    let content = content.get(start..start + length).ok_or_else(|| {
                        CoreError::Storage("a chunk does not have the expected size".to_owned())
                    })?;
                    part.copy_from_slice(content);
                }
            }
            offset += length as u64;
            buffer = rest;
        }
        Ok(())
    }

    /// Which parts of a range are empty. Neighbours are different.
    pub fn extents(&self, offset: u64, length: u64) -> Vec<Extent> {
        let end = offset.saturating_add(length).min(self.size());
        let mut extents: Vec<Extent> = Vec::new();
        let mut offset = offset;
        while offset < end {
            let (index, start) = position(offset);
            let length = ((CHUNK_BYTES - start) as u64).min(end - offset);
            let is_empty = self.image.chunks.get(index).copied().flatten().is_none();
            match extents.last_mut().filter(|last| last.is_empty == is_empty) {
                Some(last) => last.length += length,
                None => extents.push(Extent { length, is_empty }),
            }
            offset += length;
        }
        extents
    }
}

fn position(offset: u64) -> (usize, usize) {
    let step = CHUNK_BYTES as u64;
    let index = usize::try_from(offset / step).unwrap_or(usize::MAX);
    // Less than the size of a chunk.
    (index, (offset % step) as usize)
}

/// Parts of a disk that can be read like one file.
#[derive(Clone)]
pub struct Section {
    disk: Arc<StoredDisk>,
    /// Starts and lengths of the parts, in the order of the content.
    parts: Arc<[(u64, u64)]>,
    length: u64,
    position: u64,
}

impl Section {
    pub fn whole(disk: Arc<StoredDisk>) -> Self {
        let length = disk.size();
        Self {
            disk,
            parts: Arc::new([(0, length)]),
            length,
            position: 0,
        }
    }

    /// `None` if it does not fit into this one.
    pub fn part(&self, start: u64, length: u64) -> Option<Self> {
        self.joined(&[(start, length)])
    }

    /// Several parts after each other, like [`Self::part`].
    pub fn joined(&self, wanted: &[(u64, u64)]) -> Option<Self> {
        let mut parts = Vec::new();
        let mut total = 0u64;
        for (start, length) in wanted {
            let end = start.checked_add(*length)?;
            if end > self.length {
                return None;
            }
            total = total.checked_add(*length)?;
            let mut before = 0;
            for (own_start, own_length) in self.parts.iter() {
                let from = (*start).max(before);
                let to = end.min(before + own_length);
                if from < to {
                    parts.push((own_start + from - before, to - from));
                }
                before += own_length;
            }
        }
        Some(Self {
            disk: Arc::clone(&self.disk),
            parts: parts.into(),
            length: total,
            position: 0,
        })
    }

    pub fn length(&self) -> u64 {
        self.length
    }

    pub fn read_exact_at(&self, offset: u64, buffer: &mut [u8]) -> CoreResult<()> {
        let mut skipped = offset;
        let mut rest = buffer;
        for (start, length) in self.parts.iter() {
            if rest.is_empty() {
                break;
            }
            if skipped >= *length {
                skipped -= length;
                continue;
            }
            let available = usize::try_from(length - skipped).unwrap_or(usize::MAX);
            let (part, later) = rest.split_at_mut(available.min(rest.len()));
            self.disk.read_at(start + skipped, part)?;
            (skipped, rest) = (0, later);
        }
        if rest.is_empty() {
            return Ok(());
        }
        Err(CoreError::Storage(
            "the content of the disk refers to something beyond its end".to_owned(),
        ))
    }
}

impl Read for Section {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = self.length.saturating_sub(self.position);
        let length = usize::try_from(left)
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        let buffer = buffer.get_mut(..length).unwrap_or_default();
        self.read_exact_at(self.position, buffer)
            .map_err(io::Error::other)?;
        self.position += length as u64;
        Ok(length)
    }
}

impl Seek for Section {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let position = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(offset) => self.length.checked_add_signed(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
        };
        self.position = position.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "before the start of the disk")
        })?;
        Ok(self.position)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::chunk::{is_zero, pieces};
    use crate::{BACKUPS, Digest};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// Stores `content` as a disk.
    pub(crate) fn stored(dir: &std::path::Path, content: &[u8]) -> CoreResult<Arc<StoredDisk>> {
        let store = Arc::new(PointStore::open(dir.to_owned(), &[1; 32])?);
        let workload = Uuid::new_v4();
        let mut chunks = Vec::new();
        for (offset, length) in pieces(content.len() as u64) {
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            let piece = content.get(start..start + length).unwrap_or_default();
            let digest = (!is_zero(piece)).then(|| Digest::of(piece));
            if let Some(digest) = digest {
                store.put_chunk(BACKUPS, workload, digest, piece)?;
            }
            chunks.push(digest);
        }
        let image = DiskImage {
            id: "disk0".to_owned(),
            size_gib: 1,
            bytes: content.len() as u64,
            chunks,
        };
        Ok(Arc::new(StoredDisk::new(store, BACKUPS, workload, image)))
    }

    #[test]
    fn any_part_can_be_read() -> TestResult {
        let dir = tempfile::tempdir()?;
        let step = CHUNK_BYTES;
        let mut content = vec![0; 3 * step + 1000];
        content[step - 3..step].copy_from_slice(b"abc");
        content[3 * step..3 * step + 3].copy_from_slice(b"xyz");
        let disk = stored(dir.path(), &content)?;
        assert_eq!(disk.size(), content.len() as u64);
        for (offset, length) in [(0, 10), (step - 5, 10), (step - 1, 2 * step + 9), (step, 0)] {
            let mut part = vec![7; length];
            disk.read_at(offset as u64, &mut part)?;
            assert_eq!(part, content[offset..offset + length], "{offset}");
        }
        assert!(disk.read_at(disk.size() - 1, &mut [0; 2]).is_err());
        let extent = |length: usize, is_empty| Extent {
            length: length as u64,
            is_empty,
        };
        assert_eq!(
            disk.extents(10, disk.size()),
            [
                extent(step - 10, false),
                extent(2 * step, true),
                extent(1000, false)
            ]
        );

        let mut section = Section::whole(disk);
        let mut part = section.part(step as u64 - 3, 5).ok_or("no part")?;
        let mut text = Vec::new();
        part.read_to_end(&mut text)?;
        assert_eq!(text, b"abc\0\0");
        section.seek(SeekFrom::End(-1000))?;
        let mut text = [0; 3];
        section.read_exact(&mut text)?;
        assert_eq!(&text, b"xyz");
        assert!(part.part(4, 2).is_none());
        let joined = section.joined(&[(3 * step as u64, 3), (step as u64 - 3, 3)]);
        let joined = joined
            .and_then(|joined| joined.part(2, 3))
            .ok_or("no parts")?;
        let mut text = [0; 3];
        joined.read_exact_at(0, &mut text)?;
        assert_eq!(&text, b"zab");
        assert!(joined.read_exact_at(1, &mut text).is_err());
        assert!(part.seek(SeekFrom::Current(-100)).is_err());
        Ok(())
    }
}
