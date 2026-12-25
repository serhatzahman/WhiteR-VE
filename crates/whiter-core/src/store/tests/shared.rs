//! State that several hosts share, and what they keep in it.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use serde::{Deserialize, Serialize};

use super::*;
use crate::{Migration, Record, Records};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    name: String,
    count: u32,
}

impl Record for Note {
    const KIND: &'static str = "note";

    fn key(&self) -> String {
        self.name.clone()
    }
}

/// Another kind whose name begins in the same way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Notebook(String);

impl Record for Notebook {
    const KIND: &'static str = "notebook";

    fn key(&self) -> String {
        self.0.clone()
    }
}

fn note(name: &str, count: u32) -> Note {
    Note {
        name: name.to_owned(),
        count,
    }
}

/// Applies changes on all hosts in the same order, like a cluster that never fails.
struct Agreement {
    hosts: Vec<Weak<RedbStateStore>>,
    log: Mutex<u32>,
    outdated: AtomicU32,
}

impl Replicator for Agreement {
    fn propose(&self, changes: ChangeSet) -> CoreResult<bool> {
        let mut position = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        *position += 1;
        let mut applied = Vec::new();
        for host in self.hosts.iter().filter_map(Weak::upgrade) {
            applied.push(host.apply_changes(Some(&changes), &position.to_string())?);
        }
        assert!(applied.windows(2).all(|pair| pair.first() == pair.last()));
        let applied = applied.first() == Some(&true);
        if !applied {
            self.outdated.fetch_add(1, Ordering::SeqCst);
        }
        Ok(applied)
    }
}

/// Hosts with the same state.
fn cluster(count: usize) -> CoreResult<(Vec<Arc<RedbStateStore>>, Arc<Agreement>)> {
    let first = memory_store()?;
    first.put_project_quota(&quota("prod", 16, 32_768))?;
    let (dump, _) = first.dump()?;
    let mut hosts = vec![Arc::new(first)];
    for _ in 1..count {
        let host = memory_store()?;
        host.restore(&dump, None)?;
        hosts.push(Arc::new(host));
    }
    let agreement = Arc::new(Agreement {
        hosts: hosts.iter().map(Arc::downgrade).collect(),
        log: Mutex::new(0),
        outdated: AtomicU32::new(0),
    });
    for host in &hosts {
        host.replicate_through(Arc::clone(&agreement) as Arc<dyn Replicator>)?;
    }
    Ok((hosts, agreement))
}

#[test]
fn records_are_kept_apart_by_kind() -> TestResult {
    let store = memory_store()?;
    store.create_record(&note("a", 1))?;
    store.put_record(&Notebook("a".to_owned()))?;
    assert!(matches!(
        store.create_record(&note("a", 2)),
        Err(CoreError::Conflict(_))
    ));
    let changed = store.change_record("a", |note: &mut Note| {
        note.count += 1;
        Ok(())
    })?;
    assert_eq!(changed, note("a", 2));
    let count = |note: &mut Note| {
        note.count += 10;
        Ok(())
    };
    assert_eq!(store.upsert_record(note("a", 0), count)?, note("a", 12));
    assert_eq!(store.upsert_record(note("b", 0), count)?, note("b", 10));
    assert!(matches!(
        store.change_record("c", count),
        Err(CoreError::NotFound(_))
    ));
    // A change that fails leaves everything as it was.
    let failed = store.change_record("b", |note: &mut Note| {
        note.count = 0;
        Err(CoreError::Conflict("no".to_owned()))
    });
    assert!(failed.is_err());

    assert_eq!(store.records::<Note>()?, [note("a", 12), note("b", 10)]);
    assert_eq!(store.records::<Notebook>()?, [Notebook("a".to_owned())]);
    assert_eq!(store.delete_record::<Note>("a")?, Some(note("a", 12)));
    assert_eq!(store.delete_record::<Note>("a")?, None);
    assert_eq!(store.record::<Note>("a")?, None);
    assert!(store.record::<Notebook>("a")?.is_some());
    Ok(())
}

#[test]
fn changes_at_the_same_time_are_all_kept_on_all_hosts() -> TestResult {
    const ROUNDS: u32 = 15;
    let (hosts, agreement) = cluster(3)?;
    let start = Barrier::new(hosts.len());
    let results: Vec<CoreResult<()>> = std::thread::scope(|scope| {
        let threads: Vec<_> = hosts
            .iter()
            .map(|host| {
                scope.spawn(|| {
                    start.wait();
                    for _ in 0..ROUNDS {
                        host.upsert_record(note("visits", 0), |note| {
                            note.count += 1;
                            Ok(())
                        })?;
                    }
                    Ok(())
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| {
                thread
                    .join()
                    .unwrap_or_else(|_| Err(CoreError::Storage("a thread failed".to_owned())))
            })
            .collect()
    });
    for result in results {
        result?;
    }
    for host in &hosts {
        assert_eq!(host.record("visits")?, Some(note("visits", 3 * ROUNDS)));
        assert_eq!(
            host.raft_marker()?,
            hosts.first().ok_or("no hosts")?.raft_marker()?
        );
    }
    // Without a retry, some would have been lost.
    let attempts = *agreement.log.lock().unwrap_or_else(PoisonError::into_inner);
    let outdated = agreement.outdated.load(Ordering::SeqCst);
    assert_eq!(attempts, 3 * ROUNDS + outdated);
    Ok(())
}

#[test]
fn only_one_host_wins_a_vmid() -> TestResult {
    let (hosts, _) = cluster(2)?;
    let [a, b] = hosts.as_slice() else {
        return Err("two hosts are needed".into());
    };
    let created = a.create_workload_checked(&sample_workload(100, "prod", 1, 1))?;
    let other = sample_workload(100, "prod", 1, 1);
    assert!(matches!(
        b.check_new_workload(&other),
        Err(CoreError::Conflict(_))
    ));
    assert!(matches!(
        b.create_workload_checked(&other),
        Err(CoreError::Conflict(_))
    ));
    b.check_new_workload(&sample_workload(101, "prod", 1, 1))?;
    assert!(
        b.check_new_workload(&sample_workload(101, "prod", 16, 1))
            .is_err()
    );
    assert_eq!(b.list_workloads()?, std::slice::from_ref(&created));
    // Its key is readable everywhere, but not without the passphrase.
    let key = a.create_workload_key(created.id)?;
    assert_eq!(*b.workload_key(created.id)?, *key);
    Ok(())
}

#[test]
fn a_state_replaces_another_one_completely_or_not_at_all() -> TestResult {
    let store = memory_store()?;
    store.put_project_quota(&quota("prod", 16, 32_768))?;
    store.create_workload_checked(&sample_workload(100, "prod", 1, 1))?;
    store.put_host_secret("key", b"content")?;
    store.put_record(&note("kept", 1))?;
    let (dump, marker) = store.dump()?;
    assert_eq!((dump.version, marker), (store.state_version()?, None));

    let target = memory_store()?;
    target.put_record(&note("gone", 1))?;
    target.restore(&dump, Some("7"))?;
    assert_eq!(target.dump()?, (dump.clone(), Some("7".to_owned())));
    assert_eq!(target.records::<Note>()?, [note("kept", 1)]);
    let secret = target.host_secret("key")?;
    assert_eq!(secret.as_deref().map(Vec::as_slice), Some(&b"content"[..]));
    target.clear_raft_marker()?;
    assert_eq!(target.raft_marker()?, None);

    let stranger = RedbStateStore::in_memory(cipher_with("another-passphrase")?)?;
    stranger.put_record(&note("mine", 1))?;
    assert!(
        stranger
            .verify_sentinel_json(&store.sentinel_json()?)
            .is_err()
    );
    assert!(stranger.restore(&dump, None).is_err());
    assert_eq!(stranger.records::<Note>()?, [note("mine", 1)]);
    assert!(stranger.list_workloads()?.is_empty());
    Ok(())
}

#[test]
fn outdated_changes_only_move_the_marker() -> TestResult {
    let store = memory_store()?;
    let version = store.state_version()?;
    let set = |base_version, count| ChangeSet {
        base_version,
        changes: vec![Change {
            table: "records".to_owned(),
            key: "note/a".to_owned(),
            value: Some(format!(r#"{{"name":"a","count":{count}}}"#)),
        }],
    };
    assert!(store.apply_changes(Some(&set(version, 1)), "1")?);
    assert!(!store.apply_changes(Some(&set(version, 2)), "2")?);
    assert!(!store.apply_changes(None, "3")?);
    assert_eq!(store.record("a")?, Some(note("a", 1)));
    assert_eq!(store.state_version()?, version + 1);
    assert_eq!(store.raft_marker()?.as_deref(), Some("3"));
    // A table that no host shares cannot be written from outside.
    let foreign = ChangeSet {
        base_version: version + 1,
        changes: vec![Change {
            table: "raft_meta".to_owned(),
            key: "marker".to_owned(),
            value: None,
        }],
    };
    assert!(store.apply_changes(Some(&foreign), "4").is_err());
    assert_eq!(store.raft_marker()?.as_deref(), Some("3"));
    Ok(())
}

#[test]
fn a_moving_workload_cannot_change_otherwise() -> TestResult {
    let store = memory_store()?;
    store.put_project_quota(&quota("prod", 16, 32_768))?;
    let workload = store.create_workload_checked(&sample_workload(100, "prod", 1, 1))?;
    let update = |revision, change| store.update_workload(100, workload.id, revision, change);
    let begun = || {
        WorkloadChange::MigrationBegun(Migration {
            id: Uuid::from_u128(1),
            to: "pve-02".to_owned(),
            was: WorkloadStatus::Stopped,
        })
    };
    let limits = || WorkloadChange::Limits {
        vcpus: 2,
        memory: workload.memory,
    };
    assert!(update(1, WorkloadChange::MigrationCalledOff).is_err());
    let moving = update(1, begun())?;
    assert_eq!(moving.node, "pve-01");
    assert!(update(moving.revision, begun()).is_err());
    assert!(update(moving.revision, limits()).is_err());
    let running = WorkloadStatus::Running;
    let started = store.update_workload_status(100, workload.id, moving.revision, running);
    assert!(started.is_err());

    let stayed = update(moving.revision, WorkloadChange::MigrationCalledOff)?;
    assert_eq!(stayed.migration, None);
    let moving = update(stayed.revision, begun())?;
    let copied_disks = Vec::new();
    let moved = update(moving.revision, WorkloadChange::Moved { copied_disks })?;
    assert_eq!((moved.node.as_str(), &moved.migration), ("pve-02", &None));
    let node = "pve-03".to_owned();
    let taken = update(moved.revision, WorkloadChange::TakenOver { node })?;
    assert_eq!(taken.node, "pve-03");
    assert!(update(taken.revision, limits()).is_ok());
    Ok(())
}

#[test]
fn keys_from_elsewhere_never_replace_one_in_use() -> TestResult {
    let store = memory_store()?;
    store.put_project_quota(&quota("prod", 16, 32_768))?;
    let id = Uuid::new_v4();
    let (first, second) = ("ab".repeat(32), "cd".repeat(32));
    for wrong in ["", "ab", &"xy".repeat(32)] {
        assert!(store.restore_workload_key(id, wrong).is_err());
    }
    store.restore_workload_key(id, &first)?;
    store.restore_workload_key(id, &first)?;
    // Nothing uses it yet, so it may be the rest of an attempt that has failed.
    store.restore_workload_key(id, &second)?;
    let mut workload = sample_workload(100, "prod", 1, 1);
    workload.id = id;
    store.create_workload_checked(&workload)?;
    store.restore_workload_key(id, &second)?;
    assert!(matches!(
        store.restore_workload_key(id, &first),
        Err(CoreError::Conflict(_))
    ));
    assert_eq!(*store.workload_key(id)?, second);
    Ok(())
}
