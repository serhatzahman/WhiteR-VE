//! Moves the content of disks to where copies are kept, and back.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::pin::pin;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::{StreamExt, TryStreamExt, stream};
use uuid::Uuid;
use whiter_core::{BoxedDisk, CoreError, CoreResult, Progress};

use crate::MAX_BATCH;
use crate::chunk::{CHUNK_BYTES, Digest, is_zero, pieces};
use crate::point::{DiskImage, Point};
use crate::retention::Retention;
use crate::site::SiteClient;
use crate::store::{PointStore, Protection};

/// Chunks held in memory at a time.
const BATCH: usize = 8;
/// Hides the delay of long distances.
const PARALLEL_UPLOADS: usize = 4;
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

/// Reads a whole disk and sends what is not there yet.
pub async fn send_disk(
    disk: &mut BoxedDisk,
    (id, size_gib): (&str, u32),
    (sink, workload): (&dyn ChunkSink, Uuid),
    progress: &Progress,
) -> CoreResult<DiskImage> {
    let bytes = disk.size();
    let all: Vec<_> = pieces(bytes).collect();
    let mut chunks = Vec::with_capacity(all.len());
    for batch in all.chunks(BATCH) {
        let mut contents = Vec::new();
        for (offset, length) in batch {
            let mut content = vec![0; *length];
            disk.read(*offset, &mut content).await?;
            contents.push(content);
        }
        let contents = blocking(move || {
            let digest = |content: Vec<u8>| {
                let digest = (!is_zero(&content)).then(|| Digest::of(&content));
                (digest, content)
            };
            Ok(contents.into_iter().map(digest).collect::<Vec<_>>())
        })
        .await?;
        chunks.extend(contents.iter().map(|(digest, _)| *digest));
        // The same content often occurs more than once.
        let mut unique = BTreeMap::new();
        for (digest, content) in contents {
            if let Some(digest) = digest {
                unique.insert(digest, content);
            }
        }
        if !unique.is_empty() {
            let digests: Vec<Digest> = unique.keys().copied().collect();
            let missing: HashSet<Digest> = sink
                .missing(workload, &digests)
                .await?
                .into_iter()
                .collect();
            unique.retain(|digest, _| missing.contains(digest));
            stream::iter(unique)
                .map(|(digest, content)| sink.put(workload, digest, content))
                .buffer_unordered(PARALLEL_UPLOADS)
                .try_collect::<Vec<()>>()
                .await?;
        }
        progress.advance(batch.iter().map(|(_, length)| *length as u64).sum());
    }
    disk.finish().await?;
    Ok(DiskImage {
        id: id.to_owned(),
        size_gib,
        bytes,
        chunks,
    })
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
