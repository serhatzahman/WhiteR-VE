//! Moves the content of disks to where copies are kept, and back.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;
use std::pin::pin;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::future::try_join;
use futures_util::{StreamExt, TryStreamExt, stream};
use uuid::Uuid;
use whiter_core::{BoxedDisk, CoreError, CoreResult, Progress};

use crate::MAX_BATCH;
use crate::chunk::{CHUNK_BYTES, Digest, is_zero, pieces};
use crate::point::{DiskImage, Point, Unusual};
use crate::retention::Retention;
use crate::site::SiteClient;
use crate::store::{PointStore, Protection};

/// Chunks that are read together. Twice as many are in memory, because the next ones are read
/// while these are on their way.
const BATCH: usize = 8;
/// Hides the delay of long distances.
const PARALLEL_UPLOADS: usize = 8;
/// Fewer different chunks than these 256 MiB say nothing about a disk.
const MIN_CHANGED: u64 = 64;
/// Of the content that the copy before had.
const UNUSUAL_CHANGE_PERCENT: u64 = 20;
const UNUSUAL_NOISE_PERCENT: u64 = 90;
/// Bits per byte. Encrypted and compressed content has almost eight, programs and text far less.
const NOISE_BITS: f64 = 7.9;
const PARALLEL_LOADS: usize = 4;

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> CoreResult<T> + Send + 'static,
) -> CoreResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| CoreError::Storage(format!("a copy task failed: {err}")))?
}

/// Takes the chunks of one workload.
#[async_trait]
pub trait ChunkSink: Send + Sync {
    /// Which of them it does not have yet.
    async fn missing(&self, workload: Uuid, digests: &[Digest]) -> CoreResult<Vec<Digest>>;
    async fn put(&self, workload: Uuid, digest: Digest, content: Vec<u8>) -> CoreResult<()>;
}

#[async_trait]
impl ChunkSink for SiteClient {
    async fn missing(&self, workload: Uuid, digests: &[Digest]) -> CoreResult<Vec<Digest>> {
        self.missing(workload, digests).await
    }

    async fn put(&self, workload: Uuid, digest: Digest, content: Vec<u8>) -> CoreResult<()> {
        self.put_chunk(workload, digest, content).await
    }
}

/// Part of a store on this host.
#[derive(Clone)]
pub struct Shelf {
    pub store: Arc<PointStore>,
    pub source: String,
}

#[async_trait]
impl ChunkSink for Shelf {
    async fn missing(&self, workload: Uuid, digests: &[Digest]) -> CoreResult<Vec<Digest>> {
        let (shelf, digests) = (self.clone(), digests.to_vec());
        blocking(move || shelf.store.missing(&shelf.source, workload, &digests)).await
    }

    async fn put(&self, workload: Uuid, digest: Digest, content: Vec<u8>) -> CoreResult<()> {
        let shelf = self.clone();
        blocking(move || {
            let store = &shelf.store;
            store.put_chunk(&shelf.source, workload, digest, &content)
        })
        .await
    }
}

/// Copies a point from one store to another, such as one on a removable disk.
pub async fn copy_point(
    from: &Shelf,
    to: &Shelf,
    point: Point,
    (retention, protection): (Retention, Protection),
    progress: &Progress,
) -> CoreResult<()> {
    let workload = point.workload.id;
    let digests: BTreeSet<Digest> = point.digests().collect();
    let digests: Vec<Digest> = digests.into_iter().collect();
    progress.expect_more(digests.len() as u64 * CHUNK_BYTES as u64);
    for batch in digests.chunks(MAX_BATCH) {
        let missing = to.missing(workload, batch).await?;
        let present = batch.len() - missing.len();
        progress.advance(present as u64 * CHUNK_BYTES as u64);
        stream::iter(missing)
            .map(|digest| async move {
                let (source, target) = (from.clone(), to.clone());
                blocking(move || {
                    let content = source.store.chunk(&source.source, workload, digest)?;
                    let store = &target.store;
                    store.put_chunk(&target.source, workload, digest, &content)
                })
                .await?;
                progress.advance(CHUNK_BYTES as u64);
                Ok::<_, CoreError>(())
            })
            .buffer_unordered(PARALLEL_UPLOADS)
            .try_collect::<Vec<()>>()
            .await?;
    }
    let to = to.clone();
    blocking(move || {
        let store = &to.store;
        store.add_point(&to.source, &point, &retention, protection)
    })
    .await
}

/// What is known about a disk from an earlier copy.
#[derive(Clone, Copy)]
pub struct Earlier<'a> {
    pub image: &'a DiskImage,
    /// Everything else is still the same.
    pub changed: &'a [Range<u64>],
}

/// Chunks of the earlier copy that are still right, by their number. Others have to be read.
fn unchanged(
    earlier: Option<Earlier<'_>>,
    id: &str,
    bytes: u64,
) -> BTreeMap<usize, Option<Digest>> {
    let same_disk = |known: &Earlier<'_>| known.image.id == id && known.image.bytes == bytes;
    let Some(Earlier { image, changed }) = earlier.filter(same_disk) else {
        return BTreeMap::new();
    };
    let chunks = pieces(bytes).zip(&image.chunks).enumerate();
    chunks
        .filter(|(_, ((offset, length), _))| {
            let end = offset + *length as u64;
            !changed
                .iter()
                .any(|part| part.start < end && *offset < part.end)
        })
        .map(|(index, (_, chunk))| (index, *chunk))
        .collect()
}

/// What reading a disk has shown, next to its content.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reading {
    pub bytes: u64,
    /// Chunks with content in the copy before.
    pub known: u64,
    /// Chunks that are different from the copy before.
    pub changed: u64,
    /// Different chunks that look like noise.
    pub random: u64,
}

impl Reading {
    pub fn add(&mut self, other: Reading) {
        self.bytes += other.bytes;
        self.known += other.known;
        self.changed += other.changed;
        self.random += other.random;
    }

    /// Set if much is new at once and nearly all of that looks encrypted. An update or new
    /// films change a lot too, but leave programs and text among the new content.
    pub fn unusual(&self) -> Option<Unusual> {
        let known = self.known.max(1);
        let is_much = self.changed >= MIN_CHANGED
            && self.changed.saturating_mul(100) >= known.saturating_mul(UNUSUAL_CHANGE_PERCENT);
        let is_noise =
            self.random.saturating_mul(100) >= self.changed.saturating_mul(UNUSUAL_NOISE_PERCENT);
        let percent = |part: u64, whole: u64| {
            u8::try_from((part.saturating_mul(100) / whole.max(1)).min(100)).unwrap_or(100)
        };
        (is_much && is_noise).then(|| Unusual {
            changed_percent: percent(self.changed, known),
            random_percent: percent(self.random, self.changed),
        })
    }
}

/// Whether every value of a byte is about as frequent as every other.
fn is_noise(content: &[u8]) -> bool {
    let mut counts = [0u32; 256];
    for byte in content {
        counts[usize::from(*byte)] += 1;
    }
    let total = f64::from(u32::try_from(content.len()).unwrap_or(u32::MAX));
    let bits: f64 = counts
        .iter()
        .filter(|count| **count != 0)
        .map(|count| {
            let share = f64::from(*count) / total;
            -share * share.log2()
        })
        .sum();
    bits >= NOISE_BITS
}

/// A chunk as it was read.
struct Piece {
    index: usize,
    /// `None` for zeros.
    digest: Option<Digest>,
    is_noise: bool,
    content: Vec<u8>,
}

/// Reads the chunks at `places`, which are their numbers, offsets, and lengths.
async fn read_pieces(
    disk: &mut BoxedDisk,
    places: Option<&[(usize, (u64, usize))]>,
    judge: bool,
) -> CoreResult<Vec<Piece>> {
    let mut contents = Vec::new();
    for (index, (offset, length)) in places.unwrap_or_default() {
        let mut content = vec![0; *length];
        disk.read(*offset, &mut content).await?;
        contents.push((*index, content));
    }
    if contents.is_empty() {
        return Ok(Vec::new());
    }
    blocking(move || {
        let piece = |(index, content): (usize, Vec<u8>)| {
            let digest = (!is_zero(&content)).then(|| Digest::of(&content));
            Piece {
                index,
                digest,
                is_noise: judge && digest.is_some() && is_noise(&content),
                content,
            }
        };
        Ok(contents.into_iter().map(piece).collect())
    })
    .await
}

/// Sends the chunks that are not there yet.
async fn send_chunks(
    (sink, workload): (&dyn ChunkSink, Uuid),
    mut chunks: BTreeMap<Digest, Vec<u8>>,
) -> CoreResult<()> {
    if chunks.is_empty() {
        return Ok(());
    }
    let digests: Vec<Digest> = chunks.keys().copied().collect();
    let missing: HashSet<Digest> = sink
        .missing(workload, &digests)
        .await?
        .into_iter()
        .collect();
    chunks.retain(|digest, _| missing.contains(digest));
    stream::iter(chunks)
        .map(|(digest, content)| sink.put(workload, digest, content))
        .buffer_unordered(PARALLEL_UPLOADS)
        .try_collect::<Vec<()>>()
        .await
        .map(|_| ())
}

/// Reads a disk, except for what is known from an earlier copy at the same place, and sends what
/// is not there yet. Also returns what reading it has shown.
pub async fn send_disk(
    disk: &mut BoxedDisk,
    (id, size_gib): (&str, u32),
    (sink, workload): (&dyn ChunkSink, Uuid),
    earlier: Option<Earlier<'_>>,
    progress: &Progress,
) -> CoreResult<(DiskImage, Reading)> {
    let bytes = disk.size();
    let before = earlier
        .map(|known| known.image)
        .filter(|image| image.id == id && image.bytes == bytes);
    let mut chunks = unchanged(earlier, id, bytes);
    let to_read: Vec<_> = pieces(bytes)
        .enumerate()
        .filter(|(index, _)| !chunks.contains_key(index))
        .collect();
    let read: u64 = to_read.iter().map(|(_, (_, length))| *length as u64).sum();
    let mut reading = Reading {
        bytes: read,
        known: before.map_or(0, |image| image.chunks.iter().flatten().count() as u64),
        ..Reading::default()
    };
    progress.advance(bytes - read);
    let mut places = to_read.chunks(BATCH);
    let mut batch = read_pieces(disk, places.next(), before.is_some()).await?;
    while !batch.is_empty() {
        let done: u64 = batch.iter().map(|piece| piece.content.len() as u64).sum();
        // The same content often occurs more than once.
        let mut unique = BTreeMap::new();
        for piece in batch {
            let old = before.and_then(|image| image.chunks.get(piece.index).copied());
            if old.is_some_and(|old| old != piece.digest) {
                reading.changed += 1;
                reading.random += u64::from(piece.is_noise);
            }
            chunks.insert(piece.index, piece.digest);
            if let Some(digest) = piece.digest {
                unique.insert(digest, piece.content);
            }
        }
        // The next ones are read while these are on their way.
        let next = read_pieces(disk, places.next(), before.is_some());
        let sent = send_chunks((sink, workload), unique);
        (batch, _) = try_join(next, sent).await?;
        progress.advance(done);
    }
    disk.finish().await?;
    let image = DiskImage {
        id: id.to_owned(),
        size_gib,
        bytes,
        chunks: chunks.into_values().collect(),
    };
    Ok((image, reading))
}

/// Writes a stored disk to a new one.
pub async fn fill_disk(
    disk: &mut BoxedDisk,
    image: &DiskImage,
    shelf: &Shelf,
    workload: Uuid,
    progress: &Progress,
) -> CoreResult<()> {
    if disk.size() < image.bytes {
        return Err(CoreError::Conflict(format!(
            "the new disk {} is smaller than its copy",
            image.id
        )));
    }
    let load = |((offset, length), chunk): ((u64, usize), Option<Digest>)| async move {
        let Some(digest) = chunk else {
            return Ok((offset, length, None));
        };
        let shelf = shelf.clone();
        let content = blocking(move || shelf.store.chunk(&shelf.source, workload, digest)).await?;
        if content.len() != length {
            return Err(CoreError::Storage(format!(
                "chunk {digest} does not have the expected size"
            )));
        }
        Ok((offset, length, Some(content)))
    };
    let chunks = pieces(image.bytes).zip(image.chunks.iter().copied());
    // Loaded ahead, because the copy may be far away, but written in order.
    let mut chunks = pin!(stream::iter(chunks).map(load).buffered(PARALLEL_LOADS));
    while let Some((offset, length, content)) = chunks.try_next().await? {
        match content {
            None => disk.write_zeroes(offset, length).await?,
            Some(content) => disk.write(offset, &content).await?,
        }
        progress.advance(length as u64);
    }
    disk.finish().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_content_is_noise_and_programs_are_not() {
        // A generator of numbers that look random, so that the test needs nothing else.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let noise: Vec<u8> = (0..1 << 20)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state.to_le_bytes()[3]
            })
            .collect();
        assert!(is_noise(&noise));
        let text = b"The quick brown fox jumps over the lazy dog. ".repeat(20_000);
        assert!(!is_noise(&text));
        let numbers: Vec<u8> = (0..1 << 20).map(|n: u32| n.to_le_bytes()[1]).collect();
        // Every value is as frequent as the others, which is all that this can tell.
        assert!(is_noise(&numbers));
        assert!(!is_noise(&[7; 4096]));
    }

    #[test]
    fn only_much_new_noise_is_unusual() {
        let reading = |known, changed, random| Reading {
            bytes: 0,
            known,
            changed,
            random,
        };
        assert_eq!(reading(1000, 0, 0).unusual(), None);
        // Too little to tell.
        assert_eq!(reading(100, 63, 63).unusual(), None);
        // A small part of a large disk.
        assert_eq!(reading(1000, 150, 150).unusual(), None);
        // An update: much is new, but programs are among it.
        assert_eq!(reading(1000, 400, 300).unusual(), None);
        let unusual = reading(1000, 400, 380).unusual();
        assert_eq!(
            unusual,
            Some(Unusual {
                changed_percent: 40,
                random_percent: 95
            })
        );
        // The first copy has nothing to compare with.
        assert_eq!(reading(0, 0, 0).unusual(), None);
    }

    #[test]
    fn only_chunks_without_changes_are_known() {
        const CHUNK: u64 = CHUNK_BYTES as u64;
        let bytes = 3 * CHUNK + 100;
        let digest = |number: u8| Some(Digest::of(&[number]));
        let image = DiskImage {
            id: "disk0".to_owned(),
            size_gib: 1,
            bytes,
            chunks: vec![digest(0), None, digest(2), digest(3)],
        };
        let known = |changed: &[Range<u64>], id, bytes| -> Vec<usize> {
            let earlier = Earlier {
                image: &image,
                changed,
            };
            unchanged(Some(earlier), id, bytes).into_keys().collect()
        };
        assert_eq!(known(&[], "disk0", bytes), [0, 1, 2, 3]);
        // Ends right before a chunk, and covers a single byte of the next but one.
        let (first, third) = (10..CHUNK, 3 * CHUNK - 1..3 * CHUNK);
        assert_eq!(known(&[first, third], "disk0", bytes), [1, 3]);
        let border = CHUNK - 1..CHUNK + 1;
        assert_eq!(known(&[border], "disk0", bytes), [2, 3]);
        let everything = 0..u64::MAX;
        assert!(known(&[everything], "disk0", bytes).is_empty());
        assert!(known(&[], "disk1", bytes).is_empty());
        assert!(known(&[], "disk0", bytes + 1).is_empty());
        assert!(unchanged(None, "disk0", bytes).is_empty());
    }
}
