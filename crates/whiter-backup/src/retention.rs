//! Which points stay when new ones arrive.

use std::collections::BTreeSet;

use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};
use whiter_core::{CoreError, CoreResult};

const MAX_KEPT: u16 = 1000;

/// Every rule keeps points on its own, and a point goes when no rule wants it any more. Days,
/// weeks, and months are those of UTC, and count only if they have a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    /// The newest ones.
    pub last: u16,
    /// The newest one of each of so many days.
    #[serde(default)]
    pub daily: u16,
    #[serde(default)]
    pub weekly: u16,
    #[serde(default)]
    pub monthly: u16,
}

impl Retention {
    pub fn last(last: u16) -> Self {
        Self {
            last,
            daily: 0,
            weekly: 0,
            monthly: 0,
        }
    }

    pub fn validate(&self) -> CoreResult<()> {
        let rules = [self.daily, self.weekly, self.monthly];
        if self.last == 0
            || rules
                .iter()
                .chain([&self.last])
                .any(|kept| *kept > MAX_KEPT)
        {
            return Err(CoreError::Validation(format!(
                "at least the last copy has to be kept, and no rule can keep more than {MAX_KEPT}"
            )));
        }
        Ok(())
    }

    /// Whether to keep each of the points that arrived at `times`, oldest first.
    pub(crate) fn keeps(&self, times: &[DateTime<Utc>]) -> Vec<bool> {
        let day = |time: &DateTime<Utc>| i64::from(time.num_days_from_ce());
        let week = |time: &DateTime<Utc>| (day(time) - 1).div_euclid(7);
        let month = |time: &DateTime<Utc>| i64::from(time.year()) * 12 + i64::from(time.month0());
        let mut kept: Vec<bool> = (0..times.len())
            .map(|index| times.len() - index <= usize::from(self.last))
            .collect();
        let mut keep = |count: u16, period: &dyn Fn(&DateTime<Utc>) -> i64| {
            let mut seen = BTreeSet::new();
            for (time, kept) in times.iter().zip(&mut kept).rev() {
                if seen.len() < usize::from(count) && seen.insert(period(time)) {
                    *kept = true;
                }
            }
        };
        keep(self.daily, &day);
        keep(self.weekly, &week);
        keep(self.monthly, &month);
        kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(retention: Retention, times: &[&str]) -> Result<Vec<String>, chrono::ParseError> {
        let parse = |time: &&str| {
            DateTime::parse_from_rfc3339(&format!("{time}:00Z")).map(|time| time.to_utc())
        };
        let parsed = times.iter().map(parse).collect::<Result<Vec<_>, _>>()?;
        let kept = retention.keeps(&parsed);
        let kept = times.iter().zip(kept).filter(|(_, kept)| *kept);
        Ok(kept.map(|(time, _)| (*time).to_owned()).collect())
    }

    #[test]
    fn rules_add_up() -> Result<(), chrono::ParseError> {
        let times = [
            "2026-10-31T10:00",
            "2026-11-30T10:00",
            "2026-12-20T10:00", // Sunday
            "2026-12-21T10:00", // Monday
            "2026-12-22T01:00",
            "2026-12-22T23:00",
            "2026-12-23T01:00",
            "2026-12-23T02:00",
        ];
        assert_eq!(kept(Retention::last(2), &times)?, times[6..]);
        assert_eq!(kept(Retention::last(20), &times)?, times);
        let daily = Retention {
            daily: 3,
            ..Retention::last(1)
        };
        assert_eq!(kept(daily, &times)?, [times[3], times[5], times[7]]);
        let weekly = Retention {
            weekly: 2,
            ..Retention::last(1)
        };
        assert_eq!(kept(weekly, &times)?, [times[2], times[7]]);
        let monthly = Retention {
            monthly: 12,
            ..Retention::last(1)
        };
        assert_eq!(kept(monthly, &times)?, [times[0], times[1], times[7]]);
        assert!(kept(Retention::last(1), &[])?.is_empty());
        assert!(Retention::last(0).validate().is_err());
        Ok(())
    }
}
