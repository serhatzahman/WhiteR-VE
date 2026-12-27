//! Snapshots of the disks of a workload, kept in the storage pools next to the disks themselves.
//! They are quick to take and to go back to, but are lost together with the pool, so they do not
//! replace backups.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::store::Record;
use crate::{CoreError, CoreResult, StackConfig};

/// Every snapshot slows some kinds of storage down a little.
pub const MAX_SNAPSHOTS: usize = 32;
const MAX_NAME_LEN: usize = 32;
const MAX_DESCRIPTION_LEN: usize = 256;

/// What the disks look like in a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotContent {
    /// The workload did not run.
    Stopped,
    /// The file systems were complete, while the programs in the workload kept running.
    FileSystems,
    /// As if the power had failed, because no guest agent answered.
    PowerLoss,
}

/// What a backend has kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenSnapshot {
    pub disks: Vec<String>,
    pub content: SnapshotContent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotState {
    /// Being taken, or abandoned while it was.
    Incomplete,
    Ready,
    /// Partly deleted.
    Deleting,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub created_at: DateTime<Utc>,
    pub created_by: String,
    pub state: SnapshotState,
    pub content: SnapshotContent,
    /// Ids of the disks it contains. Others stay as they are when it is restored.
    pub disks: Vec<String>,
    /// Settings of a stack, whose services are part of its disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<StackConfig>,
}

/// All snapshots of one workload, oldest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkloadSnapshots {
    pub workload: Uuid,
    #[serde(default)]
    pub snapshots: Vec<Snapshot>,
    /// Snapshot that is being restored. The disks are a mixture until that has succeeded.
    #[serde(default)]
    pub restoring: Option<String>,
}

impl WorkloadSnapshots {
    pub fn new(workload: Uuid) -> Self {
        Self {
            workload,
            snapshots: Vec::new(),
            restoring: None,
        }
    }

    pub fn find(&self, name: &str) -> CoreResult<&Snapshot> {
        self.snapshots
            .iter()
            .find(|snapshot| snapshot.name == name)
            .ok_or_else(|| CoreError::NotFound(format!("there is no snapshot {name}")))
    }

    /// Whether the disk must stay where it is.
    pub fn contain(&self, disk: &str) -> bool {
        self.snapshots
            .iter()
            .any(|snapshot| snapshot.disks.iter().any(|known| known == disk))
    }

    /// Adds a snapshot that is about to be taken.
    pub fn begin(&mut self, snapshot: Snapshot) -> CoreResult<()> {
        if self.find(&snapshot.name).is_ok() {
            return Err(CoreError::Conflict(format!(
                "there is already a snapshot {}",
                snapshot.name
            )));
        }
        if self.snapshots.len() >= MAX_SNAPSHOTS {
            return Err(CoreError::Conflict(format!(
                "a workload can have {MAX_SNAPSHOTS} snapshots, delete one first"
            )));
        }
        self.ensure_not_restoring()?;
        self.snapshots.push(snapshot);
        Ok(())
    }

    /// Changes a snapshot that exists.
    pub fn change(&mut self, name: &str, change: impl FnOnce(&mut Snapshot)) -> CoreResult<()> {
        let mut snapshots = self.snapshots.iter_mut();
        let snapshot = snapshots
            .find(|snapshot| snapshot.name == name)
            .ok_or_else(|| CoreError::NotFound(format!("there is no snapshot {name}")))?;
        change(snapshot);
        Ok(())
    }

    pub fn remove(&mut self, name: &str) {
        self.snapshots.retain(|snapshot| snapshot.name != name);
    }

    pub fn ensure_not_restoring(&self) -> CoreResult<()> {
        match &self.restoring {
            None => Ok(()),
            Some(name) => Err(CoreError::Conflict(format!(
                "going back to snapshot {name} was interrupted and has to be repeated first"
            ))),
        }
    }
}

impl Record for WorkloadSnapshots {
    const KIND: &'static str = "snapshots";

    fn key(&self) -> String {
        self.workload.to_string()
    }
}

/// Names become part of volume names in every kind of storage.
pub fn validate_snapshot_name(name: &str) -> CoreResult<()> {
    let is_valid = (1..=MAX_NAME_LEN).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if is_valid {
        return Ok(());
    }
    Err(CoreError::Validation(format!(
        "names of snapshots have 1 to {MAX_NAME_LEN} lowercase letters, digits, and hyphens in \
         between"
    )))
}

pub fn validate_snapshot_description(text: &str) -> CoreResult<()> {
    if text.len() <= MAX_DESCRIPTION_LEN && !text.chars().any(char::is_control) {
        return Ok(());
    }
    Err(CoreError::Validation(format!(
        "descriptions of snapshots are one line of up to {MAX_DESCRIPTION_LEN} bytes"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(name: &str) -> Snapshot {
        Snapshot {
            name: name.to_owned(),
            description: String::new(),
            created_at: Utc::now(),
            created_by: "root".to_owned(),
            state: SnapshotState::Ready,
            content: SnapshotContent::Stopped,
            disks: vec!["disk0".to_owned()],
            stack: None,
        }
    }

    #[test]
    fn names_work_in_every_kind_of_storage() {
        for name in ["a", "before-update", "2026-12-27", &"x".repeat(32)] {
            assert!(validate_snapshot_name(name).is_ok(), "{name}");
        }
        for name in [
            "",
            "-a",
            "a-",
            "A",
            "a b",
            "a@b",
            "a.b",
            "a_b",
            &"x".repeat(33),
        ] {
            assert!(validate_snapshot_name(name).is_err(), "{name}");
        }
        assert!(validate_snapshot_description("Önce").is_ok());
        assert!(validate_snapshot_description("a\nb").is_err());
        assert!(validate_snapshot_description(&"x".repeat(257)).is_err());
    }

    #[test]
    fn names_are_unique_and_their_number_is_limited() -> CoreResult<()> {
        let mut all = WorkloadSnapshots::new(Uuid::new_v4());
        all.begin(snapshot("first"))?;
        assert!(matches!(
            all.begin(snapshot("first")),
            Err(CoreError::Conflict(_))
        ));
        assert!(all.contain("disk0") && !all.contain("disk1"));
        for number in 1..MAX_SNAPSHOTS {
            all.begin(snapshot(&format!("s{number}")))?;
        }
        assert!(all.begin(snapshot("one-more")).is_err());
        all.remove("first");
        all.change("s1", |snapshot| snapshot.state = SnapshotState::Deleting)?;
        assert_eq!(all.find("s1")?.state, SnapshotState::Deleting);
        assert!(all.change("first", |_| {}).is_err());

        all.restoring = Some("s2".to_owned());
        assert!(all.begin(snapshot("later")).is_err());
        Ok(())
    }
}
