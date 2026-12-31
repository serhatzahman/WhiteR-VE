//! In-process state that never reaches the store: login throttling, per-workload locks, bounded
//! Argon2 work, pending TOTP enrollments, WebSocket tickets, and counters.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::{OwnedMutexGuard, Semaphore};
use uuid::Uuid;
use whiter_core::{
    ContainerUsage, CoreResult, NodeStatus, StorageForecast, TerminalRequest, Traffic,
    hash_password_argon2id,
};
use zeroize::Zeroizing;

use crate::auth::Session;
use crate::backup::place::FarRepositories;
use crate::backup::recovery::Recoveries;
use crate::copies::Copies;
use crate::directory::DirectoryRuntime;
use crate::error::ApiError;
use crate::mail::MailRuntime;
use crate::migration::Migrations;
use crate::network::NetworkRuntime;
use crate::notices::NoticeRuntime;
use crate::orchestrator::Orchestrator;
use crate::passkeys::Challenge;
use crate::sso::SsoRuntime;
use crate::syslog::SyslogRuntime;
use crate::tasks::Tasks;
use crate::ups::UpsRuntime;

/// Each Argon2id run needs about 19 MiB, so this also bounds memory.
const MAX_CONCURRENT_ARGON2: usize = 4;
/// Every open console keeps a process and a few buffers.
const MAX_CONSOLES: usize = 64;
const ARGON2_QUEUE_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) const TOTP_ENROLLMENT_TTL: Duration = Duration::from_secs(600);
/// How long somebody has to answer with their passkey.
const PASSKEY_CHALLENGE_TTL: Duration = Duration::from_secs(300);
pub(crate) const WS_TICKET_TTL: Duration = Duration::from_secs(30);

pub(crate) struct RuntimeState {
    pub(crate) login_limiter: LoginLimiter,
    /// Separate from `crypto_permits` so a login flood cannot starve authenticated callers.
    pub(crate) login_permits: Arc<Semaphore>,
    pub(crate) crypto_permits: Arc<Semaphore>,
    /// Verified against when the user is unknown, so response time does not reveal that.
    pub(crate) dummy_password_hash: String,
    pub(crate) totp_enrollments: ExpiringMap<String, Zeroizing<String>>,
    pub(crate) passkey_challenges: ExpiringMap<String, Challenge>,
    pub(crate) ws_tickets: ExpiringMap<Uuid, Session>,
    pub(crate) console_tickets: ExpiringMap<Uuid, ConsoleTicket>,
    pub(crate) console_permits: Arc<Semaphore>,
    pub(crate) counters: Counters,
    pub(crate) disk_moves: DiskMoves,
    pub(crate) tasks: Arc<Tasks>,
    pub(crate) network: NetworkRuntime,
    pub(crate) migrations: Migrations,
    pub(crate) orchestrator: Orchestrator,
    pub(crate) copies: Copies,
    pub(crate) recoveries: Recoveries,
    pub(crate) far_repositories: FarRepositories,
    pub(crate) notices: NoticeRuntime,
    /// Held while network shares change.
    pub(crate) shares: tokio::sync::Mutex<()>,
    pub(crate) ups: UpsRuntime,
    pub(crate) mail: MailRuntime,
    pub(crate) syslog: SyslogRuntime,
    pub(crate) directory: DirectoryRuntime,
    pub(crate) computers: crate::computers::ComputerRuntime,
    /// Recovery plans that are being carried out.
    pub(crate) recovering: Mutex<std::collections::BTreeSet<uuid::Uuid>>,
    pub(crate) sso: SsoRuntime,
    pub(crate) started: Instant,
    last_status: Mutex<Option<NodeStatus>>,
    /// What each workload had used when it was last looked at.
    last_usages: Mutex<HashMap<Uuid, (Instant, ContainerUsage)>>,
    /// The same for the host.
    last_traffic: Mutex<Option<(Instant, Traffic)>>,
    /// When the history was last tidied up, in seconds since 1970.
    history_tidied: AtomicU64,
    /// By storage pool.
    forecasts: Mutex<BTreeMap<String, StorageForecast>>,
    /// Storage pools of this host that were not there when it started.
    missing_pools: Mutex<std::collections::BTreeSet<String>>,
    /// Updates of the operating system that were counted last.
    system_look: Mutex<crate::handlers::sysupdate::SystemLook>,
    workload_locks: WorkloadLocks,
}

impl RuntimeState {
    pub(crate) fn new() -> CoreResult<Self> {
        Ok(Self {
            login_limiter: LoginLimiter::default(),
            login_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_ARGON2)),
            crypto_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_ARGON2)),
            dummy_password_hash: hash_password_argon2id(&Uuid::new_v4().to_string())?,
            totp_enrollments: ExpiringMap::new(TOTP_ENROLLMENT_TTL),
            passkey_challenges: ExpiringMap::new(PASSKEY_CHALLENGE_TTL),
            ws_tickets: ExpiringMap::new(WS_TICKET_TTL),
            console_tickets: ExpiringMap::new(WS_TICKET_TTL),
            console_permits: Arc::new(Semaphore::new(MAX_CONSOLES)),
            counters: Counters::default(),
            disk_moves: DiskMoves::default(),
            tasks: Arc::default(),
            network: NetworkRuntime::default(),
            migrations: Migrations::default(),
            orchestrator: Orchestrator::default(),
            copies: Copies::default(),
            recoveries: Recoveries::default(),
            far_repositories: FarRepositories::default(),
            notices: NoticeRuntime::default(),
            shares: tokio::sync::Mutex::default(),
            ups: UpsRuntime::default(),
            mail: MailRuntime::default(),
            syslog: SyslogRuntime::default(),
            directory: DirectoryRuntime::default(),
            computers: crate::computers::ComputerRuntime::default(),
            recovering: Mutex::default(),
            sso: SsoRuntime::default(),
            started: Instant::now(),
            last_status: Mutex::default(),
            last_usages: Mutex::default(),
            last_traffic: Mutex::default(),
            history_tidied: AtomicU64::default(),
            forecasts: Mutex::default(),
            missing_pools: Mutex::default(),
            system_look: Mutex::default(),
            workload_locks: WorkloadLocks::default(),
        })
    }

    /// Serializes lifecycle operations on one `vmid`.
    pub(crate) async fn lock_workload(&self, vmid: u32) -> OwnedMutexGuard<()> {
        self.workload_locks.lock(vmid).await
    }

    pub(crate) fn last_status(&self) -> Option<NodeStatus> {
        lock(&self.last_status).clone()
    }

    pub(crate) fn note_status(&self, status: &NodeStatus) {
        *lock(&self.last_status) = Some(status.clone());
    }

    /// Load in percent of one CPU and bytes per second since the last call. `None` the first
    /// time.
    pub(crate) fn rates(&self, workload: Uuid, usage: ContainerUsage) -> Option<(f32, Traffic)> {
        let now = Instant::now();
        let last = lock(&self.last_usages).insert(workload, (now, usage));
        let (since, before) = last?;
        let elapsed = now.duration_since(since).as_secs_f64();
        // The counter starts again with the workload.
        let used = usage.cpu_usec.checked_sub(before.cpu_usec)? as f64;
        let traffic = usage.traffic.per_second(before.traffic, elapsed);
        (elapsed > 0.0).then(|| ((used / elapsed / 10_000.0) as f32, traffic))
    }

    pub(crate) fn forget_other_usages(&self, present: &[Uuid]) {
        lock(&self.last_usages).retain(|id, _| present.contains(id));
    }

    /// Bytes per second that the host moved since the last call. `None` the first time.
    pub(crate) fn host_rate(&self, traffic: Traffic) -> Option<Traffic> {
        let now = Instant::now();
        let last = lock(&self.last_traffic).replace((now, traffic));
        let (since, before) = last?;
        Some(traffic.per_second(before, now.duration_since(since).as_secs_f64()))
    }

    /// Whether tidying up is due. From then on it counts as done.
    pub(crate) fn is_history_untidy(&self, now: u64, interval: u64) -> bool {
        let last = self.history_tidied.load(Ordering::Relaxed);
        let is_due = now.abs_diff(last) >= interval;
        if is_due {
            self.history_tidied.store(now, Ordering::Relaxed);
        }
        is_due
    }

    pub(crate) fn system_look(
        &self,
    ) -> std::sync::MutexGuard<'_, crate::handlers::sysupdate::SystemLook> {
        lock(&self.system_look)
    }

    pub(crate) fn note_missing_pools(&self, pools: std::collections::BTreeSet<String>) {
        *lock(&self.missing_pools) = pools;
    }

    pub(crate) fn missing_pools(&self) -> std::collections::BTreeSet<String> {
        lock(&self.missing_pools).clone()
    }

    pub(crate) fn note_forecasts(&self, forecasts: BTreeMap<String, StorageForecast>) {
        *lock(&self.forecasts) = forecasts;
    }

    pub(crate) fn forecast(&self, pool: &str) -> Option<StorageForecast> {
        lock(&self.forecasts).get(pool).copied()
    }

    /// Whether a lifecycle operation is running.
    pub(crate) fn is_busy(&self, vmid: u32) -> bool {
        self.try_lock_workload(vmid).is_none()
    }

    /// Takes the lock only if no lifecycle operation is running or waiting.
    pub(crate) fn try_lock_workload(&self, vmid: u32) -> Option<OwnedMutexGuard<()>> {
        self.workload_locks.entry(vmid).try_lock_owned().ok()
    }
}

/// Runs CPU-heavy work on the blocking pool while holding one of `permits`.
pub(crate) async fn run_blocking<T, F>(permits: &Arc<Semaphore>, work: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ApiError> + Send + 'static,
{
    let permit = tokio::time::timeout(ARGON2_QUEUE_TIMEOUT, Arc::clone(permits).acquire_owned())
        .await
        .map_err(|_| ApiError::TooManyRequests {
            retry_after_secs: ARGON2_QUEUE_TIMEOUT.as_secs(),
        })?
        .map_err(|err| ApiError::Internal(format!("Argon2 semaphore closed: {err}")))?;
    // The permit moves into the task: a cancelled request must not free it while Argon2 runs.
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|err| ApiError::Internal(format!("blocking task failed: {err}")))?
}

/// Runs `operation` to completion even if the client disconnects, so a mutation cannot stop
/// between the hypervisor, the store, and the audit log.
pub(crate) async fn detached<T, F>(operation: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    tokio::spawn(operation)
        .await
        .map_err(|err| ApiError::Internal(format!("request task failed: {err}")))?
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Every critical section below leaves the maps consistent, so poisoning carries no meaning.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct WorkloadLocks {
    locks: Mutex<HashMap<u32, Arc<tokio::sync::Mutex<()>>>>,
}

impl WorkloadLocks {
    async fn lock(&self, vmid: u32) -> OwnedMutexGuard<()> {
        self.entry(vmid).lock_owned().await
    }

    fn entry(&self, vmid: u32) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = lock(&self.locks);
        // Holders and waiters keep a second reference; anything else is no longer in use.
        locks.retain(|_, entry| Arc::strong_count(entry) > 1);
        Arc::clone(locks.entry(vmid).or_default())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DiskMoveState {
    /// Being set up or, for a stopped workload, copied in one go.
    Starting,
    Mirroring,
    Completed,
    Failed,
    Cancelled,
}

impl DiskMoveState {
    fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Mirroring)
    }
}

/// Current or last move of a disk. Lost on restart, like the move itself.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct DiskMove {
    #[serde(skip)]
    pub(crate) id: Uuid,
    pub(crate) disk_id: String,
    pub(crate) target_pool: String,
    pub(crate) state: DiskMoveState,
    pub(crate) done_bytes: u64,
    pub(crate) total_bytes: u64,
}

#[derive(Default)]
pub(crate) struct DiskMoves {
    moves: Mutex<HashMap<(Uuid, String), DiskMove>>,
}

impl DiskMoves {
    /// Registers a move unless the disk is already being moved.
    pub(crate) fn begin(
        &self,
        workload_id: Uuid,
        disk_id: &str,
        target_pool: &str,
    ) -> Option<DiskMove> {
        let mut moves = lock(&self.moves);
        let key = (workload_id, disk_id.to_owned());
        if moves.get(&key).is_some_and(|last| last.state.is_active()) {
            return None;
        }
        let started = DiskMove {
            id: Uuid::new_v4(),
            disk_id: disk_id.to_owned(),
            target_pool: target_pool.to_owned(),
            state: DiskMoveState::Starting,
            done_bytes: 0,
            total_bytes: 0,
        };
        moves.insert(key, started.clone());
        Some(started)
    }

    pub(crate) fn get(&self, workload_id: Uuid, disk_id: &str) -> Option<DiskMove> {
        lock(&self.moves)
            .get(&(workload_id, disk_id.to_owned()))
            .cloned()
    }

    /// Applies `change` to `started` if it is still the current move of its disk and active.
    /// Returns whether it was.
    pub(crate) fn update(
        &self,
        workload_id: Uuid,
        started: &DiskMove,
        change: impl FnOnce(&mut DiskMove),
    ) -> bool {
        lock(&self.moves)
            .get_mut(&(workload_id, started.disk_id.clone()))
            .filter(|current| current.id == started.id && current.state.is_active())
            .map(change)
            .is_some()
    }

    pub(crate) fn is_active(&self, workload_id: Uuid, disk_id: &str) -> bool {
        self.get(workload_id, disk_id)
            .is_some_and(|last| last.state.is_active())
    }

    pub(crate) fn forget_workload(&self, workload_id: Uuid) {
        lock(&self.moves).retain(|(id, _), _| *id != workload_id);
    }
}

/// Map whose entries disappear after a fixed time to live.
pub(crate) struct ExpiringMap<K, V> {
    ttl: Duration,
    entries: Mutex<HashMap<K, (Instant, V)>>,
}

impl<K: Eq + std::hash::Hash, V: Clone> ExpiringMap<K, V> {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn insert(&self, key: K, value: V) {
        let now = Instant::now();
        let mut entries = lock(&self.entries);
        entries.retain(|_, (created, _)| now.duration_since(*created) < self.ttl);
        entries.insert(key, (now, value));
    }

    pub(crate) fn get(&self, key: &K) -> Option<V> {
        lock(&self.entries)
            .get(key)
            .filter(|(created, _)| created.elapsed() < self.ttl)
            .map(|(_, value)| value.clone())
    }

    pub(crate) fn count(&self, wanted: impl Fn(&V) -> bool) -> usize {
        let entries = lock(&self.entries);
        let current = entries
            .values()
            .filter(|(created, _)| created.elapsed() < self.ttl);
        current.filter(|(_, value)| wanted(value)).count()
    }

    /// Removes the entry, so each one can be taken only once.
    pub(crate) fn take(&self, key: &K) -> Option<V> {
        lock(&self.entries)
            .remove(key)
            .filter(|(created, _)| created.elapsed() < self.ttl)
            .map(|(_, value)| value)
    }
}

/// Permission to open one console, which has already been approved and audited.
#[derive(Debug, Clone)]
pub(crate) struct ConsoleTicket {
    pub(crate) session: Session,
    pub(crate) vmid: u32,
    pub(crate) workload_id: Uuid,
    pub(crate) console: Console,
}

#[derive(Debug, Clone)]
pub(crate) enum Console {
    Terminal(TerminalRequest),
    /// Screen of a VM, with its keyboard and mouse.
    Display,
}

#[derive(Default)]
pub(crate) struct Counters {
    auth_failures: AtomicU64,
    jit_consumptions: AtomicU64,
}

impl Counters {
    pub(crate) fn auth_failure(&self) {
        self.auth_failures.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn jit_consumption(&self) {
        self.jit_consumptions.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn auth_failures(&self) -> u64 {
        self.auth_failures.load(Ordering::Relaxed)
    }

    pub(crate) fn jit_consumptions(&self) -> u64 {
        self.jit_consumptions.load(Ordering::Relaxed)
    }
}

const FREE_ATTEMPTS: u32 = 5;
const BASE_LOCKOUT: Duration = Duration::from_secs(30);
const MAX_LOCKOUT: Duration = Duration::from_secs(900);
const MAX_TRACKED_LOGINS: usize = 10_000;

/// Password attempts are throttled per client address and account. Including the address keeps an
/// attacker from locking the account's owner out.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct LoginKey {
    ip: Option<IpAddr>,
    /// `None` for names that can never belong to an account.
    username: Option<String>,
}

impl LoginKey {
    pub(crate) fn new(ip: Option<IpAddr>, username: Option<&str>) -> Self {
        Self {
            ip: ip.map(|addr| match addr.to_canonical() {
                // One IPv6 client usually controls a whole /64.
                IpAddr::V6(v6) => {
                    let prefix = u128::from(v6) & (u128::MAX << 64);
                    IpAddr::V6(Ipv6Addr::from(prefix))
                }
                v4 => v4,
            }),
            username: username.map(str::to_owned),
        }
    }
}

struct LoginAttempts {
    count: u32,
    last: Instant,
    blocked_until: Option<Instant>,
}

/// Allows a few attempts, then blocks for a period that doubles with every further failure.
#[derive(Default)]
pub(crate) struct LoginLimiter {
    attempts: Mutex<HashMap<LoginKey, LoginAttempts>>,
}

impl LoginLimiter {
    /// Counts an attempt before it is evaluated, so parallel requests cannot outrun the limit.
    /// [`LoginLimiter::reset`] takes it back after a success.
    pub(crate) fn begin(&self, key: &LoginKey) -> Result<(), ApiError> {
        self.begin_at(key, Instant::now())
    }

    pub(crate) fn reset(&self, key: &LoginKey) {
        lock(&self.attempts).remove(key);
    }

    fn begin_at(&self, key: &LoginKey, now: Instant) -> Result<(), ApiError> {
        let mut attempts = lock(&self.attempts);
        if !attempts.contains_key(key) && attempts.len() >= MAX_TRACKED_LOGINS {
            evict(&mut attempts, now);
        }
        let entry = attempts
            .entry(key.clone())
            .or_insert_with(|| LoginAttempts {
                count: 0,
                last: now,
                blocked_until: None,
            });
        if let Some(until) = entry.blocked_until
            && until > now
        {
            return Err(ApiError::TooManyRequests {
                retry_after_secs: until.duration_since(now).as_secs().saturating_add(1),
            });
        }
        if is_stale(entry, now) {
            entry.count = 0;
        }
        entry.count = entry.count.saturating_add(1);
        entry.last = now;
        entry.blocked_until = entry
            .count
            .checked_sub(FREE_ATTEMPTS)
            .map(|excess| now + lockout_duration(excess));
        Ok(())
    }
}

fn lockout_duration(excess: u32) -> Duration {
    BASE_LOCKOUT
        .saturating_mul(2u32.saturating_pow(excess))
        .min(MAX_LOCKOUT)
}

/// Failures are forgotten after a quiet period longer than any lockout.
fn is_stale(entry: &LoginAttempts, now: Instant) -> bool {
    now.duration_since(entry.last) > MAX_LOCKOUT.saturating_mul(2)
}

fn evict(attempts: &mut HashMap<LoginKey, LoginAttempts>, now: Instant) {
    attempts.retain(|_, entry| !is_stale(entry, now));
    if attempts.len() >= MAX_TRACKED_LOGINS
        && let Some(oldest) = attempts
            .iter()
            .min_by_key(|(_, entry)| entry.last)
            .map(|(key, _)| key.clone())
    {
        attempts.remove(&oldest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retry_after(result: Result<(), ApiError>) -> Option<u64> {
        match result {
            Err(ApiError::TooManyRequests { retry_after_secs }) => Some(retry_after_secs),
            _ => None,
        }
    }

    #[test]
    fn login_lockout_grows_and_resets() {
        let limiter = LoginLimiter::default();
        let key = LoginKey::new(None, Some("admin"));
        let start = Instant::now();
        for _ in 0..FREE_ATTEMPTS {
            assert!(limiter.begin_at(&key, start).is_ok());
        }
        assert_eq!(retry_after(limiter.begin_at(&key, start)), Some(31));

        let later = start + BASE_LOCKOUT;
        assert!(limiter.begin_at(&key, later).is_ok());
        assert_eq!(retry_after(limiter.begin_at(&key, later)), Some(61));

        // Another address or account is unaffected.
        let other = LoginKey::new(Some(IpAddr::from([203, 0, 113, 9])), Some("admin"));
        assert!(limiter.begin_at(&other, later).is_ok());
        assert!(
            limiter
                .begin_at(&LoginKey::new(None, Some("root")), later)
                .is_ok()
        );

        limiter.reset(&key);
        assert!(limiter.begin_at(&key, later).is_ok());
        assert_eq!(lockout_duration(40), MAX_LOCKOUT);
    }

    #[test]
    fn login_key_groups_ipv6_prefix_and_mapped_ipv4() -> Result<(), std::net::AddrParseError> {
        let key = |addr: &str| {
            addr.parse()
                .map(|ip: IpAddr| LoginKey::new(Some(ip), Some("a")))
        };
        assert_eq!(key("2001:db8::1")?, key("2001:db8::ffff:2")?);
        assert_ne!(key("2001:db8::1")?, key("2001:db8:0:1::1")?);
        assert_eq!(key("::ffff:192.0.2.1")?, key("192.0.2.1")?);
        Ok(())
    }

    #[test]
    fn expiring_map_entries_are_single_use_and_time_limited() {
        let map = ExpiringMap::new(Duration::from_secs(60));
        map.insert(1, "a");
        assert_eq!(map.get(&1), Some("a"));
        assert_eq!(map.take(&1), Some("a"));
        assert_eq!(map.take(&1), None);

        let expired = ExpiringMap::new(Duration::ZERO);
        expired.insert(1, "a");
        assert_eq!(expired.get(&1), None);
        assert_eq!(expired.take(&1), None);
    }

    #[test]
    fn unused_workload_locks_are_dropped() -> Result<(), std::io::Error> {
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        runtime.block_on(async {
            let locks = WorkloadLocks::default();
            let held = locks.lock(100).await;
            for vmid in 101..200 {
                drop(locks.lock(vmid).await);
            }
            assert!(lock(&locks.locks).len() <= 2);
            assert!(lock(&locks.locks).contains_key(&100));
            drop(held);
        });
        Ok(())
    }
}
