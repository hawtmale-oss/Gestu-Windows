use chrono::{DateTime, Datelike, Local, LocalResult, TimeZone, Timelike};
use std::collections::BTreeSet;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CronError {
    #[error("cron expression must have exactly 5 whitespace-separated fields")]
    InvalidFieldCount,

    #[error("invalid cron field '{0}': {1}")]
    InvalidField(String, String),
}

/// Hardened 5-field cron expression (`minute hour day_of_month month day_of_week`).
/// Explicitly validates `step > 0` to prevent `*/0` or negative-step infinite loops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpression {
    minutes: BTreeSet<u32>,
    hours: BTreeSet<u32>,
    days_of_month: BTreeSet<u32>,
    months: BTreeSet<u32>,
    days_of_week: BTreeSet<u32>,
}

impl CronExpression {
    pub fn parse(expr: &str) -> Result<Self, CronError> {
        let parts: Vec<&str> = expr.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(CronError::InvalidFieldCount);
        }
        let minutes = parse_field(parts[0], 0, 59)?;
        let hours = parse_field(parts[1], 0, 23)?;
        let days_of_month = parse_field(parts[2], 1, 31)?;
        let months = parse_field(parts[3], 1, 12)?;
        let raw_dow = parse_field(parts[4], 0, 7)?;
        let days_of_week = raw_dow
            .into_iter()
            .map(|d| if d == 7 { 0 } else { d })
            .collect();

        Ok(Self {
            minutes,
            hours,
            days_of_month,
            months,
            days_of_week,
        })
    }

    /// Computes the next matching local-time epoch millisecond strictly after `after_epoch_ms`,
    /// bounded to a 4-year search horizon.
    pub fn next_fire_after(&self, after_epoch_ms: i64) -> Option<i64> {
        let base_secs = after_epoch_ms.div_euclid(1000);
        // Advance to the start of the next whole minute.
        let next_min_secs = ((base_secs / 60) + 1) * 60;
        let max_minutes = 4 * 366 * 24 * 60;

        let mut cursor_secs = next_min_secs;
        for _ in 0..max_minutes {
            let dt: DateTime<Local> = match Local.timestamp_opt(cursor_secs, 0) {
                LocalResult::Single(dt) => dt,
                LocalResult::Ambiguous(dt, _) => dt,
                LocalResult::None => {
                    cursor_secs += 60;
                    continue;
                }
            };
            let month = dt.month();
            let day = dt.day();
            let dow = dt.weekday().num_days_from_sunday();
            let hour = dt.hour();
            let minute = dt.minute();

            if self.months.contains(&month)
                && self.days_of_month.contains(&day)
                && self.days_of_week.contains(&dow)
                && self.hours.contains(&hour)
                && self.minutes.contains(&minute)
            {
                return Some(dt.timestamp_millis());
            }
            cursor_secs += 60;
        }
        None
    }
}

fn parse_field(field: &str, min: u32, max: u32) -> Result<BTreeSet<u32>, CronError> {
    let mut set = BTreeSet::new();
    for part in field.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(CronError::InvalidField(
                field.to_string(),
                "empty list item".into(),
            ));
        }

        let (range_part, step) = if let Some((lhs, rhs)) = part.split_once('/') {
            let step_val: i64 = rhs.parse().map_err(|_| {
                CronError::InvalidField(field.to_string(), format!("invalid step '{rhs}'"))
            })?;
            if step_val <= 0 {
                return Err(CronError::InvalidField(
                    field.to_string(),
                    "step must be strictly positive".into(),
                ));
            }
            (lhs, step_val as u32)
        } else {
            (part, 1)
        };

        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let s: u32 = a.parse().map_err(|_| {
                CronError::InvalidField(field.to_string(), format!("invalid start '{a}'"))
            })?;
            let e: u32 = b.parse().map_err(|_| {
                CronError::InvalidField(field.to_string(), format!("invalid end '{b}'"))
            })?;
            if s < min || e > max || s > e {
                return Err(CronError::InvalidField(
                    field.to_string(),
                    format!("range {s}-{e} out of bounds {min}..={max}"),
                ));
            }
            (s, e)
        } else {
            let v: u32 = range_part.parse().map_err(|_| {
                CronError::InvalidField(field.to_string(), format!("invalid value '{range_part}'"))
            })?;
            if v < min || v > max {
                return Err(CronError::InvalidField(
                    field.to_string(),
                    format!("value {v} out of bounds {min}..={max}"),
                ));
            }
            if step > 1 { (v, max) } else { (v, v) }
        };

        let mut v = start;
        while v <= end {
            set.insert(v);
            v = v.saturating_add(step);
            if v == u32::MAX {
                break;
            }
        }
    }
    if set.is_empty() {
        return Err(CronError::InvalidField(
            field.to_string(),
            "matched zero values".into(),
        ));
    }
    Ok(set)
}
