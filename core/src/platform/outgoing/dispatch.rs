//! The one sender of notifications (lina#177). It alone moves a row of `public.outgoing` to `sent`, and Web Push and the
//! messenger bridges deliver only what is in that state. It runs after each commit and every 10 seconds.

use std::collections::HashSet;
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, TimeDelta, TimeZone as _, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::classify::interruption_level;
use super::clock::{format_rfc3339_micros, parse_clock};
use super::{Class, InterruptionLevel, OutgoingId, OutgoingRow, State, row_from_pg};
use crate::scheduler::{self, FollowUpGate};
use crate::settings;
use crate::store::{StoreError, Transaction};

/// The events lock, tagged so that `pg_stat_activity` tells a waiting dispatcher from the core's other writers.
const LOCK: &str =
    "SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0)) /* dispatch */";

/// Periodic sweep interval for the single dispatcher (in addition to immediate commit wakeups).
pub const DISPATCH_TICK: Duration = Duration::from_secs(10);

const DEFAULT_TODO_TIMES: &[&str] = &["09:00", "18:00"];

const SELECT_PENDING_DUE: &str =
    "SELECT id, agent, kind, purpose, item_kind, item_id, class, state,
        title, body, attention, due_at, deliver_after, sent_at, once_key, created_at, updated_at,
        delivery_kind, delivery_tag
    FROM public.outgoing
    WHERE state = 'pending' AND (deliver_after IS NULL OR deliver_after <= $1)
    ORDER BY created_at, id";

/// Questions an earlier digest named that still wait, unseen, at the set time `$1`.
const SELECT_STILL_WAITING: &str =
    "SELECT id, agent, kind, purpose, item_kind, item_id, class, state,
        title, body, attention, due_at, deliver_after, sent_at, once_key, created_at, updated_at,
        delivery_kind, delivery_tag
    FROM public.outgoing
    WHERE state = 'sent' AND class = 'later' AND resolved_at IS NULL AND seen_at IS NULL AND sent_at < $1
      AND kind IN ('question', 'approval', 'hand_over')
    ORDER BY created_at, id";

const MARK_SENT: &str = "UPDATE public.outgoing
    SET state = 'sent', sent_at = $2, delivery_kind = $3, delivery_tag = $4, updated_at = $2
    WHERE id = $1 AND state IN ('pending', 'sent')";

const MARK_DROPPED: &str = "UPDATE public.outgoing
    SET state = 'dropped', resolved_at = coalesce(resolved_at, $2), updated_at = $2
    WHERE id = $1 AND state IN ('pending', 'held')";

/// Takes back every row that could still alert. `resolved_at` stays empty: the item is still open, so the icon still
/// counts it and a later due day can still raise it. A follow-up set for later has not come up yet and stays, and so
/// does a to-do its agent still holds back (`$2`): it is new to the person once it is shown.
const SUPPRESS: &str = "UPDATE public.outgoing
    SET state = 'dropped', updated_at = $1
    WHERE resolved_at IS NULL
      AND (item_kind IS DISTINCT FROM 'todo' OR item_id <> ALL($2))
      AND (state = 'sent'
           OR (state IN ('pending', 'held') AND (deliver_after IS NULL OR deliver_after <= $1)))
    RETURNING class, kind";

/// Ends the digests from before the set time `$1` once its own is out, so a device holds one. The questions that still
/// wait have moved to the new one, and one the person has seen left its digest then and stays open.
const RETIRE_DIGESTS: &str = "UPDATE public.outgoing
    SET resolved_at = $2, updated_at = $2
    WHERE state = 'sent' AND delivery_kind = 'later_digest' AND resolved_at IS NULL AND seen_at IS NULL
      AND sent_at < $1";

const EVENT_DISPATCHED: &str =
    "INSERT INTO public.events (source, kind, id) VALUES ('outgoing', 'dispatched', $1)";

const RELEASED_SINCE: &str = "SELECT id, agent, kind, purpose, item_kind, item_id, class, state,
        title, body, attention, due_at, deliver_after, sent_at, once_key, created_at, updated_at,
        delivery_kind, delivery_tag
    FROM public.outgoing
    WHERE state = 'sent' AND resolved_at IS NULL AND seen_at IS NULL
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
    /// One silent digest notification of a `todos.times` slot, listing title and agent (no count).
    LaterDigest {
        tag: String,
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
}

/// Global notification switch stored at `public.settings.settings["notifications"]["enabled"]`.
/// Defaults to `true` when omitted so existing installs preserve current behavior.
pub fn notifications_enabled(settings: &Value) -> bool {
    settings
        .pointer("/notifications/enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Takes back everything that could still alert, delivered or not. It runs when the switch turns either way and on each
/// pass while it is off, so nothing from before or during the silence is sent after it. Classes still rise first, or a
/// question that came due during the silence would ring as new after it.
pub(crate) async fn suppress(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
    zone: &str,
) -> Result<Vec<OutgoingId>, StoreError> {
    let promoted = super::promote_due_today(tx, now, zone, false).await?;
    let todos = super::unresolved_todos(tx).await?;
    let todos: Vec<&str> = todos.iter().map(String::as_str).collect();
    let hidden = crate::goals::todos_hidden(tx, &todos).await?;
    let hidden: Vec<String> = hidden.into_iter().collect();
    let taken = tx
        .query(SUPPRESS, &[&SystemTime::from(now), &hidden])
        .await?;
    // Nothing is sent, so nothing else tells the clients that a new urgent item raised the icon's number.
    if !promoted.is_empty() || taken.iter().any(super::counted) {
        super::event_counted(tx).await?;
    }
    Ok(promoted)
}

/// Runs one deterministic dispatcher pass inside `tx` at `now` in `zone`.
///
/// 1. Ends the rows of to-dos that are over, whichever path closed them.
/// 2. With notifications off, takes back every row of every class, `risk` included, and sends nothing.
/// 3. Raises `later` questions that are due today to `now`.
/// 4. Sends each `now` row at once, and all `later` rows in one silent digest at each `todos.times` slot, together with
///    the questions an earlier digest named that still wait. `listed` rows are never sent.
///
/// A to-do its agent holds back is not sent before the person can see it.
pub async fn dispatch_due(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
    zone: &str,
) -> Result<DispatchBatch, StoreError> {
    // Before any outgoing row, as a settings write and the World switch take it (`0427_world_switch.sql`), so a pass never
    // sends on a switch that is being turned off.
    tx.execute(LOCK, &[]).await?;
    super::end_closed_todos(tx).await?;
    let settings = settings::settings_revision(tx, None)
        .await?
        .map_or_else(|| json!({}), |r| r.settings);
    if !notifications_enabled(&settings) {
        return Ok(DispatchBatch {
            promoted: suppress(tx, now, zone).await?,
            released: Vec::new(),
        });
    }

    let mut batch = DispatchBatch {
        promoted: super::promote_due_today(tx, now, zone, true).await?,
        released: Vec::new(),
    };
    let now_sys = SystemTime::from(now);
    let pending: Vec<OutgoingRow> = tx
        .query(SELECT_PENDING_DUE, &[&now_sys])
        .await?
        .iter()
        .map(row_from_pg)
        .collect();
    let pending = gate_follow_ups(tx, pending, now_sys).await?;
    let hidden = hidden_todos(tx, &pending).await?;

    let slot = latest_todo_slot(&settings, now, parse_zone(zone));
    let mut digest: Vec<OutgoingRow> = Vec::new();
    for row in pending {
        if row.item_kind.as_deref() == Some("todo")
            && row.item_id.as_ref().is_some_and(|id| hidden.contains(id))
        {
            continue;
        }
        match row.class {
            Class::Now => {
                if mark_sent(tx, &row, now, "single", None).await? {
                    let interruption = interruption_level(row.kind, row.class);
                    batch.released.push(Released::Single {
                        row: Box::new(OutgoingRow {
                            state: State::Sent,
                            sent_at: Some(now),
                            sent_at_rfc3339: Some(format_rfc3339_micros(now)),
                            delivery_kind: "single".to_owned(),
                            delivery_tag: None,
                            updated_at: now,
                            ..row
                        }),
                        interruption,
                    });
                }
            }
            Class::Later if slot.is_some_and(|slot| row.created_at <= slot) => digest.push(row),
            Class::Later | Class::Listed => {}
        }
    }
    if let Some(slot) = slot {
        digest.extend(
            tx.query(SELECT_STILL_WAITING, &[&SystemTime::from(slot)])
                .await?
                .iter()
                .map(row_from_pg),
        );
        digest.sort_by_key(|row| (row.created_at, row.id.0));
        batch
            .released
            .extend(release_digest(tx, digest, slot, now).await?);
    }

    if !batch.released.is_empty() {
        let batch_id = Uuid::new_v4().to_string();
        tx.execute(EVENT_DISPATCHED, &[&batch_id]).await?;
    } else if !batch.promoted.is_empty() {
        super::event_counted(tx).await?;
    }
    Ok(batch)
}

async fn mark_sent(
    tx: &Transaction<'_>,
    row: &OutgoingRow,
    at: DateTime<Utc>,
    kind: &str,
    tag: Option<&str>,
) -> Result<bool, StoreError> {
    let sent = tx
        .execute(MARK_SENT, &[&row.id.0, &SystemTime::from(at), &kind, &tag])
        .await?;
    Ok(sent > 0)
}

/// Sends `rows` as the digest of `slot`. The tag names the slot, so a to-do shown a moment after the digest went out
/// joins that notice instead of making a second one.
async fn release_digest(
    tx: &Transaction<'_>,
    rows: Vec<OutgoingRow>,
    slot: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Option<Released>, StoreError> {
    let tag = format!("later-digest:{}", slot.timestamp());
    // One step after the single notices of this pass: a bridge reads rows by time and then id, so an equal time would
    // mix them and split the digest.
    let at = now + TimeDelta::microseconds(1);
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        if mark_sent(tx, &row, at, "later_digest", Some(&tag)).await? {
            entries.push(DigestEntry {
                id: row.id.0,
                agent: row.agent,
                title: row.title,
            });
        }
    }
    if entries.is_empty() {
        return Ok(None);
    }
    tx.execute(
        RETIRE_DIGESTS,
        &[&SystemTime::from(slot), &SystemTime::from(now)],
    )
    .await?;
    Ok(Some(Released::LaterDigest {
        tag,
        entries,
        interruption: InterruptionLevel::Passive,
        at: now.timestamp(),
    }))
}

/// Lists the open rows the dispatcher has already released (`state = 'sent'`), and none while notifications are off.
/// Messenger bridges (such as `lina-telegram`) read only this feed, so they never bypass the switch or the pacing.
/// Uses `(sent_at, id)` tie-breaking so sub-second and equal-timestamp rows are neither duplicated nor skipped.
pub async fn released_since(
    tx: &Transaction<'_>,
    after: Option<DateTime<Utc>>,
    after_id: Option<Uuid>,
    agent: Option<&str>,
    limit: i64,
) -> Result<Vec<OutgoingRow>, StoreError> {
    if !super::read_notifications_enabled(tx).await? {
        return Ok(Vec::new());
    }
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

async fn hidden_todos(
    tx: &Transaction<'_>,
    rows: &[OutgoingRow],
) -> Result<HashSet<String>, StoreError> {
    let todos: Vec<&str> = rows
        .iter()
        .filter(|row| row.item_kind.as_deref() == Some("todo"))
        .filter_map(|row| row.item_id.as_deref())
        .collect();
    if todos.is_empty() {
        return Ok(HashSet::new());
    }
    crate::goals::todos_hidden(tx, &todos).await
}

/// Parses an IANA timezone string, falling back to UTC.
pub fn parse_zone(zone: &str) -> Tz {
    Tz::from_str(zone).unwrap_or(Tz::UTC)
}
