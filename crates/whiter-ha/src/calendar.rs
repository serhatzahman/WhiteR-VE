//! Things that happen at fixed times, such as switching test machines off in the evening.

use std::collections::BTreeSet;

use chrono::{
    DateTime, Datelike, Days, NaiveDate, NaiveDateTime, TimeDelta, TimeZone, Timelike, Utc,
};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use whiter_core::{
    CoreError, CoreResult, Record, validate_node_name, validate_project_id, validate_vmid,
};

use crate::settings::validate_label;

/// The rarest possible date, February 29, can be eight years away.
const MAX_DAYS: u64 = 366 * 9;
const MAX_TARGETS: usize = 256;

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::Validation(message.into())
}

/// Time table with the five fields of cron: minute, hour, day of the month, month, and day of the
/// week. Fields are `*`, numbers, ranges such as `1-5`, steps such as `*/15`, and lists of these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Calendar {
    minutes: BTreeSet<u32>,
    hours: BTreeSet<u32>,
    days: BTreeSet<u32>,
    months: BTreeSet<u32>,
    weekdays: BTreeSet<u32>,
    /// Like cron does it: if both kinds of days are given, either is enough.
    any_day_matches: bool,
    timezone: Tz,
}

fn parse_field(text: &str, first: u32, last: u32) -> Option<BTreeSet<u32>> {
    let number = |text: &str| {
        let digits = !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
        digits.then(|| text.parse::<u32>().ok()).flatten()
    };
    let mut values = BTreeSet::new();
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, number(step).filter(|step| *step > 0)?),
            None => (part, 1),
        };
        let (from, to) = match range.split_once('-') {
            _ if range == "*" => (first, last),
            Some((from, to)) => (number(from)?, number(to)?),
            None if part.contains('/') => (number(range)?, last),
            None => (number(range)?, number(range)?),
        };
        if from < first || to > last || from > to {
            return None;
        }
        values.extend((from..=to).step_by(usize::try_from(step).ok()?));
    }
    Some(values)
}

impl Calendar {
    pub fn parse(expression: &str, timezone: &str) -> CoreResult<Self> {
        let timezone = timezone.parse::<Tz>().map_err(|_| {
            invalid("the time zone is not known, it has to look like Europe/Istanbul")
        })?;
        let fields: Vec<&str> = expression.split_ascii_whitespace().collect();
        let [minutes, hours, days, months, weekdays] = fields.as_slice() else {
            return Err(invalid(
                "a time table has five fields: minute, hour, day, month, and day of the week",
            ));
        };
        let field = |name: &str, text: &str, first, last| {
            parse_field(text, first, last)
                .ok_or_else(|| invalid(format!("the {name} of the time table is not valid")))
        };
        // Sunday can be written as 0 or 7.
        let weekday_set = field("day of the week", weekdays, 0, 7)?;
        let calendar = Self {
            minutes: field("minute", minutes, 0, 59)?,
            hours: field("hour", hours, 0, 23)?,
            days: field("day", days, 1, 31)?,
            months: field("month", months, 1, 12)?,
            weekdays: weekday_set.into_iter().map(|day| day % 7).collect(),
            any_day_matches: !days.starts_with('*') && !weekdays.starts_with('*'),
            timezone,
        };
        if calendar.next_after(Utc::now()).is_none() {
            return Err(invalid("the time table never comes true"));
        }
        Ok(calendar)
    }

    fn has_day(&self, date: NaiveDate) -> bool {
        let day = self.days.contains(&date.day());
        let weekday = date.weekday().num_days_from_sunday();
        let weekday = self.weekdays.contains(&weekday);
        self.months.contains(&date.month())
            && if self.any_day_matches {
                day || weekday
            } else {
                day && weekday
            }
    }

    /// The local time as a point in time. Times that a change of the clocks skips happen as much
    /// later as the clocks were moved, and those that happen twice only count the first time.
    fn resolve(&self, local: NaiveDateTime) -> Option<DateTime<Utc>> {
        let found = self.timezone.from_local_datetime(&local).earliest();
        let found = found.or_else(|| {
            let before = local.checked_sub_signed(TimeDelta::hours(3))?;
            let before = self.timezone.from_local_datetime(&before).earliest()?;
            before.checked_add_signed(TimeDelta::hours(3))
        });
        found.map(|time| time.with_timezone(&Utc))
    }

    /// The first time after `after`.
    pub fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let start = after.with_timezone(&self.timezone).date_naive();
        // The change of the clocks can move a time into the next day.
        let start = start.pred_opt().unwrap_or(start);
        (0..MAX_DAYS)
            .filter_map(|offset| start.checked_add_days(Days::new(offset)))
            .filter(|date| self.has_day(*date))
            .find_map(|date| {
                let times = self.hours.iter().flat_map(|hour| {
                    let minutes = self.minutes.iter();
                    minutes.filter_map(move |minute| date.and_hms_opt(*hour, *minute, 0))
                });
                times
                    .filter_map(|local| self.resolve(local))
                    .filter(|time| *time > after)
                    .min()
            })
    }

    /// Whether some point in time in `(after, until]` is due.
    pub fn is_due(&self, after: DateTime<Utc>, until: DateTime<Utc>) -> bool {
        self.next_after(after).is_some_and(|next| next <= until)
    }

    /// Local time, for people.
    pub fn local(&self, time: DateTime<Utc>) -> String {
        let local = time.with_timezone(&self.timezone);
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            local.year(),
            local.month(),
            local.day(),
            local.hour(),
            local.minute()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
pub enum CalendarAction {
    StartWorkloads {
        vmids: BTreeSet<u32>,
    },
    /// Shuts them down in an orderly way. Those that do not react keep running.
    StopWorkloads {
        vmids: BTreeSet<u32>,
    },
    StartVapp {
        vapp: Uuid,
    },
    StopVapp {
        vapp: Uuid,
    },
    EnterMaintenance {
        node: String,
    },
    LeaveMaintenance {
        node: String,
    },
    /// Empties a host and switches it off.
    PowerOffNode {
        node: String,
    },
    PowerOnNode {
        node: String,
    },
    /// Lets the cluster save energy, or not, from now on.
    SaveEnergy {
        enabled: bool,
    },
}

impl CalendarAction {
    /// Things that concern more than one project.
    pub fn needs_admin(&self) -> bool {
        !matches!(
            self,
            Self::StartWorkloads { .. }
                | Self::StopWorkloads { .. }
                | Self::StartVapp { .. }
                | Self::StopVapp { .. }
        )
    }

    fn validate(&self) -> CoreResult<()> {
        match self {
            Self::StartWorkloads { vmids } | Self::StopWorkloads { vmids } => {
                if vmids.is_empty() || vmids.len() > MAX_TARGETS {
                    return Err(invalid(format!(
                        "an entry needs 1 to {MAX_TARGETS} workloads"
                    )));
                }
                vmids.iter().try_for_each(|vmid| validate_vmid(*vmid))
            }
            Self::EnterMaintenance { node }
            | Self::LeaveMaintenance { node }
            | Self::PowerOffNode { node }
            | Self::PowerOnNode { node } => validate_node_name(node),
            Self::StartVapp { .. } | Self::StopVapp { .. } | Self::SaveEnergy { .. } => Ok(()),
        }
    }
}

/// Entry of the calendar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledAction {
    pub id: Uuid,
    /// `*` for things only administrators may do.
    pub project_id: String,
    pub name: String,
    pub calendar: String,
    pub timezone: String,
    pub action: CalendarAction,
    pub enabled: bool,
    /// Everything up to this moment has been dealt with.
    pub done_until: DateTime<Utc>,
    #[serde(default)]
    pub last_run: Option<DateTime<Utc>>,
    /// Problems of the last run, if there were any.
    #[serde(default)]
    pub last_error: Option<String>,
}

impl ScheduledAction {
    pub fn validate(&self) -> CoreResult<()> {
        validate_label(&self.name)?;
        if self.project_id != "*" {
            validate_project_id(&self.project_id)?;
        }
        if self.action.needs_admin() != (self.project_id == "*") {
            return Err(invalid(
                "entries for hosts belong to the project '*', all others to a real one",
            ));
        }
        self.action.validate()?;
        self.parsed().map(|_| ())
    }

    pub fn parsed(&self) -> CoreResult<Calendar> {
        Calendar::parse(&self.calendar, &self.timezone)
    }
}

impl Record for ScheduledAction {
    const KIND: &'static str = "scheduled_action";

    fn key(&self) -> String {
        self.id.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn next(
        expression: &str,
        timezone: &str,
        after: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let calendar = Calendar::parse(expression, timezone)?;
        let after: DateTime<Utc> = after.parse()?;
        let next = calendar.next_after(after).ok_or("never")?;
        Ok(next.format("%Y-%m-%dT%H:%MZ").to_string())
    }

    #[test]
    fn times_are_found_in_the_local_time_zone() -> TestResult {
        for (expression, zone, after, expected) in [
            (
                "0 19 * * 1-5",
                "Europe/Istanbul",
                "2026-12-25T16:00:00Z",
                "2026-12-28T16:00Z",
            ),
            (
                "0 19 * * 1-5",
                "Europe/Istanbul",
                "2026-12-25T15:59:59Z",
                "2026-12-25T16:00Z",
            ),
            (
                "*/20 * * * *",
                "UTC",
                "2026-01-01T00:41:00Z",
                "2026-01-01T01:00Z",
            ),
            (
                "5/20 3 * * *",
                "UTC",
                "2026-01-01T03:10:00Z",
                "2026-01-01T03:25Z",
            ),
            (
                "0 0 29 2 *",
                "UTC",
                "2026-01-01T00:00:00Z",
                "2028-02-29T00:00Z",
            ),
            (
                "0 0 * * 7",
                "UTC",
                "2026-12-24T00:00:00Z",
                "2026-12-27T00:00Z",
            ),
            // The first of the month or any Monday.
            (
                "0 0 1 * 1",
                "UTC",
                "2026-12-24T00:00:00Z",
                "2026-12-28T00:00Z",
            ),
            (
                "0 0 1 * 1",
                "UTC",
                "2026-12-28T00:00:00Z",
                "2027-01-01T00:00Z",
            ),
        ] {
            assert_eq!(next(expression, zone, after)?, expected, "{expression}");
        }
        Ok(())
    }

    #[test]
    fn changes_of_the_clocks_neither_skip_nor_repeat() -> TestResult {
        // At 2:00 the clocks go to 3:00, so 2:30 happens at 3:30 summer time.
        let skipped = next("30 2 * * *", "Europe/Berlin", "2026-03-28T12:00:00Z")?;
        assert_eq!(skipped, "2026-03-29T01:30Z");
        // 2:30 happens twice in autumn.
        let first = next("30 2 * * *", "Europe/Berlin", "2026-10-24T12:00:00Z")?;
        assert_eq!(first, "2026-10-25T00:30Z");
        let second = next("30 2 * * *", "Europe/Berlin", "2026-10-25T00:30:00Z")?;
        assert_eq!(second, "2026-10-26T01:30Z");
        Ok(())
    }

    #[test]
    fn nonsense_is_refused() {
        for expression in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "5-1 * * * *",
            "*/0 * * * *",
            "a * * * *",
            "+1 * * * *",
            "0 0 31 2 *",
            "1, * * * *",
        ] {
            assert!(Calendar::parse(expression, "UTC").is_err(), "{expression}");
        }
        assert!(Calendar::parse("* * * * *", "Mars/Base").is_err());
    }

    #[test]
    fn entries_for_hosts_are_not_for_projects() {
        let mut entry = ScheduledAction {
            id: Uuid::nil(),
            project_id: "dev".to_owned(),
            name: "Evening".to_owned(),
            calendar: "0 19 * * 1-5".to_owned(),
            timezone: "Europe/Istanbul".to_owned(),
            action: CalendarAction::StopWorkloads {
                vmids: [100].into(),
            },
            enabled: true,
            done_until: DateTime::UNIX_EPOCH,
            last_run: None,
            last_error: None,
        };
        assert!(entry.validate().is_ok());
        entry.action = CalendarAction::SaveEnergy { enabled: true };
        assert!(entry.validate().is_err());
        entry.project_id = "*".to_owned();
        assert!(entry.validate().is_ok());
    }
}
