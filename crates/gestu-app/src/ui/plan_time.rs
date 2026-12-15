//! Read schedule rows in local time. Text from a reply never becomes a reminder.
use chrono::{DateTime, Duration, Local, NaiveDateTime, TimeZone};
use regex::{Captures, Regex};
use std::sync::LazyLock;

static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b([01]?\d|2[0-3])(?::([0-5]\d))?(?:\s*([ap])\.?m\.?)?\b").unwrap()
});
static PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\s|>*_#•+-]*(?:\d+[.)]\s+)?[\s*_]*").unwrap());
static RANGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\s*(?:[–—-]|to\b)\s*").unwrap());

fn period<'a>(c: &Captures<'a>) -> Option<&'a str> {
    c.get(3).map(|s| s.as_str())
}

fn minutes(c: &Captures<'_>, fallback: Option<&str>) -> Option<i64> {
    let mut hour = c[1].parse::<i64>().ok()?;
    let suffix = period(c).or(fallback);
    if let Some(s) = suffix {
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour = hour % 12 + if s.eq_ignore_ascii_case("p") { 12 } else { 0 };
    } else if c.get(2).is_none() {
        return None;
    }
    Some(hour * 60 + c.get(2).map_or(0, |m| m.as_str().parse().unwrap_or(0)))
}

fn starts(request: &str, reply: &str) -> Vec<i64> {
    let mut requested = CLOCK
        .captures_iter(request)
        .filter_map(|c| minutes(&c, None));
    let only = requested.next().filter(|_| requested.next().is_none());
    let mut anchor = only;
    let mut result = Vec::new();
    let bounded: String = reply.chars().take(16_384).collect();
    for line in bounded.lines() {
        let line: String = line.chars().take(256).collect();
        let row = PREFIX.replace(&line, "");
        let Some(start) = CLOCK
            .captures(&row)
            .filter(|c| c.get(0).unwrap().start() == 0)
        else {
            if anchor.is_none() && result.is_empty() {
                anchor = CLOCK
                    .captures_iter(&row)
                    .find(|c| period(c).is_some())
                    .and_then(|c| minutes(&c, None));
            }
            continue;
        };
        let after = row[start.get(0).unwrap().end()..].trim_start_matches(['*', '_']);
        if after.starts_with(':') {
            continue;
        }
        let end = RANGE
            .find(after)
            .and_then(|r| CLOCK.captures(&after[r.end()..]))
            .filter(|c| c.get(0).unwrap().start() == 0);
        let suffix = end.as_ref().and_then(period);
        let Some(mut m) = minutes(&start, suffix) else {
            continue;
        };
        if period(&start).is_none() {
            if suffix.is_some()
                && m >= 720
                && end
                    .as_ref()
                    .and_then(|c| minutes(c, None))
                    .is_some_and(|e| e < m)
            {
                m -= 720;
            } else if suffix.is_none()
                && m < 720
                && result
                    .last()
                    .copied()
                    .or(anchor)
                    .is_some_and(|prev| (prev..=prev + 360).contains(&(m + 720)))
            {
                m += 720;
            }
        }
        result.push(m);
    }
    if result.is_empty() {
        result.extend(only);
    }
    result
}

const FORMAT: &str = "%Y-%m-%d %H:%M";
pub fn validate(value: &str, now: DateTime<Local>) -> Option<i64> {
    let local = NaiveDateTime::parse_from_str(value, FORMAT).ok()?;
    if local.format(FORMAT).to_string() != value {
        return None;
    }
    let due = Local.from_local_datetime(&local).single()?;
    (due > now).then(|| due.timestamp_millis())
}

pub fn draft(
    request: &str,
    reply: &str,
    tomorrow: bool,
    requested: i64,
    now: DateTime<Local>,
) -> String {
    let day = Local
        .timestamp_millis_opt(requested)
        .single()
        .filter(|d| requested > 0 && *d <= now)
        .unwrap_or(now)
        .date_naive()
        + chrono::Days::new(u64::from(tomorrow));
    for minute in starts(request, reply) {
        let Some(t) = day.and_hms_opt((minute / 60) as u32, (minute % 60) as u32, 0) else {
            continue;
        };
        let Some(start) = Local.from_local_datetime(&t).single().filter(|d| *d > now) else {
            continue;
        };
        for lead in (1..=5).rev() {
            let candidate = (start - Duration::minutes(lead)).format(FORMAT).to_string();
            if validate(&candidate, now).is_some() {
                return candidate;
            }
        }
        break;
    }
    format!("{} ", day.max(now.date_naive()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn starts_ignore_list_indices_durations_end_times_and_descriptions() {
        assert_eq!(
            starts(
                "start at 5 pm",
                "1. **5:00–5:45** desk\n| 5:45 | tea at 6 pm |\n- 30 minutes\n**7–8 PM** email"
            ),
            [1020, 1065, 1140]
        );
        assert_eq!(
            starts(
                "",
                "11–1 pm\n12:15 PM to 1:20 pm\n13:45 work\n17:90 invalid"
            ),
            [660, 735, 825]
        );
        assert_eq!(starts("Meeting at 9:30 am", "That sounds good."), [570]);
        assert!(starts("two options at 4 pm and 5 pm", "1. work for 30 min").is_empty());
    }
    #[test]
    fn review_has_no_guessed_time_and_never_uses_a_past_minute() {
        let now = Local
            .with_ymd_and_hms(2026, 12, 12, 11, 0, 0)
            .single()
            .unwrap();
        assert_eq!(
            draft("", "10:00 break\n11:04 lunch", false, 0, now),
            "2026-12-12 11:01"
        );
        assert_eq!(draft("", "10:00 break", true, 0, now), "2026-12-13 09:55");
        assert_eq!(draft("", "No clear start", false, 0, now), "2026-12-12 ");
        for s in [
            "2026-12-12 11:00",
            "2026-12-12 11:60",
            "2026-12-12 ",
            "2026-12-13 9:05",
        ] {
            assert_eq!(validate(s, now), None);
        }
    }
}
