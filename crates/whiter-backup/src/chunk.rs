//! Pieces of disks.

use std::fmt;

use ruzstd::decoding::FrameDecoder;
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use whiter_core::{CoreError, CoreResult};

/// Every chunk except for the last one of a disk has this size.
pub const CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// SHA-256 of the content of a chunk.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Digest([u8; 32]);

impl Digest {
    pub fn of(content: &[u8]) -> Self {
        Self(Sha256::digest(content).into())
    }
}

impl AsRef<[u8]> for Digest {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl std::str::FromStr for Digest {
    type Err = CoreError;

    fn from_str(text: &str) -> CoreResult<Self> {
        let mut bytes = [0; 32];
        hex::decode_to_slice(text, &mut bytes)
            .map_err(|_| CoreError::Validation("a digest needs 64 hex digits".to_owned()))?;
        Ok(Self(bytes))
    }
}

impl TryFrom<String> for Digest {
    type Error = CoreError;

    fn try_from(text: String) -> CoreResult<Self> {
        text.parse()
    }
}

impl From<Digest> for String {
    fn from(digest: Digest) -> Self {
        digest.to_string()
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({self})")
    }
}

/// Offsets and lengths of the chunks of a disk.
pub(crate) fn pieces(bytes: u64) -> impl Iterator<Item = (u64, usize)> {
    let step = CHUNK_BYTES as u64;
    (0..bytes.div_ceil(step)).map(move |index| {
        let offset = index * step;
        // At most the size of a chunk.
        (offset, (bytes - offset).min(step) as usize)
    })
}

pub(crate) fn is_zero(content: &[u8]) -> bool {
    // Words are much faster to compare than single bytes.
    let (words, rest) = content.as_chunks::<16>();
    words.iter().all(|word| *word == [0; 16]) && rest.iter().all(|byte| *byte == 0)
}

/// First byte of packed content.
const PLAIN: u8 = 0;
const ZSTD: u8 = 1;

/// Compresses content if that makes it smaller.
pub(crate) fn pack(content: &[u8]) -> Vec<u8> {
    // Nothing would help if the content could not be unpacked later, so this is found out now. A
    // compressor that gives up is no reason to go without the copy either.
    let compressed =
        std::panic::catch_unwind(|| compress_to_vec(content, CompressionLevel::Fastest));
    if let Ok(compressed) = compressed
        && compressed.len() < content.len()
        && decompress(&compressed, content.len()).is_some_and(|unpacked| unpacked == content)
    {
        return [&[ZSTD][..], &compressed].concat();
    }
    [&[PLAIN][..], content].concat()
}

fn decompress(compressed: &[u8], length: usize) -> Option<Vec<u8>> {
    // The decoder only writes into the capacity.
    let mut content = Vec::with_capacity(length);
    FrameDecoder::new()
        .decode_all_to_vec(compressed, &mut content)
        .ok()?;
    Some(content)
}

/// `None` if it is damaged or longer than `limit`.
pub(crate) fn unpack(packed: &[u8], limit: usize) -> Option<Vec<u8>> {
    let (kind, content) = packed.split_first()?;
    match *kind {
        PLAIN => (content.len() <= limit).then(|| content.to_vec()),
        ZSTD => decompress(content, limit),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disks_are_cut_into_chunks() {
        let step = CHUNK_BYTES as u64;
        let cut: Vec<_> = pieces(2 * step + 5).collect();
        assert_eq!(cut, [(0, CHUNK_BYTES), (step, CHUNK_BYTES), (2 * step, 5)]);
        assert_eq!(pieces(0).count(), 0);
    }

    #[test]
    fn empty_content_is_recognized() {
        assert!(is_zero(&[0; 100]));
        for index in [0, 50, 99] {
            let mut content = [0; 100];
            content[index] = 1;
            assert!(!is_zero(&content), "{index}");
        }
    }

    #[test]
    fn content_is_compressed_without_loss() {
        let mut state = 1u64;
        let mut noise = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 56) as u8
        };
        let random: Vec<u8> = (0..300_000).map(|_| noise()).collect();
        let text = b"the same words again and again, ".repeat(20_000);
        let mixed = [&text[..70_001], &random[..99_999], &[0; 200_000]].concat();
        for content in [&random[..], &text, &mixed, b"", b"x"] {
            let packed = pack(content);
            assert!(packed.len() <= content.len() + 1);
            assert_eq!(unpack(&packed, content.len()).as_deref(), Some(content));
        }
        let packed = pack(&text);
        assert!(packed.len() < text.len() / 20);
        assert!(unpack(&packed, text.len() - 1).is_none());
        assert!(unpack(&packed[..packed.len() / 2], text.len()).is_none());
        assert!(unpack(&[], 1).is_none() && unpack(&[7, 0], 1).is_none());
    }

    #[test]
    fn digests_survive_as_text() -> CoreResult<()> {
        let digest = Digest::of(b"abc");
        assert!(digest.to_string().starts_with("ba7816bf"));
        assert_eq!(digest.to_string().parse::<Digest>()?, digest);
        for text in ["", "ba78", "../../etc/passwd", &"z".repeat(64)] {
            assert!(text.parse::<Digest>().is_err(), "{text}");
        }
        Ok(())
    }
}
