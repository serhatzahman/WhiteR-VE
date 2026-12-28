//! What the host and its workloads used over the past year.
//!
//! Every host keeps its own, in a database of its own: it changes every minute, and losing it
//! would do no harm, so the other hosts of a cluster do not get a copy.
//!
//! Points become coarser with their age. Those of the coarser levels are calculated again from
//! the finer ones whenever there is a new one, so a restart in between changes nothing.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use redb::backends::InMemoryBackend;
use redb::{Database, Durability, ReadableTable, Table, TableDefinition};
use serde::{Deserialize, Serialize};

use crate::{CoreError, CoreResult};

/// What is stored about the host itself.
pub const HOST_SERIES: &str = "host";

/// What is stored about a storage pool. Names of pools contain no slash.
pub fn pool_series(pool: &str) -> String {
    format!("pool/{pool}")
}

/// Series, level, and when the time that a point covers began.
type Key = (&'static str, u8, u64);
const POINTS: TableDefinition<Key, &[u8]> = TableDefinition::new("points");

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
const FIELDS: usize = 9;

struct Level {
    /// Seconds that a point covers. A multiple of the one of the level before.
    step: u64,
    /// Seconds after which points are deleted.
    kept: u64,
}

const LEVELS: [Level; 3] = [
    Level {
        step: MINUTE,
        kept: 25 * HOUR,
    },
    Level {
        step: 30 * MINUTE,
        kept: 32 * DAY,
    },
    Level {
        step: DAY,
        kept: 370 * DAY,
    },
];

/// Bytes in total, or per second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Traffic {
    pub disk_read: u64,
    pub disk_written: u64,
    /// Seen from the workload, or from the host.
    pub net_received: u64,
    pub net_sent: u64,
}

impl Traffic {
    /// Bytes per second between two totals. Counters that started again count as unchanged.
    pub fn per_second(self, before: Self, secs: f64) -> Self {
        let rate = |now: u64, before: u64| {
            let bytes = now.saturating_sub(before) as f64;
            if secs > 0.0 { (bytes / secs) as u64 } else { 0 }
        };
        Self {
            disk_read: rate(self.disk_read, before.disk_read),
            disk_written: rate(self.disk_written, before.disk_written),
            net_received: rate(self.net_received, before.net_received),
            net_sent: rate(self.net_sent, before.net_sent),
        }
    }
}

/// How far back to look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryRange {
    Hour,
    #[default]
    Day,
    Week,
    Month,
    Year,
}

impl HistoryRange {
    pub const ALL: [Self; 5] = [Self::Hour, Self::Day, Self::Week, Self::Month, Self::Year];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
        }
    }

    pub fn secs(self) -> u64 {
        match self {
            Self::Hour => HOUR,
            Self::Day => DAY,
            Self::Week => 7 * DAY,
            Self::Month => 30 * DAY,
            Self::Year => 365 * DAY,
        }
    }

    /// Seconds that each point covers.
    pub fn step_secs(self) -> u64 {
        match self {
            Self::Hour => MINUTE,
            Self::Day => 5 * MINUTE,
            Self::Week => 30 * MINUTE,
            Self::Month => 2 * HOUR,
            Self::Year => DAY,
        }
    }

    fn level(self) -> usize {
        match self {
            Self::Hour | Self::Day => 0,
            Self::Week | Self::Month => 1,
            Self::Year => 2,
        }
    }
}

/// Averages over some time. What could not be measured is missing.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct HistoryPoint {
    /// When that time began, in seconds since 1970.
    pub at: u64,
    /// Of the whole host, or for a workload of one CPU, so that it can exceed 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<f32>,
    /// The highest load that lasted for a few seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_max_pct: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<f32>,
    /// Bytes per second, like the next three.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_read: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_written: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_received: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_sent: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watts: Option<f32>,
    /// What a storage pool contains, in GiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_gib: Option<f32>,
}

impl HistoryPoint {
    pub fn new(
        at: u64,
        cpu_pct: f32,
        memory_mib: u64,
        traffic: Option<Traffic>,
        watts: Option<f32>,
    ) -> Self {
        let rate = |field: fn(&Traffic) -> u64| traffic.as_ref().map(|known| field(known) as f32);
        Self {
            at,
            cpu_pct: Some(cpu_pct),
            cpu_max_pct: Some(cpu_pct),
            memory_mib: Some(memory_mib as f32),
            disk_read: rate(|traffic| traffic.disk_read),
            disk_written: rate(|traffic| traffic.disk_written),
            net_received: rate(|traffic| traffic.net_received),
            net_sent: rate(|traffic| traffic.net_sent),
            watts,
            storage_gib: None,
        }
    }

    /// Of a storage pool.
    pub fn of_storage(at: u64, used_bytes: u64) -> Self {
        const GIB: f64 = (1u64 << 30) as f64;
        Self {
            at,
            storage_gib: Some((used_bytes as f64 / GIB) as f32),
            ..Self::default()
        }
    }

    fn values(&self) -> [Option<f32>; FIELDS] {
        [
            self.cpu_pct,
            self.cpu_max_pct,
            self.memory_mib,
            self.disk_read,
            self.disk_written,
            self.net_received,
            self.net_sent,
            self.watts,
            self.storage_gib,
        ]
    }

    fn from_values(at: u64, values: [Option<f32>; FIELDS]) -> Self {
        let [
            cpu_pct,
            cpu_max_pct,
            memory_mib,
            disk_read,
            disk_written,
            net_received,
            net_sent,
            watts,
            storage_gib,
        ] = values;
        Self {
            at,
            cpu_pct,
            cpu_max_pct,
            memory_mib,
            disk_read,
            disk_written,
            net_received,
            net_sent,
            watts,
            storage_gib,
        }
    }

    fn encode(&self) -> Vec<u8> {
        let values = self.values().into_iter();
        values
            .flat_map(|value| value.unwrap_or(f32::NAN).to_le_bytes())
            .collect()
    }

    /// Fields that a later version adds or that an earlier one did not have do no harm.
    fn decode(at: u64, bytes: &[u8]) -> Self {
        let mut values = [None; FIELDS];
        for (value, bytes) in values.iter_mut().zip(bytes.as_chunks().0) {
            *value = Some(f32::from_le_bytes(*bytes)).filter(|value| value.is_finite());
        }
        Self::from_values(at, values)
    }
}

/// Merges points into ones that cover `step` seconds each.
pub fn condense(points: impl IntoIterator<Item = HistoryPoint>, step: u64) -> Vec<HistoryPoint> {
    let mut slots: BTreeMap<u64, Sums> = BTreeMap::new();
    for point in points {
        slots
            .entry(start_of(point.at, step))
            .or_default()
            .add(&point);
    }
    slots.iter().map(|(at, sums)| sums.point(*at)).collect()
}

fn start_of(at: u64, step: u64) -> u64 {
    at - at % step.max(1)
}

#[derive(Default)]
struct Sums {
    sums: [f64; FIELDS],
    counts: [u32; FIELDS],
    cpu_max_pct: Option<f32>,
}

impl Sums {
    fn add(&mut self, point: &HistoryPoint) {
        for (index, value) in point.values().into_iter().enumerate() {
            if let (Some(value), Some(sum), Some(count)) =
                (value, self.sums.get_mut(index), self.counts.get_mut(index))
            {
                *sum += f64::from(value);
                *count += 1;
            }
        }
        let known = self.cpu_max_pct.into_iter().chain(point.cpu_max_pct);
        self.cpu_max_pct = known.reduce(f32::max);
    }

    fn point(&self, at: u64) -> HistoryPoint {
        let mut values = [None; FIELDS];
        for ((value, sum), count) in values.iter_mut().zip(self.sums).zip(self.counts) {
            *value = (count > 0).then(|| (sum / f64::from(count)) as f32);
        }
        HistoryPoint {
            cpu_max_pct: self.cpu_max_pct,
            ..HistoryPoint::from_values(at, values)
        }
    }
}

/// Answer to the question for the history of something.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HistoryView {
    pub range: HistoryRange,
    /// Seconds that each point covers. Where the next one is further away, nothing was running
    /// or nobody was measuring.
    pub step_secs: u64,
    /// The time looked at, in seconds since 1970.
    pub since: u64,
    pub until: u64,
    pub points: Vec<HistoryPoint>,
}

pub struct History {
    db: Database,
    recent: Mutex<Recent>,
}

/// What is not in the database yet.
#[derive(Default)]
struct Recent {
    /// The current minute.
    open: BTreeMap<String, (u64, Sums)>,
    closed: Vec<(String, HistoryPoint)>,
}

impl History {
    /// Blocks, like everything else here except for [`Self::note`].
    pub fn open(path: &Path) -> CoreResult<Self> {
        let db = Database::create(path).map_err(error("open the history"))?;
        Self::with_database(db)
    }

    /// Keeps everything in memory.
    pub fn in_memory() -> CoreResult<Self> {
        let db = Database::builder()
            .create_with_backend(InMemoryBackend::new())
            .map_err(error("create the history"))?;
        Self::with_database(db)
    }

    fn with_database(db: Database) -> CoreResult<Self> {
        let history = Self {
            db,
            recent: Mutex::default(),
        };
        history.change(|_| Ok(()))?;
        Ok(history)
    }

    /// Takes a measurement. Returns whether there is something to [save](Self::save).
    pub fn note(&self, series: &str, sample: &HistoryPoint) -> bool {
        let minute = start_of(sample.at, MINUTE);
        let mut recent = self.recent();
        let Recent { open, closed } = &mut *recent;
        // Also those of workloads that have ended.
        open.retain(|series, (at, sums)| {
            if *at != minute {
                closed.push((series.clone(), sums.point(*at)));
            }
            *at == minute
        });
        let (_, sums) = open
            .entry(series.to_owned())
            .or_insert_with(|| (minute, Sums::default()));
        sums.add(sample);
        !closed.is_empty()
    }

    /// Writes down all minutes that are over.
    pub fn save(&self) -> CoreResult<()> {
        let closed = std::mem::take(&mut self.recent().closed);
        if closed.is_empty() {
            return Ok(());
        }
        self.change(|table| {
            for (series, point) in &closed {
                put(table, series, 0, point)?;
                for (level, (finer, coarser)) in
                    LEVELS.iter().zip(LEVELS.iter().skip(1)).enumerate()
                {
                    let level = level as u8;
                    let start = start_of(point.at, coarser.step);
                    // A slot is shorter than the points of the finer level are kept.
                    debug_assert!(finer.kept > coarser.step);
                    let covered = read(table, series, level, start, start + coarser.step)?;
                    for merged in condense(covered, coarser.step) {
                        put(table, series, level + 1, &merged)?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Deletes what is too old, and everything about series that `is_known` does not know.
    pub fn tidy(&self, now: u64, is_known: impl Fn(&str) -> bool) -> CoreResult<()> {
        self.change(|table| {
            table
                .retain(|(series, level, at), _| {
                    let level = LEVELS.get(usize::from(level));
                    is_known(series)
                        && level.is_some_and(|level| at.saturating_add(level.kept) > now)
                })
                .map_err(error("tidy the history"))
        })
    }

    pub fn view(&self, series: &str, range: HistoryRange, now: u64) -> CoreResult<HistoryView> {
        let step = range.step_secs();
        // Whole slots only, so that the last one is the one that is still going on.
        let until = start_of(now, step) + step;
        let since = until.saturating_sub(range.secs());
        let read_txn = self.db.begin_read().map_err(error("read the history"))?;
        let table = read_txn
            .open_table(POINTS)
            .map_err(error("read the history"))?;
        let points = read(&table, series, range.level() as u8, since, until)?;
        Ok(HistoryView {
            range,
            step_secs: step,
            since,
            until,
            points: condense(points, step),
        })
    }

    fn recent(&self) -> MutexGuard<'_, Recent> {
        // Nothing here is ever left half done.
        self.recent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(
        &self,
        apply: impl FnOnce(&mut Table<'_, Key, &'static [u8]>) -> CoreResult<()>,
    ) -> CoreResult<()> {
        let mut txn = self.db.begin_write().map_err(error("change the history"))?;
        // Losing the last minutes in a power failure is better than waiting for the disk.
        txn.set_durability(Durability::Eventual);
        {
            let mut table = txn
                .open_table(POINTS)
                .map_err(error("change the history"))?;
            apply(&mut table)?;
        }
        txn.commit().map_err(error("change the history"))
    }
}

fn put(
    table: &mut Table<'_, Key, &'static [u8]>,
    series: &str,
    level: u8,
    point: &HistoryPoint,
) -> CoreResult<()> {
    table
        .insert((series, level, point.at), point.encode().as_slice())
        .map(|_| ())
        .map_err(error("write the history"))
}

/// Points from `since` until before `until`.
fn read(
    table: &impl ReadableTable<Key, &'static [u8]>,
    series: &str,
    level: u8,
    since: u64,
    until: u64,
) -> CoreResult<Vec<HistoryPoint>> {
    let mut points = Vec::new();
    let found = table
        .range((series, level, since)..(series, level, until))
        .map_err(error("read the history"))?;
    for entry in found {
        let (key, value) = entry.map_err(error("read the history"))?;
        points.push(HistoryPoint::decode(key.value().2, value.value()));
    }
    Ok(points)
}

fn error<E: std::fmt::Display>(action: &'static str) -> impl Fn(E) -> CoreError {
    move |err| CoreError::Storage(format!("failed to {action}: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn sample(at: u64, cpu_pct: f32) -> HistoryPoint {
        let traffic = Traffic {
            disk_read: 1000,
            ..Traffic::default()
        };
        HistoryPoint::new(at, cpu_pct, 512, Some(traffic), None)
    }

    /// Two samples a minute with a load of 10 and 30 percent.
    fn fill(history: &History, series: &str, since: u64, until: u64) {
        for at in (since..until).step_by(60) {
            history.note(series, &sample(at, 10.0));
            history.note(series, &sample(at + 30, 30.0));
        }
        // Ends the last minute.
        history.note(series, &sample(until, 10.0));
    }

    #[test]
    fn minutes_become_points_of_every_range() -> CoreResult<()> {
        let history = History::in_memory()?;
        fill(&history, "host", NOW - 3 * HOUR, NOW);
        history.save()?;

        let hour = history.view("host", HistoryRange::Hour, NOW)?;
        assert_eq!(hour.step_secs, 60);
        assert_eq!(hour.until, NOW + 60);
        assert_eq!(hour.points.len(), 59);
        let expected = HistoryPoint {
            at: NOW - 60,
            cpu_pct: Some(20.0),
            cpu_max_pct: Some(30.0),
            memory_mib: Some(512.0),
            disk_read: Some(1000.0),
            disk_written: Some(0.0),
            net_received: Some(0.0),
            net_sent: Some(0.0),
            watts: None,
            storage_gib: None,
        };
        assert_eq!(hour.points.last(), Some(&expected));

        for (range, count) in [
            (HistoryRange::Day, 36),
            (HistoryRange::Week, 6),
            (HistoryRange::Month, 2),
            (HistoryRange::Year, 1),
        ] {
            let view = history.view("host", range, NOW)?;
            assert_eq!(view.points.len(), count, "{range:?}");
            for point in &view.points {
                assert_eq!(point.at % view.step_secs, 0);
                assert_eq!(point.cpu_pct, Some(20.0), "{range:?}");
                assert_eq!(point.cpu_max_pct, Some(30.0), "{range:?}");
            }
        }
        assert!(
            history
                .view("other", HistoryRange::Day, NOW)?
                .points
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn gaps_stay_gaps_and_ended_workloads_are_written_down() -> CoreResult<()> {
        let history = History::in_memory()?;
        history.note("ended", &sample(NOW - 600, 50.0));
        // Only another workload is still there.
        assert!(history.note("host", &sample(NOW, 10.0)));
        history.save()?;
        history.note("ended", &sample(NOW + 120, 50.0));
        history.note("ended", &sample(NOW + 180, 50.0));
        history.save()?;
        let view = history.view("ended", HistoryRange::Hour, NOW + 180)?;
        let times: Vec<u64> = view.points.iter().map(|point| point.at).collect();
        assert_eq!(times, [NOW - 600, NOW + 120]);
        Ok(())
    }

    #[test]
    fn a_restart_does_not_distort_coarser_points() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("history.redb");
        let start = start_of(NOW, DAY);
        for (since, until) in [
            (start, start + HOUR),
            (start + HOUR + 600, start + 2 * HOUR),
        ] {
            let history = History::open(&path)?;
            fill(&history, "host", since, until);
            history.save()?;
        }
        let history = History::open(&path)?;
        let view = history.view("host", HistoryRange::Week, start + 2 * HOUR)?;
        assert_eq!(view.points.len(), 4);
        let loads = view.points.iter().map(|point| point.cpu_pct);
        assert!(loads.into_iter().all(|load| load == Some(20.0)));
        Ok(())
    }

    #[test]
    fn old_points_and_unknown_series_are_deleted() -> CoreResult<()> {
        let history = History::in_memory()?;
        fill(&history, "kept", NOW - 40 * DAY, NOW - 40 * DAY + 120);
        fill(&history, "deleted", NOW - 300, NOW);
        fill(&history, "kept", NOW - 300, NOW);
        history.save()?;
        history.tidy(NOW, |series| series == "kept")?;
        assert_eq!(
            history.view("kept", HistoryRange::Hour, NOW)?.points.len(),
            5
        );
        let then = NOW - 40 * DAY;
        assert!(
            history
                .view("kept", HistoryRange::Hour, then)?
                .points
                .is_empty()
        );
        assert!(
            history
                .view("kept", HistoryRange::Month, then)?
                .points
                .is_empty()
        );
        assert_eq!(
            history.view("kept", HistoryRange::Year, NOW)?.points.len(),
            2
        );
        assert!(
            history
                .view("deleted", HistoryRange::Year, NOW)?
                .points
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn rates_survive_counters_that_start_again() {
        let traffic = |disk_read, net_sent| Traffic {
            disk_read,
            net_sent,
            ..Traffic::default()
        };
        let rate = traffic(3000, 10).per_second(traffic(1000, 500), 2.0);
        assert_eq!(rate, traffic(1000, 0));
        assert_eq!(traffic(5, 5).per_second(traffic(0, 0), 0.0), traffic(0, 0));
    }
}
