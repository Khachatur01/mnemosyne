//! Cron schedules: five fields (minute, hour, day of month, month, day of
//! week), read in a time zone. Each field takes `*`, numbers, ranges `a-b`,
//! steps `*/n` and `a-b/n`, and lists `a,b`; months and days take names
//! (`JAN`, `MON`), and Sunday is `0` or `7`. `@hourly`, `@daily`, `@weekly`,
//! `@monthly` and `@yearly` stand for the usual lines. As in cron, a line
//! that restricts both the day of month and the day of week fires on either.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Datelike, Days, LocalResult, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

/// How far ahead `next_after` looks: a schedule that never fires within it
/// (such as 31 February) has no next time.
const SEARCH_DAYS: u64 = 366 * 5;

const MONTHS: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];
const WEEKDAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];

/// A checked cron line, kept as written for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CronSchedule {
    text: String,
    minutes: BTreeSet<u32>,
    hours: BTreeSet<u32>,
    days_of_month: BTreeSet<u32>,
    months: BTreeSet<u32>,
    /// 0 = Sunday.
    days_of_week: BTreeSet<u32>,
    day_of_month_restricted: bool,
    day_of_week_restricted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronError(String);

impl fmt::Display for CronError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CronError {}

impl FromStr for CronSchedule {
    type Err = CronError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        let expanded = match text.to_ascii_lowercase().as_str() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            "@yearly" | "@annually" => "0 0 1 1 *",
            _ => text,
        };
        let fields: Vec<&str> = expanded.split_whitespace().collect();
        let [minute, hour, day_of_month, month, day_of_week] = fields[..] else {
            return Err(CronError(format!(
                "`{text}`: a schedule has five fields (minute hour day-of-month month day-of-week)"
            )));
        };
        let mut days_of_week = parse_field(day_of_week, "day of week", 0, 7, &WEEKDAYS, 0)?;
        if days_of_week.remove(&7) {
            days_of_week.insert(0);
        }
        Ok(Self {
            text: text.to_owned(),
            minutes: parse_field(minute, "minute", 0, 59, &[], 0)?,
            hours: parse_field(hour, "hour", 0, 23, &[], 0)?,
            days_of_month: parse_field(day_of_month, "day of month", 1, 31, &[], 0)?,
            months: parse_field(month, "month", 1, 12, &MONTHS, 1)?,
            days_of_week,
            day_of_month_restricted: day_of_month != "*",
            day_of_week_restricted: day_of_week != "*",
        })
    }
}

impl TryFrom<String> for CronSchedule {
    type Error = CronError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<CronSchedule> for String {
    fn from(schedule: CronSchedule) -> Self {
        schedule.text
    }
}

impl fmt::Display for CronSchedule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

/// One field: `*`, `n`, `a-b`, with an optional `/step`, in a list.
fn parse_field(
    field: &str,
    name: &str,
    min: u32,
    max: u32,
    names: &[&str],
    first_name_value: u32,
) -> Result<BTreeSet<u32>, CronError> {
    let invalid = |reason: &str| CronError(format!("{name} `{field}`: {reason}"));
    let value = |text: &str| -> Result<u32, CronError> {
        if let Some(index) = names
            .iter()
            .position(|known| known.eq_ignore_ascii_case(text))
        {
            return Ok(index as u32 + first_name_value);
        }
        let number: u32 = text
            .parse()
            .map_err(|_| invalid(&format!("`{text}` is not a number or name")))?;
        if (min..=max).contains(&number) {
            Ok(number)
        } else {
            Err(invalid(&format!("{number} is outside {min}-{max}")))
        }
    };
    let mut values = BTreeSet::new();
    for part in field.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => {
                let step: u32 = step
                    .parse()
                    .ok()
                    .filter(|step| *step > 0)
                    .ok_or_else(|| invalid("a step must be a number above 0"))?;
                (range, step)
            }
            None => (part, 1),
        };
        let (start, end) = match range {
            "*" => (min, max),
            range => match range.split_once('-') {
                Some((start, end)) => (value(start)?, value(end)?),
                None if step > 1 => (value(range)?, max),
                None => {
                    let single = value(range)?;
                    (single, single)
                }
            },
        };
        if start > end {
            return Err(invalid("a range must go upwards"));
        }
        values.extend((start..=end).step_by(step as usize));
    }
    Ok(values)
}

impl CronSchedule {
    fn matches_day(&self, date: NaiveDate) -> bool {
        if !self.months.contains(&date.month()) {
            return false;
        }
        let by_month_day = self.days_of_month.contains(&date.day());
        let by_week_day = self
            .days_of_week
            .contains(&date.weekday().num_days_from_sunday());
        match (self.day_of_month_restricted, self.day_of_week_restricted) {
            (true, true) => by_month_day || by_week_day,
            (true, false) => by_month_day,
            (false, true) => by_week_day,
            (false, false) => true,
        }
    }

    /// The first time strictly after `after` the schedule fires, read in
    /// `timezone`. A local time skipped by a clock change does not fire that
    /// day; one that happens twice fires at its first occurrence.
    pub fn next_after(&self, after: DateTime<Utc>, timezone: Tz) -> Option<DateTime<Utc>> {
        let start = after.with_timezone(&timezone).date_naive();
        for offset in 0..SEARCH_DAYS {
            let date = start.checked_add_days(Days::new(offset))?;
            if !self.matches_day(date) {
                continue;
            }
            for hour in &self.hours {
                for minute in &self.minutes {
                    let time = NaiveTime::from_hms_opt(*hour, *minute, 0)?;
                    let local = match timezone.from_local_datetime(&date.and_time(time)) {
                        LocalResult::Single(local) => local,
                        LocalResult::Ambiguous(earliest, _) => earliest,
                        LocalResult::None => continue,
                    };
                    let utc = local.with_timezone(&Utc);
                    if utc > after {
                        return Some(utc);
                    }
                }
            }
        }
        None
    }

    /// The last time at or before `now`, and after `since`, the schedule fired.
    pub fn last_between(
        &self,
        since: DateTime<Utc>,
        now: DateTime<Utc>,
        timezone: Tz,
    ) -> Option<DateTime<Utc>> {
        let mut last = None;
        let mut cursor = since;
        while let Some(next) = self.next_after(cursor, timezone) {
            if next > now {
                break;
            }
            last = Some(next);
            cursor = next;
        }
        last
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn parses_fields_names_steps_and_shortcuts() {
        let weekdays: CronSchedule = "45 9 * * MON-FRI".parse().unwrap();
        assert_eq!(weekdays.days_of_week, BTreeSet::from([1, 2, 3, 4, 5]));
        let every: CronSchedule = "*/15 8-18/2 1,15 JAN,jul 7".parse().unwrap();
        assert_eq!(every.minutes, BTreeSet::from([0, 15, 30, 45]));
        assert_eq!(every.hours, BTreeSet::from([8, 10, 12, 14, 16, 18]));
        assert_eq!(every.months, BTreeSet::from([1, 7]));
        assert_eq!(every.days_of_week, BTreeSet::from([0]), "7 is Sunday");
        assert_eq!(
            "@weekly".parse::<CronSchedule>().unwrap().to_string(),
            "@weekly"
        );
        for bad in [
            "",
            "* * * *",
            "60 * * * *",
            "* * * * MOON",
            "5-1 * * * *",
            "*/0 * * * *",
            "* * 0 * *",
        ] {
            assert!(bad.parse::<CronSchedule>().is_err(), "{bad}");
        }
    }

    #[test]
    fn next_times_follow_the_time_zone_and_clock_changes() {
        let yerevan: Tz = "Asia/Yerevan".parse().unwrap();
        let weekdays: CronSchedule = "45 9 * * MON-FRI".parse().unwrap();
        // Friday 2026-12-18 10:00 in Yerevan (UTC+4): next is Monday 09:45 local.
        let next = weekdays
            .next_after(utc("2026-12-18T06:00:00Z"), yerevan)
            .unwrap();
        assert_eq!(next, utc("2026-12-21T05:45:00Z"));

        // 02:30 does not exist in Berlin on 2027-03-28 (clocks go 02:00 -> 03:00).
        let berlin: Tz = "Europe/Berlin".parse().unwrap();
        let night: CronSchedule = "30 2 * * *".parse().unwrap();
        let next = night
            .next_after(utc("2027-03-27T12:00:00Z"), berlin)
            .unwrap();
        assert_eq!(
            next,
            utc("2027-03-29T00:30:00Z"),
            "the skipped day is skipped"
        );

        let never: CronSchedule = "0 0 31 2 *".parse().unwrap();
        assert!(
            never
                .next_after(utc("2026-01-01T00:00:00Z"), berlin)
                .is_none()
        );

        // Either restricted day field may match.
        let either: CronSchedule = "0 12 1 * FRI".parse().unwrap();
        let next = either
            .next_after(utc("2026-12-16T00:00:00Z"), Tz::UTC)
            .unwrap();
        assert_eq!(next, utc("2026-12-18T12:00:00Z"));
    }

    #[test]
    fn the_last_firing_in_a_window() {
        let hourly: CronSchedule = "@hourly".parse().unwrap();
        let last = hourly.last_between(
            utc("2026-12-16T07:30:00Z"),
            utc("2026-12-16T10:15:00Z"),
            Tz::UTC,
        );
        assert_eq!(last, Some(utc("2026-12-16T10:00:00Z")));
        assert!(
            hourly
                .last_between(
                    utc("2026-12-16T10:01:00Z"),
                    utc("2026-12-16T10:59:00Z"),
                    Tz::UTC
                )
                .is_none()
        );
    }
}
