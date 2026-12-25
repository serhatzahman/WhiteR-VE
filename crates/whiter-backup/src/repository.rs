//! Directories with backups, which can be on a disk that is only connected at times.
//!
//! A repository has its own key. Whoever has the key and the directory can read everything
//! without the cluster it comes from, which is the point of keeping backups.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;
use whiter_core::{CoreError, CoreResult, validate_node_name};
use zeroize::Zeroizing;

use crate::retention::Retention;
use crate::store::{PointStore, create_dir, entries, failed, write_file};

/// The part of a repository that holds the points of workloads.
pub const BACKUPS: &str = "workloads";
/// The part that holds the settings of hosts.
const CONFIGS: &str = "configs";
const CONFIG_EXTENSION: &str = ".whiterconfig";
const LABEL: &str = "whiter-repository.json";
const VERSION: u8 = 1;

/// Opens everything in a repository.
#[derive(Clone)]
pub struct RepositoryKey(Zeroizing<[u8; 32]>);

impl RepositoryKey {
    pub fn random() -> Self {
        let mut key = Zeroizing::new([0; 32]);
        OsRng.fill_bytes(key.as_mut());
        Self(key)
    }

    pub fn from_bytes(bytes: &[u8]) -> CoreResult<Self> {
        let key = bytes
            .try_into()
            .map_err(|_| CoreError::Crypto("the key of a repository is damaged".to_owned()))?;
        Ok(Self(Zeroizing::new(key)))
    }

    /// Reads what [`Self::to_text`] has written. Spaces and hyphens do not matter.
    pub fn from_text(text: &str) -> CoreResult<Self> {
        let digits = text.chars().filter(|c| !c.is_whitespace() && *c != '-');
        let digits = Zeroizing::new(digits.collect::<String>());
        let mut key = Zeroizing::new([0; 32]);
        hex::decode_to_slice(digits.as_bytes(), key.as_mut()).map_err(|_| {
            CoreError::Validation("a recovery key consists of 64 hex digits".to_owned())
        })?;
        Ok(Self(key))
    }

    /// To be written down by a person.
    pub fn to_text(&self) -> Zeroizing<String> {
        let digits = Zeroizing::new(hex::encode(self.0.as_ref()));
        let mut text = Zeroizing::new(String::with_capacity(72));
        for (index, digit) in digits.chars().enumerate() {
            if index > 0 && index % 8 == 0 {
                text.push('-');
            }
            text.push(digit);
        }
        text
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_ref()
    }

    /// Tells whether a key is the right one, but nothing about the key.
    fn check(&self) -> String {
        let hash = Sha256::new()
            .chain_update(b"whiter-repository-check-v1")
            .chain_update(self.0.as_ref());
        hex::encode(hash.finalize())
    }
}

#[derive(Serialize, Deserialize)]
struct Label {
    version: u8,
    id: Uuid,
    key_check: String,
}

fn read_label(path: &Path) -> CoreResult<Option<Label>> {
    let path = path.join(LABEL);
    let content = match std::fs::read(&path) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        content => content.map_err(failed("read", &path))?,
    };
    let label: Label = serde_json::from_slice(&content)
        .map_err(|err| CoreError::Storage(format!("{} is damaged: {err}", path.display())))?;
    if label.version != VERSION {
        return Err(CoreError::Unsupported(
            "the repository was made by a newer version".to_owned(),
        ));
    }
    Ok(Some(label))
}

#[derive(Clone)]
pub struct Repository {
    pub id: Uuid,
    pub store: Arc<PointStore>,
    path: PathBuf,
}

impl Repository {
    /// Makes a repository out of an empty directory.
    pub fn create(path: &Path, key: &RepositoryKey) -> CoreResult<Self> {
        create_dir(path)?;
        let mut content = std::fs::read_dir(path).map_err(failed("read", path))?;
        // Every new ext4 file system has a directory for lost files.
        let is_used = content.any(|entry| entry.is_ok_and(|e| e.file_name() != "lost+found"));
        if is_used {
            return Err(CoreError::Conflict(format!(
                "{} is not empty and not a repository either",
                path.display()
            )));
        }
        let label = Label {
            version: VERSION,
            id: Uuid::new_v4(),
            key_check: key.check(),
        };
        let content = serde_json::to_vec_pretty(&label)
            .map_err(|err| CoreError::Storage(format!("failed to encode a label: {err}")))?;
        write_file(&path.join(LABEL), &content)?;
        Self::open(path, Some(label.id), key)
    }

    /// Whether there is a repository. Its disk may not be connected.
    pub fn exists(path: &Path) -> CoreResult<bool> {
        read_label(path).map(|label| label.is_some())
    }

    /// Opens a repository that has to be the one called `id`, so that nothing ends up below the
    /// mount point of a missing disk or on another disk.
    pub fn open(path: &Path, id: Option<Uuid>, key: &RepositoryKey) -> CoreResult<Self> {
        let label = read_label(path)?.ok_or_else(|| {
            CoreError::Unavailable(format!(
                "there is no repository at {}, its disk may not be connected",
                path.display()
            ))
        })?;
        if id.is_some_and(|id| id != label.id) {
            return Err(CoreError::Conflict(format!(
                "another repository is at {}",
                path.display()
            )));
        }
        if label.key_check != key.check() {
            return Err(CoreError::Validation(
                "this is not the recovery key of the repository".to_owned(),
            ));
        }
        Ok(Self {
            id: label.id,
            store: Arc::new(PointStore::open(path.to_owned(), &key.0)?),
            path: path.to_owned(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Total and available bytes, if the system can tell.
    pub fn space(&self) -> Option<(u64, u64)> {
        #[cfg(target_os = "linux")]
        {
            let stats = nix::sys::statvfs::statvfs(&self.path).ok()?;
            let block = stats.fragment_size();
            Some((
                stats.blocks().saturating_mul(block),
                stats.blocks_available().saturating_mul(block),
            ))
        }
        #[cfg(not(target_os = "linux"))]
        None
    }

    fn config_dir(&self, node: &str) -> CoreResult<PathBuf> {
        validate_node_name(node)?;
        Ok(self.path.join(CONFIGS).join(node))
    }

    /// Stores an archive with the settings of a host, and removes those that `retention` does
    /// not want any more.
    pub fn add_config(
        &self,
        node: &str,
        archive: &[u8],
        retention: &Retention,
    ) -> CoreResult<StoredConfig> {
        let dir = self.config_dir(node)?;
        let stored = StoredConfig {
            node: node.to_owned(),
            taken: Utc::now().timestamp_millis(),
            bytes: archive.len() as u64,
        };
        write_file(&dir.join(stored.file_name()), archive)?;
        let known = self.configs_of(node)?;
        let times: Vec<_> = known
            .iter()
            .map(|config| DateTime::from_timestamp_millis(config.taken).unwrap_or_default())
            .collect();
        for (config, keep) in known.iter().zip(retention.keeps(&times)) {
            if !keep {
                let path = dir.join(config.file_name());
                std::fs::remove_file(&path).map_err(failed("remove", &path))?;
            }
        }
        Ok(stored)
    }

    /// Oldest first.
    fn configs_of(&self, node: &str) -> CoreResult<Vec<StoredConfig>> {
        let mut configs = Vec::new();
        for path in entries(&self.config_dir(node)?)? {
            let taken = path.file_name().and_then(|name| name.to_str());
            let taken = taken.and_then(|name| name.strip_suffix(CONFIG_EXTENSION));
            if let Some(taken) = taken.and_then(|taken| taken.parse().ok()) {
                configs.push(StoredConfig {
                    node: node.to_owned(),
                    taken,
                    bytes: std::fs::metadata(&path).map_or(0, |data| data.len()),
                });
            }
        }
        configs.sort_by_key(|config| config.taken);
        Ok(configs)
    }

    /// Of all hosts.
    pub fn configs(&self) -> CoreResult<Vec<StoredConfig>> {
        let mut configs = Vec::new();
        for dir in entries(&self.path.join(CONFIGS))? {
            let node = dir.file_name().and_then(|name| name.to_str());
            if let Some(node) = node.filter(|node| validate_node_name(node).is_ok()) {
                configs.extend(self.configs_of(node)?);
            }
        }
        Ok(configs)
    }

    pub fn config(&self, node: &str, taken: i64) -> CoreResult<Vec<u8>> {
        let path = self.config_dir(node)?.join(config_name(taken));
        match std::fs::read(&path) {
            Err(err) if err.kind() == ErrorKind::NotFound => {
                Err(CoreError::NotFound("there is no such archive".to_owned()))
            }
            content => content.map_err(failed("read", &path)),
        }
    }
}

/// Archive with the settings of a host, see [`crate::HostConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoredConfig {
    pub node: String,
    /// Unix time in milliseconds, which also identifies it.
    pub taken: i64,
    pub bytes: u64,
}

fn config_name(taken: i64) -> String {
    format!("{taken}{CONFIG_EXTENSION}")
}

impl StoredConfig {
    fn file_name(&self) -> String {
        config_name(self.taken)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn repositories_are_recognized() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("backups");
        let key = RepositoryKey::random();
        assert!(matches!(
            Repository::open(&path, None, &key),
            Err(CoreError::Unavailable(_))
        ));
        let created = Repository::create(&path, &key)?;
        assert!(Repository::exists(&path)?);
        assert!(Repository::create(&path, &key).is_err());

        let text = key.to_text();
        assert_eq!(text.split('-').count(), 8);
        let same = RepositoryKey::from_text(&text.to_uppercase().replace('-', " "))?;
        let opened = Repository::open(&path, Some(created.id), &same)?;
        assert_eq!(opened.id, created.id);
        assert!(Repository::open(&path, Some(Uuid::new_v4()), &key).is_err());
        let other = RepositoryKey::random();
        assert!(Repository::open(&path, None, &other).is_err());
        assert!(RepositoryKey::from_text("1234").is_err());

        assert!(opened.configs()?.is_empty());
        let first = opened.add_config("n1", b"one", &Retention::last(1))?;
        std::thread::sleep(std::time::Duration::from_millis(5));
        let second = opened.add_config("n1", b"two", &Retention::last(1))?;
        assert_eq!(opened.configs()?, std::slice::from_ref(&second));
        assert_eq!(opened.config("n1", second.taken)?, b"two");
        assert!(opened.config("n1", first.taken).is_err());
        assert!(opened.config("../n1", second.taken).is_err());
        assert!(opened.store.list()?.is_empty());

        let used = dir.path().join("used");
        std::fs::create_dir(&used)?;
        std::fs::write(used.join("notes"), b"mine")?;
        assert!(Repository::create(&used, &key).is_err());
        Ok(())
    }
}
