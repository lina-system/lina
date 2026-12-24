//! Single outgoing dispatcher: commit-immediate wakeup + 10-second tick, DND holding and
//! title-only summary flush, `todos.times` batching, and the feed of released rows.

use std::str::FromStr;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, TimeZone as _, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::classify::interruption_level;
use super::dnd::{DndState, dnd_allows, format_rfc3339, format_rfc3339_micros, parse_clock};
use super::{Class, InterruptionLevel, Kind, OutgoingId, OutgoingRow, State, row_from_pg};
use crate::events;
use crate::judge::{Asker, Case, Judge, Point};
use crate::scheduler::{self, FollowUpGate};
use crate::settings;
use crate::store::{StoreError, Transaction};

/// Periodic sweep interval for the single dispatcher (in addition to immediate commit wakeups).
pub const DISPATCH_TICK: Duration = Duration::from_secs(10);

const DEFAULT_TODO_TIMES: &[&str] = &["09:00", "18:00"];

const SELECT_ACTIVE_DUE: &str = "SELECT id, agent, kind, purpose, item_kind, item_id, class, state,
        title, body, attention, due_at, deliver_after, sent_at, once_key, created_at, updated_at,
        delivery_kind, delivery_tag
    FROM public.outgoing
    WHERE state IN ('pending', 'held') AND (deliver_after IS NULL OR deliver_after <= $1)
    ORDER BY created_at, id";

const SELECT_PENDING_DUE: &str =
    "SELECT id, agent, kind, purpose, item_kind, item_id, class, state,
        title, body, attention, due_at, deliver_after, sent_at, once_key, created_at, updated_at,
        delivery_kind, delivery_tag
    FROM public.outgoing
    WHERE state = 'pending' AND (deliver_after IS NULL OR deliver_after <= $1)
    ORDER BY created_at, id";

const SELECT_HELD_DUE: &str = "SELECT id, agent, kind, purpose, item_kind, item_id, class, state,
        title, body, attention, due_at, deliver_after, sent_at, once_key, created_at, updated_at,
        delivery_kind, delivery_tag
    FROM public.outgoing
    WHERE state = 'held' AND (deliver_after IS NULL OR deliver_after <= $1)
    ORDER BY created_at, id";

const MARK_SENT: &str = "UPDATE public.outgoing
    SET state = 'sent', sent_at = $2, delivery_kind = $3, delivery_tag = $4, updated_at = $2
    WHERE id = $1 AND state IN ('pending', 'held')";

const MARK_HELD: &str = "UPDATE public.outgoing
    SET state = 'held', updated_at = $2
    WHERE id = $1 AND state = 'pending'";

const MARK_DROPPED: &str = "UPDATE public.outgoing
    SET state = 'dropped', resolved_at = coalesce(resolved_at, $2), updated_at = $2
    WHERE id = $1 AND state IN ('pending', 'held')";

const EVENT_DISPATCHED: &str =
    "INSERT INTO public.events (source, kind, id) VALUES ('outgoing', 'dispatched', $1)";

const RELEASED_SINCE: &str = "SELECT id, agent, kind, purpose, item_kind, item_id, class, state,
        title, body, attention, due_at, deliver_after, sent_at, once_key, created_at, updated_at,
        delivery_kind, delivery_tag
    FROM public.outgoing
    WHERE state = 'sent'
      AND (
          $1::timestamptz IS NULL
          OR sent_at > $1
          OR (sent_at = $1 AND $2::uuid IS NOT NULL AND id > $2)
      )
      AND ($3::text IS NULL OR agent = $3)
    ORDER BY sent_at, id
    LIMIT $4";

/// One entry in a `todos.times` digest notification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigestEntry {
    pub id: Uuid,
    pub agent: String,
    pub title: String,
}

/// One notification unit emitted by the single dispatcher.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "delivery", rename_all = "snake_case")]
pub enum Released {
    /// Immediate single push (`now` or released `reach_out`).
    Single {
        row: Box<OutgoingRow>,
        interruption: InterruptionLevel,
    },
    /// One summary notification emitted when DND ends, listing titles of all held rows (no count).
    DndSummary {
        ids: Vec<Uuid>,
        titles: Vec<String>,
        agents: Vec<String>,
        interruption: InterruptionLevel,
        at: i64,
    },
    /// One silent digest notification emitted at a `todos.times` slot, listing title and agent (no count).
    LaterDigest {
        ids: Vec<Uuid>,
        entries: Vec<DigestEntry>,
        interruption: InterruptionLevel,
        at: i64,
    },
}

/// Outcome of one dispatcher sweep at `now`.
#[derive(Clone, Debug, Default)]
pub struct DispatchBatch {
    pub promoted: Vec<OutgoingId>,
    pub released: Vec<Released>,
    pub held: Vec<OutgoingId>,
    pub dnd_active: bool,
}

/// Global notification switch stored at `public.settings.settings["notifications"]["enabled"]`.
/// Defaults to `true` when omitted so existing installs preserve current behavior.
pub fn notifications_enabled(settings: &Value) -> bool {
    settings
        .pointer("/notifications/enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Drops all due `pending` or `held` outgoing rows (respecting follow-up gating so future waiting
/// follow-ups stay intact). Used both while notifications are off and when turning them back on
/// so suppressed alerts never replay as catch-up notifications.
pub async fn drop_due_for_reenable(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
) -> Result<u64, StoreError> {
    drop_due_active(tx, SystemTime::from(now)).await
}

async fn drop_due_active(tx: &Transaction<'_>, now_sys: SystemTime) -> Result<u64, StoreError> {
    let active: Vec<OutgoingRow> = tx
        .query(SELECT_ACTIVE_DUE, &[&now_sys])
        .await?
        .iter()
        .map(row_from_pg)
        .collect();
    // Do not skip waiting follow-ups here: any row already due (deliver_after <= now) must be
    // suppressed so re-enabling notifications after downtime cannot emit a catch-up alert.
    let mut dropped = 0;
    for row in active {
        dropped += tx.execute(MARK_DROPPED, &[&row.id.0, &now_sys]).await?;
    }
    Ok(dropped)
}

/// Runs one deterministic dispatcher pass inside `tx` at `now` in `zone`.
///
/// 1. When `notifications.enabled` is `false`, suppresses and drops every due outgoing row across
///    all classes (including `risk`, blocking items, `reach_out`, and `report`) with no alerts and
///    no catch-up backlog.
/// 2. Promotes `later` blocking items that are now due today to `now` (upgrade-only).
/// 3. Under active DND: allows only `risk` and due-today blocking `question`/`approval`/`hand_over`
///    (plus borderline `now` items if `notify_or_wait` judge explicitly says `"notify"`, defaulting
///    to `"wait"`); marks all other non-listed due rows as `held`.
/// 4. Outside DND: flushes any `held` rows as one title-list summary, immediately releases `now`
///    and `reach_out` rows, and releases `later` rows in one silent title+agent digest at each
///    `todos.times` slot. `listed` rows are never pushed.
pub async fn dispatch_due(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
    zone: &str,
    judge: Option<&Judge>,
) -> Result<DispatchBatch, StoreError> {
    // Before any outgoing row, as a settings change and the World switch take them (`0401_world_switch.sql`).
    tx.execute(events::LOCK, &[]).await?;
    let settings_rev = settings::settings_revision(tx, None).await?;
    let settings_val = settings_rev
        .as_ref()
        .map(|r| r.settings.clone())
        .unwrap_or_else(|| json!({}));
    let now_sys = SystemTime::from(now);
    if !notifications_enabled(&settings_val) {
        // Suppress every due row immediately so re-enabling notifications emits no catch-up.
        drop_due_active(tx, now_sys).await?;
        return Ok(DispatchBatch::default());
    }

    let mut batch = DispatchBatch {
        promoted: super::promote_due_today(tx, now, zone).await?,
        ..Default::default()
    };

    let dnd = DndState::from_settings(&settings_val);
    let day_start_hour = settings::day_start_hour_from(&settings_val);
    let tz = dnd.resolved_zone(zone);
    let dnd_active = dnd.is_active(now, zone);
    batch.dnd_active = dnd_active;

    if dnd_active {
        // Evaluate both `pending` and `held` rows so items promoted to due-today `now` while held
        // are re-evaluated against `dnd_allows` immediately.
        let active: Vec<OutgoingRow> = tx
            .query(SELECT_ACTIVE_DUE, &[&now_sys])
            .await?
            .iter()
            .map(row_from_pg)
            .collect();
        let active = gate_follow_ups(tx, active, now_sys).await?;
        let quiet_ends = dnd.ends_at(now, zone).map(format_rfc3339);
        for row in active {
            if row.class == Class::Listed {
                continue;
            }
            let blocking = is_blocking(&row);
            let allowed = if dnd_allows(row.kind, blocking, row.due_at, now, tz, day_start_hour) {
                true
            } else if row.class == Class::Now && row.kind != Kind::ReachOut {
                consult_notify_or_wait(judge, &row, now, tz, quiet_ends.as_deref()).await
            } else {
                false
            };

            if allowed {
                let no_tag: Option<&str> = None;
                if tx
                    .execute(MARK_SENT, &[&row.id.0, &now_sys, &"single", &no_tag])
                    .await?
                    > 0
                {
                    let level = interruption_level(row.kind, row.class);
                    let mut sent_row = row;
                    sent_row.state = State::Sent;
                    sent_row.sent_at = Some(now);
                    sent_row.sent_at_rfc3339 = Some(format_rfc3339_micros(now));
                    sent_row.delivery_kind = "single".to_owned();
                    sent_row.delivery_tag = None;
                    sent_row.updated_at = now;
                    batch.released.push(Released::Single {
                        row: Box::new(sent_row),
                        interruption: level,
                    });
                }
            } else if row.state == State::Pending
                && tx.execute(MARK_HELD, &[&row.id.0, &now_sys]).await? > 0
            {
                batch.held.push(row.id);
            }
        }
    } else {
        let pending: Vec<OutgoingRow> = tx
            .query(SELECT_PENDING_DUE, &[&now_sys])
            .await?
            .iter()
            .map(row_from_pg)
            .collect();
        let pending = gate_follow_ups(tx, pending, now_sys).await?;

        // 1. Flush any rows held during DND as one summary notification listing their titles.
        let held_rows: Vec<OutgoingRow> = tx
            .query(SELECT_HELD_DUE, &[&now_sys])
            .await?
            .iter()
            .map(row_from_pg)
            .collect();
        let held_rows = gate_follow_ups(tx, held_rows, now_sys).await?;
        if !held_rows.is_empty() {
            let summary_tag = format!("dnd-summary:{}", now.timestamp());
            let tag_opt = Some(summary_tag.as_str());
            let mut ids = Vec::with_capacity(held_rows.len());
            let mut titles = Vec::with_capacity(held_rows.len());
            let mut agents = Vec::with_capacity(held_rows.len());
            for row in held_rows {
                if tx
                    .execute(MARK_SENT, &[&row.id.0, &now_sys, &"dnd_summary", &tag_opt])
                    .await?
                    > 0
                {
                    ids.push(row.id.0);
                    titles.push(row.title);
                    if !agents.contains(&row.agent) {
                        agents.push(row.agent);
                    }
                }
            }
            if !ids.is_empty() {
                batch.released.push(Released::DndSummary {
                    ids,
                    titles,
                    agents,
                    interruption: InterruptionLevel::Passive,
                    at: now.timestamp(),
                });
            }
        }

        // 2. Release `now` (including `reach_out`) immediately, and collect `later` for `todos.times`.
        let slot_at = latest_todo_slot(&settings_val, now, tz);
        let mut later_ready: Vec<OutgoingRow> = Vec::new();

        for row in pending {
            match row.class {
                Class::Now => {
                    let no_tag: Option<&str> = None;
                    if tx
                        .execute(MARK_SENT, &[&row.id.0, &now_sys, &"single", &no_tag])
                        .await?
                        > 0
                    {
                        let level = interruption_level(row.kind, row.class);
                        let mut sent_row = row;
                        sent_row.state = State::Sent;
                        sent_row.sent_at = Some(now);
                        sent_row.sent_at_rfc3339 = Some(format_rfc3339_micros(now));
                        sent_row.delivery_kind = "single".to_owned();
                        sent_row.delivery_tag = None;
                        sent_row.updated_at = now;
                        batch.released.push(Released::Single {
                            row: Box::new(sent_row),
                            interruption: level,
                        });
                    }
                }
                Class::Later => {
                    if let Some(slot) = slot_at
                        && row.created_at <= slot
                    {
                        later_ready.push(row);
                    }
                }
                Class::Listed => {
                    // Listed items never push.
                }
            }
        }

        // 3. Emit one silent title+agent digest for all `later` rows due at this `todos.times` slot.
        if !later_ready.is_empty() {
            let digest_tag = format!("later-digest:{}", now.timestamp());
            let tag_opt = Some(digest_tag.as_str());
            let mut ids = Vec::with_capacity(later_ready.len());
            let mut entries = Vec::with_capacity(later_ready.len());
            for row in later_ready {
                if tx
                    .execute(MARK_SENT, &[&row.id.0, &now_sys, &"later_digest", &tag_opt])
                    .await?
                    > 0
                {
                    ids.push(row.id.0);
                    entries.push(DigestEntry {
                        id: row.id.0,
                        agent: row.agent,
                        title: row.title,
                    });
                }
            }
            if !ids.is_empty() {
                batch.released.push(Released::LaterDigest {
                    ids,
                    entries,
                    interruption: InterruptionLevel::Passive,
                    at: now.timestamp(),
                });
            }
        }
    }

    if !batch.released.is_empty() {
        let batch_id = Uuid::new_v4().to_string();
        tx.execute(EVENT_DISPATCHED, &[&batch_id]).await?;
    }

    Ok(batch)
}

/// Lists outgoing rows that the dispatcher has already released (`state = 'sent'`).
/// Messenger bridges (such as `lina-telegram`) read only this feed so they never bypass DND or pacing.
/// Uses `(sent_at, id)` tie-breaking so sub-second and equal-timestamp rows are neither duplicated nor skipped.
pub async fn released_since(
    tx: &Transaction<'_>,
    after: Option<DateTime<Utc>>,
    after_id: Option<Uuid>,
    agent: Option<&str>,
    limit: i64,
) -> Result<Vec<OutgoingRow>, StoreError> {
    let after_sys = after.map(SystemTime::from);
    let capped = limit.clamp(1, 500);
    Ok(tx
        .query(RELEASED_SINCE, &[&after_sys, &after_id, &agent, &capped])
        .await?
        .iter()
        .map(row_from_pg)
        .collect())
}

/// Computes the latest `todos.times` slot timestamp on `now`'s local calendar day that is `<= now`.
pub fn latest_todo_slot(settings: &Value, now: DateTime<Utc>, tz: Tz) -> Option<DateTime<Utc>> {
    let custom: Vec<&str> = settings
        .pointer("/todos/times")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let times: &[&str] = if custom.is_empty() {
        DEFAULT_TODO_TIMES
    } else {
        &custom
    };

    let local = now.with_timezone(&tz);
    let local_date = local.date_naive();
    let local_time = local.time();

    let best_time = times
        .iter()
        .filter_map(|t| parse_clock(t))
        .filter(|t| *t <= local_time)
        .max()?;

    let naive = local_date.and_time(best_time);
    tz.from_local_datetime(&naive)
        .earliest()
        .or_else(|| tz.from_local_datetime(&naive).latest())
        .map(|dt| dt.with_timezone(&Utc))
}

async fn gate_follow_ups(
    tx: &Transaction<'_>,
    rows: Vec<OutgoingRow>,
    now_sys: SystemTime,
) -> Result<Vec<OutgoingRow>, StoreError> {
    let mut allowed = Vec::with_capacity(rows.len());
    for row in rows {
        if row.item_kind.as_deref() == Some("follow_up")
            && let Some(once_key) = row.once_key.as_deref()
            && let Some((routine_id, version)) = scheduler::parse_follow_up_once_key(once_key)
        {
            match scheduler::follow_up_dispatch_gate(tx, routine_id, version).await? {
                FollowUpGate::Allow => allowed.push(row),
                FollowUpGate::Wait => {}
                FollowUpGate::Drop => {
                    tx.execute(MARK_DROPPED, &[&row.id.0, &now_sys]).await?;
                }
            }
            continue;
        }
        allowed.push(row);
    }
    Ok(allowed)
}

fn is_blocking(row: &OutgoingRow) -> bool {
    matches!(row.kind, Kind::Question | Kind::Approval | Kind::HandOver)
        && row.class != Class::Listed
}

async fn consult_notify_or_wait(
    judge: Option<&Judge>,
    row: &OutgoingRow,
    now: DateTime<Utc>,
    tz: Tz,
    quiet_ends: Option<&str>,
) -> bool {
    let Some(judge) = judge else {
        return false;
    };
    let local_time = now.with_timezone(&tz).format("%Y-%m-%d %H:%M").to_string();
    let deadline = row
        .due_at
        .map(|d| d.with_timezone(&tz).format("%Y-%m-%d %H:%M").to_string());
    let notice = if row.body.is_empty() {
        row.title.clone()
    } else {
        format!("{}: {}", row.title, row.body)
    };
    let facts = json!({
        "notice": notice,
        "local_time": local_time,
        "quiet_ends": quiet_ends,
        "deadline": deadline,
    });
    let Ok(case) = Case::own(Point::NotifyOrWait, facts, "wait") else {
        return false;
    };
    let ruling = judge.decide(&case, Asker::default()).await;
    ruling.answer == "notify"
}

/// Parses an IANA timezone string, falling back to UTC.
pub fn parse_zone(zone: &str) -> Tz {
    Tz::from_str(zone).unwrap_or(Tz::UTC)
}
