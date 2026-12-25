//! Write transactions that remember what they changed, so that a cluster can replicate them.
//!
//! In a cluster a change is first tried out on the local state. What it wrote is then proposed to
//! the other hosts together with the version of the state it was based on. Every host applies it
//! only if its state still has that version, so all checks made here remain valid. Otherwise the
//! change is tried again on the newer state.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use rand::Rng;
use redb::{ReadableTable, TableDefinition, WriteTransaction};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::runtime::{Handle, RuntimeFlavor};

use super::{
    ALERT_RULES_TABLE, JIT_APPROVALS_TABLE, NODES_TABLE, PROJECT_QUOTAS_TABLE, RAFT_META_TABLE,
    RECORDS_TABLE, RedbStateStore, SCHEMA_META_TABLE, USERS_TABLE, VAULT_META_TABLE,
    VAULT_SECRETS_TABLE, WORKLOAD_KEYS_TABLE, WORKLOADS_TABLE, deserialize_json, network,
    serialize_json, storage_err,
};
use crate::{CoreError, CoreResult, Workload};

pub(super) type Table = TableDefinition<'static, &'static str, &'static [u8]>;

const STATE_VERSION_KEY: &str = "state_version";
const RAFT_MARKER_KEY: &str = "applied";
const WORKLOADS: &str = "workloads";
const MAX_ATTEMPTS: u32 = 40;

/// Everything all hosts of a cluster share, apart from workloads, whose keys are numbers.
const SHARED_TABLES: [(&str, Table); 13] = [
    ("nodes", NODES_TABLE),
    ("project_quotas", PROJECT_QUOTAS_TABLE),
    ("vault_secrets", VAULT_SECRETS_TABLE),
    ("alert_rules", ALERT_RULES_TABLE),
    ("users", USERS_TABLE),
    ("jit_approvals", JIT_APPROVALS_TABLE),
    ("workload_keys", WORKLOAD_KEYS_TABLE),
    ("records", RECORDS_TABLE),
    ("vault_meta", VAULT_META_TABLE),
    ("networks", network::NETWORKS_TABLE),
    ("tunnels", network::TUNNELS_TABLE),
    ("proxy_routes", network::PROXY_ROUTES_TABLE),
    ("host_secrets", network::HOST_SECRETS_TABLE),
];

/// One written or deleted record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub table: String,
    pub key: String,
    /// JSON, or `None` for a deletion.
    pub value: Option<String>,
}

/// The changes of one transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeSet {
    /// Version of the state the transaction has read.
    pub base_version: u64,
    pub changes: Vec<Change>,
}

/// The complete shared state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateDump {
    pub version: u64,
    pub records: Vec<Change>,
}

/// Gets changes agreed on by a cluster.
pub trait Replicator: Send + Sync {
    /// Returns once the outcome is known and visible in the local state: `true` if the change was
    /// applied, `false` if it was based on an outdated version. Fails with
    /// [`CoreError::Unavailable`] if the cluster does not answer in time, in which case the change
    /// may still take effect later.
    fn propose(&self, changes: ChangeSet) -> CoreResult<bool>;
}

/// A write transaction. All records are JSON.
pub(super) struct Writer {
    txn: WriteTransaction,
    changes: RefCell<Vec<Change>>,
}

fn shared_table(name: &str) -> CoreResult<Table> {
    SHARED_TABLES
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, table)| *table)
        .ok_or_else(|| CoreError::Storage(format!("there is no shared table '{name}'")))
}

fn parse_vmid(key: &str) -> CoreResult<u32> {
    key.parse()
        .map_err(|_| CoreError::Storage(format!("'{key}' is not a vmid")))
}

pub(super) fn read_version(table: &impl ReadableTable<&'static str, u64>) -> CoreResult<u64> {
    let version = table
        .get(STATE_VERSION_KEY)
        .map_err(storage_err("read state version"))?;
    Ok(version.map_or(0, |version| version.value()))
}

pub(super) fn read_all<T: DeserializeOwned>(
    table: &impl ReadableTable<&'static str, &'static [u8]>,
) -> CoreResult<Vec<T>> {
    let mut items = Vec::new();
    for entry in table.iter().map_err(storage_err("iterate records"))? {
        let (_, value) = entry.map_err(storage_err("read record"))?;
        items.push(deserialize_json(value.value(), "record")?);
    }
    Ok(items)
}

pub(super) fn read_workload(
    table: &impl ReadableTable<u32, &'static [u8]>,
    vmid: u32,
) -> CoreResult<Option<Workload>> {
    let bytes = table.get(vmid).map_err(storage_err("read workload"))?;
    bytes
        .map(|bytes| deserialize_json(bytes.value(), "workload"))
        .transpose()
}

pub(super) fn read_workloads(
    table: &impl ReadableTable<u32, &'static [u8]>,
) -> CoreResult<Vec<Workload>> {
    let mut items = Vec::new();
    for entry in table.iter().map_err(storage_err("iterate workloads"))? {
        let (_, value) = entry.map_err(storage_err("read workload entry"))?;
        items.push(deserialize_json(value.value(), "workload")?);
    }
    Ok(items)
}

impl Writer {
    pub(super) fn new(txn: WriteTransaction) -> Self {
        Self {
            txn,
            changes: RefCell::new(Vec::new()),
        }
    }

    fn record(&self, table: &str, key: &str, payload: Option<Vec<u8>>) -> CoreResult<()> {
        let value = payload
            .map(String::from_utf8)
            .transpose()
            .map_err(storage_err("encode record"))?;
        self.changes.borrow_mut().push(Change {
            table: table.to_owned(),
            key: key.to_owned(),
            value,
        });
        Ok(())
    }

    pub(super) fn get<T: DeserializeOwned>(
        &self,
        table: Table,
        key: &str,
    ) -> CoreResult<Option<T>> {
        let table = self
            .txn
            .open_table(table)
            .map_err(storage_err("open table"))?;
        super::read_json(&table, key, "record")
    }

    pub(super) fn all<T: DeserializeOwned>(&self, table: Table) -> CoreResult<Vec<T>> {
        read_all(
            &self
                .txn
                .open_table(table)
                .map_err(storage_err("open table"))?,
        )
    }

    pub(super) fn put<T: Serialize>(&self, table: Table, key: &str, value: &T) -> CoreResult<()> {
        let payload = serialize_json(value, "record")?;
        self.txn
            .open_table(table)
            .map_err(storage_err("open table"))?
            .insert(key, payload.as_slice())
            .map_err(storage_err("write record"))?;
        self.record(redb::TableHandle::name(&table), key, Some(payload))
    }

    /// Stores a record that must not exist yet.
    pub(super) fn create<T: Serialize>(
        &self,
        table: Table,
        key: &str,
        value: &T,
        label: impl FnOnce() -> String,
    ) -> CoreResult<()> {
        let exists = {
            let table = self
                .txn
                .open_table(table)
                .map_err(storage_err("open table"))?;
            let existing = table.get(key).map_err(storage_err("check record"))?;
            existing.is_some()
        };
        if exists {
            return Err(CoreError::Conflict(format!("{} already exists", label())));
        }
        self.put(table, key, value)
    }

    pub(super) fn remove<T: DeserializeOwned>(
        &self,
        table: Table,
        key: &str,
    ) -> CoreResult<Option<T>> {
        let removed = {
            let mut table = self
                .txn
                .open_table(table)
                .map_err(storage_err("open table"))?;
            let removed = table.remove(key).map_err(storage_err("delete record"))?;
            removed
                .map(|bytes| deserialize_json(bytes.value(), "record"))
                .transpose()?
        };
        if removed.is_some() {
            self.record(redb::TableHandle::name(&table), key, None)?;
        }
        Ok(removed)
    }

    pub(super) fn workload(&self, vmid: u32) -> CoreResult<Option<Workload>> {
        let table = self
            .txn
            .open_table(WORKLOADS_TABLE)
            .map_err(storage_err("open workloads table"))?;
        read_workload(&table, vmid)
    }

    pub(super) fn workloads(&self) -> CoreResult<Vec<Workload>> {
        let table = self
            .txn
            .open_table(WORKLOADS_TABLE)
            .map_err(storage_err("open workloads table"))?;
        read_workloads(&table)
    }

    pub(super) fn put_workload(&self, workload: &Workload) -> CoreResult<()> {
        let payload = serialize_json(workload, "workload")?;
        self.txn
            .open_table(WORKLOADS_TABLE)
            .map_err(storage_err("open workloads table"))?
            .insert(workload.vmid, payload.as_slice())
            .map_err(storage_err("write workload"))?;
        self.record(WORKLOADS, &workload.vmid.to_string(), Some(payload))
    }

    pub(super) fn remove_workload(&self, vmid: u32) -> CoreResult<()> {
        self.txn
            .open_table(WORKLOADS_TABLE)
            .map_err(storage_err("open workloads table"))?
            .remove(vmid)
            .map_err(storage_err("delete workload"))?;
        self.record(WORKLOADS, &vmid.to_string(), None)
    }

    fn version(&self) -> CoreResult<u64> {
        read_version(
            &self
                .txn
                .open_table(SCHEMA_META_TABLE)
                .map_err(storage_err("open schema_meta table"))?,
        )
    }

    fn set_version(&self, version: u64) -> CoreResult<()> {
        self.txn
            .open_table(SCHEMA_META_TABLE)
            .map_err(storage_err("open schema_meta table"))?
            .insert(STATE_VERSION_KEY, version)
            .map_err(storage_err("write state version"))?;
        Ok(())
    }

    /// Writes a change made on another host.
    fn replay(&self, change: &Change) -> CoreResult<()> {
        let payload = change.value.as_deref().map(str::as_bytes);
        if change.table == WORKLOADS {
            let vmid = parse_vmid(&change.key)?;
            let mut table = self
                .txn
                .open_table(WORKLOADS_TABLE)
                .map_err(storage_err("open workloads table"))?;
            match payload {
                Some(payload) => table.insert(vmid, payload),
                None => table.remove(vmid),
            }
            .map_err(storage_err("replay change"))?;
            return Ok(());
        }
        let mut table = self
            .txn
            .open_table(shared_table(&change.table)?)
            .map_err(storage_err("open table"))?;
        match payload {
            Some(payload) => table.insert(change.key.as_str(), payload),
            None => table.remove(change.key.as_str()),
        }
        .map_err(storage_err("replay change"))?;
        Ok(())
    }

    fn set_marker(&self, marker: &str) -> CoreResult<()> {
        self.txn
            .open_table(RAFT_META_TABLE)
            .map_err(storage_err("open raft_meta table"))?
            .insert(RAFT_MARKER_KEY, marker.as_bytes())
            .map_err(storage_err("write raft marker"))?;
        Ok(())
    }

    fn commit(self) -> CoreResult<()> {
        self.txn.commit().map_err(storage_err("commit change"))
    }
}

/// Runs something that may wait for other hosts, without holding up other tasks if possible.
fn block<T>(wait: impl FnOnce() -> T) -> T {
    match Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(wait),
        _ => wait(),
    }
}

impl RedbStateStore {
    /// Runs `change` in a transaction. In a cluster it runs again if others were faster, so it
    /// must have no effects apart from those on the transaction.
    pub(super) fn write<T>(&self, change: impl Fn(&Writer) -> CoreResult<T>) -> CoreResult<T> {
        for attempt in 0..MAX_ATTEMPTS {
            let writer = Writer::new(self.begin_write()?);
            let result = change(&writer)?;
            let base_version = writer.version()?;
            let Some(replicator) = self.replicator.get() else {
                if !writer.changes.borrow().is_empty() {
                    writer.set_version(base_version.saturating_add(1))?;
                }
                writer.commit()?;
                return Ok(result);
            };
            // Dropping the transaction undoes the trial run.
            let changes = writer.changes.take();
            drop(writer);
            if changes.is_empty() {
                return Ok(result);
            }
            let set = ChangeSet {
                base_version,
                changes,
            };
            if block(|| replicator.propose(set))? {
                return Ok(result);
            }
            let limit = 2 + u64::from(attempt) * 2;
            let pause = Duration::from_millis(rand::thread_rng().gen_range(0..limit));
            block(|| std::thread::sleep(pause));
        }
        Err(CoreError::Unavailable(
            "the cluster state keeps changing, try again".to_owned(),
        ))
    }

    /// From now on every change has to be agreed on through `replicator`.
    pub fn replicate_through(&self, replicator: Arc<dyn Replicator>) -> CoreResult<()> {
        self.replicator
            .set(replicator)
            .map_err(|_| CoreError::Conflict("the state is already part of a cluster".to_owned()))
    }

    pub fn is_replicated(&self) -> bool {
        self.replicator.get().is_some()
    }

    pub fn state_version(&self) -> CoreResult<u64> {
        let txn = self.begin_read()?;
        read_version(
            &txn.open_table(SCHEMA_META_TABLE)
                .map_err(storage_err("open schema_meta table"))?,
        )
    }

    /// Applies an agreed change, or only stores `marker` if there is none or it is outdated.
    /// Returns whether the change was applied. The outcome is the same on every host, because it
    /// only depends on the agreed changes before.
    ///
    /// `marker` describes the position in the replicated log. It is stored in the same
    /// transaction, so no change is applied twice or skipped after a crash.
    pub fn apply_changes(&self, changes: Option<&ChangeSet>, marker: &str) -> CoreResult<bool> {
        let writer = Writer::new(self.begin_write()?);
        writer.set_marker(marker)?;
        let mut applied = false;
        if let Some(set) = changes
            && set.base_version == writer.version()?
        {
            for change in &set.changes {
                writer.replay(change)?;
            }
            writer.set_version(set.base_version.saturating_add(1))?;
            applied = true;
        }
        writer.commit()?;
        Ok(applied)
    }

    pub fn raft_marker(&self) -> CoreResult<Option<String>> {
        let txn = self.begin_read()?;
        let table = txn
            .open_table(RAFT_META_TABLE)
            .map_err(storage_err("open raft_meta table"))?;
        let marker = table
            .get(RAFT_MARKER_KEY)
            .map_err(storage_err("read raft marker"))?;
        marker
            .map(|bytes| String::from_utf8(bytes.value().to_vec()))
            .transpose()
            .map_err(storage_err("decode raft marker"))
    }

    /// The whole shared state together with the marker it belongs to.
    pub fn dump(&self) -> CoreResult<(StateDump, Option<String>)> {
        let txn = self.begin_read()?;
        let text =
            |bytes: &[u8]| String::from_utf8(bytes.to_vec()).map_err(storage_err("decode record"));
        let version = read_version(
            &txn.open_table(SCHEMA_META_TABLE)
                .map_err(storage_err("open schema_meta table"))?,
        )?;
        let mut records = Vec::new();
        let workloads = txn
            .open_table(WORKLOADS_TABLE)
            .map_err(storage_err("open workloads table"))?;
        for entry in workloads.iter().map_err(storage_err("iterate workloads"))? {
            let (key, value) = entry.map_err(storage_err("read workload"))?;
            records.push(Change {
                table: WORKLOADS.to_owned(),
                key: key.value().to_string(),
                value: Some(text(value.value())?),
            });
        }
        for (name, definition) in SHARED_TABLES {
            let table = txn
                .open_table(definition)
                .map_err(storage_err("open table"))?;
            for entry in table.iter().map_err(storage_err("iterate records"))? {
                let (key, value) = entry.map_err(storage_err("read record"))?;
                records.push(Change {
                    table: name.to_owned(),
                    key: key.value().to_owned(),
                    value: Some(text(value.value())?),
                });
            }
        }
        let marker = txn
            .open_table(RAFT_META_TABLE)
            .map_err(storage_err("open raft_meta table"))?
            .get(RAFT_MARKER_KEY)
            .map_err(storage_err("read raft marker"))?
            .map(|bytes| text(bytes.value()))
            .transpose()?;
        Ok((StateDump { version, records }, marker))
    }

    /// Replaces the whole shared state. Fails without changing anything if this host does not
    /// have the vault passphrase of the new state.
    pub fn restore(&self, dump: &StateDump, marker: Option<&str>) -> CoreResult<()> {
        self.check_passphrase(dump)?;
        let writer = Writer::new(self.begin_write()?);
        writer
            .txn
            .open_table(WORKLOADS_TABLE)
            .map_err(storage_err("open workloads table"))?
            .retain(|_, _| false)
            .map_err(storage_err("clear workloads"))?;
        for (_, table) in SHARED_TABLES {
            writer
                .txn
                .open_table(table)
                .map_err(storage_err("open table"))?
                .retain(|_, _| false)
                .map_err(storage_err("clear table"))?;
        }
        for record in &dump.records {
            writer.replay(record)?;
        }
        writer.set_version(dump.version)?;
        if let Some(marker) = marker {
            writer.set_marker(marker)?;
        }
        writer.commit()
    }

    fn check_passphrase(&self, dump: &StateDump) -> CoreResult<()> {
        let sentinel = dump
            .records
            .iter()
            .find(|record| record.table == "vault_meta" && record.key == super::VAULT_SENTINEL_KEY)
            .and_then(|record| record.value.as_deref())
            .ok_or_else(|| CoreError::Storage("the state has no vault sentinel".to_owned()))?;
        self.verify_sentinel(&deserialize_json(sentinel.as_bytes(), "vault sentinel")?)
    }

    /// Checks that a state from elsewhere was sealed with the passphrase of this host.
    pub fn verify_sentinel_json(&self, sentinel: &str) -> CoreResult<()> {
        self.verify_sentinel(&deserialize_json(sentinel.as_bytes(), "vault sentinel")?)
    }

    /// The sealed text other hosts can check their passphrase with.
    pub fn sentinel_json(&self) -> CoreResult<String> {
        let txn = self.begin_read()?;
        let table = txn
            .open_table(VAULT_META_TABLE)
            .map_err(storage_err("open vault_meta table"))?;
        let sentinel = table
            .get(super::VAULT_SENTINEL_KEY)
            .map_err(storage_err("read vault sentinel"))?
            .ok_or_else(|| CoreError::Crypto("the vault sentinel is missing".to_owned()))?;
        String::from_utf8(sentinel.value().to_vec()).map_err(storage_err("decode vault sentinel"))
    }

    /// Forgets the position in a replicated log, to leave a cluster or start a new one.
    pub fn clear_raft_marker(&self) -> CoreResult<()> {
        let writer = Writer::new(self.begin_write()?);
        writer
            .txn
            .open_table(RAFT_META_TABLE)
            .map_err(storage_err("open raft_meta table"))?
            .remove(RAFT_MARKER_KEY)
            .map_err(storage_err("clear raft marker"))?;
        writer.commit()
    }
}
