//! The person's day: one canonical definition shared by due checks, daily limits, usage by day, and daily alerts.
//! Clock times (routine schedules, notice set times, quiet hours, message timestamps, and memory dates) do not move.

use std::time::SystemTime;

use chrono::{DateTime, Datelike, NaiveDate, TimeZone as _, Utc};
use chrono_tz::{GapInfo, Tz};

/// The hour (`0..=23`) when a person's day begins when unset (midnight).
pub const DEFAULT_DAY_START_HOUR: u8 = 0;

/// Key representing the single owner person in `public.settings`.
pub const OWNER_PERSON: &str = "owner";

/// The single canonical function giving a person's day at `at` in `zone` when their day begins at `start_hour` (`0..=23`).
/// Compares `at` against resolved [`day_start`] boundaries so the day never moves backwards across a DST fold.
pub fn person_day(at: DateTime<Utc>, zone: Tz, start_hour: u8) -> NaiveDate {
    let date = at.with_timezone(&zone).date_naive();
    if let Some(next) = date.succ_opt()
        && at >= day_start(next, zone, start_hour)
    {
        next
    } else if at < day_start(date, zone, start_hour) {
        date.pred_opt().unwrap_or(date)
    } else {
        date
    }
}

/// Convenience helper parsing an IANA zone string (falling back to UTC).
pub fn person_day_in(at: DateTime<Utc>, zone: &str, start_hour: u8) -> NaiveDate {
    person_day(at, parse_zone(zone), start_hour)
}

/// Parses an IANA timezone string, falling back to UTC.
pub fn parse_zone(zone: &str) -> Tz {
    zone.parse().unwrap_or(Tz::UTC)
}

/// Keeps `start_hour` in `0..=23`, falling back to midnight (`0`) if out of range.
pub const fn clamp_hour(start_hour: u8) -> u8 {
    if start_hour < 24 {
        start_hour
    } else {
        DEFAULT_DAY_START_HOUR
    }
}

/// The instant `day` begins at `start_hour:00:00` in `zone`.
///
/// On a spring-forward DST gap, starts at the first instant that exists after the gap;
/// on a fall-back ambiguous hour, starts at the earliest occurrence so a day turns over once.
pub fn day_start(day: NaiveDate, zone: Tz, start_hour: u8) -> DateTime<Utc> {
    let naive = day
        .and_hms_opt(u32::from(clamp_hour(start_hour)), 0, 0)
        .expect("clamped start_hour is in 0..=23");
    match zone.from_local_datetime(&naive) {
        chrono::LocalResult::Single(at) => at,
        chrono::LocalResult::Ambiguous(first, _) => first,
        chrono::LocalResult::None => GapInfo::new(&naive, &zone)
            .and_then(|g| g.end)
            .or_else(|| {
                zone.from_local_datetime(&(naive + chrono::Duration::hours(1)))
                    .earliest()
            })
            .expect("a day has a start instant"),
    }
    .with_timezone(&Utc)
}

/// The `[start, end)` instants of `day` in `zone` when days begin at `start_hour`.
pub fn day_bounds(day: NaiveDate, zone: Tz, start_hour: u8) -> (DateTime<Utc>, DateTime<Utc>) {
    let start = day_start(day, zone, start_hour);
    let end = match day.succ_opt() {
        Some(next) => day_start(next, zone, start_hour),
        None => start + chrono::Duration::days(1),
    };
    (start, end)
}

/// The `(day_start, week_start, month_start)` instants containing `now`, anchored to [`person_day`].
/// Weeks begin on Monday; months begin on day 1.
pub fn period_starts(
    now: DateTime<Utc>,
    zone: Tz,
    start_hour: u8,
) -> (DateTime<Utc>, DateTime<Utc>, DateTime<Utc>) {
    let today = person_day(now, zone, start_hour);
    let monday = today - chrono::Days::new(u64::from(today.weekday().num_days_from_monday()));
    let first =
        NaiveDate::from_ymd_opt(today.year(), today.month(), 1).expect("first of month exists");
    (
        day_start(today, zone, start_hour),
        day_start(monday, zone, start_hour),
        day_start(first, zone, start_hour),
    )
}

/// Converts a UTC timestamp into `SystemTime` for PostgreSQL `timestamptz` parameters.
pub fn to_sys(at: DateTime<Utc>) -> SystemTime {
    SystemTime::from(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn midnight_default_matches_calendar_day() {
        let seoul: Tz = "Asia/Seoul".parse().unwrap();
        // 2026-12-20 14:59:59Z = 2026-12-20 23:59:59 KST
        assert_eq!(
            person_day(utc("2026-12-20T14:59:59Z"), seoul, DEFAULT_DAY_START_HOUR),
            d("2026-12-20")
        );
        // 2026-12-20 15:00:00Z = 2026-12-21 00:00:00 KST
        assert_eq!(
            person_day(utc("2026-12-20T15:00:00Z"), seoul, DEFAULT_DAY_START_HOUR),
            d("2026-12-21")
        );
    }

    #[test]
    fn six_am_keeps_0130_on_previous_day_and_turns_over_at_0600() {
        let utc_tz = Tz::UTC;
        assert_eq!(
            person_day(utc("2026-12-21T01:30:00Z"), utc_tz, 6),
            d("2026-12-20")
        );
        assert_eq!(
            person_day(utc("2026-12-21T05:59:59Z"), utc_tz, 6),
            d("2026-12-20")
        );
        assert_eq!(
            person_day(utc("2026-12-21T06:00:00Z"), utc_tz, 6),
            d("2026-12-21")
        );

        let (start, end) = day_bounds(d("2026-12-20"), utc_tz, 6);
        assert_eq!(start, utc("2026-12-20T06:00:00Z"));
        assert_eq!(end, utc("2026-12-21T06:00:00Z"));
    }

    #[test]
    fn dst_transitions_preserve_day_bounds_bijection() {
        // Spring forward in America/New_York: 2026-03-08 02:00 EST -> 03:00 EDT.
        let ny: Tz = "America/New_York".parse().unwrap();
        let (s2, e2) = day_bounds(d("2026-03-08"), ny, 2);
        assert_eq!(s2, utc("2026-03-08T07:00:00Z")); // 03:00 EDT (first instant >= 02:00)
        assert_eq!(e2, utc("2026-03-09T06:00:00Z")); // 02:00 EDT
        assert_eq!(
            person_day(s2 - chrono::Duration::seconds(1), ny, 2),
            d("2026-03-07")
        );
        assert_eq!(person_day(s2, ny, 2), d("2026-03-08"));
        assert_eq!(
            person_day(e2 - chrono::Duration::seconds(1), ny, 2),
            d("2026-03-08")
        );
        assert_eq!(person_day(e2, ny, 2), d("2026-03-09"));
        assert_eq!((e2 - s2).num_hours(), 23);

        // With 06:00 on spring forward day, 05:59:59 EDT is still previous day, 06:00 EDT starts new day.
        assert_eq!(
            person_day(utc("2026-03-08T09:59:59Z"), ny, 6),
            d("2026-03-07")
        );
        assert_eq!(
            person_day(utc("2026-03-08T10:00:00Z"), ny, 6),
            d("2026-03-08")
        );

        // Fall back in America/New_York: 2026-11-01 02:00 EDT -> 01:00 EST (01:00 occurs twice).
        let (f1, fe1) = day_bounds(d("2026-11-01"), ny, 1);
        assert_eq!(f1, utc("2026-11-01T05:00:00Z")); // 01:00 EDT (earliest)
        assert_eq!(fe1, utc("2026-11-02T06:00:00Z")); // 01:00 EST
        assert_eq!((fe1 - f1).num_hours(), 25);
        assert_eq!(
            person_day(utc("2026-11-01T04:59:59Z"), ny, 1),
            d("2026-10-31")
        );
        assert_eq!(
            person_day(utc("2026-11-01T05:00:00Z"), ny, 1),
            d("2026-11-01")
        );
        assert_eq!(
            person_day(utc("2026-11-01T06:30:00Z"), ny, 1),
            d("2026-11-01")
        ); // second 01:30

        // With 06:00 on fall back day, 05:30 EST is still 2026-10-31, 06:00 EST starts 2026-11-01.
        assert_eq!(
            person_day(utc("2026-11-01T10:30:00Z"), ny, 6),
            d("2026-10-31")
        );
        assert_eq!(
            person_day(utc("2026-11-01T11:00:00Z"), ny, 6),
            d("2026-11-01")
        );

        // 30-minute DST gap in Australia/Lord_Howe: 2026-10-04 02:00 -> 02:30.
        let lh: Tz = "Australia/Lord_Howe".parse().unwrap();
        let (ls, le) = day_bounds(d("2026-10-04"), lh, 2);
        assert_eq!(
            person_day(ls - chrono::Duration::seconds(1), lh, 2),
            d("2026-10-03")
        );
        assert_eq!(person_day(ls, lh, 2), d("2026-10-04"));
        assert_eq!(
            person_day(le - chrono::Duration::seconds(1), lh, 2),
            d("2026-10-04")
        );
        assert_eq!(person_day(le, lh, 2), d("2026-10-05"));

        // 2-hour fall-back crossing start_hour=2 in Antarctica/Troll: 2026-10-25 00:00Z is 02:00 +02,
        // 01:00Z falls back to 00:00 +00, 01:30Z is 00:30 +00, 03:00Z is 02:00 +00. Day must not move backwards.
        let troll: Tz = "Antarctica/Troll".parse().unwrap();
        let (ts, te) = day_bounds(d("2026-10-25"), troll, 2);
        assert_eq!(ts, utc("2026-10-25T00:00:00Z"));
        assert_eq!(
            person_day(utc("2026-10-24T23:59:59Z"), troll, 2),
            d("2026-10-24")
        );
        assert_eq!(
            person_day(utc("2026-10-25T00:30:00Z"), troll, 2),
            d("2026-10-25")
        );
        assert_eq!(
            person_day(utc("2026-10-25T01:30:00Z"), troll, 2),
            d("2026-10-25")
        );
        assert_eq!(
            person_day(utc("2026-10-25T02:30:00Z"), troll, 2),
            d("2026-10-25")
        );
        assert_eq!(
            person_day(te - chrono::Duration::seconds(1), troll, 2),
            d("2026-10-25")
        );
        assert_eq!(person_day(te, troll, 2), d("2026-10-26"));
    }

    #[test]
    fn period_starts_stay_ordered_across_month_and_week_boundaries() {
        // 2026-12-01 is Tuesday; at 01:30Z with 06:00 start, person_day is 2026-11-30 (Monday).
        let (day_s, week_s, month_s) = period_starts(utc("2026-12-01T01:30:00Z"), Tz::UTC, 6);
        assert_eq!(day_s, utc("2026-11-30T06:00:00Z"));
        assert_eq!(week_s, utc("2026-11-30T06:00:00Z"));
        assert_eq!(month_s, utc("2026-11-01T06:00:00Z"));
        assert!(day_s >= week_s && day_s >= month_s);

        // At 06:00Z, day and month roll over to December 2026.
        let (day_s2, week_s2, month_s2) = period_starts(utc("2026-12-01T06:00:00Z"), Tz::UTC, 6);
        assert_eq!(day_s2, utc("2026-12-01T06:00:00Z"));
        assert_eq!(week_s2, utc("2026-11-30T06:00:00Z"));
        assert_eq!(month_s2, utc("2026-12-01T06:00:00Z"));
    }
}
