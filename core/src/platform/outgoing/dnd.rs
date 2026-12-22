//! Single do-not-disturb (DND) state, exception policy, and settings persistence.

use std::str::FromStr;

use chrono::{DateTime, NaiveTime, SecondsFormat, TimeDelta, TimeZone as _, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::classify::is_due_today_or_past;
use super::{Kind, OutgoingError};
use crate::events;
use crate::settings::{self, SettingsEdit, SettingsWrite};
use crate::store::{StoreError, Transaction};

/// Stored do-not-disturb configuration under `public.settings.settings["dnd"]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DndState {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_end: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_until_next_window: Option<String>,
}

/// Evaluated DND status at a specific point in time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DndStatus {
    pub active: bool,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_end: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub override_until_next_window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<String>,
}

/// Result of writing DND state into `public.settings`.
#[derive(Clone, Debug)]
pub struct DndWriteResult {
    pub status: DndStatus,
    pub revision: i32,
    pub changed: bool,
}

impl DndState {
    /// Parses `DndState` from a `public.settings` JSON document.
    pub fn from_settings(settings: &Value) -> Self {
        settings
            .get("dnd")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    }

    /// Returns a validated `DndState` or a descriptive validation error.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(until) = &self.until {
            parse_rfc3339(until)
                .ok_or_else(|| "dnd.until must be an RFC 3339 timestamp".to_owned())?;
        }
        if let Some(override_at) = &self.override_until_next_window {
            parse_rfc3339(override_at).ok_or_else(|| {
                "dnd.override_until_next_window must be an RFC 3339 timestamp".to_owned()
            })?;
        }
        match (&self.daily_start, &self.daily_end) {
            (Some(start), Some(end)) => {
                parse_clock(start)
                    .ok_or_else(|| "dnd.daily_start must be HH:MM (00:00 to 23:59)".to_owned())?;
                parse_clock(end)
                    .ok_or_else(|| "dnd.daily_end must be HH:MM (00:00 to 23:59)".to_owned())?;
            }
            (None, None) => {}
            _ => {
                return Err(
                    "dnd.daily_start and dnd.daily_end must both be set or both omitted".to_owned(),
                );
            }
        }
        if let Some(zone) = &self.zone {
            Tz::from_str(zone)
                .map_err(|_| format!("dnd.zone is not a valid IANA time zone: {zone}"))?;
        }
        Ok(())
    }

    /// Resolves the effective time zone for this DND state.
    pub fn resolved_zone(&self, default_zone: &str) -> Tz {
        self.zone
            .as_deref()
            .and_then(|z| Tz::from_str(z).ok())
            .or_else(|| Tz::from_str(default_zone).ok())
            .unwrap_or(Tz::UTC)
    }

    fn next_daily_start(&self, now: DateTime<Utc>, default_zone: &str) -> Option<DateTime<Utc>> {
        let start = parse_clock(self.daily_start.as_deref()?)?;
        if self.daily_start == self.daily_end {
            return None;
        }
        let zone = self.resolved_zone(default_zone);
        let today = now.with_timezone(&zone).date_naive();
        let next_on = |date: chrono::NaiveDate| {
            let local = date.and_time(start);
            let candidates = match zone.from_local_datetime(&local) {
                chrono::LocalResult::Single(at) => [Some(at), None],
                chrono::LocalResult::Ambiguous(first, second) => [Some(first), Some(second)],
                chrono::LocalResult::None => [chrono_tz::GapInfo::new(&local, &zone)?.end, None],
            };
            candidates.into_iter().flatten().find(|at| *at > now)
        };
        next_on(today)
            .or_else(|| next_on(today.succ_opt()?))
            .map(|at| at.with_timezone(&Utc))
    }

    /// True if DND is active at `now`.
    pub fn is_active(&self, now: DateTime<Utc>, default_zone: &str) -> bool {
        if let Some(until) = self.until.as_deref().and_then(parse_rfc3339) {
            if now < until {
                return true;
            }
        } else if self.enabled {
            return true;
        }
        self.daily_window_end(now, default_zone).is_some()
    }

    /// When the current DND period ends, if known. Returns `None` when DND is inactive or manual
    /// without an end time.
    pub fn ends_at(&self, now: DateTime<Utc>, default_zone: &str) -> Option<DateTime<Utc>> {
        let mut end: Option<DateTime<Utc>> = None;
        if let Some(until) = self.until.as_deref().and_then(parse_rfc3339)
            && now < until
        {
            end = Some(until);
        }
        if let Some(window_end) = self.daily_window_end(now, default_zone) {
            end = Some(match end {
                Some(existing) if existing > window_end => existing,
                _ => window_end,
            });
        }
        end
    }

    /// Evaluates the DND state at `now`, clearing an expired `until` in the returned status view.
    pub fn status(&self, now: DateTime<Utc>, default_zone: &str) -> DndStatus {
        let until_dt = self.until.as_deref().and_then(parse_rfc3339);
        let until_live = until_dt.filter(|t| now < *t);
        let enabled = if until_dt.is_some() {
            until_live.is_some()
        } else {
            self.enabled
        };
        let active = self.is_active(now, default_zone);
        let ends_at = self.ends_at(now, default_zone).map(format_rfc3339);
        DndStatus {
            active,
            enabled,
            until: until_live.map(format_rfc3339),
            daily_start: self.daily_start.clone(),
            daily_end: self.daily_end.clone(),
            zone: self.zone.clone(),
            override_until_next_window: self
                .override_until_next_window
                .as_deref()
                .and_then(parse_rfc3339)
                .filter(|t| now < *t)
                .map(format_rfc3339),
            ends_at,
        }
    }

    /// Returns the UTC end instant of the active daily quiet window, or `None` if not inside one
    /// (or if overridden until the next window).
    pub fn daily_window_end(
        &self,
        now: DateTime<Utc>,
        default_zone: &str,
    ) -> Option<DateTime<Utc>> {
        let (start_s, end_s) = (self.daily_start.as_deref()?, self.daily_end.as_deref()?);
        let (start, end) = (parse_clock(start_s)?, parse_clock(end_s)?);
        if start == end {
            return None;
        }
        if let Some(override_until) = self
            .override_until_next_window
            .as_deref()
            .and_then(parse_rfc3339)
            && now < override_until
        {
            return None;
        }
        let tz = self.resolved_zone(default_zone);
        let local = now.with_timezone(&tz);
        let local_time = local.time();
        let local_date = local.date_naive();

        let end_date = if start < end {
            if local_time >= start && local_time < end {
                local_date
            } else {
                return None;
            }
        } else if local_time >= start {
            local_date + TimeDelta::days(1)
        } else if local_time < end {
            local_date
        } else {
            return None;
        };

        let end_naive = end_date.and_time(end);
        tz.from_local_datetime(&end_naive)
            .earliest()
            .or_else(|| tz.from_local_datetime(&end_naive).latest())
            .map(|dt| dt.with_timezone(&Utc))
    }
}

/// Single DND exception policy in code.
///
/// While DND is active, only `risk` and blocking `question`/`approval`/`hand_over` items due today
/// (or past due) in the person's time zone pass through. Everything else, including `reach_out`,
/// is held until DND ends.
pub fn dnd_allows(
    kind: Kind,
    blocking: bool,
    due_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    zone: Tz,
    day_start_hour: u8,
) -> bool {
    match kind {
        Kind::Risk => true,
        Kind::Question | Kind::Approval | Kind::HandOver => {
            blocking && is_due_today_or_past(due_at, now, zone, day_start_hour)
        }
        Kind::GoalEnd
        | Kind::Monitor
        | Kind::FollowUp
        | Kind::Report
        | Kind::Notice
        | Kind::ReachOut => false,
    }
}

/// Reads the current DND status from `public.settings` inside an existing transaction.
pub async fn read_dnd(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
    default_zone: &str,
) -> Result<DndStatus, StoreError> {
    let rev = settings::settings_revision(tx, None).await?;
    let state = rev
        .as_ref()
        .map(|r| DndState::from_settings(&r.settings))
        .unwrap_or_default();
    Ok(state.status(now, default_zone))
}

/// Writes the DND state to `public.settings` and appends a `settings` event when changed.
/// Also callable by Stage 2's `quiet` conversational tool adapter.
pub async fn write_dnd(
    tx: &Transaction<'_>,
    state: &DndState,
    by: &Value,
    now: DateTime<Utc>,
    default_zone: &str,
) -> Result<DndWriteResult, OutgoingError> {
    state.validate().map_err(OutgoingError::InvalidDnd)?;
    let mut state = state.clone();
    if let Some(release) = state
        .override_until_next_window
        .as_deref()
        .and_then(parse_rfc3339)
        && let Some(start) = state.next_daily_start(now, default_zone)
        && release > start
    {
        state.override_until_next_window = Some(format_rfc3339(start));
    }

    let current = settings::settings_revision(tx, None)
        .await?
        .expect("the newest revision always exists: no row is r0");
    let current_state = DndState::from_settings(&current.settings);

    let dnd_value = json!({
        "enabled": state.enabled,
        "until": state.until,
        "daily_start": state.daily_start,
        "daily_end": state.daily_end,
        "zone": state.zone,
        "override_until_next_window": state.override_until_next_window,
    });
    let patch = json!({ "dnd": dnd_value });
    let person = crate::goals::person(tx).await?;
    let areas = crate::world::responsibilities::list_areas(tx).await?;
    let expect = current.etag_with_responsibilities(&person, false, &areas);

    match settings::settings_write(tx, &expect, SettingsEdit::Patch(&patch), by, false).await? {
        SettingsWrite::Written {
            revision, changes, ..
        } => {
            let changed = !changes.is_empty() || current_state != state;
            Ok(DndWriteResult {
                status: state.status(now, default_zone),
                revision: revision.rev,
                changed,
            })
        }
        SettingsWrite::Invalid(faults) => {
            let msg = faults
                .into_iter()
                .map(|(p, f)| if p.is_empty() { f } else { format!("{p}: {f}") })
                .collect::<Vec<_>>()
                .join("; ");
            Err(OutgoingError::InvalidDnd(msg))
        }
        SettingsWrite::Stale { .. } => {
            // settings_write already holds the events advisory lock; a stale ETag here cannot
            // happen within the same transaction unless another writer raced before the lock.
            tx.execute(events::LOCK, &[]).await?;
            Err(OutgoingError::InvalidDnd(
                "concurrent settings update; retry".to_owned(),
            ))
        }
    }
}

pub fn parse_rfc3339(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

pub fn format_rfc3339(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub fn format_rfc3339_micros(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Micros, true)
}

pub fn parse_clock(text: &str) -> Option<NaiveTime> {
    let bytes = text.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return None;
    }
    let hour: u32 = text[0..2].parse().ok()?;
    let minute: u32 = text[3..5].parse().ok()?;
    NaiveTime::from_hms_opt(hour, minute, 0)
}
