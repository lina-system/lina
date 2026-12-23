//! When a source really collected. Each report appends one interval; the state of a time is computed from the facts of
//! the interval that covers it and is never stored. A report can claim the switch was on when it was not, so the times
//! the store knows the source was off count over every report.

use std::collections::BTreeSet;
use std::time::SystemTime;

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_postgres::Row;

use super::sources::{Kind, Source};
use super::{CaptureError, invalid, time};
use crate::store::Transaction;

/// The longest range one read answers.
pub const MOST: TimeDelta = TimeDelta::days(31);
/// How far a device's clock may run ahead of the core's.
pub(super) const CLOCK_SKEW: TimeDelta = TimeDelta::minutes(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Switch {
    On,
    Off,
}

/// What a source says about the time since its last report.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub from: String,
    pub until: String,
    pub switch: Switch,
    /// Why a switched-on source could not collect, such as `grant_revoked` or `provider_blocked`.
    pub blocked: Option<String>,
    pub last_read_at: Option<String>,
    /// When the oldest observation still waiting for extraction was made.
    pub oldest_pending_at: Option<String>,
    #[serde(default)]
    pub dropped: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// No interval covers the time: nothing can be said about it.
    NotRecorded,
    Off,
    Blocked,
    /// The process was alive, but its reads or the extraction behind them stood still.
    Stalled,
    Covered,
}

#[derive(Clone, Debug)]
pub struct Interval {
    pub from: DateTime<Utc>,
    pub until: DateTime<Utc>,
    pub switch: Switch,
    pub blocked: Option<String>,
    pub last_read_at: Option<DateTime<Utc>>,
    pub last_keep_at: Option<DateTime<Utc>>,
    pub oldest_pending_at: Option<DateTime<Utc>>,
    pub dropped: i64,
}

impl Interval {
    pub(super) fn from_row(row: &Row) -> Self {
        let at = |name: &str| {
            row.get::<_, Option<SystemTime>>(name)
                .map(DateTime::<Utc>::from)
        };
        Self {
            from: row.get::<_, SystemTime>("from_at").into(),
            until: row.get::<_, SystemTime>("until_at").into(),
            switch: if row.get::<_, &str>("switch") == "on" {
                Switch::On
            } else {
                Switch::Off
            },
            blocked: row.get("blocked"),
            last_read_at: at("last_read_at"),
            last_keep_at: at("last_keep_at"),
            oldest_pending_at: at("oldest_pending_at"),
            dropped: row.get("dropped"),
        }
    }

    /// From when the interval's facts say nothing came through any more.
    fn stalls_at(&self, stall_after: TimeDelta) -> DateTime<Utc> {
        let read = self.last_read_at.map_or(self.from, |at| at + stall_after);
        self.oldest_pending_at
            .map_or(read, |pending| read.min(pending + stall_after))
    }

    fn state_at(&self, at: DateTime<Utc>, stall_after: TimeDelta) -> (State, Option<&str>) {
        match (self.switch, &self.blocked) {
            (Switch::Off, _) => (State::Off, None),
            (Switch::On, Some(reason)) => (State::Blocked, Some(reason)),
            (Switch::On, None) if at >= self.stalls_at(stall_after) => (State::Stalled, None),
            (Switch::On, None) => (State::Covered, None),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub from: DateTime<Utc>,
    pub until: DateTime<Utc>,
    pub state: State,
    pub reason: Option<String>,
}

pub fn rfc3339(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

impl Segment {
    pub fn json(&self) -> Value {
        json!({"from": rfc3339(self.from), "until": rfc3339(self.until), "state": self.state, "reason": self.reason})
    }
}

/// The state of every moment of `[from, until)`. `intervals` are in the order they were recorded, and where two cover
/// the same moment the later record counts.
pub fn timeline(
    intervals: &[Interval],
    stall_after: TimeDelta,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Vec<Segment> {
    let mut edges = vec![(from, None), (until, None)];
    for (index, interval) in intervals.iter().enumerate() {
        let (starts, ends) = (interval.from.max(from), interval.until.min(until));
        if starts >= ends {
            continue;
        }
        edges.push((starts, Some((index, true))));
        edges.push((ends, Some((index, false))));
        // The state can change inside an interval only here.
        let stalls = interval.stalls_at(stall_after);
        if starts < stalls && stalls < ends {
            edges.push((stalls, None));
        }
    }
    edges.sort_unstable();
    let mut covering = BTreeSet::new();
    let mut segments: Vec<Segment> = Vec::new();
    for (n, (at, change)) in edges.iter().enumerate() {
        match change {
            Some((index, true)) => {
                covering.insert(*index);
            }
            Some((index, false)) => {
                covering.remove(index);
            }
            None => {}
        }
        let Some((next, _)) = edges.get(n + 1).filter(|(next, _)| next > at) else {
            continue;
        };
        let (state, reason) = covering.last().map_or((State::NotRecorded, None), |index| {
            intervals[*index].state_at(*at, stall_after)
        });
        match segments.last_mut() {
            Some(last) if last.state == state && last.reason.as_deref() == reason => {
                last.until = *next
            }
            _ => segments.push(Segment {
                from: *at,
                until: *next,
                state,
                reason: reason.map(str::to_owned),
            }),
        }
    }
    segments
}

/// The state now, from the latest interval. A source that stopped reporting is not recorded, whatever it last said.
pub fn current(
    source: &Source,
    latest: Option<&Interval>,
    now: DateTime<Utc>,
) -> (State, Option<String>) {
    if !source.enabled {
        return (State::Off, None);
    }
    match latest.filter(|interval| now - interval.until <= source.stall_after) {
        None => (State::NotRecorded, None),
        Some(interval) => {
            let (state, reason) = interval.state_at(now, source.stall_after);
            (state, reason.map(str::to_owned))
        }
    }
}

/// A report whose times and codes hold together.
pub struct Checked {
    from: DateTime<Utc>,
    until: DateTime<Utc>,
    switch: Switch,
    blocked: Option<String>,
    last_read_at: Option<DateTime<Utc>>,
    oldest_pending_at: Option<DateTime<Utc>>,
    dropped: u32,
    /// Items of the same pass the store refused because the source was off by then.
    pub(super) refused: usize,
    received_at: DateTime<Utc>,
}

pub fn check(
    source: &Source,
    report: &Report,
    now: DateTime<Utc>,
) -> Result<Checked, CaptureError> {
    if source.kind == Kind::Submission {
        return Err(invalid("a submission source has no coverage"));
    }
    let optional =
        |name, value: &Option<String>| value.as_deref().map(|at| time(name, at)).transpose();
    let checked = Checked {
        from: time("from", &report.from)?,
        until: time("until", &report.until)?,
        switch: report.switch,
        blocked: report.blocked.clone(),
        last_read_at: optional("last_read_at", &report.last_read_at)?,
        oldest_pending_at: optional("oldest_pending_at", &report.oldest_pending_at)?,
        dropped: report.dropped,
        refused: 0,
        received_at: now,
    };
    if checked.from >= checked.until || checked.until > now + CLOCK_SKEW {
        return Err(invalid(
            "from must be before until, and until not in the future",
        ));
    }
    // One read at the end says nothing about hours before it, as after a sleep. A periodic pass reads its whole interval.
    if source.kind == Kind::Stream
        && (checked.switch, &checked.blocked) == (Switch::On, &None)
        && checked.until - checked.from > source.stall_after
    {
        return Err(invalid(
            "a stream reports at most stall_after_seconds at once and leaves out time it did not run",
        ));
    }
    if checked.last_read_at.max(checked.oldest_pending_at) > Some(checked.until) {
        return Err(invalid(
            "last_read_at and oldest_pending_at must not be after until",
        ));
    }
    let code = |c: &str| {
        c.len() <= 40
            && c.starts_with(|c: char| c.is_ascii_lowercase())
            && c.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    if checked.blocked.as_deref().is_some_and(|c| !code(c)) {
        return Err(invalid(
            "blocked must be a code of lower-case letters, digits and underscores, at most 40",
        ));
    }
    Ok(checked)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Recorded {
    Recorded,
    /// The same interval with the same facts was recorded before.
    Repeated,
    /// The interval is recorded with other facts, which stay.
    Conflict,
}

pub async fn record(
    tx: &Transaction<'_>,
    source: &Source,
    report: &Checked,
) -> Result<Recorded, CaptureError> {
    let system = |at: Option<DateTime<Utc>>| at.map(SystemTime::from);
    let row = tx
        .query_one(
            "SELECT capture.record_coverage($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            &[
                &source.id,
                &SystemTime::from(report.from),
                &SystemTime::from(report.until),
                &match report.switch {
                    Switch::On => "on",
                    Switch::Off => "off",
                },
                &report.blocked,
                &system(report.last_read_at),
                &system(report.oldest_pending_at),
                &i64::from(report.dropped),
                &(report.refused as i64),
                &SystemTime::from(report.received_at),
            ],
        )
        .await?;
    match row.get(0) {
        "recorded" => Ok(Recorded::Recorded),
        "repeated" => Ok(Recorded::Repeated),
        "conflict" => Ok(Recorded::Conflict),
        _ => Err(CaptureError::Missing),
    }
}

/// When the source last read well.
pub(super) async fn last_read(
    tx: &Transaction<'_>,
    source: &Source,
) -> Result<Option<DateTime<Utc>>, CaptureError> {
    let sql = "SELECT max(last_read_at) FROM capture.coverage WHERE source_id = $1";
    let row = tx.query_one(sql, &[&source.id]).await?;
    Ok(row.get::<_, Option<SystemTime>>(0).map(Into::into))
}

/// The intervals that touch `[from, until)`, in the order they were recorded, and after them the parts of each for which
/// the source was switched off.
pub async fn read(
    tx: &Transaction<'_>,
    source: &Source,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Vec<Interval>, CaptureError> {
    if source.kind == Kind::Submission {
        return Err(invalid("a submission source has no coverage"));
    }
    if from >= until || until - from > MOST {
        return Err(invalid("from must be before until, at most 31 days apart"));
    }
    let rows = tx
        .query(
            "WITH told AS (SELECT * FROM capture.coverage WHERE source_id = $1 AND until_at > $2 AND from_at < $3)
             SELECT from_at, until_at, switch, blocked, last_read_at, last_keep_at, oldest_pending_at,
                 dropped + refused AS dropped, coverage_id
             FROM told
             UNION ALL
             SELECT greatest(c.from_at, w.from_at), least(c.until_at, w.until_at), 'off', NULL, NULL, NULL, NULL, 0, NULL
             FROM told AS c JOIN capture.off_times AS w
                 ON w.source_id = c.source_id AND w.from_at < c.until_at AND w.until_at > c.from_at
             ORDER BY coverage_id NULLS LAST",
            &[&source.id, &SystemTime::from(from), &SystemTime::from(until)],
        )
        .await?;
    Ok(rows.iter().map(Interval::from_row).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_900_000_000 + minute * 60, 0).unwrap()
    }

    fn interval(from: i64, until: i64, read: Option<i64>) -> Interval {
        Interval {
            from: at(from),
            until: at(until),
            switch: Switch::On,
            blocked: None,
            last_read_at: read.map(at),
            last_keep_at: None,
            oldest_pending_at: None,
            dropped: 0,
        }
    }

    fn states(intervals: &[Interval], until: i64) -> Vec<(i64, State, Option<String>)> {
        timeline(intervals, TimeDelta::minutes(5), at(0), at(until))
            .into_iter()
            .map(|s| ((s.from - at(0)).num_minutes(), s.state, s.reason))
            .collect()
    }

    #[test]
    fn a_suspended_machine_leaves_a_gap_that_is_not_recorded() {
        let kept = [interval(0, 10, Some(10)), interval(40, 50, Some(50))];
        assert_eq!(
            states(&kept, 60),
            [
                (0, State::Covered, None),
                (10, State::NotRecorded, None),
                (40, State::Covered, None),
                (50, State::NotRecorded, None),
            ]
        );
    }

    #[test]
    fn a_stale_success_stalls_until_a_new_read_recovers_it() {
        let kept = [
            interval(0, 10, Some(2)),
            interval(10, 20, Some(2)),
            interval(20, 30, Some(30)),
        ];
        assert_eq!(
            states(&kept, 30),
            [
                (0, State::Covered, None),
                (7, State::Stalled, None),
                (20, State::Covered, None),
            ]
        );
    }

    #[test]
    fn a_revoked_grant_and_a_blocked_provider_name_their_reason() {
        let blocked = |from, until, reason: &str| Interval {
            blocked: Some(reason.to_owned()),
            ..interval(from, until, Some(from))
        };
        let kept = [
            blocked(0, 10, "grant_revoked"),
            blocked(10, 20, "provider_blocked"),
            interval(20, 30, Some(30)),
        ];
        assert_eq!(
            states(&kept, 30),
            [
                (0, State::Blocked, Some("grant_revoked".to_owned())),
                (10, State::Blocked, Some("provider_blocked".to_owned())),
                (20, State::Covered, None),
            ]
        );
    }

    #[test]
    fn extraction_that_stands_still_stalls_a_source_whose_reads_are_fresh() {
        let kept = [Interval {
            oldest_pending_at: Some(at(0)),
            ..interval(0, 10, Some(10))
        }];
        assert_eq!(
            states(&kept, 10),
            [(0, State::Covered, None), (5, State::Stalled, None)]
        );
    }

    #[test]
    fn the_later_record_counts_where_two_overlap() {
        let off = Interval {
            switch: Switch::Off,
            ..interval(5, 15, None)
        };
        assert_eq!(
            states(&[interval(0, 20, Some(20)), off], 20),
            [
                (0, State::Covered, None),
                (5, State::Off, None),
                (15, State::Covered, None),
            ]
        );
    }
}
