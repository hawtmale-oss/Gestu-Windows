//! Verify a reminder against the submitted user message, never tool-supplied context.
use std::sync::LazyLock;

use chrono::{DateTime, Datelike, Days, Local, NaiveDate, TimeZone, Utc, Weekday};
use regex::Regex;
use serde_json::Value;

const MINUTE: i64 = 60_000;
const DAY: i64 = 1440 * MINUTE;
static REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:please[ ,]+)?(?:remind me|check back with me|follow up on|let me know|ping me|nudge me|set (?:me )?a reminder|make sure (?:you|to) .*tell me)\b").unwrap()
});
static EXCLUDED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[?\r\n]|\b(?:if|unless|maybe|never|not|no|don['’]t|every|daily|weekly|monthly|yearly|recurring)\b|[.!]\s+\S").unwrap()
});

pub(super) fn verify(args: &Value) -> Result<(&str, i64), &'static str> {
    let Some((source, started)) = crate::turn::user_text().zip(crate::turn::started_at_ms()) else {
        return Err("Reminder creation requires the current user message.");
    };
    let text = args
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if args.as_object().is_none_or(|o| o.len() != 2)
        || text.chars().count() > 280
        || !REQUEST.is_match(text)
        || EXCLUDED.is_match(text)
        || !is_sentence(&source, text)
    {
        return Err(
            "Copy one explicit reminder request sentence verbatim from this user message, including its time.",
        );
    }
    let due = args
        .get("due_at")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
        .ok_or("Use an RFC 3339 due_at with time zone.")?;
    if due <= Utc::now().timestamp_millis() || due > started + 5 * 365 * DAY {
        return Err("Choose a future reminder time within five years.");
    }
    if !quoted_time(text, started)
        .is_some_and(|at| at > started && at.abs_diff(due) <= MINUTE as u64)
    {
        return Err(
            "Use the time in the request. Ask for a single explicit date and time if unclear.",
        );
    }
    Ok((text, due))
}

fn is_sentence(source: &str, text: &str) -> bool {
    source.match_indices(text).any(|(i, _)| {
        let before = source[..i].trim_end();
        let after = &source[i + text.len()..];
        (before.is_empty() || before.ends_with(['.', '!', '?']))
            && (after.trim().is_empty()
                || (text.ends_with(['.', '!']) && after.starts_with(char::is_whitespace)))
    })
}

// Only match complete time phrases. Multiple candidates, invalid dates, and
// ambiguous or nonexistent local times are refused instead of guessing.
static TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:in\s+(?<amount>[0-9]+|an?|one|two|three|four|five|six|seven|eight|nine|ten|fifteen|twenty|thirty|forty|fifty)\s+(?<unit>mins?|minutes?|hrs?|hours?|days?|weeks?)",
        r"|(?<instant>[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?(?:Z|[+-][0-9]{2}:[0-9]{2}))",
        r"|(?:(?<day>today|tomorrow|mon(?:day)?|tue(?:sday)?|wed(?:nesday)?|thu(?:rsday)?|fri(?:day)?|sat(?:urday)?|sun(?:day)?|[0-9]{4}-[0-9]{2}-[0-9]{2})(?:\s+(?:at\s+)?)?|(?<at>at\s+))(?:(?<hour>[0-9]{1,2})(?::(?<minute>[0-9]{2}))?(?:\s*(?<ampm>am|pm))?)?",
        r"|(?<clock>[0-9]{1,2})(?::(?<minutes>[0-9]{2})(?:\s*(?<meridiem>am|pm))?|\s*(?<period>am|pm)))\b"
    )).unwrap()
});

fn quoted_time(text: &str, started: i64) -> Option<i64> {
    let lower = text.to_ascii_lowercase();
    // A bare "at" may introduce a place or an ISO instant rather than a clock.
    let mut matches = TIME
        .captures_iter(&lower)
        .filter(|c| c.name("at").is_none() || c.name("hour").is_some());
    let c = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let capture = |name| c.name(name).map(|m| m.as_str());
    if let Some(instant) = capture("instant") {
        return Some(
            DateTime::parse_from_rfc3339(instant)
                .ok()?
                .timestamp_millis(),
        );
    }
    if let Some(amount) = capture("amount") {
        let n: i64 = match amount {
            "a" | "an" | "one" => 1,
            "two" => 2,
            "three" => 3,
            "four" => 4,
            "five" => 5,
            "six" => 6,
            "seven" => 7,
            "eight" => 8,
            "nine" => 9,
            "ten" => 10,
            "fifteen" => 15,
            "twenty" => 20,
            "thirty" => 30,
            "forty" => 40,
            "fifty" => 50,
            _ => amount.parse().ok()?,
        };
        let unit = match capture("unit")?.as_bytes()[0] {
            b'm' => MINUTE,
            b'h' => 60 * MINUTE,
            b'd' => DAY,
            b'w' => 7 * DAY,
            _ => return None,
        };
        return started.checked_add(n.checked_mul(unit)?);
    }
    let today = DateTime::from_timestamp_millis(started)?
        .with_timezone(&Local)
        .date_naive();
    let day = capture("day").map(str::trim);
    let date = match day {
        Some("tomorrow") => today.succ_opt()?,
        None | Some("today") => today,
        Some(s) if s.contains('-') => s.parse::<NaiveDate>().ok()?,
        Some(s) => {
            let dow = s.parse::<Weekday>().ok()?;
            let days = dow.days_since(today.weekday());
            today.checked_add_days(Days::new(if days == 0 { 7 } else { days.into() }))?
        }
    };
    let hour = capture("hour").or_else(|| capture("clock"));
    if hour.is_none() && day.is_none() {
        return None;
    }
    let mut h: u32 = hour.unwrap_or("9").parse().ok()?;
    let m: u32 = capture("minute")
        .or_else(|| capture("minutes"))
        .unwrap_or("0")
        .parse()
        .ok()?;
    if let Some(ampm) = capture("ampm")
        .or_else(|| capture("meridiem"))
        .or_else(|| capture("period"))
    {
        if !(1..=12).contains(&h) {
            return None;
        }
        h = h % 12 + if ampm == "pm" { 12 } else { 0 };
    } else if (1..=6).contains(&h) && hour.is_some_and(|s| s.len() == 1) {
        h += 12;
    }
    let at = |d: NaiveDate| {
        Some(
            Local
                .from_local_datetime(&d.and_hms_opt(h, m, 0)?)
                .single()?
                .timestamp_millis(),
        )
    };
    let due = at(date)?;
    if day.is_none() && due <= started {
        return at(date.succ_opt()?);
    }
    Some(due)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminder_time_must_be_unambiguous() {
        let started = Utc::now().timestamp_millis();
        assert_eq!(
            quoted_time("in two hours", started),
            Some(started + 120 * MINUTE)
        );
        assert_eq!(quoted_time("in 1 week", started), Some(started + 7 * DAY));
        let iso = DateTime::from_timestamp_millis(started)
            .unwrap()
            .to_rfc3339();
        assert_eq!(quoted_time(&iso, started), Some(started));
        assert_eq!(quoted_time(&format!("at {iso}"), started), Some(started));
        assert_eq!(
            quoted_time("check at home in 10 minutes", started),
            Some(started + 10 * MINUTE)
        );
        for invalid in [
            "in 2 hours or tomorrow",
            "tomorrow at 25:00",
            "in 999999999999999999 weeks",
            "2030-02-30 at 4pm",
        ] {
            assert_eq!(quoted_time(invalid, started), None, "{invalid}");
        }
        let tomorrow = DateTime::from_timestamp_millis(started)
            .unwrap()
            .with_timezone(&Local)
            .date_naive()
            .succ_opt()
            .unwrap()
            .and_hms_opt(15, 30, 0)
            .unwrap();
        assert_eq!(
            quoted_time("tomorrow at 3:30 pm", started),
            Local
                .from_local_datetime(&tomorrow)
                .single()
                .map(|t| t.timestamp_millis())
        );
    }
}
