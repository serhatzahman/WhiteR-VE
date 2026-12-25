//! Encrypted Secrets Vault cipher using Argon2id key derivation and AES-256-GCM AEAD.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{CoreError, CoreResult, SecretEntry};

/// Version tag written into every vault ciphertext produced by this build.
pub(crate) const VAULT_FORMAT_VERSION: u8 = 1;
const SECRET_AAD_DOMAIN: &[u8] = b"whiter-vault-secret-v1";

// Stored records choose their own KDF cost, so cap it: a corrupted or tampered record must not
// be able to request an allocation large enough to abort the daemon.
const MAX_M_COST_KIB: u32 = 1_048_576;
const MAX_T_COST: u32 = 16;
const MAX_P_COST: u32 = 16;

/// Argon2id parameters for deriving per-secret AES-256-GCM keys from the vault passphrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultArgon2Params {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

impl Default for VaultArgon2Params {
    /// OWASP production defaults (19 MiB memory, 2 iterations, 1 lane).
    fn default() -> Self {
        Self {
            m_cost_kib: 19_456,
            t_cost: 2,
            p_cost: 1,
        }
    }
}

impl VaultArgon2Params {
    /// Reduced-cost parameters for unit and integration tests only.
    pub fn fast_for_tests() -> Self {
        Self {
            m_cost_kib: 1024,
            t_cost: 1,
            p_cost: 1,
        }
    }

    fn to_argon2(self) -> CoreResult<Params> {
        if self.m_cost_kib > MAX_M_COST_KIB || self.t_cost > MAX_T_COST || self.p_cost > MAX_P_COST
        {
            return Err(CoreError::Crypto(
                "vault Argon2id params exceed the supported maximum".to_owned(),
            ));
        }
        Params::new(self.m_cost_kib, self.t_cost, self.p_cost, Some(32))
            .map_err(|err| CoreError::Crypto(format!("invalid vault Argon2id params: {err}")))
    }
}

/// Self-describing vault ciphertext: carries the format version and KDF cost used to seal it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedBlob {
    pub version: u8,
    pub kdf: VaultArgon2Params,
    pub salt: [u8; 16],
    pub nonce: [u8; 12],
    pub ciphertext: Vec<u8>,
}

/// Internal persisted representation of an encrypted vault entry.
/// Never expose this structure directly in API list responses or logs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedSecretRecord {
    pub version: u8,
    pub kdf: VaultArgon2Params,
    pub entry: SecretEntry,
    pub salt: [u8; 16],
    pub nonce: [u8; 12],
    pub ciphertext: Vec<u8>,
}

/// Argon2id + AES-256-GCM vault cipher holding the master passphrase in zeroizing memory.
#[derive(Clone)]
pub struct VaultCipher {
    passphrase: Zeroizing<Vec<u8>>,
    params: VaultArgon2Params,
}

impl VaultCipher {
    /// Creates a new vault cipher with OWASP production Argon2id defaults.
    pub fn new(passphrase: impl Into<String>) -> CoreResult<Self> {
        Self::with_params(passphrase, VaultArgon2Params::default())
    }

    /// Creates a new vault cipher with explicit Argon2id cost parameters.
    pub fn with_params(
        passphrase: impl Into<String>,
        params: VaultArgon2Params,
    ) -> CoreResult<Self> {
        let raw = passphrase.into();
        if raw.is_empty() {
            return Err(CoreError::Validation(
                "vault passphrase must not be empty".to_owned(),
            ));
        }
        params.to_argon2()?;
        Ok(Self {
            passphrase: Zeroizing::new(raw.into_bytes()),
            params,
        })
    }

    /// Encrypts a secret payload with a fresh random salt and nonce bound to all entry metadata via AAD.
    pub fn encrypt(
        &self,
        entry: SecretEntry,
        plaintext: &[u8],
    ) -> CoreResult<EncryptedSecretRecord> {
        if plaintext.is_empty() {
            return Err(CoreError::Validation(
                "secret value must not be empty".to_owned(),
            ));
        }
        if entry.project_id.trim().is_empty() {
            return Err(CoreError::Validation(
                "secret project_id must not be empty".to_owned(),
            ));
        }
        if entry.name.trim().is_empty() {
            return Err(CoreError::Validation(
                "secret name must not be empty".to_owned(),
            ));
        }

        let aad = secret_aad(&entry)?;
        let blob = self.encrypt_blob(&aad, plaintext)?;
        Ok(EncryptedSecretRecord {
            version: blob.version,
            kdf: blob.kdf,
            entry,
            salt: blob.salt,
            nonce: blob.nonce,
            ciphertext: blob.ciphertext,
        })
    }

    /// Decrypts a persisted vault record, verifying AAD binding and AES-256-GCM authentication tag.
    pub fn decrypt(&self, record: &EncryptedSecretRecord) -> CoreResult<Zeroizing<Vec<u8>>> {
        let aad = secret_aad(&record.entry)?;
        self.open_sealed(
            &aad,
            record.version,
            record.kdf,
            &record.salt,
            &record.nonce,
            &record.ciphertext,
        )
    }

    /// Encrypts arbitrary bytes with a fresh random salt and nonce, authenticating `aad`.
    /// Callers must make `aad` unique per purpose and record so blobs cannot be swapped.
    pub fn encrypt_blob(&self, aad: &[u8], plaintext: &[u8]) -> CoreResult<EncryptedBlob> {
        let mut salt = [0u8; 16];
        let mut nonce = [0u8; 12];
        OsRng.fill_bytes(&mut salt);
        OsRng.fill_bytes(&mut nonce);

        let ciphertext = self
            .aead(self.params, &salt)?
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|err| CoreError::Crypto(format!("failed to encrypt secret: {err}")))?;
        Ok(EncryptedBlob {
            version: VAULT_FORMAT_VERSION,
            kdf: self.params,
            salt,
            nonce,
            ciphertext,
        })
    }

    /// Decrypts a blob using the KDF parameters stored in it, verifying `aad`.
    pub fn decrypt_blob(&self, aad: &[u8], blob: &EncryptedBlob) -> CoreResult<Zeroizing<Vec<u8>>> {
        self.open_sealed(
            aad,
            blob.version,
            blob.kdf,
            &blob.salt,
            &blob.nonce,
            &blob.ciphertext,
        )
    }

    fn open_sealed(
        &self,
        aad: &[u8],
        version: u8,
        kdf: VaultArgon2Params,
        salt: &[u8; 16],
        nonce: &[u8; 12],
        ciphertext: &[u8],
    ) -> CoreResult<Zeroizing<Vec<u8>>> {
        if version != VAULT_FORMAT_VERSION {
            return Err(CoreError::Crypto(format!(
                "unsupported vault format version {version}"
            )));
        }
        self.aead(kdf, salt)?
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| {
                CoreError::Crypto("failed to decrypt secret: authentication failed".to_owned())
            })
    }

    fn aead(&self, kdf: VaultArgon2Params, salt: &[u8; 16]) -> CoreResult<Aes256Gcm> {
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, kdf.to_argon2()?);
        let mut key = Zeroizing::new([0u8; 32]);
        argon2
            .hash_password_into(&self.passphrase, salt, key.as_mut())
            .map_err(|err| CoreError::Crypto(format!("vault key derivation failed: {err}")))?;
        Aes256Gcm::new_from_slice(key.as_ref())
            .map_err(|err| CoreError::Crypto(format!("failed to initialize AES-256-GCM: {err}")))
    }
}

/// Encodes AAD fields as `len:u32be || bytes`, so no two field lists share an encoding.
pub(crate) fn length_prefixed_aad(fields: &[&[u8]]) -> CoreResult<Vec<u8>> {
    let mut aad = Vec::new();
    for field in fields {
        let len = u32::try_from(field.len())
            .map_err(|_| CoreError::Validation("vault metadata field is too long".to_owned()))?;
        aad.extend_from_slice(&len.to_be_bytes());
        aad.extend_from_slice(field);
    }
    Ok(aad)
}

fn secret_aad(entry: &SecretEntry) -> CoreResult<Vec<u8>> {
    length_prefixed_aad(&[
        SECRET_AAD_DOMAIN,
        entry.id.to_string().as_bytes(),
        entry.project_id.as_bytes(),
        entry.name.as_bytes(),
        entry.kind.as_str().as_bytes(),
        entry.created_utc.as_bytes(),
    ])
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::SecretKind;

    fn sample_entry() -> SecretEntry {
        SecretEntry {
            id: Uuid::new_v4(),
            project_id: "prod-core".to_owned(),
            name: "tailscale-key".to_owned(),
            kind: SecretKind::TailscaleAuthKey,
            created_utc: "2026-12-24T00:00:00Z".to_owned(),
        }
    }

    #[test]
    fn vault_encrypt_decrypt_round_trip_and_tamper_checks() -> CoreResult<()> {
        let cipher =
            VaultCipher::with_params("master-pass-123", VaultArgon2Params::fast_for_tests())?;
        let wrong =
            VaultCipher::with_params("wrong-pass-456", VaultArgon2Params::fast_for_tests())?;
        let entry = sample_entry();
        let secret = b"tskey-auth-super-secret";

        let rec1 = cipher.encrypt(entry.clone(), secret)?;
        let rec2 = cipher.encrypt(entry.clone(), secret)?;

        assert_ne!(rec1.salt, rec2.salt);
        assert_ne!(rec1.nonce, rec2.nonce);
        assert_ne!(rec1.ciphertext, rec2.ciphertext);
        assert_eq!(cipher.decrypt(&rec1)?.as_slice(), secret);
        assert!(wrong.decrypt(&rec1).is_err());

        let mutations: [fn(&mut EncryptedSecretRecord); 7] = [
            |r| r.entry.id = Uuid::new_v4(),
            |r| r.entry.project_id = "other".to_owned(),
            |r| r.entry.name = "renamed-key".to_owned(),
            |r| r.entry.kind = SecretKind::WebhookToken,
            |r| r.entry.created_utc = "2027-01-01T00:00:00Z".to_owned(),
            |r| r.version = 2,
            |r| r.kdf.t_cost = 2,
        ];
        for (index, mutate) in mutations.iter().enumerate() {
            let mut tampered = rec1.clone();
            mutate(&mut tampered);
            assert!(
                matches!(cipher.decrypt(&tampered), Err(CoreError::Crypto(_))),
                "mutation {index}"
            );
        }
        Ok(())
    }

    #[test]
    fn length_prefix_prevents_moving_bytes_between_fields() -> CoreResult<()> {
        let cipher = VaultCipher::with_params("master-pass", VaultArgon2Params::fast_for_tests())?;
        let mut entry = sample_entry();
        entry.project_id = "a|b".to_owned();
        entry.name = "c".to_owned();
        let mut record = cipher.encrypt(entry, b"value")?;
        record.entry.project_id = "a".to_owned();
        record.entry.name = "b|c".to_owned();
        assert!(cipher.decrypt(&record).is_err());
        Ok(())
    }

    #[test]
    fn records_decrypt_with_their_own_kdf_after_cost_change() -> CoreResult<()> {
        let old = VaultCipher::with_params("master-pass", VaultArgon2Params::fast_for_tests())?;
        let new = VaultCipher::with_params(
            "master-pass",
            VaultArgon2Params {
                m_cost_kib: 2048,
                t_cost: 2,
                p_cost: 1,
            },
        )?;
        let record = old.encrypt(sample_entry(), b"value")?;
        assert_eq!(new.decrypt(&record)?.as_slice(), b"value");

        let blob = old.encrypt_blob(b"context-a", b"value")?;
        assert_eq!(new.decrypt_blob(b"context-a", &blob)?.as_slice(), b"value");
        assert!(new.decrypt_blob(b"context-b", &blob).is_err());

        let mut excessive = blob;
        excessive.kdf.m_cost_kib = u32::MAX;
        assert!(matches!(
            new.decrypt_blob(b"context-a", &excessive),
            Err(CoreError::Crypto(_))
        ));
        Ok(())
    }

    #[test]
    fn vault_rejects_empty_passphrase_and_plaintext() -> CoreResult<()> {
        assert!(VaultCipher::new("").is_err());
        let cipher = VaultCipher::with_params("valid-pass", VaultArgon2Params::fast_for_tests())?;
        assert!(cipher.encrypt(sample_entry(), b"").is_err());
        Ok(())
    }
}
