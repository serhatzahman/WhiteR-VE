//! What the binary contains of the web interface.

use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::LazyLock;

use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};

include!(concat!(env!("OUT_DIR"), "/files.rs"));

/// Changes with every file, so that browsers never mix two versions.
pub(crate) static BUILD: LazyLock<String> = LazyLock::new(|| {
    let mut hasher = Sha256::new();
    for (name, content) in FILES {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(Sha256::digest(content));
    }
    let digest = hasher.finalize();
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
});

static COMPRESSED: LazyLock<HashMap<&str, Vec<u8>>> = LazyLock::new(|| {
    FILES
        .iter()
        .filter(|(name, _)| media_type(name).starts_with("text/"))
        .filter_map(|(name, content)| Some((*name, compress(content).ok()?)))
        .collect()
});

fn compress(content: &[u8]) -> io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(content)?;
    encoder.finish()
}

fn media_type(name: &str) -> &'static str {
    match name.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("webp") => "image/webp",
        Some("png") => "image/png",
        Some("woff2") => "font/woff2",
        // Licenses.
        _ => "text/plain; charset=utf-8",
    }
}

#[derive(Clone, Copy)]
pub(crate) struct File {
    name: &'static str,
    pub(crate) content: &'static [u8],
}

impl File {
    pub(crate) fn find(name: &str) -> Option<Self> {
        let position = FILES.binary_search_by_key(&name, |(name, _)| name).ok()?;
        let (name, content) = *FILES.get(position)?;
        Some(Self { name, content })
    }

    pub(crate) fn text(self) -> Option<&'static str> {
        std::str::from_utf8(self.content).ok()
    }

    pub(crate) fn media_type(self) -> &'static str {
        media_type(self.name)
    }

    /// `None` for what is compressed already.
    pub(crate) fn compressed(self) -> Option<&'static [u8]> {
        COMPRESSED.get(self.name).map(Vec::as_slice)
    }

    #[cfg(test)]
    pub(crate) fn all() -> impl Iterator<Item = (&'static str, &'static [u8])> {
        FILES.iter().copied()
    }
}
