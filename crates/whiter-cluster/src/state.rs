//! Applies agreed changes to the state of the host.

#![allow(
    clippy::result_large_err,
    reason = "the traits of openraft prescribe the error type"
)]

use std::io::Cursor;
use std::sync::Arc;

use openraft::storage::{RaftStateMachine, Snapshot, SnapshotMeta};
use openraft::{
    AnyError, EntryPayload, ErrorSubject, ErrorVerb, OptionalSend, RaftSnapshotBuilder,
    StorageError, StorageIOError,
};
use serde::{Deserialize, Serialize};
use whiter_core::{ChangeSet, RedbStateStore, StateDump};

use crate::raft::{Entry, LogId, Member, NodeId, StoredMembership, TypeConfig};

type StateResult<T> = Result<T, StorageError<NodeId>>;

fn failed(verb: ErrorVerb, err: impl std::error::Error + 'static) -> StorageError<NodeId> {
    StorageIOError::new(ErrorSubject::StateMachine, verb, AnyError::new(&err)).into()
}

/// Position of the state in the log, stored together with the state.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Marker {
    pub(crate) last_applied: Option<LogId>,
    pub(crate) membership: StoredMembership,
}

#[derive(Clone)]
pub(crate) struct StateMachine {
    store: Arc<RedbStateStore>,
}

fn decode(marker: Option<String>) -> StateResult<Marker> {
    marker.map_or_else(
        || Ok(Marker::default()),
        |json| serde_json::from_str(&json).map_err(|err| failed(ErrorVerb::Read, err)),
    )
}

fn encode(marker: &Marker) -> StateResult<String> {
    serde_json::to_string(marker).map_err(|err| failed(ErrorVerb::Write, err))
}

impl StateMachine {
    pub(crate) fn new(store: Arc<RedbStateStore>) -> Self {
        Self { store }
    }

    fn marker(&self) -> StateResult<Marker> {
        let marker = self.store.raft_marker();
        decode(marker.map_err(|err| failed(ErrorVerb::Read, err))?)
    }

    fn apply_one(&self, marker: &Marker, changes: Option<&ChangeSet>) -> StateResult<bool> {
        self.store
            .apply_changes(changes, &encode(marker)?)
            .map_err(|err| failed(ErrorVerb::Write, err))
    }

    /// The state itself is what gets sent, so there is nothing to keep.
    fn snapshot(&self) -> StateResult<Snapshot<TypeConfig>> {
        let dump = self.store.dump();
        let (dump, marker) = dump.map_err(|err| failed(ErrorVerb::Read, err))?;
        let marker = decode(marker)?;
        let json = serde_json::to_vec(&dump).map_err(|err| failed(ErrorVerb::Read, err))?;
        Ok(Snapshot {
            meta: SnapshotMeta {
                last_log_id: marker.last_applied,
                last_membership: marker.membership,
                snapshot_id: marker
                    .last_applied
                    .map_or_else(|| "empty".to_owned(), |last| last.to_string()),
            },
            snapshot: Box::new(Cursor::new(json)),
        })
    }
}

impl RaftSnapshotBuilder<TypeConfig> for StateMachine {
    async fn build_snapshot(&mut self) -> StateResult<Snapshot<TypeConfig>> {
        self.snapshot()
    }
}

impl RaftStateMachine<TypeConfig> for StateMachine {
    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> StateResult<(Option<LogId>, StoredMembership)> {
        let marker = self.marker()?;
        Ok((marker.last_applied, marker.membership))
    }

    async fn apply<I>(&mut self, entries: I) -> StateResult<Vec<bool>>
    where
        I: IntoIterator<Item = Entry> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let mut marker = self.marker()?;
        let mut results = Vec::new();
        for entry in entries {
            marker.last_applied = Some(entry.log_id);
            let applied = match entry.payload {
                EntryPayload::Blank => self.apply_one(&marker, None)?,
                EntryPayload::Normal(changes) => self.apply_one(&marker, Some(&changes))?,
                EntryPayload::Membership(membership) => {
                    marker.membership = StoredMembership::new(Some(entry.log_id), membership);
                    self.apply_one(&marker, None)?
                }
            };
            results.push(applied);
        }
        Ok(results)
    }

    async fn get_snapshot_builder(&mut self) -> Self {
        self.clone()
    }

    async fn begin_receiving_snapshot(&mut self) -> StateResult<Box<Cursor<Vec<u8>>>> {
        Ok(Box::default())
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMeta<NodeId, Member>,
        snapshot: Box<Cursor<Vec<u8>>>,
    ) -> StateResult<()> {
        let dump: StateDump = serde_json::from_slice(snapshot.get_ref())
            .map_err(|err| failed(ErrorVerb::Write, err))?;
        let marker = Marker {
            last_applied: meta.last_log_id,
            membership: meta.last_membership.clone(),
        };
        self.store
            .restore(&dump, Some(&encode(&marker)?))
            .map_err(|err| failed(ErrorVerb::Write, err))
    }

    async fn get_current_snapshot(&mut self) -> StateResult<Option<Snapshot<TypeConfig>>> {
        let snapshot = self.snapshot()?;
        Ok(snapshot.meta.last_log_id.is_some().then_some(snapshot))
    }
}
