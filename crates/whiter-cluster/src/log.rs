//! The replicated log of one host, in a file of its own.

#![allow(
    clippy::result_large_err,
    reason = "the traits of openraft prescribe the error type"
)]

use std::fmt::Debug;
use std::ops::{Bound, RangeBounds};
use std::path::Path;
use std::sync::Arc;

use openraft::storage::{LogFlushed, RaftLogStorage};
use openraft::{
    AnyError, ErrorSubject, ErrorVerb, LogState, OptionalSend, RaftLogReader, StorageError,
    StorageIOError,
};
use redb::{Database, ReadableTable, TableDefinition};
use serde::Serialize;
use serde::de::DeserializeOwned;
use whiter_core::CoreResult;

use crate::identity::storage_error;
use crate::raft::{Entry, LogId, NodeId, TypeConfig, Vote};

const LOG_TABLE: TableDefinition<u64, &[u8]> = TableDefinition::new("log");
const META_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
const VOTE: &str = "vote";
const PURGED: &str = "purged";
const COMMITTED: &str = "committed";

type LogResult<T> = Result<T, StorageError<NodeId>>;

fn failed(verb: ErrorVerb, err: impl std::error::Error + 'static) -> StorageError<NodeId> {
    StorageIOError::new(ErrorSubject::Logs, verb, AnyError::new(&err)).into()
}

fn read_failed(err: impl std::error::Error + 'static) -> StorageError<NodeId> {
    failed(ErrorVerb::Read, err)
}

fn write_failed(err: impl std::error::Error + 'static) -> StorageError<NodeId> {
    failed(ErrorVerb::Write, err)
}

#[derive(Clone)]
pub(crate) struct LogStore {
    db: Arc<Database>,
}

impl LogStore {
    pub(crate) fn open(path: &Path) -> CoreResult<Self> {
        let db = Database::create(path)
            .map_err(|err| storage_error("failed to open the replicated log", err))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .map_err(|err| storage_error("failed to protect the replicated log", err))?;
        }
        Self::with_database(db)
    }

    #[cfg(test)]
    pub(crate) fn in_memory() -> CoreResult<Self> {
        let db = Database::builder()
            .create_with_backend(redb::backends::InMemoryBackend::new())
            .map_err(|err| storage_error("failed to create a log", err))?;
        Self::with_database(db)
    }

    fn with_database(db: Database) -> CoreResult<Self> {
        let prepare = || -> Result<(), redb::Error> {
            let txn = db.begin_write()?;
            txn.open_table(LOG_TABLE)?;
            txn.open_table(META_TABLE)?;
            txn.commit()?;
            Ok(())
        };
        prepare().map_err(|err| storage_error("failed to prepare the replicated log", err))?;
        Ok(Self { db: Arc::new(db) })
    }

    fn meta<T: DeserializeOwned>(&self, key: &str) -> LogResult<Option<T>> {
        let txn = self.db.begin_read().map_err(read_failed)?;
        let table = txn.open_table(META_TABLE).map_err(read_failed)?;
        let value = table.get(key).map_err(read_failed)?;
        value
            .map(|bytes| serde_json::from_slice(bytes.value()))
            .transpose()
            .map_err(read_failed)
    }

    fn set_meta<T: Serialize>(&self, key: &str, value: &T) -> LogResult<()> {
        let json = serde_json::to_vec(value).map_err(write_failed)?;
        let txn = self.db.begin_write().map_err(write_failed)?;
        txn.open_table(META_TABLE)
            .map_err(write_failed)?
            .insert(key, json.as_slice())
            .map_err(write_failed)?;
        txn.commit().map_err(write_failed)
    }

    /// Starts an empty log that continues after `last`, which only a snapshot can bring others to.
    pub(crate) fn begin_after(&self, last: LogId, vote: &Vote) -> LogResult<()> {
        let txn = self.db.begin_write().map_err(write_failed)?;
        txn.open_table(LOG_TABLE)
            .map_err(write_failed)?
            .retain(|_, _| false)
            .map_err(write_failed)?;
        txn.commit().map_err(write_failed)?;
        self.set_meta(COMMITTED, &Some(last))?;
        self.set_meta(PURGED, &last)?;
        self.set_meta(VOTE, vote)
    }

    pub(crate) fn last_index(&self) -> LogResult<u64> {
        let state = self.state()?;
        Ok(state.last_log_id.map_or(0, |id| id.index))
    }

    pub(crate) fn vote(&self) -> LogResult<Option<Vote>> {
        self.meta(VOTE)
    }

    fn state(&self) -> LogResult<LogState<TypeConfig>> {
        let purged: Option<LogId> = self.meta(PURGED)?;
        let txn = self.db.begin_read().map_err(read_failed)?;
        let table = txn.open_table(LOG_TABLE).map_err(read_failed)?;
        let last = match table.last().map_err(read_failed)? {
            Some((_, bytes)) => {
                let entry: Entry = serde_json::from_slice(bytes.value()).map_err(read_failed)?;
                Some(entry.log_id)
            }
            None => purged,
        };
        Ok(LogState {
            last_purged_log_id: purged,
            last_log_id: last,
        })
    }

    fn remove(&self, range: impl RangeBounds<u64>) -> LogResult<()> {
        let txn = self.db.begin_write().map_err(write_failed)?;
        txn.open_table(LOG_TABLE)
            .map_err(write_failed)?
            .retain_in(range, |_, _| false)
            .map_err(write_failed)?;
        txn.commit().map_err(write_failed)
    }
}

impl RaftLogReader<TypeConfig> for LogStore {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> LogResult<Vec<Entry>> {
        let txn = self.db.begin_read().map_err(read_failed)?;
        let table = txn.open_table(LOG_TABLE).map_err(read_failed)?;
        let mut entries = Vec::new();
        for entry in table.range(range).map_err(read_failed)? {
            let (_, bytes) = entry.map_err(read_failed)?;
            entries.push(serde_json::from_slice(bytes.value()).map_err(read_failed)?);
        }
        Ok(entries)
    }
}

impl RaftLogStorage<TypeConfig> for LogStore {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> LogResult<LogState<TypeConfig>> {
        self.state()
    }

    async fn get_log_reader(&mut self) -> Self {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &Vote) -> LogResult<()> {
        self.set_meta(VOTE, vote)
    }

    async fn read_vote(&mut self) -> LogResult<Option<Vote>> {
        self.vote()
    }

    async fn save_committed(&mut self, committed: Option<LogId>) -> LogResult<()> {
        self.set_meta(COMMITTED, &committed)
    }

    async fn read_committed(&mut self) -> LogResult<Option<LogId>> {
        Ok(self.meta::<Option<LogId>>(COMMITTED)?.flatten())
    }

    async fn append<I>(&mut self, entries: I, callback: LogFlushed<TypeConfig>) -> LogResult<()>
    where
        I: IntoIterator<Item = Entry> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let txn = self.db.begin_write().map_err(write_failed)?;
        {
            let mut table = txn.open_table(LOG_TABLE).map_err(write_failed)?;
            for entry in entries {
                let json = serde_json::to_vec(&entry).map_err(write_failed)?;
                table
                    .insert(entry.log_id.index, json.as_slice())
                    .map_err(write_failed)?;
            }
        }
        // A commit is on disk when it returns.
        txn.commit().map_err(write_failed)?;
        callback.log_io_completed(Ok(()));
        Ok(())
    }

    async fn truncate(&mut self, log_id: LogId) -> LogResult<()> {
        self.remove(log_id.index..)
    }

    async fn purge(&mut self, log_id: LogId) -> LogResult<()> {
        self.set_meta(PURGED, &log_id)?;
        self.remove((Bound::Unbounded, Bound::Included(log_id.index)))
    }
}
