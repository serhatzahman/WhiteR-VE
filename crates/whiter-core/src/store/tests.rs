mod shared;

use std::sync::Barrier;

use super::*;
use crate::auth::hash_password_argon2id;
use crate::vault::VaultArgon2Params;
use crate::{
    AlertMetric, DiskBus, DiskSpec, DynamicMemory, MemorySpec, MemoryUnit, NicModel, NicNetwork,
    NicSpec, SecretKind, VmConfig, WorkloadChange, WorkloadKind, generate_mac,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const CREATED: &str = "2026-12-24T00:00:00Z";
const NOW: &str = "2026-12-24T00:01:00Z";
const EXPIRES: &str = "2026-12-24T00:05:00Z";
const TOTP_SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

fn cipher_with(passphrase: &str) -> CoreResult<VaultCipher> {
    VaultCipher::with_params(passphrase, VaultArgon2Params::fast_for_tests())
}

fn test_cipher() -> CoreResult<VaultCipher> {
    cipher_with("test-vault-passphrase")
}

fn memory_store() -> CoreResult<RedbStateStore> {
    RedbStateStore::in_memory(test_cipher()?)
}

fn quota(project_id: &str, max_vcpus: u32, max_memory_mib: u64) -> ProjectQuota {
    ProjectQuota {
        project_id: project_id.to_owned(),
        display_name: project_id.to_owned(),
        max_vcpus,
        max_memory_mib,
        max_storage_gib: 500,
        allowed_vlans: vec![10],
    }
}

fn sample_workload(vmid: u32, project_id: &str, vcpus: u16, mem_gb: u64) -> Workload {
    Workload {
        id: Uuid::new_v4(),
        vmid,
        project_id: project_id.to_owned(),
        name: format!("vm-{vmid}"),
        kind: WorkloadKind::KvmVm,
        status: WorkloadStatus::Stopped,
        node: "pve-01".to_owned(),
        vcpus,
        memory: MemorySpec {
            value: mem_gb,
            unit: MemoryUnit::Gb,
        },
        ip_address: None,
        tailscale_dns: None,
        shielded_vtpm: false,
        vm: None,
        container: None,
        stack: None,
        network_policy: Default::default(),
        cpu_control: Default::default(),
        migration: None,
        labels: Default::default(),
        revision: 0,
    }
}

fn sample_user(username: &str) -> CoreResult<UserAccount> {
    Ok(UserAccount {
        id: Uuid::new_v4(),
        username: username.to_owned(),
        password_hash: hash_password_argon2id("admin-password")?,
        role: UserRole::Admin,
        allowed_projects: vec!["*".to_owned()],
        totp_secret_encrypted: None,
        created_utc: CREATED.to_owned(),
        disabled: false,
        must_change_password: true,
        token_version: 0,
        last_totp_counter: None,
    })
}

fn sample_secret(id: Uuid) -> SecretEntry {
    SecretEntry {
        id,
        project_id: "prod".to_owned(),
        name: "s3-creds".to_owned(),
        kind: SecretKind::S3Credential,
        created_utc: CREATED.to_owned(),
    }
}

fn pending_ticket(requested_by: &str) -> JitApproval {
    JitApproval {
        id: Uuid::new_v4(),
        requested_by: requested_by.to_owned(),
        project_id: "prod".to_owned(),
        action: "workload.delete".to_owned(),
        target: "vm/100".to_owned(),
        status: JitApprovalStatus::Pending,
        approved_by: None,
        created_utc: CREATED.to_owned(),
        expires_utc: EXPIRES.to_owned(),
        self_approval: false,
    }
}

fn approve(store: &RedbStateStore, id: Uuid, actor: &str) -> CoreResult<JitApproval> {
    store.transition_jit_approval(
        id,
        JitApprovalStatus::Pending,
        JitApprovalStatus::Approved,
        actor,
        false,
        NOW,
    )
}

fn consume(store: &RedbStateStore, id: Uuid, now: &str) -> CoreResult<JitApproval> {
    store.consume_jit_approval(id, "alice", "prod", "workload.delete", "vm/100", now)
}

/// Releases `threads` threads at once and collects what each of them returned.
fn run_concurrently<T: Send>(
    threads: usize,
    operation: impl Fn(usize) -> T + Sync,
) -> Result<Vec<T>, Box<dyn std::error::Error>> {
    let barrier = Barrier::new(threads);
    let (barrier, operation) = (&barrier, &operation);
    let joined: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|index| {
                scope.spawn(move || {
                    barrier.wait();
                    operation(index)
                })
            })
            .collect();
        handles.into_iter().map(|handle| handle.join()).collect()
    });
    let mut results = Vec::with_capacity(threads);
    for result in joined {
        results.push(result.map_err(|_| "worker thread panicked")?);
    }
    Ok(results)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[test]
fn on_disk_redb_persists_across_reopen() -> TestResult {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("state.redb");
    let secret_id = Uuid::new_v4();

    {
        let store = RedbStateStore::open(&db_path, test_cipher()?)?;
        store.put_project_quota(&quota("prod", 16, 32_768))?;
        store.create_workload_checked(&sample_workload(101, "prod", 4, 4))?;
        store.put_node(&ClusterNode {
            name: "pve-01".to_owned(),
            cpu_usage_pct: 15.0,
            memory_used_mib: 4096,
            memory_total_mib: 65_536,
            maintenance_mode: false,
            active_zfs_boot_env: "whiter-a".to_owned(),
            smart_health_pct: 99,
            disk_iops: 0.0,
        })?;
        store.put_secret(&sample_secret(secret_id), b"super-secret-token")?;
        store.put_alert_rule(&AlertRule {
            id: Uuid::new_v4(),
            project_id: "prod".to_owned(),
            metric: AlertMetric::CpuPct,
            threshold: 85.0,
            duration_secs: 60,
            enabled: true,
        })?;
        store.create_user_checked(&sample_user("admin")?)?;
    }

    let reopened = RedbStateStore::open(&db_path, test_cipher()?)?;
    assert!(reopened.get_workload(101)?.is_some());
    assert_eq!(reopened.list_nodes()?.len(), 1);
    assert_eq!(reopened.list_alert_rules(Some("prod"))?.len(), 1);
    assert_eq!(reopened.list_secrets(Some("prod"))?.len(), 1);
    assert!(reopened.get_user("admin")?.is_some());
    let (entry, plaintext) = reopened
        .get_secret_plaintext(secret_id)?
        .ok_or("expected persisted secret")?;
    assert_eq!(entry.name, "s3-creds");
    assert_eq!(plaintext.as_slice(), b"super-secret-token");
    Ok(())
}

#[test]
fn checked_workload_create_enforces_quotas_conflicts_and_cleanup() -> CoreResult<()> {
    let store = memory_store()?;
    let missing = store.create_workload_checked(&sample_workload(200, "unknown", 2, 2));
    assert!(matches!(missing, Err(CoreError::NotFound(_))));

    store.put_project_quota(&quota("dev", 4, 6144))?;

    let first = store.create_workload_checked(&sample_workload(201, "dev", 2, 4))?;
    assert_eq!(first.revision, 1);
    assert_eq!(store.get_workload(201)?, Some(first.clone()));
    let dup = store.create_workload_checked(&sample_workload(201, "dev", 1, 1));
    assert!(matches!(dup, Err(CoreError::Conflict(_))));
    let mut same_id = sample_workload(202, "dev", 1, 1);
    same_id.id = first.id;
    assert!(matches!(
        store.create_workload_checked(&same_id),
        Err(CoreError::Conflict(_))
    ));

    let over_cpu = store.create_workload_checked(&sample_workload(202, "dev", 3, 1));
    assert!(matches!(over_cpu, Err(CoreError::QuotaExceeded { .. })));

    let over_mem = store.create_workload_checked(&sample_workload(203, "dev", 1, 4));
    assert!(matches!(over_mem, Err(CoreError::QuotaExceeded { .. })));

    store.create_workload_checked(&sample_workload(204, "dev", 2, 2))?;

    assert!(matches!(
        store.delete_workload_if(201, Uuid::new_v4(), "dev"),
        Err(CoreError::Conflict(_))
    ));
    assert!(matches!(
        store.delete_workload_if(201, first.id, "prod"),
        Err(CoreError::Conflict(_))
    ));
    assert_eq!(store.delete_workload_if(201, first.id, "dev")?, first);
    assert!(matches!(
        store.delete_workload_if(201, first.id, "dev"),
        Err(CoreError::NotFound(_))
    ));

    store.create_workload_checked(&sample_workload(205, "dev", 2, 4))?;
    assert_eq!(store.list_workloads()?.len(), 2);
    Ok(())
}

#[test]
fn store_rejects_identifiers_usable_for_qemu_injection() -> CoreResult<()> {
    let store = memory_store()?;
    store.put_project_quota(&quota("prod", 16, 32_768))?;
    let mut injected = sample_workload(100, "prod", 1, 1);
    injected.name = "x,debug-threads=on\n".to_owned();
    let mut bad_vmid = sample_workload(100, "prod", 1, 1);
    bad_vmid.vmid = 0;
    for workload in [injected, bad_vmid] {
        assert!(matches!(
            store.create_workload_checked(&workload),
            Err(CoreError::Validation(_))
        ));
    }
    assert!(store.list_workloads()?.is_empty());
    Ok(())
}

#[test]
fn status_update_never_resurrects_or_overwrites() -> CoreResult<()> {
    let store = memory_store()?;
    store.put_project_quota(&quota("prod", 16, 32_768))?;
    let original = store.create_workload_checked(&sample_workload(100, "prod", 1, 1))?;

    let running = store.update_workload_status(
        100,
        original.id,
        original.revision,
        WorkloadStatus::Running,
    )?;
    assert_eq!(running.revision, 2);
    assert_eq!(store.get_workload(100)?, Some(running.clone()));

    // Stale revision and foreign id.
    assert!(matches!(
        store.update_workload_status(100, original.id, 1, WorkloadStatus::Stopped),
        Err(CoreError::Conflict(_))
    ));
    assert!(matches!(
        store.update_workload_status(100, Uuid::new_v4(), 2, WorkloadStatus::Stopped),
        Err(CoreError::Conflict(_))
    ));
    assert_eq!(store.get_workload(100)?, Some(running.clone()));

    // Deleted workloads stay deleted.
    store.delete_workload_if(100, running.id, "prod")?;
    assert!(matches!(
        store.update_workload_status(100, running.id, running.revision, WorkloadStatus::Stopped),
        Err(CoreError::NotFound(_))
    ));
    assert_eq!(store.get_workload(100)?, None);

    // A new workload reusing the vmid is not affected by updates meant for the old one.
    let replacement = store.create_workload_checked(&sample_workload(100, "prod", 1, 1))?;
    assert!(matches!(
        store.update_workload_status(100, running.id, 1, WorkloadStatus::Running),
        Err(CoreError::Conflict(_))
    ));
    assert_eq!(store.get_workload(100)?, Some(replacement));
    Ok(())
}

#[test]
fn isolated_workload_cannot_be_started_directly() -> CoreResult<()> {
    let store = memory_store()?;
    store.put_project_quota(&quota("prod", 16, 32_768))?;
    let created = store.create_workload_checked(&sample_workload(100, "prod", 1, 1))?;
    let isolated = store.update_workload_status(100, created.id, 1, WorkloadStatus::Isolated)?;
    assert!(matches!(
        store.update_workload_status(100, created.id, isolated.revision, WorkloadStatus::Running),
        Err(CoreError::Conflict(_))
    ));
    assert_eq!(store.get_workload(100)?, Some(isolated));

    store.update_workload_status(100, created.id, 2, WorkloadStatus::Stopped)?;
    let running = store.update_workload_status(100, created.id, 3, WorkloadStatus::Running)?;
    assert_eq!(running.revision, 4);
    Ok(())
}

#[test]
fn concurrent_status_updates_with_same_revision_have_one_winner() -> TestResult {
    let store = memory_store()?;
    store.put_project_quota(&quota("prod", 16, 32_768))?;
    let created = store.create_workload_checked(&sample_workload(100, "prod", 1, 1))?;
    let results = run_concurrently(16, |_| {
        store.update_workload_status(100, created.id, 1, WorkloadStatus::Running)
    })?;
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let stored = store.get_workload(100)?.ok_or("expected workload")?;
    assert_eq!(stored.revision, 2);
    Ok(())
}

#[test]
fn jit_ticket_is_consumed_exactly_once_under_contention() -> TestResult {
    let store = memory_store()?;
    for round in 0..100 {
        let ticket = pending_ticket("alice");
        store.create_jit_approval(&ticket)?;
        approve(&store, ticket.id, "bob")?;

        let results = run_concurrently(16, |_| consume(&store, ticket.id, NOW))?;
        let consumed = results.iter().filter(|result| result.is_ok()).count();
        assert_eq!(consumed, 1, "round {round}");
        assert!(
            results
                .iter()
                .all(|result| matches!(result, Ok(_) | Err(CoreError::JitApprovalRequired(_)))),
            "round {round}"
        );
        let stored = store
            .get_jit_approval(ticket.id)?
            .ok_or("expected stored ticket")?;
        assert_eq!(stored.status, JitApprovalStatus::Consumed);
    }
    Ok(())
}

#[test]
fn jit_consume_requires_matching_unexpired_approved_ticket() -> CoreResult<()> {
    let store = memory_store()?;
    let ticket = pending_ticket("alice");
    store.create_jit_approval(&ticket)?;
    // Not approved yet.
    assert!(matches!(
        consume(&store, ticket.id, NOW),
        Err(CoreError::JitApprovalRequired(_))
    ));
    approve(&store, ticket.id, "bob")?;

    assert!(matches!(
        store.consume_jit_approval(
            ticket.id,
            "mallory",
            "prod",
            "workload.delete",
            "vm/100",
            NOW
        ),
        Err(CoreError::Forbidden(_))
    ));
    for (project, action, target) in [
        ("dev", "workload.delete", "vm/100"),
        ("prod", "workload.stop", "vm/100"),
        ("prod", "workload.delete", "vm/101"),
    ] {
        assert!(matches!(
            store.consume_jit_approval(ticket.id, "alice", project, action, target, NOW),
            Err(CoreError::JitApprovalRequired(_))
        ));
    }
    // The expiry instant itself is already too late.
    assert!(matches!(
        consume(&store, ticket.id, EXPIRES),
        Err(CoreError::JitApprovalRequired(_))
    ));
    assert!(matches!(
        consume(&store, Uuid::new_v4(), NOW),
        Err(CoreError::NotFound(_))
    ));

    // None of the failed attempts used up the ticket.
    let consumed = consume(&store, ticket.id, NOW)?;
    assert_eq!(consumed.status, JitApprovalStatus::Consumed);
    assert_eq!(consumed.approved_by.as_deref(), Some("bob"));
    Ok(())
}

#[test]
fn jit_self_approval_is_forbidden_unless_allowed() -> CoreResult<()> {
    let store = memory_store()?;
    let ticket = pending_ticket("alice");
    store.create_jit_approval(&ticket)?;
    for actor in ["alice", "Alice", " ALICE "] {
        assert!(
            matches!(
                approve(&store, ticket.id, actor),
                Err(CoreError::Forbidden(_))
            ),
            "{actor:?}"
        );
    }
    let stored = store.get_jit_approval(ticket.id)?;
    assert_eq!(stored, Some(ticket.clone()));

    let approved = store.transition_jit_approval(
        ticket.id,
        JitApprovalStatus::Pending,
        JitApprovalStatus::Approved,
        "alice",
        true,
        NOW,
    )?;
    assert_eq!(approved.approved_by.as_deref(), Some("alice"));
    Ok(())
}

#[test]
fn concurrent_jit_decisions_have_one_winner() -> TestResult {
    let store = memory_store()?;
    for round in 0..25 {
        let ticket = pending_ticket("alice");
        store.create_jit_approval(&ticket)?;
        let results = run_concurrently(16, |index| {
            let to = if index % 2 == 0 {
                JitApprovalStatus::Approved
            } else {
                JitApprovalStatus::Denied
            };
            store.transition_jit_approval(
                ticket.id,
                JitApprovalStatus::Pending,
                to,
                &format!("admin-{index}"),
                false,
                NOW,
            )
        })?;
        let winners: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
        assert_eq!(winners.len(), 1, "round {round}");
        assert_eq!(
            store.get_jit_approval(ticket.id)?.as_ref(),
            winners.first().copied()
        );
    }
    Ok(())
}

#[test]
fn jit_lifecycle_rejects_invalid_creation_and_transitions() -> CoreResult<()> {
    let store = memory_store()?;
    let ticket = pending_ticket("alice");
    store.create_jit_approval(&ticket)?;
    assert!(matches!(
        store.create_jit_approval(&ticket),
        Err(CoreError::Conflict(_))
    ));
    let mut pre_approved = pending_ticket("alice");
    pre_approved.status = JitApprovalStatus::Approved;
    assert!(matches!(
        store.create_jit_approval(&pre_approved),
        Err(CoreError::Validation(_))
    ));

    let transition =
        |from, to, now| store.transition_jit_approval(ticket.id, from, to, "bob", false, now);
    use JitApprovalStatus::{Approved, Consumed, Expired, Pending};
    // Consumption must go through `consume_jit_approval`, and tickets never return to pending.
    assert!(matches!(
        transition(Pending, Consumed, NOW),
        Err(CoreError::Validation(_))
    ));
    assert!(matches!(
        transition(Approved, Pending, NOW),
        Err(CoreError::Validation(_))
    ));
    assert!(matches!(
        transition(Pending, Approved, EXPIRES),
        Err(CoreError::Conflict(_))
    ));
    assert!(matches!(
        transition(Pending, Expired, NOW),
        Err(CoreError::Conflict(_))
    ));
    assert_eq!(transition(Pending, Expired, EXPIRES)?.status, Expired);
    assert!(matches!(
        transition(Pending, Approved, NOW),
        Err(CoreError::Conflict(_))
    ));
    Ok(())
}

#[test]
fn wrong_vault_passphrase_is_rejected_at_open() -> TestResult {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("state.redb");
    drop(RedbStateStore::open(&db_path, test_cipher()?)?);

    let wrong = RedbStateStore::open(&db_path, cipher_with("another-passphrase")?);
    assert!(matches!(wrong, Err(CoreError::Crypto(_))));
    drop(wrong);

    // Different KDF cost with the right passphrase still opens.
    let stronger = VaultCipher::with_params(
        "test-vault-passphrase",
        VaultArgon2Params {
            m_cost_kib: 2048,
            t_cost: 1,
            p_cost: 1,
        },
    )?;
    let store = RedbStateStore::open(&db_path, stronger)?;

    // A removed sentinel must not be recreated for whichever passphrase comes next.
    let write_txn = store.db.begin_write()?;
    write_txn
        .open_table(VAULT_META_TABLE)?
        .remove(VAULT_SENTINEL_KEY)?;
    write_txn.commit()?;
    drop(store);
    assert!(matches!(
        RedbStateStore::open(&db_path, cipher_with("another-passphrase")?),
        Err(CoreError::Crypto(_))
    ));
    Ok(())
}

#[test]
fn unsupported_or_missing_schema_version_is_rejected() -> TestResult {
    let dir = tempfile::tempdir()?;
    let future_path = dir.path().join("future.redb");
    let legacy_path = dir.path().join("legacy.redb");
    for path in [&future_path, &legacy_path] {
        let store = RedbStateStore::open(path, test_cipher()?)?;
        store.put_project_quota(&quota("prod", 16, 32_768))?;
        let write_txn = store.db.begin_write()?;
        {
            let mut schema = write_txn.open_table(SCHEMA_META_TABLE)?;
            if path == &future_path {
                schema.insert(SCHEMA_VERSION_KEY, SCHEMA_VERSION + 1)?;
            } else {
                schema.remove(SCHEMA_VERSION_KEY)?;
                write_txn
                    .open_table(VAULT_META_TABLE)?
                    .remove(VAULT_SENTINEL_KEY)?;
            }
        }
        write_txn.commit()?;
    }
    for path in [&future_path, &legacy_path] {
        assert!(
            matches!(
                RedbStateStore::open(path, test_cipher()?),
                Err(CoreError::Storage(_))
            ),
            "{}",
            path.display()
        );
    }
    Ok(())
}

#[test]
fn tampered_secret_metadata_in_database_is_rejected() -> TestResult {
    let store = memory_store()?;
    let id = Uuid::new_v4();
    let key = id.to_string();
    let mutations: [fn(&mut EncryptedSecretRecord); 2] = [
        |record| record.entry.kind = SecretKind::SshKey,
        |record| record.entry.created_utc = "2030-01-01T00:00:00Z".to_owned(),
    ];
    for mutate in mutations {
        store.put_secret(&sample_secret(id), b"value")?;
        assert!(store.get_secret_plaintext(id)?.is_some());

        let write_txn = store.db.begin_write()?;
        {
            let mut table = write_txn.open_table(VAULT_SECRETS_TABLE)?;
            let mut record: EncryptedSecretRecord =
                read_json(&table, &key, "encrypted secret")?.ok_or("expected secret record")?;
            mutate(&mut record);
            table.insert(
                key.as_str(),
                serialize_json(&record, "encrypted secret")?.as_slice(),
            )?;
        }
        write_txn.commit()?;
        assert!(matches!(
            store.get_secret_plaintext(id),
            Err(CoreError::Crypto(_))
        ));
    }
    Ok(())
}

#[test]
fn totp_secret_is_encrypted_at_rest_and_bound_to_user() -> TestResult {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("state.redb");
    {
        let store = RedbStateStore::open(&db_path, test_cipher()?)?;
        store.create_user_checked(&sample_user("Raw-Marker-User")?)?;
        assert!(matches!(
            store.set_user_totp("raw-marker-user", &"A".repeat(24)),
            Err(CoreError::Validation(_))
        ));
        let user = store.set_user_totp("raw-marker-user", TOTP_SECRET)?;
        assert_eq!(user.token_version, 1);
        assert!(crate::UserPublicView::from(&user).mfa_enabled);
    }

    let raw = std::fs::read(&db_path)?;
    // The username proves the scan sees record contents.
    assert!(contains(&raw, b"raw-marker-user"));
    assert!(!contains(&raw, TOTP_SECRET.as_bytes()));

    let store = RedbStateStore::open(&db_path, test_cipher()?)?;
    let user = store
        .get_user("raw-marker-user")?
        .ok_or("expected stored user")?;
    let secret = store
        .decrypt_user_totp(&user)?
        .ok_or("expected TOTP secret")?;
    assert_eq!(secret.as_str(), TOTP_SECRET);

    let mut other_user = user.clone();
    other_user.username = "someone-else".to_owned();
    assert!(store.decrypt_user_totp(&other_user).is_err());
    let mut other_id = user;
    other_id.id = Uuid::new_v4();
    assert!(store.decrypt_user_totp(&other_id).is_err());
    Ok(())
}

#[test]
fn totp_counter_cannot_be_reused() -> TestResult {
    let store = memory_store()?;
    store.create_user_checked(&sample_user("admin")?)?;
    store.set_user_totp("admin", TOTP_SECRET)?;

    store.record_totp_used_counter("admin", 10)?;
    for counter in [10, 9] {
        assert!(matches!(
            store.record_totp_used_counter("ADMIN", counter),
            Err(CoreError::Unauthorized(_))
        ));
    }
    let results = run_concurrently(16, |_| store.record_totp_used_counter("admin", 11))?;
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);

    let user = store.set_user_totp("admin", TOTP_SECRET)?;
    assert_eq!(user.last_totp_counter, None);
    Ok(())
}

#[test]
fn users_are_case_insensitive_and_updates_invalidate_tokens() -> TestResult {
    let store = memory_store()?;
    let account = sample_user("Admin")?;
    let created = run_concurrently(8, |_| store.create_user_checked(&account))?;
    assert_eq!(created.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(matches!(
        store.create_user_checked(&sample_user("ADMIN")?),
        Err(CoreError::Conflict(_))
    ));
    let stored = store.get_user("aDmIn")?.ok_or("expected stored user")?;
    assert_eq!(stored.username, "admin");
    assert_eq!(store.get_user("")?, None);

    assert!(matches!(
        store.update_user_password("admin", "plaintext".to_owned(), true),
        Err(CoreError::Validation(_))
    ));
    let new_hash = hash_password_argon2id("another-password")?;
    let kept = store.update_user_password("Admin", new_hash.clone(), false)?;
    assert!(kept.must_change_password);
    let updated = store.update_user_password("Admin", new_hash.clone(), true)?;
    assert!(!updated.must_change_password);
    assert_eq!(updated.password_hash, new_hash);
    assert_eq!(updated.token_version, 2);

    let disabled = store.set_user_disabled("Admin", true)?;
    assert!(disabled.disabled);
    assert_eq!(disabled.token_version, 3);
    let projects = vec!["web".to_owned()];
    let changed = store.set_user_access("Admin", UserRole::Operator, projects.clone(), false)?;
    assert_eq!(changed.role, UserRole::Operator);
    assert_eq!(changed.allowed_projects, projects);
    assert!(!changed.disabled);
    store.set_user_totp("Admin", "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP")?;
    let reset = store.reset_user("Admin", new_hash.clone(), false)?;
    assert!(reset.must_change_password && reset.totp_secret_encrypted.is_some());
    let reset = store.reset_user("Admin", new_hash, true)?;
    assert!(reset.totp_secret_encrypted.is_none());
    assert_eq!(reset.token_version, 7);
    assert!(matches!(
        store.set_user_disabled("nobody", true),
        Err(CoreError::NotFound(_))
    ));
    Ok(())
}

#[cfg(unix)]
#[test]
fn state_files_are_private_on_unix() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir()?;
    let data_dir = dir.path().join("data");
    let db_path = data_dir.join("state.redb");
    let mode = |path: &Path| -> std::io::Result<u32> {
        Ok(std::fs::metadata(path)?.permissions().mode() & 0o777)
    };
    drop(RedbStateStore::open(&db_path, test_cipher()?)?);
    assert_eq!(mode(&data_dir)?, 0o700);
    assert_eq!(mode(&db_path)?, 0o600);

    // Permissions loosened later are tightened again.
    std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o644))?;
    drop(RedbStateStore::open(&db_path, test_cipher()?)?);
    assert_eq!(mode(&db_path)?, 0o600);
    Ok(())
}

fn vm_with(disk_gib: &[u32], vlan: Option<u16>) -> VmConfig {
    let mut vm = VmConfig::default();
    for size_gib in disk_gib {
        vm.disks.push(DiskSpec {
            id: vm.free_device_id("disk"),
            size_gib: *size_gib,
            pool: "local".to_owned(),
            bus: DiskBus::default(),
            source: None,
        });
    }
    if vlan.is_some() {
        vm.nics.push(NicSpec {
            id: "net0".to_owned(),
            mac: generate_mac(),
            model: NicModel::default(),
            network: NicNetwork::Bridge {
                bridge: "vmbr0".to_owned(),
                vlan,
            },
        });
    }
    vm
}

#[test]
fn quota_covers_storage_vlans_and_dynamic_memory() -> TestResult {
    let store = memory_store()?;
    // 500 GiB of storage and VLAN 10.
    store.put_project_quota(&quota("prod", 16, 8192))?;
    let create = |vmid: u32, vm: VmConfig| {
        let mut workload = sample_workload(vmid, "prod", 1, 1);
        workload.vm = Some(vm);
        store.create_workload_checked(&workload)
    };
    let first = create(100, vm_with(&[300, 100], Some(10)))?;
    let grown = VmConfig {
        dynamic_memory: Some(DynamicMemory {
            max_mib: 7170,
            target_mib: 1024,
        }),
        ..VmConfig::default()
    };
    for (vm, reason) in [
        (vm_with(&[101], None), "storage_gib"),
        (vm_with(&[1], Some(20)), "vlan 20"),
        (grown, "memory_mib"),
    ] {
        match create(101, vm) {
            Err(CoreError::QuotaExceeded { resource, .. }) => {
                assert!(resource.contains(reason), "{resource}");
            }
            other => return Err(format!("{reason} was not enforced: {other:?}").into()),
        }
    }

    // Growing is checked, shrinking works even above a quota that was lowered meanwhile.
    let update = |workload: &Workload, vm: VmConfig| {
        store.update_workload(100, workload.id, workload.revision, WorkloadChange::Vm(vm))
    };
    assert!(matches!(
        update(&first, vm_with(&[300, 100, 101], Some(10))),
        Err(CoreError::QuotaExceeded { .. })
    ));
    let mut lowered = quota("prod", 16, 8192);
    lowered.max_storage_gib = 50;
    lowered.allowed_vlans.clear();
    store.put_project_quota(&lowered)?;
    let shrunk = update(&first, vm_with(&[300], Some(10)))?;
    assert_eq!(shrunk.revision, first.revision + 1);
    assert!(matches!(
        update(&first, vm_with(&[], None)),
        Err(CoreError::Conflict(_))
    ));
    Ok(())
}

#[test]
fn workload_key_is_unique_and_dies_with_its_workload() -> TestResult {
    let store = memory_store()?;
    store.put_project_quota(&quota("prod", 16, 32_768))?;
    let workload = store.create_workload_checked(&sample_workload(100, "prod", 1, 1))?;
    assert!(matches!(
        store.workload_key(workload.id),
        Err(CoreError::NotFound(_))
    ));
    let key = store.create_workload_key(workload.id)?;
    assert_eq!(key.len(), 64);
    assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(*store.workload_key(workload.id)?, *key);
    assert!(matches!(
        store.create_workload_key(workload.id),
        Err(CoreError::Conflict(_))
    ));

    store.delete_workload_if(100, workload.id, "prod")?;
    assert!(matches!(
        store.workload_key(workload.id),
        Err(CoreError::NotFound(_))
    ));
    Ok(())
}

#[test]
fn version_1_database_is_upgraded_in_place() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.redb");
    let store = RedbStateStore::open(&path, test_cipher()?)?;
    store.put_project_quota(&quota("prod", 16, 32_768))?;
    let workload = store.create_workload_checked(&sample_workload(100, "prod", 1, 1))?;
    assert!(!String::from_utf8(serialize_json(&workload, "workload")?)?.contains("\"vm\""));
    let write_txn = store.db.begin_write()?;
    write_txn
        .open_table(SCHEMA_META_TABLE)?
        .insert(SCHEMA_VERSION_KEY, 1)?;
    write_txn.delete_table(WORKLOAD_KEYS_TABLE)?;
    write_txn.commit()?;
    drop(store);

    // A wrong passphrase must not upgrade anything.
    assert!(RedbStateStore::open(&path, cipher_with("another-passphrase")?).is_err());
    let store = RedbStateStore::open(&path, test_cipher()?)?;
    assert_eq!(store.get_workload(100)?, Some(workload.clone()));
    store.create_workload_key(workload.id)?;
    let version = store
        .db
        .begin_read()?
        .open_table(SCHEMA_META_TABLE)?
        .get(SCHEMA_VERSION_KEY)?
        .map(|guard| guard.value());
    assert_eq!(version, Some(SCHEMA_VERSION));
    Ok(())
}

fn network(name: &str, project: Option<&str>, address: Option<&str>) -> CoreResult<crate::Network> {
    Ok(crate::Network {
        name: name.to_owned(),
        project_id: project.map(str::to_owned),
        description: String::new(),
        segment: crate::Segment::Internal,
        vlan_aware: true,
        address: address.map(str::parse).transpose()?,
        nat: false,
        mtu: None,
        dhcp: None,
    })
}

fn connected_workload(vmid: u32, project: &str, bridge: &str, vlan: Option<u16>) -> Workload {
    let mut workload = sample_workload(vmid, project, 1, 1);
    workload.vm = Some(VmConfig {
        nics: vec![NicSpec {
            id: "net0".to_owned(),
            mac: generate_mac(),
            model: NicModel::Virtio,
            network: NicNetwork::Bridge {
                bridge: bridge.to_owned(),
                vlan,
            },
        }],
        ..VmConfig::default()
    });
    workload
}

#[test]
fn networks_belong_to_projects_and_stay_while_in_use() -> TestResult {
    let store = memory_store()?;
    store.put_project_quota(&quota("prod", 100, 102_400))?;
    store.put_project_quota(&quota("dev", 100, 102_400))?;
    store.put_network(&network("own", Some("prod"), Some("10.1.0.1/24"))?)?;
    store.put_network(&network("shared", None, None)?)?;
    assert!(
        store
            .put_network(&network("x1", Some("none"), None)?)
            .is_err()
    );
    assert!(
        store
            .put_network(&network("x1", None, Some("10.1.0.9/16"))?)
            .is_err()
    );

    let mut plain = network("plain", None, None)?;
    plain.vlan_aware = false;
    store.put_network(&plain)?;

    // A network of its own is not limited by VLAN quotas, everything else is.
    store.create_workload_checked(&connected_workload(100, "prod", "own", Some(77)))?;
    store.create_workload_checked(&connected_workload(101, "dev", "shared", None))?;
    store.create_workload_checked(&connected_workload(102, "dev", "vmbr0", Some(10)))?;
    for (project, bridge, vlan) in [
        ("dev", "own", None),
        ("dev", "shared", Some(77)),
        ("prod", "plain", Some(77)),
        ("dev", "vmbr0", None),
    ] {
        let workload = connected_workload(200, project, bridge, vlan);
        assert!(
            store.create_workload_checked(&workload).is_err(),
            "{bridge}"
        );
    }

    assert!(matches!(
        store.delete_network("own"),
        Err(CoreError::Conflict(_))
    ));
    assert!(
        store
            .put_network(&network("own", Some("dev"), None)?)
            .is_err()
    );
    let mut own = network("own", Some("prod"), None)?;
    store.put_network(&own)?;
    own.vlan_aware = false;
    assert!(store.put_network(&own).is_err(), "its VLAN is used");
    let user = store.get_workload(100)?.ok_or("missing")?;
    store.delete_workload_if(100, user.id, "prod")?;
    assert!(store.delete_network("own")?.is_some());
    assert!(store.delete_network("own")?.is_none());
    assert_eq!(store.list_networks()?.len(), 2);
    Ok(())
}

#[test]
fn tunnels_and_networks_do_not_get_in_each_others_way() -> TestResult {
    let store = memory_store()?;
    store.put_network(&network("lan1", None, Some("10.1.0.1/24"))?)?;
    let tunnel = |name: &str, address: &str, listen_port| -> CoreResult<crate::Tunnel> {
        Ok(crate::Tunnel {
            name: name.to_owned(),
            node: None,
            address: address.parse()?,
            listen_port,
            mtu: None,
            public_key: crate::generate_tunnel_keys().1,
            peers: Vec::new(),
        })
    };
    store.put_tunnel(&tunnel("mesh0", "10.9.0.1/24", 51820)?)?;
    store.put_tunnel(&tunnel("mesh0", "10.9.0.2/24", 51820)?)?;
    for (name, address, port) in [
        ("lan1", "10.8.0.1/24", 1),
        ("mesh1", "10.8.0.1/24", 51820),
        ("mesh1", "10.9.0.7/24", 1),
        ("mesh1", "10.1.0.7/24", 1),
    ] {
        assert!(store.put_tunnel(&tunnel(name, address, port)?).is_err());
    }
    assert!(store.put_network(&network("mesh0", None, None)?).is_err());
    assert!(
        store
            .put_network(&network("lan2", None, Some("10.9.0.9/24"))?)
            .is_err()
    );
    assert!(store.delete_tunnel("mesh0")?.is_some());
    assert!(store.list_tunnels()?.is_empty());
    Ok(())
}

#[test]
fn proxy_routes_are_unique_and_end_with_their_workload() -> TestResult {
    let store = memory_store()?;
    store.put_project_quota(&quota("prod", 100, 102_400))?;
    let workload = store.create_workload_checked(&sample_workload(100, "prod", 1, 1))?;
    let route = |project: &str, vmid, domain: Option<&str>, port: Option<u16>| crate::ProxyRoute {
        id: Uuid::new_v4(),
        project_id: project.to_owned(),
        vmid,
        port: 80,
        domain: domain.map(str::to_owned),
        https: false,
        tailnet: port.map(|port| crate::TailnetService { port, https: true }),
        target_address: None,
    };
    let first = route("prod", 100, Some("a.example.com"), Some(443));
    store.create_proxy_route(&first)?;
    store.create_proxy_route(&route("prod", 100, Some("b.example.com"), None))?;
    for refused in [
        route("prod", 100, Some("a.example.com"), None),
        route("prod", 100, None, Some(443)),
        route("dev", 100, Some("c.example.com"), None),
        route("prod", 101, Some("c.example.com"), None),
    ] {
        assert!(store.create_proxy_route(&refused).is_err(), "{refused:?}");
    }
    assert!(store.delete_proxy_route(first.id)?.is_some());
    assert_eq!(store.list_proxy_routes()?.len(), 1);
    store.delete_workload_if(100, workload.id, "prod")?;
    assert!(store.list_proxy_routes()?.is_empty());
    Ok(())
}

#[test]
fn host_secrets_are_encrypted_and_bound_to_their_name() -> TestResult {
    let store = memory_store()?;
    store.put_host_secret("tunnel/mesh0", b"private")?;
    let secret = store.host_secret("tunnel/mesh0")?.ok_or("missing")?;
    assert_eq!(secret.as_slice(), b"private");
    assert!(store.host_secret("tunnel/mesh1")?.is_none());
    store.delete_host_secret("tunnel/mesh0")?;
    assert!(store.host_secret("tunnel/mesh0")?.is_none());
    Ok(())
}
