//! When a storage pool will be full if it goes on like this.

use serde::{Deserialize, Serialize};

use crate::HistoryPoint;
use crate::history::condense;

const HOUR: u64 = 3600;
const DAY: f64 = 86_400.0;
const GIB: f64 = (1u64 << 30) as f64;
/// Averages of this length are compared, so that a file that comes and goes does not count.
const STEP: u64 = 6 * HOUR;
/// With less than that, one busy evening would look like a trend.
const MIN_SPAN: u64 = 3 * 24 * HOUR;
/// Nobody plans further ahead, and no trend lasts that long.
const MAX_DAYS: f64 = 365.0;

/// How the content of a pool changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageForecast {
    /// Negative if it becomes less.
    pub bytes_per_day: i64,
    /// Missing if it will not be full within a year.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_in_days: Option<u32>,
}

impl StorageForecast {
    /// `None` if too little is known. Takes the median of the growth between all pairs of
    /// points, which a single large copy or deletion does not change much.
    pub fn new(
        points: impl IntoIterator<Item = HistoryPoint>,
        available_bytes: u64,
    ) -> Option<Self> {
        let known: Vec<(u64, f64)> = condense(points, STEP)
            .into_iter()
            .filter_map(|point| Some((point.at, f64::from(point.storage_gib?))))
            .collect();
        let (first, last) = (known.first()?.0, known.last()?.0);
        if last.saturating_sub(first) < MIN_SPAN {
            return None;
        }
        let mut slopes: Vec<f64> = known
            .iter()
            .enumerate()
            .flat_map(|(index, (at, used))| {
                let later = known.iter().skip(index + 1);
                later.map(move |(then, more)| (more - used) / (then - at) as f64)
            })
            .collect();
        let middle = slopes.len() / 2;
        let (_, median, _) = slopes.select_nth_unstable_by(middle, f64::total_cmp);
        let bytes_per_day = *median * DAY * GIB;
        let days = available_bytes as f64 / bytes_per_day;
        Some(Self {
            bytes_per_day: bytes_per_day as i64,
            full_in_days: (bytes_per_day >= 1.0 && days <= MAX_DAYS).then_some(days as u32),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: u64 = 1_800_000_000;
    const FREE: u64 = 100 << 30;

    /// One point every two hours for `days`, with the content in GiB after that many days.
    fn forecast(days: u32, used: impl Fn(f64) -> f64) -> Option<StorageForecast> {
        let points = (0..days * 12).map(|slot| {
            let at = START + u64::from(slot) * 2 * HOUR;
            HistoryPoint::of_storage(at, (used(f64::from(slot) / 12.0) * GIB) as u64)
        });
        StorageForecast::new(points, FREE)
    }

    fn full_in(days: u32, used: impl Fn(f64) -> f64) -> Option<u32> {
        forecast(days, used)?.full_in_days
    }

    #[test]
    fn steady_growth_is_continued() {
        assert!(matches!(full_in(30, |day| 50.0 + 8.0 * day), Some(12)));
        assert!(matches!(full_in(4, |day| 50.0 + 25.0 * day), Some(3 | 4)));
        // More every night, and nothing during the day.
        assert!(matches!(
            full_in(30, |day| 50.0 + 8.0 * day.floor()),
            Some(11..=13)
        ));
    }

    #[test]
    fn single_events_are_no_trend() {
        let steady = |day: f64| 50.0 + 2.0 * day;
        let copied = |day: f64| steady(day) + if day > 27.0 { 300.0 } else { 0.0 };
        assert!(matches!(full_in(30, copied), Some(38..=50)));
        let deleted = |day: f64| 500.0 + 2.0 * day - if day > 27.0 { 300.0 } else { 0.0 };
        assert!(matches!(full_in(30, deleted), Some(50..=62)));
    }

    #[test]
    fn says_nothing_without_growth_or_knowledge() {
        assert_eq!(forecast(2, |day| 50.0 * day), None);
        assert_eq!(StorageForecast::new([], FREE), None);
        let flat = forecast(30, |_| 50.0);
        assert_eq!(flat.map(|flat| flat.bytes_per_day), Some(0));
        assert_eq!(full_in(30, |_| 50.0), None);
        assert_eq!(full_in(30, |day| 90.0 - day), None);
        assert_eq!(full_in(30, |day| 50.0 + 0.1 * day), None, "in years");
    }
}
