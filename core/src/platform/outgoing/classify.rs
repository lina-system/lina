//! Single notification classification table, upgrade-only ordering, and channel presentation rules.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use super::{Class, InterruptionLevel, Kind};

/// Inputs to the single classification table in code.
#[derive(Clone, Copy, Debug)]
pub struct ClassifyInput {
    pub kind: Kind,
    pub blocking: bool,
    pub due_at: Option<DateTime<Utc>>,
    pub irreversible_loss_on_wait: bool,
    pub monitor_exceeded: bool,
    pub failed_or_stopped_run: bool,
    pub now: DateTime<Utc>,
    pub zone: Tz,
    pub day_start_hour: u8,
}

/// Returns true when `due_at` is today or already past in `zone` for a day beginning at `day_start_hour`.
pub fn is_due_today_or_past(
    due_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    zone: Tz,
    day_start_hour: u8,
) -> bool {
    let Some(due) = due_at else {
        return false;
    };
    crate::day::person_day(due, zone, day_start_hour)
        <= crate::day::person_day(now, zone, day_start_hour)
}

/// Single classification table for all outgoing records.
///
/// - `now`: `risk`; blocking `question`/`approval`/`hand_over` due today (in the person's time zone)
///   or marked with irreversible loss on wait; threshold-exceeded `monitor`; `reach_out` (rings at once).
/// - `later`: blocking `question`/`approval`/`hand_over` not in `now`; due `follow_up`; `goal_end`;
///   failed or stopped run notices; `report`.
/// - `listed`: non-blocking items, ordinary `notice`, and any item with no stricter rule.
pub fn classify(input: &ClassifyInput) -> Class {
    match input.kind {
        Kind::Risk => Class::Now,
        Kind::Question | Kind::Approval | Kind::HandOver => {
            if !input.blocking {
                Class::Listed
            } else if is_due_today_or_past(
                input.due_at,
                input.now,
                input.zone,
                input.day_start_hour,
            ) || input.irreversible_loss_on_wait
            {
                Class::Now
            } else {
                Class::Later
            }
        }
        Kind::Monitor => {
            if input.monitor_exceeded {
                Class::Now
            } else {
                Class::Listed
            }
        }
        Kind::ReachOut => Class::Now,
        Kind::FollowUp | Kind::GoalEnd | Kind::Report => Class::Later,
        Kind::Notice => {
            if input.failed_or_stopped_run {
                Class::Later
            } else {
                Class::Listed
            }
        }
    }
}

/// Classes only ever move upward (`listed` -> `later` -> `now`), never downward.
pub fn can_upgrade(from: Class, to: Class) -> bool {
    to.rank() > from.rank()
}

/// Platform interruption level for a released outgoing notification.
pub fn interruption_level(kind: Kind, class: Class) -> InterruptionLevel {
    match (kind, class) {
        (Kind::ReachOut, Class::Now) => InterruptionLevel::Active,
        (_, Class::Now) => InterruptionLevel::TimeSensitive,
        (_, Class::Later) => InterruptionLevel::Passive,
        (_, Class::Listed) => InterruptionLevel::None,
    }
}

/// Whether an open outgoing row contributes to the iPhone web app badge count.
/// Only open `now` items count. A `reach_out` and a crossed `monitor` tell the person something and wait for nothing:
/// no answer ends them, so counting one would leave a number nobody can clear.
pub fn counts_for_badge(kind: Kind, class: Class) -> bool {
    class == Class::Now && !matches!(kind, Kind::ReachOut | Kind::Monitor)
}
