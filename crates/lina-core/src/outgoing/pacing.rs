//! Pure deterministic deferred reply timing ("Feeling like a person", 12-10).
//!
//! Computes `deliver_after` from stored state: closeness, agent mood/energy, agent activity,
//! the person's usual reading hours, whether the person is actively in the conversation, DND and
//! quiet hours, and an upper delay cap.

use chrono::{DateTime, TimeDelta, TimeZone as _, Timelike as _, Utc};
use chrono_tz::Tz;

use super::dnd::DndState;
use super::{Class, Kind, Purpose};

/// Default upper bound on non-quiet deferred reply delay (30 minutes).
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
    /// Current DND / daily quiet hours configuration.
    pub dnd: DndState,
    /// Stored relationship closeness in `[0.0, 1.0]` (higher means warmer, shorter wait).
    pub closeness: f32,
    /// Stored agent mood/energy in `[0.0, 1.0]` (higher means more energetic, shorter wait).
    pub mood_energy: f32,
    /// True when the agent is currently busy or away in another activity/location.
    pub agent_busy: bool,
    /// The person's usual reading hours (0..=23 in `zone`). Empty defaults to daytime 08..=21.
    pub usual_read_hours: Vec<u8>,
    /// Upper bound in seconds for non-quiet pacing delay.
    pub max_delay_secs: u64,
}

/// Pure deterministic computation of `deliver_after`.
///
/// Returns `None` when the message should be delivered immediately:
/// - protective or urgent notifications (`risk`, or `now` items other than `reach_out`),
/// - active conversation (`in_conversation == true`),
/// - immediate acknowledgements (`purpose == Purpose::Acknowledgement`).
///
/// Otherwise computes a deterministic human-like delay bounded by `max_delay_secs`, then shifts
/// any timestamp falling inside DND or quiet hours to the end of the quiet window (and to the
/// person's next usual reading hour when outside quiet hours).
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
    let zone_name = input.zone.name();

    // Base delay in seconds from stored closeness, mood/energy, and agent activity.
    // Closer relationship and higher energy reduce delay; busy/away adds delay.
    let closeness_factor = 1.0 - 0.55 * closeness;
    let energy_factor = 1.0 - 0.35 * energy;
    let base_secs: f64 = if input.agent_busy { 600.0 } else { 180.0 };
    let raw_delay = (base_secs * f64::from(closeness_factor) * f64::from(energy_factor)).round();
    let capped_delay = (raw_delay.max(0.0) as u64).min(input.max_delay_secs);

    let mut candidate = input.now + TimeDelta::seconds(capped_delay as i64);

    // Never deliver during DND or daily quiet hours: shift to the end of any active quiet window.
    candidate = shift_out_of_quiet(candidate, &input.dnd, zone_name);

    // If the person has usual reading hours and we are not forced past max_delay by quiet hours,
    // prefer a reading hour within the cap when one exists, while never entering quiet hours.
    let quiet_shifted = candidate > input.now + TimeDelta::seconds(input.max_delay_secs as i64);
    if !quiet_shifted && !input.usual_read_hours.is_empty() {
        let max_at = input.now + TimeDelta::seconds(input.max_delay_secs as i64);
        if let Some(aligned) = align_to_read_hour(
            candidate,
            max_at,
            input.zone,
            &input.usual_read_hours,
            &input.dnd,
            zone_name,
        ) {
            candidate = aligned;
        }
    }

    // Final invariant: never land inside quiet hours.
    candidate = shift_out_of_quiet(candidate, &input.dnd, zone_name);

    if candidate <= input.now {
        None
    } else {
        Some(candidate)
    }
}

/// Advances `at` past any active DND or daily quiet window. Bounded loop prevents infinite spins.
fn shift_out_of_quiet(mut at: DateTime<Utc>, dnd: &DndState, zone_name: &str) -> DateTime<Utc> {
    for _ in 0..4 {
        let Some(end) = dnd.ends_at(at, zone_name) else {
            break;
        };
        if end <= at {
            break;
        }
        at = end;
    }
    at
}

/// If `candidate`'s local hour is not in `usual_read_hours`, finds the earliest hour in
/// `usual_read_hours` at or before `max_at` that is outside DND/quiet hours.
fn align_to_read_hour(
    candidate: DateTime<Utc>,
    max_at: DateTime<Utc>,
    zone: Tz,
    usual_read_hours: &[u8],
    dnd: &DndState,
    zone_name: &str,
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
        if usual_read_hours.contains(&h) && !dnd.is_active(probe, zone_name) {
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
