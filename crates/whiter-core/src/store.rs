//! Pure-Rust embedded `redb` ACID implementation of the `StateStore` trait.

mod network;
mod records;
mod txn;

use std::path::Path;
use std::sync::{Arc, OnceLock};

use chrono::DateTime;
use rand::RngCore;
use rand::rngs::OsRng;
use redb::backends::InMemoryBackend;
use redb::{Database, ReadableTable, ReadableTableMetadata, TableDefinition};
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::alerts::validate_alert_rule;
use crate::auth::{
    JitApproval, JitApprovalStatus, UserAccount, UserRole, normalize_username,
    validate_password_hash, validate_totp_secret_base32,
};
use crate::container::WorkloadChange;
use crate::validate::{validate_node_name, validate_project_id, validate_workload};
use crate::vault::{EncryptedBlob, EncryptedSecretRecord, VaultCipher, length_prefixed_aad};
use crate::vm::ResourceUsage;
use crate::{
    AlertRule, ClusterNode, CoreError, CoreResult, ProjectQuota, SecretEntry, Workload,
    WorkloadStatus,
};

pub use network::NetworkStore;
pub use records::{Record, RecordStore, Records};
pub use txn::{Change, ChangeSet, Replicator, StateDump};
use txn::{Table, Writer, read_all, read_workload, read_workloads};

const WORKLOADS_TABLE: TableDefinition<u32, &[u8]> = TableDefinition::new("workloads");
const NODES_TABLE: Table = TableDefinition::new("nodes");
const PROJECT_QUOTAS_TABLE: Table = TableDefinition::new("project_quotas");
const VAULT_SECRETS_TABLE: Table = TableDefinition::new("vault_secrets");
const ALERT_RULES_TABLE: Table = TableDefinition::new("alert_rules");
const USERS_TABLE: Table = TableDefinition::new("users");
const JIT_APPROVALS_TABLE: Table = TableDefinition::new("jit_approvals");
/// Per-workload keys for disk and vTPM encryption, sealed with the vault passphrase.
const WORKLOAD_KEYS_TABLE: Table = TableDefinition::new("workload_keys");
/// Records of features without checks across records, by `kind/key`.
const RECORDS_TABLE: Table = TableDefinition::new("records");
/// Position of this host in the replicated log. The only state hosts do not share.
const RAFT_META_TABLE: Table = TableDefinition::new("raft_meta");
const SCHEMA_META_TABLE: TableDefinition<&str, u64> = TableDefinition::new("schema_meta");
const VAULT_META_TABLE: Table = TableDefinition::new("vault_meta");

const SCHEMA_VERSION_KEY: &str = "schema_version";
/// Version 2 added VM hardware to workloads and the workload key table, version 3 networking,
/// version 4 records and replication.
const SCHEMA_VERSION: u64 = 4;
/// Versions whose records this build reads unchanged.
const UPGRADABLE_SCHEMA_VERSIONS: [u64; 3] = [1, 2, 3];
const VAULT_SENTINEL_KEY: &str = "sentinel";
const VAULT_SENTINEL_AAD: &[u8] = b"whiter-vault-sentinel-v1";
const VAULT_SENTINEL_PLAINTEXT: &[u8] = b"whiter-vault-passphrase-ok";
const USER_TOTP_AAD_DOMAIN: &[u8] = b"whiter-user-totp-v1";
const WORKLOAD_KEY_AAD_DOMAIN: &[u8] = b"whiter-workload-key-v1";

/// Encryption keys of workloads, used by hypervisor backends for disks and vTPM state.
///
/// A key is deleted together with its workload, which makes whatever it encrypted unreadable.
pub trait WorkloadKeys: Send + Sync {
    /// Generates and stores the key of a new workload: 32 random bytes in hex. Fails if the
    /// workload already has one, because replacing it would lose data.
    fn create_workload_key(&self, workload_id: Uuid) -> CoreResult<Zeroizing<String>>;
    fn workload_key(&self, workload_id: Uuid) -> CoreResult<Zeroizing<String>>;
}

/// Storage abstraction backed by embedded pure-Rust `redb`. In a cluster, every change is agreed
/// on by the majority of the hosts before it takes effect, while reads come from the local copy.
///
/// Workloads, users, and JIT approvals only expose operations that check and write within one
/// transaction, so callers cannot overwrite a record based on a stale read.
pub trait StateStore: WorkloadKeys + NetworkStore + RecordStore {
    // Workloads
    fn get_workload(&self, vmid: u32) -> CoreResult<Option<Workload>>;
    /// Stores a new workload with `revision` 1 after conflict and project quota checks.
    fn create_workload_checked(&self, workload: &Workload) -> CoreResult<Workload>;
    /// Whether [`StateStore::create_workload_checked`] would succeed at the moment.
    fn check_new_workload(&self, workload: &Workload) -> CoreResult<()>;
    /// Changes the status only if `expected_id` and `expected_revision` still match and the state
    /// machine allows it. Returns the stored workload with its incremented revision.
    fn update_workload_status(
        &self,
        vmid: u32,
        expected_id: Uuid,
        expected_revision: u64,
        new_status: WorkloadStatus,
    ) -> CoreResult<Workload>;
    /// Changes the definition under the same conditions, checking the quota for what it adds.
    fn update_workload(
        &self,
        vmid: u32,
        expected_id: Uuid,
        expected_revision: u64,
        change: WorkloadChange,
    ) -> CoreResult<Workload>;
    /// Deletes the workload and its key only if it still has the expected id and project.
    fn delete_workload_if(
        &self,
        vmid: u32,
        expected_id: Uuid,
        expected_project_id: &str,
    ) -> CoreResult<Workload>;
    fn list_workloads(&self) -> CoreResult<Vec<Workload>>;

    /// Stores the key a workload already had somewhere else. Fails if a workload with this id has
    /// a different key here.
    fn restore_workload_key(&self, workload_id: Uuid, key: &str) -> CoreResult<()>;
    /// Forgets the key of something that never became a workload.
    fn delete_workload_key(&self, workload_id: Uuid) -> CoreResult<()>;

    // Cluster nodes
    fn get_node(&self, name: &str) -> CoreResult<Option<ClusterNode>>;
    fn put_node(&self, node: &ClusterNode) -> CoreResult<()>;
    /// Fails while the node still has workloads. `None` if there is no such node.
    fn delete_node(&self, name: &str) -> CoreResult<Option<ClusterNode>>;
    fn list_nodes(&self) -> CoreResult<Vec<ClusterNode>>;

    // Project quotas
    fn get_project_quota(&self, project_id: &str) -> CoreResult<Option<ProjectQuota>>;
    fn put_project_quota(&self, quota: &ProjectQuota) -> CoreResult<()>;
    fn list_project_quotas(&self) -> CoreResult<Vec<ProjectQuota>>;

    // Encrypted Secrets Vault
    fn put_secret(&self, entry: &SecretEntry, plaintext: &[u8]) -> CoreResult<()>;
    fn list_secrets(&self, project_id: Option<&str>) -> CoreResult<Vec<SecretEntry>>;
    fn get_secret_plaintext(
        &self,
        id: Uuid,
    ) -> CoreResult<Option<(SecretEntry, Zeroizing<Vec<u8>>)>>;
    fn delete_secret(&self, id: Uuid) -> CoreResult<Option<SecretEntry>>;

    // Alert rules
    fn put_alert_rule(&self, rule: &AlertRule) -> CoreResult<()>;
    fn list_alert_rules(&self, project_id: Option<&str>) -> CoreResult<Vec<AlertRule>>;
    fn delete_alert_rule(&self, id: Uuid) -> CoreResult<Option<AlertRule>>;

    // Users & RBAC identities (usernames are case-insensitive and stored lowercase)
    fn get_user(&self, username: &str) -> CoreResult<Option<UserAccount>>;
    /// Stores a new user. TOTP must be enrolled afterwards through `set_user_totp`.
    fn create_user_checked(&self, user: &UserAccount) -> CoreResult<()>;
    /// Replaces the Argon2id password hash and invalidates issued tokens.
    fn update_user_password(
        &self,
        username: &str,
        new_hash: String,
        clear_must_change: bool,
    ) -> CoreResult<UserAccount>;
    /// Enables or disables the account and invalidates issued tokens.
    fn set_user_disabled(&self, username: &str, disabled: bool) -> CoreResult<UserAccount>;
    /// Changes what somebody may do, and invalidates issued tokens.
    fn set_user_access(
        &self,
        username: &str,
        role: UserRole,
        allowed_projects: Vec<String>,
        disabled: bool,
    ) -> CoreResult<UserAccount>;
    /// For people who cannot sign in any more: sets a password that has to be changed, and removes
    /// the second factor if asked to. Issued tokens stop working.
    fn reset_user(
        &self,
        username: &str,
        new_hash: String,
        forget_totp: bool,
    ) -> CoreResult<UserAccount>;
    /// Encrypts and stores a TOTP secret, resets replay tracking, and invalidates issued tokens.
    fn set_user_totp(&self, username: &str, secret_base32: &str) -> CoreResult<UserAccount>;
    fn decrypt_user_totp(&self, user: &UserAccount) -> CoreResult<Option<Zeroizing<String>>>;
    /// Marks a TOTP time step as used; fails if it, or a later one, was already used.
    fn record_totp_used_counter(&self, username: &str, counter: u64) -> CoreResult<()>;
    fn list_users(&self) -> CoreResult<Vec<UserAccount>>;

    // JIT approvals
    fn get_jit_approval(&self, id: Uuid) -> CoreResult<Option<JitApproval>>;
    /// Stores a new `Pending` ticket.
    fn create_jit_approval(&self, approval: &JitApproval) -> CoreResult<()>;
    /// Moves a ticket from `expected_from` to `to`. `Consumed` is only reachable through
    /// `consume_jit_approval`; `Expired` requires the ticket to be past its expiry, and every
    /// other target requires it not to be.
    fn transition_jit_approval(
        &self,
        id: Uuid,
        expected_from: JitApprovalStatus,
        to: JitApprovalStatus,
        actor: &str,
        allow_self_approve: bool,
        now_rfc3339: &str,
    ) -> CoreResult<JitApproval>;
    /// Uses up an approved ticket exactly once for the operation it was issued for.
    fn consume_jit_approval(
        &self,
        id: Uuid,
        caller: &str,
        project_id: &str,
        action: &str,
        target: &str,
        now_rfc3339: &str,
    ) -> CoreResult<JitApproval>;
    fn list_jit_approvals(&self) -> CoreResult<Vec<JitApproval>>;
}

/// Embedded pure-Rust ACID `redb` state store with Argon2id + AES-256-GCM vault encryption.
pub struct RedbStateStore {
    db: Database,
    vault: VaultCipher,
    replicator: OnceLock<Arc<dyn Replicator>>,
}

impl RedbStateStore {
    fn with_database(db: Database, vault: VaultCipher) -> CoreResult<Self> {
        let store = Self {
            db,
            vault,
            replicator: OnceLock::new(),
        };
        store.init_tables()?;
        Ok(store)
    }

    /// Opens or creates a persistent `redb` database file and pre-creates all tables.
    ///
    /// Fails with `CoreError::Crypto` if `vault` does not hold the passphrase the database was
    /// created with, and with `CoreError::Storage` if its schema version is not supported.
    pub fn open(path: impl AsRef<Path>, vault: VaultCipher) -> CoreResult<Self> {
        let db_path = path.as_ref();
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|err| {
                CoreError::Storage(format!(
                    "failed to create state directory {}: {err}",
                    parent.display()
                ))
            })?;
            restrict_permissions(parent, 0o700)?;
        }
        let db = Database::create(db_path).map_err(|err| {
            CoreError::Storage(format!(
                "failed to open redb database {}: {err}",
                db_path.display()
            ))
        })?;
        restrict_permissions(db_path, 0o600)?;
        Self::with_database(db, vault)
    }

    /// Creates an ephemeral in-memory `redb` store (intended for tests and dry runs).
    pub fn in_memory(vault: VaultCipher) -> CoreResult<Self> {
        let db = Database::builder()
            .create_with_backend(InMemoryBackend::new())
            .map_err(|err| CoreError::Storage(format!("failed to create in-memory redb: {err}")))?;
        Self::with_database(db, vault)
    }

    /// Verifies schema version and vault passphrase, initializing both on a new database.
    /// Everything happens in one transaction, so a rejected open leaves the database unchanged.
    fn init_tables(&self) -> CoreResult<()> {
        let write_txn = self.begin_write()?;
        {
            let mut schema = write_txn
                .open_table(SCHEMA_META_TABLE)
                .map_err(storage_err("open schema_meta table"))?;
            let stored_version = schema
                .get(SCHEMA_VERSION_KEY)
                .map_err(storage_err("read schema version"))?
                .map(|guard| guard.value());
            // Check before touching other tables: their layout is unknown in other versions.
            if let Some(version) = stored_version
                && version != SCHEMA_VERSION
                && !UPGRADABLE_SCHEMA_VERSIONS.contains(&version)
            {
                return Err(CoreError::Storage(format!(
                    "unsupported state schema version {version}, this build supports {SCHEMA_VERSION}"
                )));
            }

            let workloads = write_txn
                .open_table(WORKLOADS_TABLE)
                .map_err(storage_err("open workloads table"))?;
            let mut has_data = !workloads
                .is_empty()
                .map_err(storage_err("inspect workloads table"))?;
            for definition in [
                NODES_TABLE,
                PROJECT_QUOTAS_TABLE,
                VAULT_SECRETS_TABLE,
                ALERT_RULES_TABLE,
                USERS_TABLE,
                JIT_APPROVALS_TABLE,
                WORKLOAD_KEYS_TABLE,
                RECORDS_TABLE,
                RAFT_META_TABLE,
            ]
            .into_iter()
            .chain(network::TABLES)
            {
                let table = write_txn
                    .open_table(definition)
                    .map_err(storage_err("open state table"))?;
                has_data |= !table
                    .is_empty()
                    .map_err(storage_err("inspect state table"))?;
            }
            let mut vault_meta = write_txn
                .open_table(VAULT_META_TABLE)
                .map_err(storage_err("open vault_meta table"))?;
            let sentinel: Option<EncryptedBlob> =
                read_json(&vault_meta, VAULT_SENTINEL_KEY, "vault sentinel")?;

            match (stored_version, sentinel) {
                (Some(_), Some(blob)) => {
                    self.verify_sentinel(&blob)?;
                    schema
                        .insert(SCHEMA_VERSION_KEY, SCHEMA_VERSION)
                        .map_err(storage_err("upgrade schema version"))?;
                }
                // Recreating the sentinel here would accept any passphrase.
                (Some(_), None) => {
                    return Err(CoreError::Crypto(
                        "vault sentinel is missing from an initialized state database".to_owned(),
                    ));
                }
                // Older records would lose fields such as the TOTP secret when read as version 1.
                (None, sentinel) if has_data || sentinel.is_some() => {
                    return Err(CoreError::Storage(
                        "state database contains data without a schema version and cannot be \
                         opened by this build"
                            .to_owned(),
                    ));
                }
                (None, _) => {
                    let blob = self
                        .vault
                        .encrypt_blob(VAULT_SENTINEL_AAD, VAULT_SENTINEL_PLAINTEXT)?;
                    let payload = serialize_json(&blob, "vault sentinel")?;
                    vault_meta
                        .insert(VAULT_SENTINEL_KEY, payload.as_slice())
                        .map_err(storage_err("insert vault sentinel"))?;
                    schema
                        .insert(SCHEMA_VERSION_KEY, SCHEMA_VERSION)
                        .map_err(storage_err("insert schema version"))?;
                }
            }
        }
        write_txn
            .commit()
            .map_err(storage_err("commit table initialization"))?;
        Ok(())
    }

    fn verify_sentinel(&self, blob: &EncryptedBlob) -> CoreResult<()> {
        let plaintext = self
            .vault
            .decrypt_blob(VAULT_SENTINEL_AAD, blob)
            .map_err(|_| {
                CoreError::Crypto("vault passphrase does not match this state database".to_owned())
            })?;
        if plaintext.as_slice() != VAULT_SENTINEL_PLAINTEXT {
            return Err(CoreError::Crypto(
                "vault sentinel has unexpected content".to_owned(),
            ));
        }
        Ok(())
    }

    /// Reads, modifies, and writes one user inside a single write transaction.
    fn modify_user(
        &self,
        username: &str,
        modify: impl Fn(&mut UserAccount) -> CoreResult<()>,
    ) -> CoreResult<UserAccount> {
        let key = normalize_username(username)?;
        self.write(|txn| {
            let mut user: UserAccount = txn
                .get(USERS_TABLE, &key)?
                .ok_or_else(|| CoreError::NotFound(format!("user '{key}' not found")))?;
            modify(&mut user)?;
            txn.put(USERS_TABLE, &key, &user)?;
            Ok(user)
        })
    }

    /// Reads, modifies, and writes one JIT ticket inside a single write transaction.
    fn modify_jit_approval(
        &self,
        id: Uuid,
        modify: impl Fn(&mut JitApproval) -> CoreResult<()>,
    ) -> CoreResult<JitApproval> {
        let key = id.to_string();
        self.write(|txn| {
            let mut approval: JitApproval = txn
                .get(JIT_APPROVALS_TABLE, &key)?
                .ok_or_else(|| CoreError::NotFound(format!("JIT approval {id} not found")))?;
            modify(&mut approval)?;
            txn.put(JIT_APPROVALS_TABLE, &key, &approval)?;
            Ok(approval)
        })
    }

    fn begin_write(&self) -> CoreResult<redb::WriteTransaction> {
        self.db
            .begin_write()
            .map_err(storage_err("begin write transaction"))
    }

    fn begin_read(&self) -> CoreResult<redb::ReadTransaction> {
        self.db
            .begin_read()
            .map_err(storage_err("begin read transaction"))
    }

    fn read<T: DeserializeOwned>(&self, table: Table, key: &str) -> CoreResult<Option<T>> {
        let txn = self.begin_read()?;
        let table = txn.open_table(table).map_err(storage_err("open table"))?;
        read_json(&table, key, "record")
    }

    fn read_table<T: DeserializeOwned>(&self, table: Table) -> CoreResult<Vec<T>> {
        let txn = self.begin_read()?;
        read_all(&txn.open_table(table).map_err(storage_err("open table"))?)
    }
}

impl StateStore for RedbStateStore {
    fn get_workload(&self, vmid: u32) -> CoreResult<Option<Workload>> {
        let txn = self.begin_read()?;
        let table = txn
            .open_table(WORKLOADS_TABLE)
            .map_err(storage_err("open workloads table"))?;
        read_workload(&table, vmid)
    }

    fn create_workload_checked(&self, workload: &Workload) -> CoreResult<Workload> {
        validate_workload(workload)?;
        let mut stored = workload.clone();
        stored.revision = 1;
        self.write(|txn| {
            check_new(txn, workload)?;
            txn.put_workload(&stored)
        })?;
        Ok(stored)
    }

    fn check_new_workload(&self, workload: &Workload) -> CoreResult<()> {
        validate_workload(workload)?;
        self.write(|txn| check_new(txn, workload))
    }

    fn restore_workload_key(&self, workload_id: Uuid, key: &str) -> CoreResult<()> {
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CoreError::Validation(
                "the key of a workload needs 64 hex digits".to_owned(),
            ));
        }
        let blob = self
            .vault
            .encrypt_blob(&workload_key_aad(workload_id)?, key.as_bytes())?;
        self.write(|txn| {
            let id = workload_id.to_string();
            let stored: Option<EncryptedBlob> = txn.get(WORKLOAD_KEYS_TABLE, &id)?;
            let Some(stored) = stored else {
                return txn.put(WORKLOAD_KEYS_TABLE, &id, &blob);
            };
            let stored = self
                .vault
                .decrypt_blob(&workload_key_aad(workload_id)?, &stored)?;
            if *stored == *key.as_bytes() {
                return Ok(());
            }
            let mut workloads = txn.workloads()?.into_iter();
            if workloads.any(|workload| workload.id == workload_id) {
                return Err(CoreError::Conflict(format!(
                    "workload {workload_id} already has another encryption key"
                )));
            }
            txn.put(WORKLOAD_KEYS_TABLE, &id, &blob)
        })
    }

    fn delete_workload_key(&self, workload_id: Uuid) -> CoreResult<()> {
        self.write(|txn| {
            let mut workloads = txn.workloads()?.into_iter();
            if workloads.any(|workload| workload.id == workload_id) {
                return Err(CoreError::Conflict(format!(
                    "workload {workload_id} still needs its encryption key"
                )));
            }
            txn.remove::<EncryptedBlob>(WORKLOAD_KEYS_TABLE, &workload_id.to_string())
                .map(|_| ())
        })
    }

    fn update_workload_status(
        &self,
        vmid: u32,
        expected_id: Uuid,
        expected_revision: u64,
        new_status: WorkloadStatus,
    ) -> CoreResult<Workload> {
        self.write(|txn| {
            let mut workload = read_workload_revision(txn, vmid, expected_id, expected_revision)?;
            if !workload.status.can_transition_to(new_status) {
                return Err(CoreError::Conflict(format!(
                    "workload {vmid} cannot go from {:?} to {new_status:?}",
                    workload.status
                )));
            }
            workload.status = new_status;
            increment_revision(&mut workload)?;
            txn.put_workload(&workload)?;
            Ok(workload)
        })
    }

    fn update_workload(
        &self,
        vmid: u32,
        expected_id: Uuid,
        expected_revision: u64,
        change: WorkloadChange,
    ) -> CoreResult<Workload> {
        self.write(|txn| {
            let previous = read_workload_revision(txn, vmid, expected_id, expected_revision)?;
            let mut workload = previous.clone();
            workload.ensure_accepts(&change)?;
            workload.apply(change.clone());
            validate_workload(&workload)?;
            enforce_quota(txn, &workload, Some(&previous))?;
            increment_revision(&mut workload)?;
            txn.put_workload(&workload)?;
            Ok(workload)
        })
    }

    fn delete_workload_if(
        &self,
        vmid: u32,
        expected_id: Uuid,
        expected_project_id: &str,
    ) -> CoreResult<Workload> {
        self.write(|txn| {
            let workload = read_expected_workload(txn, vmid, expected_id)?;
            if workload.project_id != expected_project_id {
                return Err(CoreError::Conflict(format!(
                    "workload {vmid} belongs to a different project"
                )));
            }
            txn.remove_workload(vmid)?;
            txn.remove::<EncryptedBlob>(WORKLOAD_KEYS_TABLE, &expected_id.to_string())?;
            network::forget_routes(txn, &workload)?;
            Ok(workload)
        })
    }

    fn list_workloads(&self) -> CoreResult<Vec<Workload>> {
        let txn = self.begin_read()?;
        let table = txn
            .open_table(WORKLOADS_TABLE)
            .map_err(storage_err("open workloads table"))?;
        read_workloads(&table)
    }

    fn get_node(&self, name: &str) -> CoreResult<Option<ClusterNode>> {
        self.read(NODES_TABLE, name)
    }

    fn put_node(&self, node: &ClusterNode) -> CoreResult<()> {
        validate_node_name(&node.name)?;
        self.write(|txn| txn.put(NODES_TABLE, &node.name, node))
    }

    fn delete_node(&self, name: &str) -> CoreResult<Option<ClusterNode>> {
        self.write(|txn| {
            let hosted = |workload: &&Workload| workload.node == name;
            let count = txn.workloads()?.iter().filter(hosted).count();
            if count > 0 {
                return Err(CoreError::Conflict(format!(
                    "node {name} still has {count} workloads"
                )));
            }
            txn.remove(NODES_TABLE, name)
        })
    }

    fn list_nodes(&self) -> CoreResult<Vec<ClusterNode>> {
        self.read_table(NODES_TABLE)
    }

    fn get_project_quota(&self, project_id: &str) -> CoreResult<Option<ProjectQuota>> {
        self.read(PROJECT_QUOTAS_TABLE, project_id)
    }

    fn put_project_quota(&self, quota: &ProjectQuota) -> CoreResult<()> {
        validate_project_id(&quota.project_id)?;
        if quota.max_vcpus == 0 || quota.max_memory_mib == 0 {
            return Err(CoreError::Validation(
                "project quota max_vcpus and max_memory_mib must be greater than zero".to_owned(),
            ));
        }
        self.write(|txn| txn.put(PROJECT_QUOTAS_TABLE, &quota.project_id, quota))
    }

    fn list_project_quotas(&self) -> CoreResult<Vec<ProjectQuota>> {
        self.read_table(PROJECT_QUOTAS_TABLE)
    }

    fn put_secret(&self, entry: &SecretEntry, plaintext: &[u8]) -> CoreResult<()> {
        let encrypted = self.vault.encrypt(entry.clone(), plaintext)?;
        self.write(|txn| txn.put(VAULT_SECRETS_TABLE, &entry.id.to_string(), &encrypted))
    }

    fn list_secrets(&self, project_id: Option<&str>) -> CoreResult<Vec<SecretEntry>> {
        let records: Vec<EncryptedSecretRecord> = self.read_table(VAULT_SECRETS_TABLE)?;
        let entries = records.into_iter().map(|record| record.entry);
        Ok(entries
            .filter(|entry| project_id.is_none_or(|pid| entry.project_id == pid))
            .collect())
    }

    fn get_secret_plaintext(
        &self,
        id: Uuid,
    ) -> CoreResult<Option<(SecretEntry, Zeroizing<Vec<u8>>)>> {
        let record: Option<EncryptedSecretRecord> =
            self.read(VAULT_SECRETS_TABLE, &id.to_string())?;
        let Some(record) = record else {
            return Ok(None);
        };
        let plaintext = self.vault.decrypt(&record)?;
        Ok(Some((record.entry, plaintext)))
    }

    fn delete_secret(&self, id: Uuid) -> CoreResult<Option<SecretEntry>> {
        let removed: Option<EncryptedSecretRecord> =
            self.write(|txn| txn.remove(VAULT_SECRETS_TABLE, &id.to_string()))?;
        Ok(removed.map(|record| record.entry))
    }

    fn put_alert_rule(&self, rule: &AlertRule) -> CoreResult<()> {
        validate_alert_rule(rule)?;
        self.write(|txn| txn.put(ALERT_RULES_TABLE, &rule.id.to_string(), rule))
    }

    fn list_alert_rules(&self, project_id: Option<&str>) -> CoreResult<Vec<AlertRule>> {
        let mut rules: Vec<AlertRule> = self.read_table(ALERT_RULES_TABLE)?;
        rules.retain(|rule| project_id.is_none_or(|pid| rule.project_id == pid));
        Ok(rules)
    }

    fn delete_alert_rule(&self, id: Uuid) -> CoreResult<Option<AlertRule>> {
        self.write(|txn| txn.remove(ALERT_RULES_TABLE, &id.to_string()))
    }

    fn get_user(&self, username: &str) -> CoreResult<Option<UserAccount>> {
        // A name that could never be stored simply does not exist.
        let Ok(key) = normalize_username(username) else {
            return Ok(None);
        };
        self.read(USERS_TABLE, &key)
    }

    fn create_user_checked(&self, user: &UserAccount) -> CoreResult<()> {
        let mut stored = user.clone();
        stored.username = normalize_username(&user.username)?;
        validate_password_hash(&stored.password_hash)?;
        if stored.totp_secret_encrypted.is_some() {
            return Err(CoreError::Validation(
                "TOTP must be enrolled after the user has been created".to_owned(),
            ));
        }
        self.write(|txn| {
            txn.create(USERS_TABLE, &stored.username, &stored, || {
                format!("user '{}'", stored.username)
            })
        })
    }

    fn update_user_password(
        &self,
        username: &str,
        new_hash: String,
        clear_must_change: bool,
    ) -> CoreResult<UserAccount> {
        validate_password_hash(&new_hash)?;
        self.modify_user(username, |user| {
            user.password_hash.clone_from(&new_hash);
            if clear_must_change {
                user.must_change_password = false;
            }
            invalidate_tokens(user)
        })
    }

    fn set_user_disabled(&self, username: &str, disabled: bool) -> CoreResult<UserAccount> {
        self.modify_user(username, |user| {
            user.disabled = disabled;
            invalidate_tokens(user)
        })
    }

    fn set_user_access(
        &self,
        username: &str,
        role: UserRole,
        allowed_projects: Vec<String>,
        disabled: bool,
    ) -> CoreResult<UserAccount> {
        self.modify_user(username, |user| {
            user.role = role;
            user.allowed_projects.clone_from(&allowed_projects);
            user.disabled = disabled;
            invalidate_tokens(user)
        })
    }

    fn reset_user(
        &self,
        username: &str,
        new_hash: String,
        forget_totp: bool,
    ) -> CoreResult<UserAccount> {
        validate_password_hash(&new_hash)?;
        self.modify_user(username, |user| {
            user.password_hash.clone_from(&new_hash);
            user.must_change_password = true;
            if forget_totp {
                user.totp_secret_encrypted = None;
                user.last_totp_counter = None;
            }
            invalidate_tokens(user)
        })
    }

    fn set_user_totp(&self, username: &str, secret_base32: &str) -> CoreResult<UserAccount> {
        validate_totp_secret_base32(secret_base32)?;
        self.modify_user(username, |user| {
            let aad = user_totp_aad(user)?;
            user.totp_secret_encrypted =
                Some(self.vault.encrypt_blob(&aad, secret_base32.as_bytes())?);
            user.last_totp_counter = None;
            invalidate_tokens(user)
        })
    }

    fn decrypt_user_totp(&self, user: &UserAccount) -> CoreResult<Option<Zeroizing<String>>> {
        let Some(blob) = &user.totp_secret_encrypted else {
            return Ok(None);
        };
        let plaintext = self.vault.decrypt_blob(&user_totp_aad(user)?, blob)?;
        let secret = std::str::from_utf8(&plaintext)
            .map_err(|_| CoreError::Crypto("stored TOTP secret is not valid UTF-8".to_owned()))?;
        Ok(Some(Zeroizing::new(secret.to_owned())))
    }

    fn record_totp_used_counter(&self, username: &str, counter: u64) -> CoreResult<()> {
        self.modify_user(username, |user| {
            if user.last_totp_counter.is_some_and(|last| last >= counter) {
                return Err(CoreError::Unauthorized("TOTP code already used".to_owned()));
            }
            user.last_totp_counter = Some(counter);
            Ok(())
        })
        .map(|_| ())
    }

    fn list_users(&self) -> CoreResult<Vec<UserAccount>> {
        self.read_table(USERS_TABLE)
    }

    fn get_jit_approval(&self, id: Uuid) -> CoreResult<Option<JitApproval>> {
        self.read(JIT_APPROVALS_TABLE, &id.to_string())
    }

    fn create_jit_approval(&self, approval: &JitApproval) -> CoreResult<()> {
        if approval.status != JitApprovalStatus::Pending || approval.approved_by.is_some() {
            return Err(CoreError::Validation(
                "new JIT approvals must be pending and unapproved".to_owned(),
            ));
        }
        // Tickets for hosts belong to no project.
        if approval.project_id != "*" {
            validate_project_id(&approval.project_id)?;
        }
        for (value, label) in [
            (&approval.requested_by, "requested_by"),
            (&approval.action, "action"),
            (&approval.target, "target"),
        ] {
            if value.trim().is_empty() {
                return Err(CoreError::Validation(format!(
                    "JIT approval {label} must not be empty"
                )));
            }
        }
        if is_expired(&approval.expires_utc, &approval.created_utc)? {
            return Err(CoreError::Validation(
                "JIT approval must expire after it is created".to_owned(),
            ));
        }
        self.write(|txn| {
            let label = || format!("JIT approval {}", approval.id);
            txn.create(
                JIT_APPROVALS_TABLE,
                &approval.id.to_string(),
                approval,
                label,
            )
        })
    }

    fn transition_jit_approval(
        &self,
        id: Uuid,
        expected_from: JitApprovalStatus,
        to: JitApprovalStatus,
        actor: &str,
        allow_self_approve: bool,
        now_rfc3339: &str,
    ) -> CoreResult<JitApproval> {
        use JitApprovalStatus::{Approved, Denied, Expired, Pending};

        let actor = normalize_username(actor)?;
        if !matches!(
            (expected_from, to),
            (Pending, Approved | Denied | Expired) | (Approved, Denied | Expired)
        ) {
            return Err(CoreError::Validation(format!(
                "JIT approvals cannot go from {expected_from:?} to {to:?}"
            )));
        }
        self.modify_jit_approval(id, |approval| {
            if approval.status != expected_from {
                return Err(CoreError::Conflict(format!(
                    "JIT approval {id} is {:?}, expected {expected_from:?}",
                    approval.status
                )));
            }
            let expired = is_expired(&approval.expires_utc, now_rfc3339)?;
            if expired != (to == Expired) {
                let reason = if expired {
                    "has expired"
                } else {
                    "has not expired yet"
                };
                return Err(CoreError::Conflict(format!("JIT approval {id} {reason}")));
            }
            if to == Approved {
                if !allow_self_approve && is_same_user(&approval.requested_by, &actor) {
                    return Err(CoreError::Forbidden(
                        "JIT approvals cannot be approved by their requester".to_owned(),
                    ));
                }
                approval.approved_by = Some(actor.clone());
            }
            approval.status = to;
            Ok(())
        })
    }

    fn consume_jit_approval(
        &self,
        id: Uuid,
        caller: &str,
        project_id: &str,
        action: &str,
        target: &str,
        now_rfc3339: &str,
    ) -> CoreResult<JitApproval> {
        self.modify_jit_approval(id, |approval| {
            if !is_same_user(&approval.requested_by, caller) {
                return Err(CoreError::Forbidden(
                    "JIT approval was requested by a different user".to_owned(),
                ));
            }
            if approval.project_id != project_id
                || approval.action != action
                || approval.target != target
            {
                return Err(CoreError::JitApprovalRequired(
                    "JIT approval does not match requested project, action, or target".to_owned(),
                ));
            }
            if approval.status != JitApprovalStatus::Approved {
                return Err(CoreError::JitApprovalRequired(format!(
                    "JIT approval {id} is not in approved state"
                )));
            }
            if is_expired(&approval.expires_utc, now_rfc3339)? {
                return Err(CoreError::JitApprovalRequired(format!(
                    "JIT approval {id} has expired"
                )));
            }
            approval.status = JitApprovalStatus::Consumed;
            Ok(())
        })
    }

    fn list_jit_approvals(&self) -> CoreResult<Vec<JitApproval>> {
        self.read_table(JIT_APPROVALS_TABLE)
    }
}

impl WorkloadKeys for RedbStateStore {
    fn create_workload_key(&self, workload_id: Uuid) -> CoreResult<Zeroizing<String>> {
        let mut bytes = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(bytes.as_mut());
        let mut key = Zeroizing::new(String::with_capacity(bytes.len() * 2));
        for byte in bytes.iter() {
            for nibble in [byte >> 4, byte & 0xf] {
                key.push(char::from_digit(u32::from(nibble), 16).unwrap_or('0'));
            }
        }
        let blob = self
            .vault
            .encrypt_blob(&workload_key_aad(workload_id)?, key.as_bytes())?;
        self.write(|txn| {
            let label = || format!("the encryption key of workload {workload_id}");
            txn.create(WORKLOAD_KEYS_TABLE, &workload_id.to_string(), &blob, label)
        })?;
        Ok(key)
    }

    fn workload_key(&self, workload_id: Uuid) -> CoreResult<Zeroizing<String>> {
        let blob: EncryptedBlob = self
            .read(WORKLOAD_KEYS_TABLE, &workload_id.to_string())?
            .ok_or_else(|| {
                CoreError::NotFound(format!("workload {workload_id} has no encryption key"))
            })?;
        let plaintext = self
            .vault
            .decrypt_blob(&workload_key_aad(workload_id)?, &blob)?;
        let key = std::str::from_utf8(&plaintext)
            .map_err(|_| CoreError::Crypto("stored workload key is not valid UTF-8".to_owned()))?;
        Ok(Zeroizing::new(key.to_owned()))
    }
}

fn workload_key_aad(workload_id: Uuid) -> CoreResult<Vec<u8>> {
    length_prefixed_aad(&[WORKLOAD_KEY_AAD_DOMAIN, workload_id.to_string().as_bytes()])
}

fn check_new(txn: &Writer, workload: &Workload) -> CoreResult<()> {
    for existing in txn.workloads()? {
        if existing.vmid == workload.vmid {
            return Err(CoreError::Conflict(format!(
                "workload vmid {} already exists",
                workload.vmid
            )));
        }
        if existing.id == workload.id {
            return Err(CoreError::Conflict(format!(
                "workload id {} already exists",
                workload.id
            )));
        }
    }
    enforce_quota(txn, workload, None)
}

type Amount = fn(&ResourceUsage) -> u64;

/// Checks what `candidate` adds compared to `previous`, its stored version. Resources that do not
/// grow are not checked, so a project over a lowered quota can still shrink.
fn enforce_quota(
    txn: &Writer,
    candidate: &Workload,
    previous: Option<&Workload>,
) -> CoreResult<()> {
    let project_id = &candidate.project_id;
    let quota: ProjectQuota = txn
        .get(PROJECT_QUOTAS_TABLE, project_id)?
        .ok_or_else(|| CoreError::NotFound(format!("project quota '{project_id}' not found")))?;
    let exceeded = |resource: String| CoreError::QuotaExceeded {
        project_id: project_id.clone(),
        resource,
    };

    let mut others = txn.workloads()?;
    others.retain(|other| other.project_id == *project_id && other.id != candidate.id);
    let wanted = candidate.resource_usage();
    let before = previous.map(Workload::resource_usage);
    let used = |amount: Amount| {
        others.iter().fold(0u64, |sum, other| {
            sum.saturating_add(amount(&other.resource_usage()))
        })
    };
    let checks: [(&str, Amount, u64); 3] = [
        ("vcpus", |r| u64::from(r.vcpus), u64::from(quota.max_vcpus)),
        ("memory_mib", |r| r.memory_mib, quota.max_memory_mib),
        ("storage_gib", |r| r.storage_gib, quota.max_storage_gib),
    ];
    for (name, amount, limit) in checks {
        if before.is_some_and(|before| amount(&wanted) <= amount(&before)) {
            continue;
        }
        let total = used(amount).saturating_add(amount(&wanted));
        if amount(&wanted) > 0 && total > limit {
            return Err(exceeded(format!("{name} ({total} > {limit})")));
        }
    }

    // It may use networks that have been taken away since, which must not get in the way here.
    let known = previous.and_then(|workload| network::check_networks(txn, workload).ok());
    let known = known.unwrap_or_default();
    match network::check_networks(txn, candidate)?
        .into_iter()
        .find(|vlan| !known.contains(vlan) && !quota.allowed_vlans.contains(vlan))
    {
        Some(vlan) => Err(exceeded(format!("vlan {vlan} is not allowed"))),
        None => Ok(()),
    }
}

fn increment_revision(workload: &mut Workload) -> CoreResult<()> {
    workload.revision = workload.revision.checked_add(1).ok_or_else(|| {
        CoreError::Storage(format!(
            "workload {} revision counter is exhausted",
            workload.vmid
        ))
    })?;
    Ok(())
}

fn read_workload_revision(
    txn: &Writer,
    vmid: u32,
    expected_id: Uuid,
    expected_revision: u64,
) -> CoreResult<Workload> {
    let workload = read_expected_workload(txn, vmid, expected_id)?;
    if workload.revision != expected_revision {
        return Err(CoreError::Conflict(format!(
            "workload {vmid} is at revision {}, expected {expected_revision}",
            workload.revision
        )));
    }
    Ok(workload)
}

fn read_expected_workload(txn: &Writer, vmid: u32, expected_id: Uuid) -> CoreResult<Workload> {
    let workload = txn
        .workload(vmid)?
        .ok_or_else(|| CoreError::NotFound(format!("workload {vmid} not found")))?;
    if workload.id != expected_id {
        return Err(CoreError::Conflict(format!(
            "vmid {vmid} belongs to a different workload"
        )));
    }
    Ok(workload)
}

fn read_json<T: DeserializeOwned>(
    table: &impl ReadableTable<&'static str, &'static [u8]>,
    key: &str,
    label: &'static str,
) -> CoreResult<Option<T>> {
    match table.get(key).map_err(storage_err(label))? {
        Some(bytes) => deserialize_json(bytes.value(), label).map(Some),
        None => Ok(None),
    }
}

fn invalidate_tokens(user: &mut UserAccount) -> CoreResult<()> {
    user.token_version = user.token_version.checked_add(1).ok_or_else(|| {
        CoreError::Storage(format!(
            "user '{}' token version is exhausted",
            user.username
        ))
    })?;
    Ok(())
}

fn user_totp_aad(user: &UserAccount) -> CoreResult<Vec<u8>> {
    length_prefixed_aad(&[
        USER_TOTP_AAD_DOMAIN,
        user.id.to_string().as_bytes(),
        user.username.as_bytes(),
    ])
}

/// Usernames are case-insensitive, so "Admin" must not count as someone other than "admin".
fn is_same_user(left: &str, right: &str) -> bool {
    match (normalize_username(left), normalize_username(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn is_expired(expires_rfc3339: &str, now_rfc3339: &str) -> CoreResult<bool> {
    let parse = |value: &str| {
        DateTime::parse_from_rfc3339(value).map_err(|err| {
            CoreError::Validation(format!("invalid RFC 3339 timestamp in JIT approval: {err}"))
        })
    };
    Ok(parse(expires_rfc3339)? <= parse(now_rfc3339)?)
}

#[cfg(unix)]
fn restrict_permissions(path: &Path, mode: u32) -> CoreResult<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|err| {
        CoreError::Storage(format!(
            "failed to restrict permissions on {}: {err}",
            path.display()
        ))
    })
}

/// Windows relies on the ACLs inherited from the data directory.
#[cfg(not(unix))]
fn restrict_permissions(_path: &Path, _mode: u32) -> CoreResult<()> {
    Ok(())
}

fn serialize_json<T: Serialize>(value: &T, label: &str) -> CoreResult<Vec<u8>> {
    serde_json::to_vec(value)
        .map_err(|err| CoreError::Storage(format!("failed to serialize {label}: {err}")))
}

fn deserialize_json<T: DeserializeOwned>(bytes: &[u8], label: &str) -> CoreResult<T> {
    serde_json::from_slice(bytes)
        .map_err(|err| CoreError::Storage(format!("failed to deserialize {label}: {err}")))
}

fn storage_err<E: std::fmt::Display>(context: &'static str) -> impl FnOnce(E) -> CoreError {
    move |err| CoreError::Storage(format!("{context}: {err}"))
}

#[cfg(test)]
mod tests;
