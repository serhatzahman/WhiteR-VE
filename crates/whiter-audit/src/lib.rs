//! Immutable Ed25519-signed, SHA-256 hash-chained audit log backed by embedded `redb`.

#![forbid(unsafe_code)]

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::Path;

use chrono::Utc;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::RngCore;
use rand::rngs::OsRng;
use redb::backends::InMemoryBackend;
use redb::{Database, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tracing::debug;
use uuid::Uuid;
use zeroize::Zeroizing;

const AUDIT_RECORDS_TABLE: TableDefinition<u64, &[u8]> = TableDefinition::new("audit_records");
const AUDIT_META_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("audit_meta");
const META_LAST_SEQ: &str = "last_seq";
const META_LAST_HASH: &str = "last_hash";

/// Domain and version tag hashed into every record.
const AUDIT_SCHEMA: &str = "whiter-audit-v1";

/// Genesis previous-hash anchor for sequence 1.
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Error)]
pub enum AuditError {
    #[error("audit storage failure: {0}")]
    Storage(String),
    #[error("audit cryptographic failure: {0}")]
    Crypto(String),
    #[error("audit chain verification failed: {0}")]
    VerificationFailed(String),
}

/// What happened to the audited operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    /// Recorded before the operation runs, so a crash midway still leaves a trace.
    Intent,
    Succeeded,
    Failed,
    Denied,
}

/// Unsigned input event handed to an `AuditSink` for sequence assignment and Ed25519 signing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditDraft {
    pub actor: String,
    pub project_id: String,
    pub action: String,
    pub target: String,
    pub via_mcp: bool,
    pub jit_approved: bool,
    pub outcome: AuditOutcome,
    pub request_id: Option<String>,
    pub source_ip: Option<String>,
}

/// Immutable, Ed25519-signed, SHA-256 hash-chained audit record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRecord {
    pub id: Uuid,
    pub sequence: u64,
    pub timestamp_utc: String,
    pub actor: String,
    pub project_id: String,
    pub action: String,
    pub target: String,
    pub via_mcp: bool,
    pub jit_approved: bool,
    pub outcome: AuditOutcome,
    pub request_id: Option<String>,
    pub source_ip: Option<String>,
    pub prev_hash_hex: String,
    pub record_hash_hex: String,
    pub signer_pubkey_hex: String,
    pub signature_hex: String,
}

/// Result of verifying the complete Ed25519 + SHA-256 hash chain from genesis to head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditVerificationReport {
    pub valid: bool,
    pub total_records: u64,
    pub head_hash_hex: String,
    pub failure_reason: Option<String>,
}

#[derive(Serialize)]
struct CanonicalAuditPayload<'a> {
    schema: &'static str,
    id: Uuid,
    sequence: u64,
    timestamp_utc: &'a str,
    actor: &'a str,
    project_id: &'a str,
    action: &'a str,
    target: &'a str,
    via_mcp: bool,
    jit_approved: bool,
    outcome: AuditOutcome,
    request_id: Option<&'a str>,
    source_ip: Option<&'a str>,
    prev_hash_hex: &'a str,
}

impl<'a> From<&'a AuditRecord> for CanonicalAuditPayload<'a> {
    fn from(record: &'a AuditRecord) -> Self {
        Self {
            schema: AUDIT_SCHEMA,
            id: record.id,
            sequence: record.sequence,
            timestamp_utc: &record.timestamp_utc,
            actor: &record.actor,
            project_id: &record.project_id,
            action: &record.action,
            target: &record.target,
            via_mcp: record.via_mcp,
            jit_approved: record.jit_approved,
            outcome: record.outcome,
            request_id: record.request_id.as_deref(),
            source_ip: record.source_ip.as_deref(),
            prev_hash_hex: &record.prev_hash_hex,
        }
    }
}

/// Append-only audit sink abstraction.
pub trait AuditSink: Send + Sync {
    fn append(&self, record: AuditRecord) -> Result<(), AuditError>;
    fn record_event(&self, draft: AuditDraft) -> Result<AuditRecord, AuditError>;
    /// Lists records newest first. `before_seq` is an exclusive cursor: pass the lowest sequence
    /// of the previous page to get the next one.
    fn list_records(
        &self,
        limit: Option<usize>,
        before_seq: Option<u64>,
    ) -> Result<Vec<AuditRecord>, AuditError>;
    fn count(&self) -> Result<u64, AuditError>;
    fn verify_chain(&self) -> Result<AuditVerificationReport, AuditError>;
    fn verifying_key_hex(&self) -> String;
}

/// Verifies a single audit record's SHA-256 digest and Ed25519 signature against `verifying_key`.
pub fn verify_record(record: &AuditRecord, verifying_key: &VerifyingKey) -> Result<(), AuditError> {
    let expected_pubkey = hex::encode(verifying_key.as_bytes());
    if record.signer_pubkey_hex != expected_pubkey {
        return Err(AuditError::VerificationFailed(format!(
            "record {} signer public key mismatch",
            record.sequence
        )));
    }

    let computed_hash = compute_record_hash(record)?;

    if record.record_hash_hex != computed_hash {
        return Err(AuditError::VerificationFailed(format!(
            "record {} hash mismatch",
            record.sequence
        )));
    }

    let sig_bytes = hex::decode(&record.signature_hex)
        .map_err(|err| AuditError::Crypto(format!("invalid signature hex: {err}")))?;
    let signature = Signature::from_slice(&sig_bytes)
        .map_err(|err| AuditError::Crypto(format!("invalid Ed25519 signature length: {err}")))?;

    verifying_key
        .verify_strict(record.record_hash_hex.as_bytes(), &signature)
        .map_err(|_| {
            AuditError::VerificationFailed(format!(
                "record {} Ed25519 signature verification failed",
                record.sequence
            ))
        })
}

/// Embedded pure-Rust `redb` implementation of an Ed25519 hash-chained immutable audit log.
pub struct RedbAuditSink {
    db: Database,
    signing_key: SigningKey,
    verifying_key_hex: String,
}

impl RedbAuditSink {
    /// Opens or creates a persistent audit database and loads or creates its Ed25519 seed key.
    /// See [`Self::open_with_pinned_pubkey`] for when creation is refused.
    pub fn open(db_path: impl AsRef<Path>, key_path: impl AsRef<Path>) -> Result<Self, AuditError> {
        Self::open_with_pinned_pubkey(db_path, key_path, None)
    }

    /// Like [`Self::open`], but also requires the signing key to match `expected_pubkey_hex`.
    ///
    /// A signing key is only generated when neither the database nor the key exists and no public
    /// key is pinned. Otherwise a missing key is an error: replacing it would hide that records
    /// signed by the original key can no longer be verified.
    pub fn open_with_pinned_pubkey(
        db_path: impl AsRef<Path>,
        key_path: impl AsRef<Path>,
        expected_pubkey_hex: Option<&str>,
    ) -> Result<Self, AuditError> {
        let db_path = db_path.as_ref();
        let key_path = key_path.as_ref();

        let signing_key = if path_exists(key_path)? {
            load_signing_key(key_path)?
        } else if path_exists(db_path)? {
            return Err(AuditError::Crypto(format!(
                "audit database {} exists but its signing key {} is missing",
                db_path.display(),
                key_path.display()
            )));
        } else if expected_pubkey_hex.is_some() {
            return Err(AuditError::Crypto(format!(
                "audit public key is pinned but signing key {} is missing",
                key_path.display()
            )));
        } else {
            create_signing_key(key_path)?
        };
        let verifying_key_hex = hex::encode(signing_key.verifying_key().as_bytes());
        if let Some(expected) = expected_pubkey_hex
            && !expected.trim().eq_ignore_ascii_case(&verifying_key_hex)
        {
            return Err(AuditError::Crypto(
                "audit signing key does not match the pinned public key".to_owned(),
            ));
        }

        if let Some(parent) = parent_dir(db_path) {
            std::fs::create_dir_all(parent).map_err(|err| {
                AuditError::Storage(format!(
                    "failed to create audit directory {}: {err}",
                    parent.display()
                ))
            })?;
            restrict_permissions(parent, 0o700)?;
        }
        let db = Database::create(db_path).map_err(|err| {
            AuditError::Storage(format!(
                "failed to open audit redb {}: {err}",
                db_path.display()
            ))
        })?;
        restrict_permissions(db_path, 0o600)?;
        let sink = Self {
            db,
            signing_key,
            verifying_key_hex,
        };
        sink.init_tables()?;
        Ok(sink)
    }

    /// Creates an ephemeral in-memory audit sink with a fresh random Ed25519 keypair.
    pub fn in_memory() -> Result<Self, AuditError> {
        let mut seed = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(seed.as_mut());
        let signing_key = SigningKey::from_bytes(&seed);
        let verifying_key_hex = hex::encode(signing_key.verifying_key().as_bytes());
        let db = Database::builder()
            .create_with_backend(InMemoryBackend::new())
            .map_err(|err| {
                AuditError::Storage(format!("failed to create in-memory audit redb: {err}"))
            })?;
        let sink = Self {
            db,
            signing_key,
            verifying_key_hex,
        };
        sink.init_tables()?;
        Ok(sink)
    }

    fn init_tables(&self) -> Result<(), AuditError> {
        let write_txn = self
            .db
            .begin_write()
            .map_err(storage_err("begin audit init write txn"))?;
        let _ = write_txn
            .open_table(AUDIT_RECORDS_TABLE)
            .map_err(storage_err("open audit_records table"))?;
        let _ = write_txn
            .open_table(AUDIT_META_TABLE)
            .map_err(storage_err("open audit_meta table"))?;
        write_txn
            .commit()
            .map_err(storage_err("commit audit init write txn"))?;
        Ok(())
    }
}

impl AuditSink for RedbAuditSink {
    fn append(&self, record: AuditRecord) -> Result<(), AuditError> {
        verify_record(&record, &self.signing_key.verifying_key())?;
        let payload = serde_json::to_vec(&record).map_err(|err| {
            AuditError::Storage(format!("failed to serialize audit record: {err}"))
        })?;

        let write_txn = self
            .db
            .begin_write()
            .map_err(storage_err("begin audit append txn"))?;
        {
            let mut records = write_txn
                .open_table(AUDIT_RECORDS_TABLE)
                .map_err(storage_err("open audit_records table"))?;
            let mut meta = write_txn
                .open_table(AUDIT_META_TABLE)
                .map_err(storage_err("open audit_meta table"))?;

            let (last_seq, last_hash) = read_chain_head(&meta)?;
            let expected_seq = last_seq.saturating_add(1);
            if record.sequence != expected_seq {
                return Err(AuditError::VerificationFailed(format!(
                    "expected audit sequence {expected_seq}, got {}",
                    record.sequence
                )));
            }
            if record.prev_hash_hex != last_hash {
                return Err(AuditError::VerificationFailed(
                    "audit prev_hash_hex does not match chain head".to_owned(),
                ));
            }
            if records
                .get(record.sequence)
                .map_err(storage_err("check duplicate audit sequence"))?
                .is_some()
            {
                return Err(AuditError::VerificationFailed(format!(
                    "audit sequence {} already exists",
                    record.sequence
                )));
            }

            records
                .insert(record.sequence, payload.as_slice())
                .map_err(storage_err("insert audit record"))?;
            let seq_bytes = record.sequence.to_be_bytes();
            meta.insert(META_LAST_SEQ, seq_bytes.as_slice())
                .map_err(storage_err("update audit last_seq"))?;
            meta.insert(META_LAST_HASH, record.record_hash_hex.as_bytes())
                .map_err(storage_err("update audit last_hash"))?;
        }
        write_txn
            .commit()
            .map_err(storage_err("commit audit append txn"))?;
        Ok(())
    }

    fn record_event(&self, draft: AuditDraft) -> Result<AuditRecord, AuditError> {
        let write_txn = self
            .db
            .begin_write()
            .map_err(storage_err("begin audit write txn"))?;
        let record = {
            let mut records = write_txn
                .open_table(AUDIT_RECORDS_TABLE)
                .map_err(storage_err("open audit_records table"))?;
            let mut meta = write_txn
                .open_table(AUDIT_META_TABLE)
                .map_err(storage_err("open audit_meta table"))?;

            let (last_seq, prev_hash_hex) = read_chain_head(&meta)?;
            let sequence = last_seq.saturating_add(1);
            if records
                .get(sequence)
                .map_err(storage_err("check audit sequence uniqueness"))?
                .is_some()
            {
                return Err(AuditError::Storage(format!(
                    "audit sequence {sequence} already exists"
                )));
            }

            let mut record = AuditRecord {
                id: Uuid::new_v4(),
                sequence,
                timestamp_utc: Utc::now().to_rfc3339(),
                actor: draft.actor,
                project_id: draft.project_id,
                action: draft.action,
                target: draft.target,
                via_mcp: draft.via_mcp,
                jit_approved: draft.jit_approved,
                outcome: draft.outcome,
                request_id: draft.request_id,
                source_ip: draft.source_ip,
                prev_hash_hex,
                record_hash_hex: String::new(),
                signer_pubkey_hex: self.verifying_key_hex.clone(),
                signature_hex: String::new(),
            };
            record.record_hash_hex = compute_record_hash(&record)?;
            let signature = self.signing_key.sign(record.record_hash_hex.as_bytes());
            record.signature_hex = hex::encode(signature.to_bytes());

            let payload = serde_json::to_vec(&record).map_err(|err| {
                AuditError::Storage(format!("failed to serialize audit record: {err}"))
            })?;
            records
                .insert(sequence, payload.as_slice())
                .map_err(storage_err("insert audit record"))?;
            let seq_bytes = sequence.to_be_bytes();
            meta.insert(META_LAST_SEQ, seq_bytes.as_slice())
                .map_err(storage_err("update audit last_seq"))?;
            meta.insert(META_LAST_HASH, record.record_hash_hex.as_bytes())
                .map_err(storage_err("update audit last_hash"))?;
            record
        };
        write_txn
            .commit()
            .map_err(storage_err("commit audit write txn"))?;
        debug!(sequence = record.sequence, action = %record.action, "audit record committed");
        Ok(record)
    }

    fn list_records(
        &self,
        limit: Option<usize>,
        before_seq: Option<u64>,
    ) -> Result<Vec<AuditRecord>, AuditError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(storage_err("begin audit read txn"))?;
        let table = read_txn
            .open_table(AUDIT_RECORDS_TABLE)
            .map_err(storage_err("open audit_records table"))?;
        let range = match before_seq {
            Some(before) => table.range(..before),
            None => table.iter(),
        }
        .map_err(storage_err("iterate audit records"))?;
        range
            .rev()
            .take(limit.unwrap_or(usize::MAX))
            .map(|entry| {
                let (_, value) = entry.map_err(storage_err("read audit entry"))?;
                serde_json::from_slice(value.value()).map_err(|err| {
                    AuditError::Storage(format!("failed to deserialize audit record: {err}"))
                })
            })
            .collect()
    }

    fn count(&self) -> Result<u64, AuditError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(storage_err("begin audit count txn"))?;
        let meta = read_txn
            .open_table(AUDIT_META_TABLE)
            .map_err(storage_err("open audit_meta table"))?;
        let Some(bytes) = meta
            .get(META_LAST_SEQ)
            .map_err(storage_err("read audit last_seq"))?
        else {
            return Ok(0);
        };
        parse_seq_bytes(bytes.value())
    }

    fn verify_chain(&self) -> Result<AuditVerificationReport, AuditError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(storage_err("begin audit verify txn"))?;
        let table = read_txn
            .open_table(AUDIT_RECORDS_TABLE)
            .map_err(storage_err("open audit_records table"))?;
        let verifying_key = self.signing_key.verifying_key();

        let mut expected_seq: u64 = 1;
        let mut expected_prev_hash = GENESIS_HASH.to_owned();
        let mut total_records: u64 = 0;

        for entry in table.iter().map_err(storage_err("iterate audit records"))? {
            let (_, value) = entry.map_err(storage_err("read audit entry"))?;
            let record: AuditRecord = match serde_json::from_slice(value.value()) {
                Ok(rec) => rec,
                Err(err) => {
                    return Ok(AuditVerificationReport {
                        valid: false,
                        total_records,
                        head_hash_hex: expected_prev_hash,
                        failure_reason: Some(format!("corrupt audit record JSON: {err}")),
                    });
                }
            };

            if record.sequence != expected_seq {
                return Ok(AuditVerificationReport {
                    valid: false,
                    total_records,
                    head_hash_hex: expected_prev_hash,
                    failure_reason: Some(format!(
                        "sequence gap: expected {expected_seq}, found {}",
                        record.sequence
                    )),
                });
            }

            if record.prev_hash_hex != expected_prev_hash {
                return Ok(AuditVerificationReport {
                    valid: false,
                    total_records,
                    head_hash_hex: expected_prev_hash,
                    failure_reason: Some(format!(
                        "broken hash chain at sequence {}",
                        record.sequence
                    )),
                });
            }

            if let Err(err) = verify_record(&record, &verifying_key) {
                return Ok(AuditVerificationReport {
                    valid: false,
                    total_records,
                    head_hash_hex: expected_prev_hash,
                    failure_reason: Some(err.to_string()),
                });
            }

            expected_prev_hash = record.record_hash_hex;
            expected_seq = expected_seq.saturating_add(1);
            total_records = total_records.saturating_add(1);
        }

        // The records alone cannot reveal removed newest entries, so compare with the stored head.
        let meta = read_txn
            .open_table(AUDIT_META_TABLE)
            .map_err(storage_err("open audit_meta table"))?;
        let failure_reason = match read_chain_head(&meta) {
            Ok((last_seq, _)) if last_seq != total_records => Some(format!(
                "audit log truncated or altered: head metadata records sequence {last_seq}, \
                 but the chain ends at {total_records}"
            )),
            Ok((_, last_hash)) if last_hash != expected_prev_hash => Some(
                "audit log altered: head metadata hash does not match the last record".to_owned(),
            ),
            Ok(_) => None,
            Err(err) => Some(format!("unreadable audit head metadata: {err}")),
        };

        Ok(AuditVerificationReport {
            valid: failure_reason.is_none(),
            total_records,
            head_hash_hex: expected_prev_hash,
            failure_reason,
        })
    }

    fn verifying_key_hex(&self) -> String {
        self.verifying_key_hex.clone()
    }
}

fn compute_record_hash(record: &AuditRecord) -> Result<String, AuditError> {
    let canonical = serde_json::to_vec(&CanonicalAuditPayload::from(record)).map_err(|err| {
        AuditError::Crypto(format!(
            "failed to serialize canonical audit payload: {err}"
        ))
    })?;
    Ok(hex::encode(Sha256::digest(&canonical)))
}

fn read_chain_head(
    meta: &impl ReadableTable<&'static str, &'static [u8]>,
) -> Result<(u64, String), AuditError> {
    let last_seq = match meta
        .get(META_LAST_SEQ)
        .map_err(storage_err("read audit last_seq"))?
    {
        Some(bytes) => parse_seq_bytes(bytes.value())?,
        None => 0,
    };
    let last_hash = match meta
        .get(META_LAST_HASH)
        .map_err(storage_err("read audit last_hash"))?
    {
        Some(bytes) => std::str::from_utf8(bytes.value())
            .map_err(|err| AuditError::Storage(format!("invalid UTF-8 in last_hash: {err}")))?
            .to_owned(),
        None => GENESIS_HASH.to_owned(),
    };
    Ok((last_seq, last_hash))
}

fn parse_seq_bytes(bytes: &[u8]) -> Result<u64, AuditError> {
    let arr: [u8; 8] = bytes
        .try_into()
        .map_err(|_| AuditError::Storage("corrupt audit last_seq byte length".to_owned()))?;
    Ok(u64::from_be_bytes(arr))
}

fn parent_dir(path: &Path) -> Option<&Path> {
    path.parent().filter(|dir| !dir.as_os_str().is_empty())
}

/// Unlike `Path::exists`, reports access failures instead of treating the file as missing.
fn path_exists(path: &Path) -> Result<bool, AuditError> {
    path.try_exists()
        .map_err(|err| AuditError::Storage(format!("failed to inspect {}: {err}", path.display())))
}

fn load_signing_key(key_path: &Path) -> Result<SigningKey, AuditError> {
    let read_failed = |err: std::io::Error| {
        AuditError::Crypto(format!(
            "failed to read audit signing key {}: {err}",
            key_path.display()
        ))
    };
    let mut file = std::fs::File::open(key_path).map_err(read_failed)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = file.metadata().map_err(read_failed)?.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(AuditError::Crypto(format!(
                "audit signing key {} is accessible by other users (mode {:03o}), expected 600",
                key_path.display(),
                mode & 0o777
            )));
        }
    }

    // A valid file holds 64 hex digits; the capacity avoids reallocating the secret.
    let mut content = Zeroizing::new(String::with_capacity(128));
    file.read_to_string(&mut content).map_err(read_failed)?;
    let mut seed = Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(content.trim(), seed.as_mut()).map_err(|err| {
        AuditError::Crypto(format!(
            "audit signing key must be 32 hex-encoded bytes: {err}"
        ))
    })?;
    Ok(SigningKey::from_bytes(&seed))
}

fn create_signing_key(key_path: &Path) -> Result<SigningKey, AuditError> {
    let persist_failed = |err: std::io::Error| {
        AuditError::Crypto(format!(
            "failed to persist audit signing key {}: {err}",
            key_path.display()
        ))
    };
    if let Some(parent) = parent_dir(key_path)
        && !path_exists(parent)?
    {
        std::fs::create_dir_all(parent).map_err(persist_failed)?;
        restrict_permissions(parent, 0o700)?;
    }

    let mut seed = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(seed.as_mut());
    let hex_seed = Zeroizing::new(hex::encode(seed.as_ref()));

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(key_path).map_err(persist_failed)?;
    file.write_all(hex_seed.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(persist_failed)?;

    // Persist the directory entry too, so a crash cannot leave a database without its key.
    #[cfg(unix)]
    if let Some(parent) = parent_dir(key_path) {
        std::fs::File::open(parent)
            .and_then(|dir| dir.sync_all())
            .map_err(persist_failed)?;
    }
    Ok(SigningKey::from_bytes(&seed))
}

#[cfg(unix)]
fn restrict_permissions(path: &Path, mode: u32) -> Result<(), AuditError> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|err| {
        AuditError::Storage(format!(
            "failed to restrict permissions on {}: {err}",
            path.display()
        ))
    })
}

/// Windows relies on the ACLs inherited from the data directory.
#[cfg(not(unix))]
fn restrict_permissions(_path: &Path, _mode: u32) -> Result<(), AuditError> {
    Ok(())
}

fn storage_err<E: std::fmt::Display>(context: &'static str) -> impl FnOnce(E) -> AuditError {
    move |err| AuditError::Storage(format!("{context}: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(action: &str, target: &str) -> AuditDraft {
        AuditDraft {
            actor: "admin".to_owned(),
            project_id: "prod-core".to_owned(),
            action: action.to_owned(),
            target: target.to_owned(),
            via_mcp: false,
            jit_approved: false,
            outcome: AuditOutcome::Succeeded,
            request_id: Some("req-1".to_owned()),
            source_ip: Some("10.0.0.5".to_owned()),
        }
    }

    /// Deletes every record newer than `keep` without touching the head metadata.
    fn truncate_records(sink: &RedbAuditSink, keep: u64) -> Result<(), Box<dyn std::error::Error>> {
        let write_txn = sink.db.begin_write()?;
        write_txn
            .open_table(AUDIT_RECORDS_TABLE)?
            .retain(|sequence, _| sequence <= keep)?;
        write_txn.commit()?;
        Ok(())
    }

    #[test]
    fn on_disk_audit_chain_persists_across_reopen() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("audit.redb");
        let key_path = dir.path().join("audit-ed25519.key");

        let first_hash = {
            let sink = RedbAuditSink::open(&db_path, &key_path)?;
            let r1 = sink.record_event(draft("workload.create", "vm/101"))?;
            let r2 = sink.record_event(draft("workload.start", "vm/101"))?;
            assert_eq!(r1.sequence, 1);
            assert_eq!(r1.prev_hash_hex, GENESIS_HASH);
            assert_eq!(r2.sequence, 2);
            assert_eq!(r2.prev_hash_hex, r1.record_hash_hex);
            r2.record_hash_hex
        };

        let reopened = RedbAuditSink::open(&db_path, &key_path)?;
        let r3 = reopened.record_event(draft("vault.put", "secret/s3"))?;
        assert_eq!(r3.sequence, 3);
        assert_eq!(r3.prev_hash_hex, first_hash);

        let report = reopened.verify_chain()?;
        assert!(report.valid);
        assert_eq!(report.total_records, 3);
        assert_eq!(report.head_hash_hex, r3.record_hash_hex);
        Ok(())
    }

    #[test]
    fn verify_chain_detects_tampered_payload_and_signature()
    -> Result<(), Box<dyn std::error::Error>> {
        let sink = RedbAuditSink::in_memory()?;
        let r1 = sink.record_event(draft("workload.create", "vm/100"))?;
        let _r2 = sink.record_event(draft("workload.delete", "vm/100"))?;
        assert!(sink.verify_chain()?.valid);

        // Tamper payload directly in redb
        let mut tampered_payload = r1.clone();
        tampered_payload.action = "workload.tampered".to_owned();
        let bytes = serde_json::to_vec(&tampered_payload)?;
        {
            let write_txn = sink.db.begin_write()?;
            {
                let mut table = write_txn.open_table(AUDIT_RECORDS_TABLE)?;
                table.insert(1u64, bytes.as_slice())?;
            }
            write_txn.commit()?;
        }
        let report_payload = sink.verify_chain()?;
        assert!(!report_payload.valid);
        assert!(report_payload.failure_reason.is_some());

        // Restore payload, tamper signature
        let mut tampered_sig = r1;
        tampered_sig.signature_hex = "00".repeat(64);
        let sig_bytes = serde_json::to_vec(&tampered_sig)?;
        {
            let write_txn = sink.db.begin_write()?;
            {
                let mut table = write_txn.open_table(AUDIT_RECORDS_TABLE)?;
                table.insert(1u64, sig_bytes.as_slice())?;
            }
            write_txn.commit()?;
        }
        let report_sig = sink.verify_chain()?;
        assert!(!report_sig.valid);
        assert!(report_sig.failure_reason.is_some());
        Ok(())
    }

    #[test]
    fn signature_covers_outcome_request_id_and_source_ip() -> Result<(), Box<dyn std::error::Error>>
    {
        let sink = RedbAuditSink::in_memory()?;
        let record = sink.record_event(draft("workload.stop", "vm/100"))?;
        let key = sink.signing_key.verifying_key();
        verify_record(&record, &key)?;

        let mutations: [fn(&mut AuditRecord); 4] = [
            |r| r.outcome = AuditOutcome::Denied,
            |r| r.request_id = None,
            |r| r.source_ip = Some("10.0.0.6".to_owned()),
            |r| r.jit_approved = true,
        ];
        for (index, mutate) in mutations.iter().enumerate() {
            let mut tampered = record.clone();
            mutate(&mut tampered);
            // Rehashing without the signing key must not help either.
            assert!(verify_record(&tampered, &key).is_err(), "mutation {index}");
            tampered.record_hash_hex = compute_record_hash(&tampered)?;
            assert!(verify_record(&tampered, &key).is_err(), "mutation {index}");
        }
        Ok(())
    }

    #[test]
    fn verify_chain_detects_tail_truncation() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("audit.redb");
        let key_path = dir.path().join("audit-ed25519.key");
        {
            let sink = RedbAuditSink::open(&db_path, &key_path)?;
            assert!(sink.verify_chain()?.valid);
            for index in 0..5 {
                sink.record_event(draft("workload.start", &format!("vm/{index}")))?;
            }
            assert!(sink.verify_chain()?.valid);
        }

        for keep in [3, 0] {
            let sink = RedbAuditSink::open(&db_path, &key_path)?;
            truncate_records(&sink, keep)?;
            let report = sink.verify_chain()?;
            assert!(!report.valid);
            assert_eq!(report.total_records, keep);
            assert!(
                report
                    .failure_reason
                    .is_some_and(|reason| reason.contains("truncated"))
            );
        }
        Ok(())
    }

    #[test]
    fn verify_chain_detects_altered_head_metadata() -> Result<(), Box<dyn std::error::Error>> {
        let sink = RedbAuditSink::in_memory()?;
        sink.record_event(draft("workload.start", "vm/100"))?;
        for (key, value) in [
            (META_LAST_HASH, GENESIS_HASH.as_bytes()),
            (META_LAST_SEQ, b"bad".as_slice()),
        ] {
            let write_txn = sink.db.begin_write()?;
            write_txn.open_table(AUDIT_META_TABLE)?.insert(key, value)?;
            write_txn.commit()?;
            let report = sink.verify_chain()?;
            assert!(!report.valid);
            assert!(report.failure_reason.is_some());
        }
        Ok(())
    }

    #[test]
    fn missing_key_for_existing_database_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("audit.redb");
        let key_path = dir.path().join("audit-ed25519.key");
        RedbAuditSink::open(&db_path, &key_path)?.record_event(draft("a", "b"))?;

        std::fs::remove_file(&key_path)?;
        assert!(matches!(
            RedbAuditSink::open(&db_path, &key_path),
            Err(AuditError::Crypto(_))
        ));
        assert!(!key_path.exists());
        Ok(())
    }

    #[test]
    fn pinned_public_key_must_match() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("audit.redb");
        let key_path = dir.path().join("audit-ed25519.key");
        let other_key = "11".repeat(32);

        // A pinned key can never match a newly generated one, so nothing may be created.
        assert!(matches!(
            RedbAuditSink::open_with_pinned_pubkey(&db_path, &key_path, Some(&other_key)),
            Err(AuditError::Crypto(_))
        ));
        assert!(!key_path.exists() && !db_path.exists());

        let pubkey = RedbAuditSink::open(&db_path, &key_path)?.verifying_key_hex();
        drop(RedbAuditSink::open_with_pinned_pubkey(
            &db_path,
            &key_path,
            Some(&pubkey),
        )?);
        assert!(matches!(
            RedbAuditSink::open_with_pinned_pubkey(&db_path, &key_path, Some(&other_key)),
            Err(AuditError::Crypto(_))
        ));
        Ok(())
    }

    #[test]
    fn list_records_pages_newest_first() -> Result<(), Box<dyn std::error::Error>> {
        let sink = RedbAuditSink::in_memory()?;
        for index in 0..5 {
            sink.record_event(draft("workload.start", &format!("vm/{index}")))?;
        }
        let page = |limit, before| -> Result<Vec<u64>, AuditError> {
            let records = sink.list_records(limit, before)?;
            Ok(records.iter().map(|record| record.sequence).collect())
        };
        assert_eq!(page(None, None)?, [5, 4, 3, 2, 1]);
        assert_eq!(page(Some(2), None)?, [5, 4]);
        assert_eq!(page(Some(2), Some(4))?, [3, 2]);
        assert_eq!(page(Some(2), Some(2))?, [1]);
        assert!(page(Some(2), Some(1))?.is_empty());
        assert!(page(Some(0), None)?.is_empty());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn audit_files_are_private_on_unix() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        let data_dir = dir.path().join("data");
        let db_path = data_dir.join("audit.redb");
        let key_path = data_dir.join("audit-ed25519.key");
        let mode = |path: &Path| -> std::io::Result<u32> {
            Ok(std::fs::metadata(path)?.permissions().mode() & 0o777)
        };
        drop(RedbAuditSink::open(&db_path, &key_path)?);
        assert_eq!(mode(&data_dir)?, 0o700);
        assert_eq!(mode(&db_path)?, 0o600);
        assert_eq!(mode(&key_path)?, 0o600);

        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o640))?;
        assert!(matches!(
            RedbAuditSink::open(&db_path, &key_path),
            Err(AuditError::Crypto(_))
        ));
        Ok(())
    }
}
