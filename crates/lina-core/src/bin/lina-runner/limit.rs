//! A tool that stopped on its usage limit, read from what it wrote: the rule of the Python goal drive
//! (hermes_cli/worker/goal_drive.py). The run then waits for the reset and is no new attempt.

use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{NaiveDate, NaiveTime};
use regex::{Captures, Regex};

/// How long a limit that names no reset is waited out.
const WAIT: i64 = 3600;

/// The usage-limit wording of magpie, Anthropic and OpenAI.
static LIMIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b429\b|usage[ _-]limit|rate[ _-]limit|too many requests|exceeded your current quota|quota exceeded",
    )
    .unwrap()
});

/// A time after "reset": the date, the time, its seconds and fraction, and its offset, as an ISO time has them.
static AT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)reset\w*[^0-9\n]{0,40}(\d{4})-(\d{2})-(\d{2})[T ](\d{2}):(\d{2})(?::(\d{2})(?:\.\d+)?)?(Z|([+-])(\d{2}):?(\d{2}))?",
    )
    .unwrap()
});

/// "reset in", "try again after", "retry in" a number of seconds, minutes or hours.
static IN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:reset\w*|try again|retry)\s+(?:in|after)\s+(\d+)\s*(seconds?|secs?|s|minutes?|mins?|m|hours?|hrs?|h)\b",
    )
    .unwrap()
});

/// When the usage limit `text` names resets, in epoch seconds: the time it gives after "reset", else the wait it
/// gives, else an hour from `now`. None when `text` names no usage limit.
pub fn reset(text: &str, now: SystemTime) -> Option<i64> {
    if !LIMIT.is_match(text) {
        return None;
    }
    if let Some(at) = AT.captures(text).and_then(|found| at(&found)) {
        return Some(at);
    }
    let now = now.duration_since(UNIX_EPOCH).map_or(0, |since| {
        i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
    });
    let wait = IN.captures(text).and_then(|found| {
        let count: i64 = found[1].parse().ok()?;
        let unit = match found[2].as_bytes()[0].to_ascii_lowercase() {
            b's' => 1,
            b'm' => 60,
            _ => 3600,
        };
        count.checked_mul(unit)
    });
    Some(now.saturating_add(wait.unwrap_or(WAIT)))
}

/// The epoch seconds of a time [`AT`] found; a time with no offset is UTC. None for a date or time that does not exist.
fn at(found: &Captures) -> Option<i64> {
    // A part the time leaves out, its seconds or its offset, is 0.
    let number = |group: usize| -> Option<u32> {
        found
            .get(group)
            .map_or(Some(0), |part| part.as_str().parse().ok())
    };
    let year = i32::try_from(number(1)?).ok()?;
    let date = NaiveDate::from_ymd_opt(year, number(2)?, number(3)?)?;
    let time = NaiveTime::from_hms_opt(number(4)?, number(5)?, number(6)?)?;
    let offset = i64::from(number(9)? * 60 + number(10)?);
    let offset = match found.get(8) {
        Some(sign) if sign.as_str() == "-" => -offset,
        _ => offset,
    };
    Some(date.and_time(time).and_utc().timestamp() - offset * 60)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// 2026-12-03T00:00:00Z.
    const NOW: u64 = 1_796_256_000;

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(NOW)
    }

    #[test]
    fn a_time_after_reset_is_the_reset() {
        let text = "Error: usage limit reached. Your limit resets at 2026-12-03T09:30:00+09:00.";
        assert_eq!(reset(text, now()), Some(1_796_257_800));
        let text = "429 Too Many Requests; quota will reset 2026-12-03 01:00Z";
        assert_eq!(reset(text, now()), Some(1_796_259_600));
        let text = "rate limit: resets 2026-12-03T02:00";
        assert_eq!(reset(text, now()), Some(1_796_263_200));
    }

    #[test]
    fn a_wait_named_in_words_counts_from_now() {
        let text = "Rate limit exceeded. Please try again in 20 minutes.";
        assert_eq!(reset(text, now()), Some(1_796_257_200));
        let text = "You have hit your usage limit; it resets in 2h";
        assert_eq!(reset(text, now()), Some(1_796_263_200));
        let text = "HTTP 429: retry after 30 seconds";
        assert_eq!(reset(text, now()), Some(1_796_256_030));
    }

    #[test]
    fn a_limit_that_names_no_reset_waits_an_hour_and_other_failures_are_none() {
        let text = "You have exceeded your current quota.";
        assert_eq!(reset(text, now()), Some(1_796_259_600));
        // A reset date that does not exist is no reset time.
        let text = "usage limit; resets at 2026-13-03T05:30:00Z";
        assert_eq!(reset(text, now()), Some(1_796_259_600));
        for text in [
            "error: the build failed",
            "commit a429b1c",
            "retry in 5 minutes",
        ] {
            assert_eq!(reset(text, now()), None, "{text}");
        }
    }
}
