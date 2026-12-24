//! Pure deterministic deferred reply timing ("Feeling like a person", 12-10).
//!
//! Computes `deliver_after` from stored state: closeness, agent mood/energy, agent activity,
//! the person's usual reading hours, whether the person is actively in the conversation, and an upper
//! delay cap.

use chrono::{DateTime, TimeDelta, TimeZone as _, Timelike as _, Utc};
use chrono_tz::Tz;

use super::{Class, Kind, Purpose};

/// Default upper bound on deferred reply delay (30 minutes).
pub const DEFAULT_MAX_DELAY_SECS: u64 = 1800;

/// Inputs for computing when a deferred reply should be delivered.
#[derive(Clone, Debug)]
pub struct DeliverAfterInput {
    pub now: DateTime<Utc>,
    pub zone: Tz,
    pub kind: Kind,
    pub purpose: Purpose,
    pub class: Class,
    /// True when the person is currently active in the conversation.
    pub in_conversation: bool,
    /// Stored relationship closeness in `[0.0, 1.0]` (higher means warmer, shorter wait).
    pub closeness: f32,
    /// Stored agent mood/energy in `[0.0, 1.0]` (higher means more energetic, shorter wait).
    pub mood_energy: f32,
    /// True when the agent is currently busy or away in another activity/location.
    pub agent_busy: bool,
    /// The person's usual reading hours (0..=23 in `zone`). Empty defaults to daytime 08..=21.
    pub usual_read_hours: Vec<u8>,
    /// Upper bound in seconds for the pacing delay.
    pub max_delay_secs: u64,
}

/// Pure deterministic computation of `deliver_after`.
///
/// Returns `None` when the message should be delivered immediately:
/// - protective or urgent notifications (`risk`, or `now` items other than `reach_out`),
/// - active conversation (`in_conversation == true`),
/// - immediate acknowledgements (`purpose == Purpose::Acknowledgement`).
///
/// Otherwise computes a deterministic human-like delay bounded by `max_delay_secs`, moved to the
/// person's next usual reading hour when one lies within that bound.
pub fn compute_deliver_after(input: &DeliverAfterInput) -> Option<DateTime<Utc>> {
    // Protective, urgent, in-conversation, or acknowledgement messages deliver immediately.
    if input.kind == Kind::Risk
        || (input.class == Class::Now && input.kind != Kind::ReachOut)
        || input.in_conversation
        || input.purpose == Purpose::Acknowledgement
    {
        return None;
    }

    let closeness = input.closeness.clamp(0.0, 1.0);
    let energy = input.mood_energy.clamp(0.0, 1.0);

    // Base delay in seconds from stored closeness, mood/energy, and agent activity.
    // Closer relationship and higher energy reduce delay; busy/away adds delay.
    let closeness_factor = 1.0 - 0.55 * closeness;
    let energy_factor = 1.0 - 0.35 * energy;
    let base_secs: f64 = if input.agent_busy { 600.0 } else { 180.0 };
    let raw_delay = (base_secs * f64::from(closeness_factor) * f64::from(energy_factor)).round();
    let capped_delay = (raw_delay.max(0.0) as u64).min(input.max_delay_secs);

    let mut candidate = input.now + TimeDelta::seconds(capped_delay as i64);

    // Prefer a usual reading hour of the person within the cap when one exists.
    let max_at = input.now + TimeDelta::seconds(input.max_delay_secs as i64);
    if !input.usual_read_hours.is_empty()
        && let Some(aligned) =
            align_to_read_hour(candidate, max_at, input.zone, &input.usual_read_hours)
    {
        candidate = aligned;
    }

    if candidate <= input.now {
        None
    } else {
        Some(candidate)
    }
}

/// If `candidate`'s local hour is not in `usual_read_hours`, finds the earliest hour in
/// `usual_read_hours` at or before `max_at`.
fn align_to_read_hour(
    candidate: DateTime<Utc>,
    max_at: DateTime<Utc>,
    zone: Tz,
    usual_read_hours: &[u8],
) -> Option<DateTime<Utc>> {
    let local = candidate.with_timezone(&zone);
    let current_hour = local.hour() as u8;
    if usual_read_hours.contains(&current_hour) {
        return Some(candidate);
    }

    // Check up to 24 upcoming hour boundaries without exceeding max_at.
    let mut probe = {
        let next_hour_local = (local + TimeDelta::hours(1))
            .with_minute(0)
            .and_then(|dt| dt.with_second(0))
            .and_then(|dt| dt.with_nanosecond(0))?;
        next_hour_local.with_timezone(&Utc)
    };

    for _ in 0..24 {
        if probe > max_at {
            return None;
        }
        let h = probe.with_timezone(&zone).hour() as u8;
        if usual_read_hours.contains(&h) {
            return Some(probe);
        }
        let next_local = probe.with_timezone(&zone) + TimeDelta::hours(1);
        let naive = next_local
            .date_naive()
            .and_hms_opt(next_local.hour(), 0, 0)?;
        probe = zone
            .from_local_datetime(&naive)
            .earliest()
            .or_else(|| zone.from_local_datetime(&naive).latest())?
            .with_timezone(&Utc);
    }
    None
}
