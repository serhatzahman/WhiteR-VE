//! Catalog of downloads with known checksums.

use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use tokio_util::io::ReaderStream;
use whiter_core::{CoreError, CoreResult};

use crate::machine::invalid;
use crate::{Library, LibraryKind, Progress, StoredFile};

const BUILT_IN: &str = include_str!("catalog.json");
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest pause within a download.
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub kind: LibraryKind,
    pub os_family: String,
    pub version: String,
    pub arch: String,
    /// Name in the library and on mirrors.
    pub file_name: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
}

impl CatalogEntry {
    fn validate(&self) -> CoreResult<()> {
        let problem = if self.id.is_empty()
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        {
            "id must consist of letters, digits, '-', and '.'"
        } else if self.kind == LibraryKind::Import {
            "kind must be image, iso, container_template, or container_image"
        } else if self.sha256.len() != 64 || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            "sha256 must have 64 hexadecimal digits"
        } else if self.size_bytes == 0 {
            "size_bytes is missing"
        } else if Url::parse(&self.url).is_ok_and(|url| matches!(url.scheme(), "https" | "http")) {
            return self.kind.validate_name(&self.file_name);
        } else {
            "url must begin with https:// or http://"
        };
        Err(invalid(format!("catalog entry '{}': {problem}", self.id)))
    }
}

/// Local replacement for the download servers, with all files in one directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mirror {
    Directory(PathBuf),
    Url(Url),
}

impl std::str::FromStr for Mirror {
    type Err = CoreError;

    fn from_str(text: &str) -> CoreResult<Self> {
        if !text.contains("://") {
            return Ok(Self::Directory(PathBuf::from(text)));
        }
        let mut url = Url::parse(text)
            .map_err(|err| invalid(format!("invalid mirror address '{text}': {err}")))?;
        if !matches!(url.scheme(), "https" | "http") {
            return Err(invalid("the mirror must be a directory or an HTTP address"));
        }
        if !url.path().ends_with('/') {
            url.set_path(&format!("{}/", url.path()));
        }
        Ok(Self::Url(url))
    }
}

#[derive(Debug)]
pub struct Catalog {
    entries: Vec<CatalogEntry>,
    mirror: Option<Mirror>,
    air_gapped: bool,
    client: reqwest::Client,
}

fn parse(text: &str) -> CoreResult<Vec<CatalogEntry>> {
    let entries: Vec<CatalogEntry> =
        serde_json::from_str(text).map_err(|err| invalid(format!("invalid catalog: {err}")))?;
    entries.iter().try_for_each(CatalogEntry::validate)?;
    Ok(entries)
}

impl Catalog {
    /// Entries of `file` are added to the built-in ones and replace those with the same id. An
    /// air-gapped catalog never contacts anything but the mirror.
    pub fn open(file: Option<&Path>, mirror: Option<Mirror>, air_gapped: bool) -> CoreResult<Self> {
        let mut entries = parse(BUILT_IN)?;
        if let Some(file) = file {
            let text = std::fs::read_to_string(file)
                .map_err(|err| invalid(format!("failed to read {}: {err}", file.display())))?;
            let own = parse(&text)?;
            entries.retain(|entry| own.iter().all(|new| new.id != entry.id));
            entries.extend(own);
        }
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build()
            .map_err(|err| CoreError::Storage(format!("failed to set up downloads: {err}")))?;
        Ok(Self {
            entries,
            mirror,
            air_gapped,
            client,
        })
    }

    pub fn entries(&self) -> &[CatalogEntry] {
        &self.entries
    }

    pub fn entry(&self, id: &str) -> Option<&CatalogEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// Fails if a download is impossible with this configuration.
    pub fn ensure_reachable(&self) -> CoreResult<()> {
        if self.air_gapped && self.mirror.is_none() {
            return Err(CoreError::Conflict(
                "this host is air-gapped and has no catalog mirror".to_owned(),
            ));
        }
        Ok(())
    }

    /// Downloads a file into the library. The checksum is always verified, no matter where the
    /// file comes from.
    pub async fn download(
        &self,
        entry: &CatalogEntry,
        library: &Library,
        progress: &Progress,
    ) -> CoreResult<StoredFile> {
        self.ensure_reachable()?;
        progress.restart(entry.size_bytes);
        let (kind, name, sha256) = (entry.kind, &entry.file_name, Some(&*entry.sha256));
        let url = match &self.mirror {
            Some(Mirror::Directory(dir)) => {
                let path = dir.join(name);
                let file = tokio::fs::File::open(&path).await.map_err(|err| {
                    CoreError::Conflict(format!("'{name}' cannot be read from the mirror: {err}"))
                })?;
                let content = ReaderStream::with_capacity(file, 256 * 1024);
                return library.store(kind, name, content, sha256, progress).await;
            }
            Some(Mirror::Url(base)) => base
                .join(name)
                .map_err(|err| invalid(format!("invalid mirror address: {err}")))?,
            None => Url::parse(&entry.url).map_err(|err| invalid(err.to_string()))?,
        };
        let response = self
            .client
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|err| CoreError::Conflict(format!("the download failed: {err}")))?;
        if response
            .content_length()
            .is_some_and(|length| length != entry.size_bytes)
        {
            return Err(CoreError::Conflict(format!(
                "the server has a different version of '{name}'"
            )));
        }
        let content = Box::pin(response.bytes_stream());
        library.store(kind, name, content, sha256, progress).await
    }
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::library::tests::{TestResult, library, run};

    fn entry(content: &[u8]) -> CatalogEntry {
        CatalogEntry {
            id: "own-1".to_owned(),
            name: "Own".to_owned(),
            kind: LibraryKind::Iso,
            os_family: "linux".to_owned(),
            version: "1".to_owned(),
            arch: "x86_64".to_owned(),
            file_name: "own.iso".to_owned(),
            url: "https://192.0.2.1/own.iso".to_owned(),
            sha256: hex::encode(Sha256::digest(content)),
            size_bytes: content.len() as u64,
        }
    }

    #[test]
    fn built_in_entries_are_valid_and_unique() -> TestResult {
        let catalog = Catalog::open(None, None, false)?;
        assert!(!catalog.entries().is_empty());
        for entry in catalog.entries() {
            assert!(entry.url.starts_with("https://"), "{}", entry.id);
            let same_id = catalog
                .entries()
                .iter()
                .filter(|other| other.id == entry.id);
            assert_eq!(same_id.count(), 1, "{}", entry.id);
        }
        Ok(())
    }

    #[test]
    fn own_entries_are_checked() -> TestResult {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("catalog.json");
        let mut own = entry(b"x");
        std::fs::write(&file, serde_json::to_vec(&[&own])?)?;
        assert!(
            Catalog::open(Some(&file), None, false)?
                .entry("own-1")
                .is_some()
        );
        let broken: [fn(&mut CatalogEntry); 4] = [
            |entry| entry.sha256 = "abc".to_owned(),
            |entry| entry.url = "file:///etc/shadow".to_owned(),
            |entry| entry.file_name = "../x.iso".to_owned(),
            |entry| entry.kind = LibraryKind::Import,
        ];
        for change in broken {
            own = entry(b"x");
            change(&mut own);
            std::fs::write(&file, serde_json::to_vec(&[&own])?)?;
            assert!(Catalog::open(Some(&file), None, false).is_err());
        }
        Ok(())
    }

    #[test]
    fn mirrors_replace_the_internet_but_not_the_checksum() -> TestResult {
        run(async {
            let root = tempfile::tempdir()?;
            let library = library(root.path())?;
            let mirror_dir = root.path().join("mirror");
            std::fs::create_dir(&mirror_dir)?;
            let entry = entry(b"good");
            let progress = Progress::default();

            let isolated = Catalog::open(None, None, true)?;
            let refused = isolated.download(&entry, &library, &progress).await;
            assert!(matches!(refused, Err(CoreError::Conflict(_))));

            let mirror = Mirror::Directory(mirror_dir.clone());
            let catalog = Catalog::open(None, Some(mirror), true)?;
            assert!(catalog.download(&entry, &library, &progress).await.is_err());
            std::fs::write(mirror_dir.join("own.iso"), b"evil")?;
            let refused = catalog.download(&entry, &library, &progress).await;
            assert!(matches!(refused, Err(CoreError::Validation(_))));

            let app = axum::Router::new()
                .route("/files/own.iso", axum::routing::get(|| async { "good" }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let address = listener.local_addr()?;
            tokio::spawn(async move { axum::serve(listener, app).await });
            let mirror = format!("http://{address}/files").parse()?;
            let catalog = Catalog::open(None, Some(mirror), true)?;
            let stored = catalog.download(&entry, &library, &progress).await?;
            assert_eq!(stored.sha256, entry.sha256);
            assert_eq!((progress.done(), progress.total()), (4, 4));
            Ok(())
        })
    }
}
