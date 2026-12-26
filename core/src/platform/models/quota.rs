//! The stored samples of each account window's used percent (`public.quota_samples`) and how fast they rise (lina#64).
//! Times are Unix seconds, as the quota read serves them.

use std::collections::HashMap;
use std::time::Duration;

use crate::store::{StoreError, Transaction};

/// How often the core reads what the gateway keeps. That read asks no provider, so samples come only as often as the
/// gateway itself reads.
pub const EVERY: Duration = Duration::from_secs(10 * 60);
const KEPT_FOR: Duration = Duration::from_secs(14 * 24 * 3600);
pub const FIVE_HOURS: Duration = Duration::from_secs(5 * 3600);
pub const SEVEN_DAYS: Duration = Duration::from_secs(7 * 24 * 3600);

/// How far a reset time may move and still name the same reset: providers count it from the seconds left, so it shifts a
/// little between reads. The shortest window is hours long, so a new reset is always further away than this.
const SAME_RESET: f64 = 600.0;

/// A reading the gateway still keeps comes with the time it is already stored at, so it stays one sample. An account may
/// list a window's name twice; the first is the one kept.
const ADD: &str = "INSERT INTO public.quota_samples (account, window_key, at, percent, resets_at)
    SELECT w.account, w.window_key, to_timestamp(w.at), w.percent, to_timestamp(w.reset)
    FROM unnest($1::text[], $2::text[], $3::float8[], $4::float8[], $5::float8[])
        AS w(account, window_key, at, percent, reset)
    ON CONFLICT DO NOTHING";
const FORGET: &str = "DELETE FROM public.quota_samples WHERE account = ANY($1)";
const PRUNE: &str = "DELETE FROM public.quota_samples WHERE at < to_timestamp($1)";
const ADD_SIGHT: &str = "INSERT INTO public.quota_reading_sights (account, read_at, first_seen_at)
    SELECT DISTINCT w.account, to_timestamp(w.read_at), to_timestamp($3::float8)
    FROM unnest($1::text[], $2::float8[]) AS w(account, read_at)
    ON CONFLICT (account, read_at) DO NOTHING";
const READ_SIGHTS: &str = "SELECT w.ord, extract(epoch FROM s.first_seen_at)::float8
    FROM unnest($1::text[], $2::float8[]) WITH ORDINALITY AS w(account, read_at, ord)
    JOIN public.quota_reading_sights s
      ON s.account = w.account AND s.read_at = to_timestamp(w.read_at)";
const PRUNE_SIGHTS: &str =
    "DELETE FROM public.quota_reading_sights WHERE read_at < to_timestamp($1)";
const LAST: &str = "SELECT extract(epoch FROM max(at))::float8 FROM public.quota_samples";
const ALL: &str = "SELECT account, window_key, extract(epoch FROM at)::float8, percent,
        extract(epoch FROM resets_at)::float8
    FROM public.quota_samples ORDER BY account, window_key, at";

pub struct Reading<'a> {
    pub account: &'a str,
    pub window: &'a str,
    /// When the gateway read it.
    pub at: f64,
    pub percent: f64,
    pub reset: Option<f64>,
}

#[derive(Clone, Copy)]
pub struct Sample {
    at: f64,
    percent: f64,
    reset: Option<f64>,
}

#[derive(Clone, Copy)]
pub struct Pace {
    pub per_hour: f64,
    /// The hours between the first and the last sample the rate is taken from.
    pub hours: f64,
}

/// Every stored sample, oldest first, by account and window.
#[derive(Default)]
pub struct History(HashMap<(String, String), Vec<Sample>>);

impl History {
    pub async fn read(tx: &Transaction<'_>) -> Result<Self, StoreError> {
        let mut windows: HashMap<_, Vec<Sample>> = HashMap::new();
        for row in tx.query(ALL, &[]).await? {
            windows
                .entry((row.get(0), row.get(1)))
                .or_default()
                .push(Sample {
                    at: row.get(2),
                    percent: row.get(3),
                    reset: row.get(4),
                });
        }
        Ok(Self(windows))
    }

    pub fn of(&self, account: &str, window: &str) -> &[Sample] {
        self.0
            .get(&(account.to_owned(), window.to_owned()))
            .map_or(&[], Vec::as_slice)
    }
}

/// Records the first time the core saw any reading dated after `now`, and returns the stored first sight for each
/// `(account, read_at)` pair in input order.
pub async fn observe_readings(
    tx: &Transaction<'_>,
    now: f64,
    readings: &[(&str, f64)],
) -> Result<Vec<Option<f64>>, StoreError> {
    if readings.is_empty() {
        return Ok(Vec::new());
    }
    let (mut future_accounts, mut future_times) = (Vec::new(), Vec::new());
    for &(account, read_at) in readings {
        if read_at > now {
            future_accounts.push(account);
            future_times.push(read_at);
        }
    }
    if !future_accounts.is_empty() {
        tx.execute(ADD_SIGHT, &[&future_accounts, &future_times, &now])
            .await?;
    }
    let accounts: Vec<&str> = readings.iter().map(|&(account, _)| account).collect();
    let times: Vec<f64> = readings.iter().map(|&(_, read_at)| read_at).collect();
    let mut out = vec![None; readings.len()];
    for row in tx.query(READ_SIGHTS, &[&accounts, &times]).await? {
        let ord: i64 = row.get(0);
        if let Ok(index) = usize::try_from(ord - 1)
            && index < out.len()
        {
            out[index] = Some(row.get(1));
        }
    }
    Ok(out)
}

/// Stores the readings that are not stored yet and removes the samples older than [`KEPT_FOR`]. The `twins`, ids that
/// two cards share, lose their whole history: a step from the samples of one to those of the other would look like use.
pub async fn record(
    tx: &Transaction<'_>,
    now: f64,
    twins: &[&str],
    readings: &[Reading<'_>],
) -> Result<(), StoreError> {
    tx.execute(FORGET, &[&twins]).await?;
    let accounts: Vec<&str> = readings.iter().map(|r| r.account).collect();
    let windows: Vec<&str> = readings.iter().map(|r| r.window).collect();
    let times: Vec<f64> = readings.iter().map(|r| r.at).collect();
    let percents: Vec<f64> = readings.iter().map(|r| r.percent).collect();
    let resets: Vec<Option<f64>> = readings.iter().map(|r| r.reset).collect();
    tx.execute(ADD, &[&accounts, &windows, &times, &percents, &resets])
        .await?;
    let cutoff = now - KEPT_FOR.as_secs_f64();
    tx.execute(PRUNE, &[&cutoff]).await?;
    tx.execute(PRUNE_SIGHTS, &[&cutoff]).await?;
    Ok(())
}

/// How long a core that starts again waits before its first read. No sample is newer than the last read, so that read is
/// never late; it comes early when the gateway's readings are older, and at once when they are older than [`EVERY`].
pub async fn next_due(tx: &Transaction<'_>, now: f64) -> Result<Duration, StoreError> {
    let last: Option<f64> = tx.query_one(LAST, &[]).await?.get(0);
    Ok(last.map_or(Duration::ZERO, |at| {
        EVERY.saturating_sub(Duration::from_secs_f64((now - at).max(0.0)))
    }))
}

/// The rise at each sample: how far it is above the highest percent since the last reset. A fall alone is no reset, since
/// providers correct their counts downwards, so the climb back to that highest value is not counted again.
fn rises(samples: &[Sample]) -> Vec<f64> {
    let mut high = samples.first().map_or(0.0, |s| s.percent);
    // The last reset time the provider named, and when. An unused window may name none until its next use.
    let mut named: Option<(f64, f64)> = None;
    samples
        .iter()
        .map(|sample| {
            if let (Some((at, old)), Some(new)) = (named, sample.reset)
                && was_reset(sample, at, old, new, high)
            {
                high = 0.0;
            }
            if let Some(reset) = sample.reset {
                named = Some((sample.at, reset));
            }
            let rise = (sample.percent - high).max(0.0);
            high = high.max(sample.percent);
            rise
        })
        .collect()
}

/// Whether the window was reset between the reading at `at`, which named the reset `old`, and this sample, which names
/// `new`. A time that stays is taken for a correction, or a kept reading from before the reset that came without its time,
/// so a refill that keeps the time is missed. A later time counts as a reset in two cases, also when it is only the next
/// step of a window that refills bit by bit, which the gateway does not mark:
/// - The old time had passed at this reading: the window was reset as planned.
/// - It had not, but the time moved ahead by more than the time between the readings, and less is used: the provider
///   reset the window early. A sliding window, whose reset is always the same time away, moves only as fast as the clock.
fn was_reset(sample: &Sample, at: f64, old: f64, new: f64, high: f64) -> bool {
    let moved = new - old;
    let planned = old <= sample.at;
    let early = moved > sample.at - at + SAME_RESET && sample.percent < high;
    moved > SAME_RESET && (planned || early)
}

/// The rise per hour over the `span` that ends at the last sample; `None` when no two samples show it. The whole history
/// is walked, so a dip just before the span is not counted as a rise inside it.
pub fn pace(samples: &[Sample], now: f64, span: Duration) -> Option<Pace> {
    let span = span.as_secs_f64();
    let last = samples.last().filter(|s| s.at >= now - span)?;
    let start = last.at - span;
    // Start at the last sample before the span, so a full history covers all of it. One from before a gap in the
    // samples would count a rise of the gap.
    let inside = samples.partition_point(|s| s.at <= start);
    let first = inside
        .checked_sub(1)
        .filter(|&i| samples[i].at >= start - 2.0 * EVERY.as_secs_f64())
        .unwrap_or(inside);
    let hours = (last.at - samples[first].at) / 3600.0;
    let risen: f64 = rises(samples)[first + 1..].iter().sum();
    (hours > 0.0).then(|| Pace {
        per_hour: risen / hours,
        hours,
    })
}

/// Whether a window at `percent` is used up before its `reset` at this pace; `None` when the next reset is not known, or
/// the pace of a window that is not full yet. The pace counts from the reading of `percent`: use has gone on since then.
pub fn runs_out(
    percent: f64,
    reset: Option<f64>,
    read_at: Option<f64>,
    now: f64,
    pace: Option<Pace>,
) -> Option<bool> {
    let hours = (reset.filter(|at| *at > now)? - read_at.unwrap_or(now)) / 3600.0;
    let left = 100.0 - percent;
    Some(left <= 0.0 || left < pace?.per_hour * hours)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: f64 = 3600.0;

    /// Samples of (hour, percent, hour of the reset the provider names).
    fn samples(rows: &[(f64, f64, Option<f64>)]) -> Vec<Sample> {
        rows.iter()
            .map(|&(at, percent, reset)| Sample {
                at: at * HOUR,
                percent,
                reset: reset.map(|r| r * HOUR),
            })
            .collect()
    }

    fn risen(rows: &[(f64, f64, Option<f64>)]) -> f64 {
        rises(&samples(rows)).iter().sum()
    }

    #[test]
    fn a_reset_is_a_later_reset_time_and_never_a_fall_alone() {
        for (what, rows, want) in [
            (
                "a planned reset",
                &[(0.0, 80.0, Some(1.0)), (2.0, 5.0, Some(169.0))][..],
                5.0,
            ),
            (
                "a planned reset the use since has passed",
                &[(0.0, 10.0, Some(1.0)), (100.0, 30.0, Some(169.0))],
                30.0,
            ),
            (
                "an early reset",
                &[(0.0, 80.0, Some(60.0)), (0.2, 3.0, Some(168.2))],
                3.0,
            ),
            (
                "a window that names no reset until it is used again",
                &[
                    (0.0, 80.0, Some(1.0)),
                    (2.0, 0.0, None),
                    (9.0, 4.0, Some(177.0)),
                ],
                4.0,
            ),
            (
                "a dip while the reset time shifts by seconds",
                &[
                    (0.0, 40.0, Some(60.0)),
                    (0.2, 38.0, Some(60.01)),
                    (0.4, 41.0, Some(60.0)),
                ],
                1.0,
            ),
            (
                "a dip of a sliding window between readings hours apart",
                &[(0.0, 40.0, Some(5.0)), (2.0, 38.0, Some(7.0))],
                0.0,
            ),
            (
                "a dip of a sliding window",
                &[
                    (0.0, 40.0, Some(5.0)),
                    (0.2, 38.0, Some(5.2)),
                    (0.4, 41.0, Some(5.4)),
                ],
                1.0,
            ),
            (
                "a kept reading from before the reset",
                &[
                    (0.0, 80.0, Some(1.0)),
                    (2.0, 80.0, Some(1.0)),
                    (2.2, 2.0, Some(169.0)),
                ],
                2.0,
            ),
        ] {
            assert_eq!(risen(rows), want, "{what}");
        }
    }

    #[test]
    fn a_span_leaves_out_what_was_used_before_it() {
        let reset = Some(400.0);
        let rows = samples(&[
            (0.0, 50.0, reset),
            (100.0, 47.0, reset),
            (184.0, 50.0, reset),
            (268.0, 60.0, reset),
        ]);
        let pace_at = |now: f64, span| pace(&rows, now * HOUR, span);
        let week = pace_at(268.0, SEVEN_DAYS).unwrap();
        // The climb from 47 back to 50 is not above the highest value, which came before the span.
        assert_eq!((week.per_hour, week.hours), (10.0 / 168.0, 168.0));
        assert!(
            pace_at(268.0, FIVE_HOURS).is_none(),
            "one sample shows no rise"
        );
        assert!(
            pace_at(500.0, SEVEN_DAYS).is_none(),
            "no sample is that recent"
        );
    }
}
