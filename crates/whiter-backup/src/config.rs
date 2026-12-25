//! Encrypted archives with the settings of a host.
//!
//! An archive can be opened anywhere with its passphrase. In a repository, the recovery key of
//! the repository is the passphrase.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use whiter_core::store::StateDump;
use whiter_core::{CoreError, CoreResult, HostFile};
use zeroize::Zeroizing;

use crate::chunk::{pack, unpack};

const MAGIC: &[u8; 8] = b"WHITERC1";
const SALT_BYTES: usize = 16;
const NONCE_BYTES: usize = 12;
const HEADER_BYTES: usize = MAGIC.len() + SALT_BYTES + NONCE_BYTES;
const MIN_PASSPHRASE_CHARS: usize = 12;
/// Far more than the settings of any cluster.
const MAX_BYTES: usize = 1024 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct HostConfig {
    pub node: String,
    pub cluster_name: String,
    pub created_utc: String,
    /// Version of the software that made the archive.
    pub version: String,
    /// Everything the cluster shares. Secrets in it are also encrypted with the passphrase of
    /// the vault, which is not part of the archive.
    pub state: StateDump,
    /// Settings of the operating system, by their path without the first slash.
    pub files: Vec<HostFile>,
}

fn crypto(reason: &str) -> CoreError {
    CoreError::Crypto(reason.to_owned())
}

fn cipher(passphrase: &str, salt: &[u8]) -> CoreResult<Aes256Gcm> {
    // 64 MiB, because an archive can be attacked for years.
    let params = Params::new(64 * 1024, 3, 1, Some(32)).map_err(|err| crypto(&err.to_string()))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon
        .hash_password_into(passphrase.as_bytes(), salt, key.as_mut())
        .map_err(|err| crypto(&format!("failed to derive a key: {err}")))?;
    Aes256Gcm::new_from_slice(key.as_ref()).map_err(|err| crypto(&err.to_string()))
}

pub fn validate_passphrase(passphrase: &str) -> CoreResult<()> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS || passphrase.len() > 1024 {
        return Err(CoreError::Validation(format!(
            "the passphrase needs at least {MIN_PASSPHRASE_CHARS} characters"
        )));
    }
    Ok(())
}

impl HostConfig {
    /// Takes a while on purpose. The same goes for [`Self::open`].
    pub fn seal(&self, passphrase: &str) -> CoreResult<Vec<u8>> {
        validate_passphrase(passphrase)?;
        let content = serde_json::to_vec(self)
            .map(Zeroizing::new)
            .map_err(|err| CoreError::Storage(format!("failed to encode the settings: {err}")))?;
        let content = Zeroizing::new(pack(&content));
        let mut header = MAGIC.to_vec();
        let mut random = [0; SALT_BYTES + NONCE_BYTES];
        OsRng.fill_bytes(&mut random);
        header.extend(random);
        let (salt, nonce) = random.split_at(SALT_BYTES);
        let payload = Payload {
            msg: &content,
            aad: &header,
        };
        let sealed = cipher(passphrase, salt)?
            .encrypt(Nonce::from_slice(nonce), payload)
            .map_err(|_| crypto("failed to encrypt the settings"))?;
        header.extend(sealed);
        Ok(header)
    }

    pub fn open(archive: &[u8], passphrase: &str) -> CoreResult<Self> {
        let (header, sealed) = archive
            .split_at_checked(HEADER_BYTES)
            .filter(|(header, _)| header.starts_with(MAGIC))
            .ok_or_else(|| {
                CoreError::Validation("this is not an archive with settings of a host".to_owned())
            })?;
        let random = header.get(MAGIC.len()..).unwrap_or_default();
        let (salt, nonce) = random.split_at(SALT_BYTES);
        let payload = Payload {
            msg: sealed,
            aad: header,
        };
        let content = cipher(passphrase, salt)?
            .decrypt(Nonce::from_slice(nonce), payload)
            .map(Zeroizing::new)
            .map_err(|_| crypto("the passphrase is wrong or the archive is damaged"))?;
        let content = unpack(&content, MAX_BYTES)
            .map(Zeroizing::new)
            .ok_or_else(|| crypto("the archive is damaged"))?;
        serde_json::from_slice(&content)
            .map_err(|err| CoreError::Validation(format!("the archive cannot be read: {err}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archives_open_with_their_passphrase_only() -> Result<(), CoreError> {
        let config = HostConfig {
            node: "n1".to_owned(),
            cluster_name: "c".to_owned(),
            created_utc: "2027-01-01T00:00:00Z".to_owned(),
            version: "0".to_owned(),
            state: StateDump {
                version: 7,
                records: Vec::new(),
            },
            files: vec![HostFile {
                name: "etc/hosts".to_owned(),
                content: b"127.0.0.1 localhost".repeat(100),
            }],
        };
        assert!(config.seal("short").is_err());
        let archive = config.seal("a long passphrase")?;
        assert!(archive.len() < 1000);
        let opened = HostConfig::open(&archive, "a long passphrase")?;
        assert_eq!((opened.state.version, opened.files.len()), (7, 1));
        assert!(HostConfig::open(&archive, "another passphrase").is_err());
        assert!(HostConfig::open(b"something else", "a long passphrase").is_err());
        for position in [9, archive.len() / 2] {
            let mut damaged = archive.clone();
            if let Some(byte) = damaged.get_mut(position) {
                *byte ^= 1;
            }
            assert!(HostConfig::open(&damaged, "a long passphrase").is_err());
        }
        Ok(())
    }
}
