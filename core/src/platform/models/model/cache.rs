//! Prompt-cache breaks of a conversation (lina#20): which request rewrote the large prefix its stream had cached, why,
//! and what the rewrite cost.
//!
//! A break is proven only from what a gateway reported, never inferred from an input total, a gap or a configured
//! price. The previous request of a stream reports `P`, the reusable prefix it left; the current one reports its
//! cache reads `R`, cache writes `W` and the part of the writes that is new material `S`. The prefix was rewritten
//! when `W - S == P - R` and that amount reaches [`MIN_REWRITE_TOKENS`]. A request missing any of the four is
//! [`Assessment::Insufficient`]: not a break, and not a measured zero either.

mod read;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Datelike as _, NaiveDate, TimeZone as _, Utc};
use chrono_tz::Tz;

pub use read::{day_of, evidence, zone};

/// The smallest rewrite that counts: a prefix shorter than this is not a large prefix.
pub const MIN_REWRITE_TOKENS: u64 = 4096;

/// The purposes whose requests carry a conversation's own prefix. A subagent's, a summary's or a search's carry
/// another, so they never take part in a stream.
const STREAMS: [&str; 2] = ["turn", "goal_turn"];

/// An amount in millionths of a millionth of a US dollar: a write price is given per million tokens in millionths of
/// a dollar, so a token count times that price is exact here and no rounding enters a sum or a threshold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Picodollars(pub u128);

impl Picodollars {
    pub fn of_micro(micro: u64) -> Self {
        Self(u128::from(micro) * 1_000_000)
    }

    /// Millionths of a dollar, exactly: a whole number, or a decimal of at most six places.
    pub fn micro_text(self) -> String {
        self.decimal(6)
    }

    /// Dollars, exactly: a whole number, or a decimal of at most twelve places.
    pub fn usd_text(self) -> String {
        self.decimal(12)
    }

    fn decimal(self, places: u32) -> String {
        let unit = 10u128.pow(places);
        let (whole, part) = (self.0 / unit, self.0 % unit);
        if part == 0 {
            whole.to_string()
        } else {
            format!("{whole}.{part:0width$}", width = places as usize)
                .trim_end_matches('0')
                .to_owned()
        }
    }
}

/// What a gateway reported of one request's prompt cache; each field absent when it reported none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub provider: Option<String>,
    pub eligible_prefix: Option<u64>,
    pub new_suffix_write: Option<u64>,
    pub write_micro_usd_per_mtok: Option<u64>,
    /// Epoch milliseconds.
    pub expires_at: Option<i64>,
}

/// One request of the usage ledger, as far as a break needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub id: String,
    pub agent: String,
    pub conversation: String,
    pub purpose: String,
    pub turn: String,
    /// Epoch milliseconds.
    pub started_at: i64,
    pub failed: bool,
    pub model: String,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub report: Report,
    /// The core process that sent the request.
    pub instance: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    CompactionCommitted,
    MemoryReinserted {
        prefix: bool,
    },
    RestartCompleted {
        before: String,
        after: String,
        affected_turns: Vec<String>,
    },
    FrozenPluginSectionRestoreFailed,
    /// Seen, but never the cause of a rewrite: an interrupted turn, for one.
    Unrelated,
}

/// Something the core confirmed in one conversation at one time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub agent: String,
    pub conversation: String,
    /// Epoch milliseconds.
    pub at: i64,
    pub kind: EventKind,
}

/// Why a prefix was rewritten, first match wins in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    Compaction,
    MemoryReinjection,
    Restart,
    ExpiryAfterGap,
    ModelSwitch,
    ProviderSwitch,
    Other(Detail),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    FrozenPluginSectionRestoreFailed,
    Unknown,
}

impl Cause {
    pub fn name(self) -> &'static str {
        match self {
            Self::Compaction => "compaction",
            Self::MemoryReinjection => "memory_reinjection",
            Self::Restart => "restart",
            Self::ExpiryAfterGap => "expiry_after_gap",
            Self::ModelSwitch => "model_switch",
            Self::ProviderSwitch => "provider_switch",
            Self::Other(_) => "other",
        }
    }

    pub fn detail(self) -> Option<&'static str> {
        match self {
            Self::Other(Detail::FrozenPluginSectionRestoreFailed) => {
                Some("frozen_plugin_section_restore_failed")
            }
            Self::Other(Detail::Unknown) => Some("unknown"),
            _ => None,
        }
    }
}

/// A proven rewrite of one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rewrite {
    pub tokens: u64,
    /// None when the gateway reported no write price; an explicit zero price costs zero.
    pub cost: Option<Picodollars>,
    pub cause: Cause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Assessment {
    /// No rewrite is proven: the cached prefix was read, the stream had none yet, or the writes are not the lost reads.
    Intact,
    /// A count or an attribution the proof needs was not reported.
    Insufficient,
    Broken(Rewrite),
}

/// Assesses `current` against the previous request of its stream, with the events of its conversation.
pub fn assess(previous: Option<&Call>, current: &Call, events: &[Event]) -> Assessment {
    let Some(previous) = previous else {
        return Assessment::Intact;
    };
    let (Some(prefix), Some(read), Some(write), Some(suffix)) = (
        previous.report.eligible_prefix,
        current.cache_read,
        current.cache_write,
        current.report.new_suffix_write,
    ) else {
        return Assessment::Insufficient;
    };
    let (Some(rewritten), Some(lost)) = (write.checked_sub(suffix), prefix.checked_sub(read))
    else {
        return Assessment::Intact;
    };
    if rewritten != lost || rewritten < MIN_REWRITE_TOKENS {
        return Assessment::Intact;
    }
    let cost = current
        .report
        .write_micro_usd_per_mtok
        .map(|price| Picodollars(u128::from(rewritten) * u128::from(price)));
    Assessment::Broken(Rewrite {
        tokens: rewritten,
        cost,
        cause: cause(previous, current, events),
    })
}

fn cause(previous: &Call, current: &Call, events: &[Event]) -> Cause {
    let within: Vec<&EventKind> = events
        .iter()
        .filter(|e| {
            e.agent == current.agent
                && e.conversation == current.conversation
                && previous.started_at < e.at
                && e.at <= current.started_at
        })
        .map(|e| &e.kind)
        .collect();
    let seen = |want: fn(&EventKind) -> bool| within.iter().any(|kind| want(kind));
    let restarted_by_event = within.iter().any(|kind| {
        matches!(kind, EventKind::RestartCompleted { before, after, affected_turns }
            if previous.instance.as_ref() == Some(before)
                && current.instance.as_ref() == Some(after)
                && affected_turns.contains(&previous.turn))
    });
    // Each request records the core process that sent it, so another process on the next request is a restart
    // between the two, in this very stream.
    let restarted_between = matches!(
        (&previous.instance, &current.instance),
        (Some(before), Some(after)) if before != after
    );
    let expired = previous
        .report
        .expires_at
        .is_some_and(|at| current.started_at > at);
    let provider_switched = matches!(
        (&previous.report.provider, &current.report.provider),
        (Some(before), Some(after)) if before != after
    );
    if seen(|k| matches!(k, EventKind::CompactionCommitted)) {
        Cause::Compaction
    } else if seen(|k| matches!(k, EventKind::MemoryReinserted { prefix: true })) {
        Cause::MemoryReinjection
    } else if restarted_by_event || restarted_between {
        Cause::Restart
    } else if expired {
        Cause::ExpiryAfterGap
    } else if previous.model != current.model {
        Cause::ModelSwitch
    } else if provider_switched {
        Cause::ProviderSwitch
    } else if seen(|k| matches!(k, EventKind::FrozenPluginSectionRestoreFailed)) {
        Cause::Other(Detail::FrozenPluginSectionRestoreFailed)
    } else {
        Cause::Other(Detail::Unknown)
    }
}

/// One proven rewrite of a call, kept for its day's sum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Charge {
    pub call: String,
    pub at: i64,
    pub tokens: u64,
    pub cost: Option<Picodollars>,
}

/// The rewrites of one turn: its first affected request sets the time, the day and the cause.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Break {
    pub day: NaiveDate,
    pub agent: String,
    pub conversation: String,
    pub purpose: String,
    pub turn: String,
    pub at: i64,
    pub cause: Cause,
    pub charges: Vec<Charge>,
}

impl Break {
    pub fn tokens(&self) -> u64 {
        self.charges.iter().map(|c| c.tokens).sum()
    }

    /// None when any of its rewrites has no price: a sum with a hole in it is not a known amount.
    pub fn cost(&self) -> Option<Picodollars> {
        self.charges
            .iter()
            .try_fold(Picodollars::default(), |sum, c| {
                Some(Picodollars(sum.0 + c.cost?.0))
            })
    }
}

/// What the record says of some local days.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ledger {
    /// In time order.
    pub breaks: Vec<Break>,
    /// The requests of those days whose evidence could not decide.
    pub insufficient: Vec<String>,
}

/// The breaks that began on one local day, and how many of its requests could not be assessed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Day {
    pub date: NaiveDate,
    /// In time order.
    pub breaks: Vec<Break>,
    pub insufficient: usize,
}

impl Day {
    /// The day `date` of a ledger read for it: a turn that began breaking the day before keeps its rewrites after
    /// midnight in that day's break.
    pub fn of(date: NaiveDate, ledger: Ledger) -> Self {
        let mut breaks = ledger.breaks;
        breaks.retain(|b| b.day == date);
        Self {
            date,
            breaks,
            insufficient: ledger.insufficient.len(),
        }
    }

    /// What the breaks with a price cost.
    pub fn known(&self) -> Picodollars {
        Picodollars(
            self.breaks
                .iter()
                .filter_map(Break::cost)
                .map(|c| c.0)
                .sum(),
        )
    }

    /// The breaks with a rewrite the gateway gave no price for, left out of [`Self::known`].
    pub fn unpriced(&self) -> usize {
        self.breaks.iter().filter(|b| b.cost().is_none()).count()
    }
}

pub const DATE_WRITTEN: &str = "date is a day written YYYY-MM-DD";

/// The day asked for: `date`, or today in `zone` when none is given.
pub fn asked_day(zone: Tz, date: Option<&str>) -> Result<NaiveDate, &'static str> {
    let Some(text) = date else {
        return Ok(local_day(
            zone,
            crate::outgoing::now_utc().timestamp_millis(),
        ));
    };
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        // Years of four digits, as written: chrono parses signed years out to its own limits, where a day has no next
        // day or no instant at its midnight in an eastern zone, and reading it would panic.
        .filter(|d| (1..=9999).contains(&d.year()))
        .ok_or(DATE_WRITTEN)
}

/// The local day of an instant in `zone`.
pub fn local_day(zone: Tz, at: i64) -> NaiveDate {
    DateTime::<Utc>::from_timestamp_millis(at)
        .expect("a stored time is in chrono's range")
        .with_timezone(&zone)
        .date_naive()
}

/// The instants `[start, end)` of a local day in `zone`, in epoch milliseconds.
pub fn day_bounds(zone: Tz, day: NaiveDate) -> (i64, i64) {
    let start = |d: NaiveDate| {
        let midnight = d.and_hms_opt(0, 0, 0).expect("midnight exists");
        // A zone that skips midnight starts the day at the first instant it has.
        zone.from_local_datetime(&midnight)
            .earliest()
            .or_else(|| {
                zone.from_local_datetime(&(midnight + chrono::Duration::hours(1)))
                    .earliest()
            })
            .expect("a day has a first hour")
            .timestamp_millis()
    };
    (
        start(day),
        start(day.succ_opt().expect("a next day exists")),
    )
}

/// The breaks and undecided requests of `days`, from `calls` that may reach back before them: the first request of a
/// day is assessed against the last one of its stream before it, whenever that was. A break is kept when it began on
/// one of `days` or has a rewrite on one: a turn held for days keeps its first day, and its later rewrites still count
/// in the cost of their own days.
pub fn ledger(calls: &[Call], events: &[Event], zone: Tz, days: &[NaiveDate]) -> Ledger {
    let mut seen = HashSet::new();
    let mut streams: BTreeMap<(&str, &str, &str), Vec<&Call>> = BTreeMap::new();
    for call in calls {
        if !seen.insert(call.id.as_str())
            || call.failed
            || !STREAMS.contains(&call.purpose.as_str())
        {
            continue;
        }
        streams
            .entry((&call.agent, &call.conversation, &call.purpose))
            .or_default()
            .push(call);
    }
    let mut out = Ledger::default();
    let mut turns: BTreeMap<(&str, &str, &str, &str), Break> = BTreeMap::new();
    for stream in streams.values_mut() {
        stream.sort_by_key(|c| c.started_at);
        for (i, current) in stream.iter().enumerate() {
            let previous = i.checked_sub(1).map(|p| stream[p]);
            match assess(previous, current, events) {
                Assessment::Intact => {}
                Assessment::Insufficient => {
                    if days.contains(&local_day(zone, current.started_at)) {
                        out.insufficient.push(current.id.clone());
                    }
                }
                Assessment::Broken(rewrite) => {
                    let charge = Charge {
                        call: current.id.clone(),
                        at: current.started_at,
                        tokens: rewrite.tokens,
                        cost: rewrite.cost,
                    };
                    let key = (
                        current.agent.as_str(),
                        current.conversation.as_str(),
                        current.purpose.as_str(),
                        current.turn.as_str(),
                    );
                    turns
                        .entry(key)
                        .or_insert_with(|| Break {
                            day: local_day(zone, current.started_at),
                            agent: current.agent.clone(),
                            conversation: current.conversation.clone(),
                            purpose: current.purpose.clone(),
                            turn: current.turn.clone(),
                            at: current.started_at,
                            cause: rewrite.cause,
                            charges: Vec::new(),
                        })
                        .charges
                        .push(charge);
                }
            }
        }
    }
    out.breaks = turns
        .into_values()
        .filter(|b| {
            days.contains(&b.day)
                || b.charges
                    .iter()
                    .any(|c| days.contains(&local_day(zone, c.at)))
        })
        .collect();
    out.breaks
        .sort_by(|a, b| (a.at, &a.agent, &a.conversation).cmp(&(b.at, &b.agent, &b.conversation)));
    out
}

/// The request at which the known rewrite costs of `day`, added in time order, first pass `threshold`; none when
/// they never do. Each rewrite counts on its own request's local day.
pub fn crossing(
    breaks: &[Break],
    zone: Tz,
    day: NaiveDate,
    threshold: Picodollars,
) -> Option<&Charge> {
    let mut charges: Vec<&Charge> = breaks
        .iter()
        .flat_map(|b| &b.charges)
        .filter(|c| c.cost.is_some() && local_day(zone, c.at) == day)
        .collect();
    charges.sort_by_key(|c| c.at);
    let mut sum = 0u128;
    charges.into_iter().find(|c| {
        sum += c.cost.map_or(0, |p| p.0);
        sum > threshold.0
    })
}
