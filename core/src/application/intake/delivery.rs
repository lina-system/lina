//! Durable delivery records, status formatting, and 3-round-trip thread loop guards (lina#30).

use std::fmt::Write as _;
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use tokio_postgres::Row;
use uuid::Uuid;

use super::rules::Route;
use crate::events;
use crate::store::{StoreError, Transaction};

pub const MAX_AGENT_ROUND_TRIPS: i32 = 3;

const DELIVERY_COLS: &str = "delivery_id, decision_id, target_agent, sender_agent, message_id, \
    sender_conversation, agent_chat_conversation, agent_chat_message_uid, target_conversation, \
    target_turn_id, reply_to_decision_id, reply_to_delivery_id, thread_root_decision_id, \
    thread_key, round_trip_count, decision, decided_by, state, filed_target_kind, \
    filed_target_id, hold_reason, target_timeline_line, sender_timeline_line, \
    floor(extract(epoch FROM delivered_at))::bigint, \
    floor(extract(epoch FROM read_at))::bigint, \
    answered_by_delivery_id, answered_by_decision_id, \
    floor(extract(epoch FROM answered_at))::bigint, \
    answer_text, floor(extract(epoch FROM created_at))::bigint";

/// Delivery disposition recorded for an agent-to-agent message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Filed,
    DeliveredMidRun,
    QueuedNextTurn,
    WokeSession,
    Held,
}

impl DeliveryState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Filed => "filed",
            Self::DeliveredMidRun => "delivered_mid_run",
            Self::QueuedNextTurn => "queued_next_turn",
            Self::WokeSession => "woke_session",
            Self::Held => "held",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "filed" => Some(Self::Filed),
            "delivered_mid_run" => Some(Self::DeliveredMidRun),
            "queued_next_turn" => Some(Self::QueuedNextTurn),
            "woke_session" => Some(Self::WokeSession),
            "held" => Some(Self::Held),
            _ => None,
        }
    }
}

/// Durable receipt for one agent-to-agent message delivery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDelivery {
    pub delivery_id: Uuid,
    pub decision_id: Uuid,
    pub target_agent: String,
    pub sender_agent: String,
    pub message_id: String,
    pub sender_conversation: Option<Uuid>,
    pub agent_chat_conversation: Uuid,
    pub agent_chat_message_uid: String,
    pub target_conversation: Option<Uuid>,
    pub target_turn_id: Option<Uuid>,
    pub reply_to_decision_id: Option<Uuid>,
    pub reply_to_delivery_id: Option<Uuid>,
    pub thread_root_decision_id: Uuid,
    pub thread_key: Option<String>,
    pub round_trip_count: i32,
    pub decision: String,
    pub decided_by: String,
    pub state: DeliveryState,
    pub filed_target_kind: Option<String>,
    pub filed_target_id: Option<Uuid>,
    pub hold_reason: Option<String>,
    pub target_timeline_line: String,
    pub sender_timeline_line: Option<String>,
    pub delivered_at: Option<i64>,
    pub read_at: Option<i64>,
    pub answered_by_delivery_id: Option<Uuid>,
    pub answered_by_decision_id: Option<Uuid>,
    pub answered_at: Option<i64>,
    pub answer_text: Option<String>,
    pub created_at: i64,
}

impl AgentDelivery {
    /// Format a one-line delivery status purely from the stored delivery record (never model text).
    pub fn status_line(&self, timezone: &str) -> String {
        format_delivery_status_line(self, timezone)
    }
}

/// Canonical `#30` decision label stored on the delivery record.
pub fn decision_label(route: Route, target_id: Option<Uuid>) -> String {
    match route {
        Route::AttachGoal => match target_id {
            Some(id) => format!("attach:{id}"),
            None => "attach_goal".to_owned(),
        },
        other => other.as_str().to_owned(),
    }
}

fn format_hhmm(epoch_secs: i64, timezone: &str) -> String {
    let dt = DateTime::<Utc>::from_timestamp(epoch_secs, 0).unwrap_or_default();
    if let Ok(tz) = timezone.parse::<Tz>() {
        return dt.with_timezone(&tz).format("%H:%M").to_string();
    }
    dt.format("%H:%M").to_string()
}

/// Format `"delivered at hh:mm ..."` and any recorded read/answer timestamps in one line.
pub fn format_delivery_status_line(delivery: &AgentDelivery, timezone: &str) -> String {
    if delivery.state == DeliveryState::Held {
        let reason = delivery
            .hold_reason
            .as_deref()
            .unwrap_or("loop limit reached");
        return format!("held: {reason}");
    }
    let delivered_time = delivery
        .delivered_at
        .map(|ts| format_hhmm(ts, timezone))
        .unwrap_or_else(|| "unknown".to_owned());
    let detail = if delivery.state == DeliveryState::Filed {
        match (
            delivery.filed_target_kind.as_deref(),
            delivery.filed_target_id,
        ) {
            (Some(kind), Some(id)) => format!("filed -> {kind}:{id}"),
            (Some(kind), None) => format!("filed -> {kind}"),
            _ => "filed".to_owned(),
        }
    } else {
        delivery.state.as_str().to_owned()
    };
    let mut line = format!("delivered at {delivered_time} ({detail})");
    if let Some(read_ts) = delivery.read_at {
        let _ = write!(line, "; read at {}", format_hhmm(read_ts, timezone));
    }
    if let Some(ans_ts) = delivery.answered_at {
        let _ = write!(line, "; answered at {}", format_hhmm(ans_ts, timezone));
        if let Some(answer) = delivery
            .answer_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let clean = answer.split_whitespace().collect::<Vec<_>>().join(" ");
            let _ = write!(line, ": {clean}");
        }
    }
    line
}

pub(crate) fn summarize_answer_line(text: &str) -> String {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match clean.char_indices().nth(240) {
        Some((idx, _)) => format!("{}...", &clean[..idx]),
        None => clean,
    }
}

pub(crate) fn agent_chat_message_uid(target_agent: &str, message_id: &str) -> String {
    format!("a2a:{target_agent}:{message_id}")
}

pub(crate) fn agent_note_message_uid(target_agent: &str, message_id: &str) -> String {
    format!("a2a_note:{target_agent}:{message_id}")
}

pub(crate) fn hold_reason(sender_agent: &str, target_agent: &str) -> String {
    format!(
        "reached {MAX_AGENT_ROUND_TRIPS} round trips between {sender_agent} and {target_agent} without an owner message; hand off remaining work as a linked goal"
    )
}

pub(crate) fn sender_held_timeline_line(
    sender_agent: &str,
    target_agent: &str,
    message_id: &str,
    reason: &str,
) -> String {
    let clean = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "[intake] source=agent from={sender_agent} to={target_agent} message_id={message_id} state=held by=rule:loop_limit reason={clean}"
    )
}

pub(crate) struct ThreadCheck {
    pub thread_root_decision_id: Option<Uuid>,
    pub reply_to_decision_id: Option<Uuid>,
    pub reply_to_delivery_id: Option<Uuid>,
    pub round_trip_count: i32,
    pub is_reply_to_target_question: bool,
}

pub(crate) struct NewDelivery<'a> {
    pub decision_id: Uuid,
    pub target_agent: &'a str,
    pub sender_agent: &'a str,
    pub message_id: &'a str,
    pub sender_conversation: Option<Uuid>,
    pub agent_chat_conversation: Uuid,
    pub agent_chat_message_uid: &'a str,
    pub target_conversation: Option<Uuid>,
    pub target_turn_id: Option<Uuid>,
    pub reply_to_decision_id: Option<Uuid>,
    pub reply_to_delivery_id: Option<Uuid>,
    pub thread_root_decision_id: Uuid,
    pub thread_key: Option<&'a str>,
    pub round_trip_count: i32,
    pub decision: &'a str,
    pub decided_by: &'a str,
    pub state: DeliveryState,
    pub filed_target_kind: Option<&'a str>,
    pub filed_target_id: Option<Uuid>,
    pub hold_reason: Option<&'a str>,
    pub target_timeline_line: &'a str,
    pub sender_timeline_line: Option<&'a str>,
}

fn delivery_from_row(row: &Row) -> AgentDelivery {
    let state_str: &str = row.get(17);
    AgentDelivery {
        delivery_id: row.get(0),
        decision_id: row.get(1),
        target_agent: row.get(2),
        sender_agent: row.get(3),
        message_id: row.get(4),
        sender_conversation: row.get(5),
        agent_chat_conversation: row.get(6),
        agent_chat_message_uid: row.get(7),
        target_conversation: row.get(8),
        target_turn_id: row.get(9),
        reply_to_decision_id: row.get(10),
        reply_to_delivery_id: row.get(11),
        thread_root_decision_id: row.get(12),
        thread_key: row.get(13),
        round_trip_count: row.get(14),
        decision: row.get(15),
        decided_by: row.get(16),
        state: DeliveryState::parse(state_str).unwrap_or(DeliveryState::Filed),
        filed_target_kind: row.get(18),
        filed_target_id: row.get(19),
        hold_reason: row.get(20),
        target_timeline_line: row.get(21),
        sender_timeline_line: row.get(22),
        delivered_at: row.get(23),
        read_at: row.get(24),
        answered_by_delivery_id: row.get(25),
        answered_by_decision_id: row.get(26),
        answered_at: row.get(27),
        answer_text: row.get(28),
        created_at: row.get(29),
    }
}

/// Inspect prior deliveries in the same `reply_to` chain or `(pair, thread_key)` thread to compute
/// the next round-trip count, honoring owner messages that reset the count.
pub(crate) async fn inspect_thread(
    tx: &Transaction<'_>,
    sender_agent: &str,
    target_agent: &str,
    thread_key: Option<&str>,
    reply_to_decision_id: Option<Uuid>,
    sender_owner_since: Option<SystemTime>,
    target_conversations: &[Uuid],
) -> Result<ThreadCheck, StoreError> {
    let mut thread_root_decision_id: Option<Uuid> = None;
    let mut reply_to_decision_exists: Option<Uuid> = None;
    let mut reply_to_delivery_id: Option<Uuid> = None;
    let mut is_reply_to_target_question = false;
    let mut last_count = 0_i32;
    let mut last_ts: Option<SystemTime> = None;

    if let Some(reply_id) = reply_to_decision_id
        && let Some(row) = tx
            .query_opt(
                "SELECT delivery_id, sender_agent, target_agent, thread_root_decision_id, round_trip_count, created_at
                 FROM public.agent_deliveries
                 WHERE decision_id = $1",
                &[&reply_id],
            )
            .await?
    {
        let prior_delivery_id: Uuid = row.get(0);
        let prior_sender: String = row.get(1);
        let prior_target: String = row.get(2);
        let root_id: Uuid = row.get(3);
        let count: i32 = row.get(4);
        let created_at: SystemTime = row.get(5);
        reply_to_decision_exists = Some(reply_id);
        reply_to_delivery_id = Some(prior_delivery_id);
        is_reply_to_target_question = prior_sender == target_agent && prior_target == sender_agent;
        thread_root_decision_id = Some(root_id);
        last_count = count;
        last_ts = Some(created_at);
        if let Some(latest_row) = tx
            .query_opt(
                "SELECT round_trip_count, created_at
                 FROM public.agent_deliveries
                 WHERE thread_root_decision_id = $1 AND state <> 'held'
                 ORDER BY created_at DESC, round_trip_count DESC
                 LIMIT 1",
                &[&root_id],
            )
            .await?
        {
            let latest_count: i32 = latest_row.get(0);
            let latest_ts: SystemTime = latest_row.get(1);
            if last_ts.is_none_or(|prev| (latest_ts, latest_count) > (prev, last_count)) {
                last_count = latest_count;
                last_ts = Some(latest_ts);
            }
        }
    } else if let Some(reply_id) = reply_to_decision_id
        && tx
            .query_opt(
                "SELECT 1 FROM public.intake_decisions WHERE decision_id = $1",
                &[&reply_id],
            )
            .await?
            .is_some()
    {
        reply_to_decision_exists = Some(reply_id);
    }

    if let Some(key) = thread_key
        && let Some(row) = tx
            .query_opt(
                "SELECT thread_root_decision_id, round_trip_count, created_at
                 FROM public.agent_deliveries
                 WHERE least(sender_agent, target_agent) = least($1, $2)
                   AND greatest(sender_agent, target_agent) = greatest($1, $2)
                   AND thread_key = $3
                   AND state <> 'held'
                 ORDER BY created_at DESC, round_trip_count DESC
                 LIMIT 1",
                &[&sender_agent, &target_agent, &key],
            )
            .await?
    {
        let root_id: Uuid = row.get(0);
        let count: i32 = row.get(1);
        let created_at: SystemTime = row.get(2);
        if thread_root_decision_id.is_none()
            || last_ts.is_none_or(|prev| (created_at, count) > (prev, last_count))
        {
            thread_root_decision_id = Some(root_id);
            last_count = count;
            last_ts = Some(created_at);
        }
    }

    if let Some(since) = last_ts {
        let mut owner_intervened = false;
        if let Some(key) = thread_key {
            let hit: bool = tx
                .query_one(
                    "SELECT EXISTS (
                         SELECT 1 FROM public.intake_decisions
                         WHERE source = 'owner' AND thread_key = $1 AND created_at > $2
                     )",
                    &[&key, &since],
                )
                .await?
                .get(0);
            owner_intervened |= hit;
        }
        if !owner_intervened && !target_conversations.is_empty() {
            owner_intervened |=
                crate::talk::queries::has_owner_message_since(tx, target_conversations, since)
                    .await?;
        }
        if !owner_intervened
            && let Some(sender_owner_ts) = sender_owner_since
            && sender_owner_ts > since
        {
            owner_intervened = true;
        }
        if owner_intervened {
            last_count = 0;
        }
    }

    Ok(ThreadCheck {
        thread_root_decision_id,
        reply_to_decision_id: reply_to_decision_exists,
        reply_to_delivery_id,
        round_trip_count: last_count + 1,
        is_reply_to_target_question,
    })
}

pub(crate) async fn sender_owner_since(
    tx: &Transaction<'_>,
    sender_agent: &str,
    target_agent: &str,
    exchange_from: Option<Uuid>,
    reply_to_decision_id: Option<Uuid>,
) -> Result<Option<SystemTime>, StoreError> {
    let convs = if let Some(from) = exchange_from {
        vec![from]
    } else {
        let mut convs = Vec::with_capacity(2);
        if let Some(reply_id) = reply_to_decision_id
            && let Some(row) = tx
                .query_opt(
                    "SELECT target_conversation FROM public.agent_deliveries
                     WHERE decision_id = $1
                       AND target_agent = $2
                       AND sender_agent = $3
                       AND target_conversation IS NOT NULL",
                    &[&reply_id, &sender_agent, &target_agent],
                )
                .await?
        {
            convs.push(row.get(0));
        }
        if let Some(app_conv) = crate::talk::queries::app_conversation_id(tx, sender_agent).await?
            && !convs.contains(&app_conv)
        {
            convs.push(app_conv);
        }
        convs
    };
    crate::talk::queries::latest_owner_ts_in_conversations(tx, &convs).await
}

pub(crate) async fn insert_delivery(
    tx: &Transaction<'_>,
    new: &NewDelivery<'_>,
) -> Result<AgentDelivery, StoreError> {
    let state_str = new.state.as_str();
    let sql = format!(
        "INSERT INTO public.agent_deliveries (
            decision_id, target_agent, sender_agent, message_id,
            sender_conversation, agent_chat_conversation, agent_chat_message_uid,
            target_conversation, target_turn_id, reply_to_decision_id, reply_to_delivery_id,
            thread_root_decision_id, thread_key, round_trip_count, decision, decided_by,
            state, filed_target_kind, filed_target_id, hold_reason,
            target_timeline_line, sender_timeline_line, delivered_at
         ) VALUES (
            $1, $2, $3, $4,
            $5, $6, $7,
            $8, $9, $10, $11,
            $12, $13, $14, $15, $16,
            $17, $18, $19, $20,
            $21, $22,
            CASE WHEN $17 = 'held' THEN NULL ELSE now() END
         )
         ON CONFLICT (target_agent, message_id) DO NOTHING
         RETURNING {DELIVERY_COLS}"
    );
    if let Some(row) = tx
        .query_opt(
            &sql,
            &[
                &new.decision_id,
                &new.target_agent,
                &new.sender_agent,
                &new.message_id,
                &new.sender_conversation,
                &new.agent_chat_conversation,
                &new.agent_chat_message_uid,
                &new.target_conversation,
                &new.target_turn_id,
                &new.reply_to_decision_id,
                &new.reply_to_delivery_id,
                &new.thread_root_decision_id,
                &new.thread_key,
                &new.round_trip_count,
                &new.decision,
                &new.decided_by,
                &state_str,
                &new.filed_target_kind,
                &new.filed_target_id,
                &new.hold_reason,
                &new.target_timeline_line,
                &new.sender_timeline_line,
            ],
        )
        .await?
    {
        return Ok(delivery_from_row(&row));
    }
    find_by_message(tx, new.target_agent, new.message_id)
        .await?
        .expect("conflict on (target_agent, message_id) must leave an existing row")
        .pipe(Ok)
}

trait Pipe: Sized {
    fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
        f(self)
    }
}
impl<T> Pipe for T {}

pub(crate) async fn mark_answered(
    tx: &Transaction<'_>,
    question_decision_id: Uuid,
    answer_delivery_id: Uuid,
    answer_decision_id: Uuid,
    answer_text: &str,
) -> Result<(), StoreError> {
    let summary = summarize_answer_line(answer_text);
    tx.execute(
        "UPDATE public.agent_deliveries
         SET answered_by_delivery_id = $2,
             answered_by_decision_id = $3,
             answered_at = now(),
             answer_text = $4
         WHERE decision_id = $1 AND answered_at IS NULL",
        &[
            &question_decision_id,
            &answer_delivery_id,
            &answer_decision_id,
            &summary,
        ],
    )
    .await?;
    Ok(())
}

/// Record `read_at` when the turn carrying an agent message begins running.
pub async fn mark_delivery_read(tx: &Transaction<'_>, turn_id: Uuid) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE public.agent_deliveries
         SET read_at = now()
         WHERE target_turn_id = $1 AND read_at IS NULL",
        &[&turn_id],
    )
    .await?;
    Ok(())
}

/// Record `read_at` when a mid-run steered agent note is handed to the running turn.
pub async fn mark_delivery_read_by_id(
    tx: &Transaction<'_>,
    delivery_id: Uuid,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE public.agent_deliveries
         SET read_at = now()
         WHERE delivery_id = $1 AND read_at IS NULL",
        &[&delivery_id],
    )
    .await?;
    Ok(())
}

/// Unread delivery persisted before its target turn began (or before an in-memory steer ran).
pub(crate) struct PendingDelivery {
    pub delivery_id: Uuid,
    pub target_agent: String,
    pub message_id: String,
    pub sender_agent: String,
    pub reply_to_decision_id: Option<Uuid>,
    pub agent_chat_message_uid: String,
    pub target_conversation: Uuid,
    pub target_turn_id: Option<Uuid>,
    pub state: DeliveryState,
}

/// List unread `delivered_mid_run`, `queued_next_turn`, and `woke_session` rows so server startup
/// replays unconsumed mid-run notes and reloads persisted queued turns.
pub(crate) async fn pending_deliveries(
    tx: &Transaction<'_>,
) -> Result<Vec<PendingDelivery>, StoreError> {
    let rows = tx
        .query(
            "SELECT delivery_id, target_agent, message_id, sender_agent, reply_to_decision_id,
                    agent_chat_message_uid, target_conversation, target_turn_id, state
             FROM public.agent_deliveries
             WHERE state IN ('delivered_mid_run', 'queued_next_turn', 'woke_session')
               AND read_at IS NULL
               AND target_conversation IS NOT NULL
             ORDER BY created_at ASC, delivery_id ASC",
            &[],
        )
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let state = DeliveryState::parse(&row.get::<_, String>(8))?;
            Some(PendingDelivery {
                delivery_id: row.get(0),
                target_agent: row.get(1),
                message_id: row.get(2),
                sender_agent: row.get(3),
                reply_to_decision_id: row.get(4),
                agent_chat_message_uid: row.get(5),
                target_conversation: row.get(6),
                target_turn_id: row.get(7),
                state,
            })
        })
        .collect())
}

/// Update `target_turn_id` when a mid-run steer falls back to the next turn after turn end.
pub async fn retarget_delivery_turn(
    tx: &Transaction<'_>,
    delivery_id: Uuid,
    turn_id: Uuid,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE public.agent_deliveries
         SET target_turn_id = $2,
             state = 'queued_next_turn'
         WHERE delivery_id = $1 AND read_at IS NULL",
        &[&delivery_id, &turn_id],
    )
    .await?;
    Ok(())
}

/// Append one `delivery_held` event on each agent's path (sender and target) without asking the owner.
pub(crate) async fn append_held_events(
    tx: &Transaction<'_>,
    delivery_id: Uuid,
    sender_agent: &str,
    target_agent: &str,
) -> Result<(), StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    for agent in [sender_agent, target_agent] {
        let id = format!("{agent}:{delivery_id}");
        tx.execute(
            "INSERT INTO public.events (source, kind, id) VALUES ('intake', 'delivery_held', $1)",
            &[&id],
        )
        .await?;
    }
    Ok(())
}

/// Find a delivery record by either `delivery_id` or `decision_id`.
pub async fn find_by_id(
    tx: &Transaction<'_>,
    id: Uuid,
) -> Result<Option<AgentDelivery>, StoreError> {
    let sql = format!(
        "SELECT {DELIVERY_COLS} FROM public.agent_deliveries
         WHERE delivery_id = $1 OR decision_id = $1
         LIMIT 1"
    );
    Ok(tx
        .query_opt(&sql, &[&id])
        .await?
        .as_ref()
        .map(delivery_from_row))
}

/// Find a delivery record by `(target_agent, message_id)`.
pub async fn find_by_message(
    tx: &Transaction<'_>,
    target_agent: &str,
    message_id: &str,
) -> Result<Option<AgentDelivery>, StoreError> {
    let sql = format!(
        "SELECT {DELIVERY_COLS} FROM public.agent_deliveries
         WHERE target_agent = $1 AND message_id = $2"
    );
    Ok(tx
        .query_opt(&sql, &[&target_agent, &message_id])
        .await?
        .as_ref()
        .map(delivery_from_row))
}

/// List recent agent deliveries involving `agent` (as sender or target).
pub async fn list_deliveries(
    tx: &Transaction<'_>,
    agent: Option<&str>,
    limit: i64,
) -> Result<Vec<AgentDelivery>, StoreError> {
    let limit = limit.clamp(1, 200);
    let rows = match agent {
        Some(agent) => {
            let sql = format!(
                "SELECT {DELIVERY_COLS} FROM public.agent_deliveries
                 WHERE sender_agent = $1 OR target_agent = $1
                 ORDER BY created_at DESC, delivery_id DESC
                 LIMIT $2"
            );
            tx.query(&sql, &[&agent, &limit]).await?
        }
        None => {
            let sql = format!(
                "SELECT {DELIVERY_COLS} FROM public.agent_deliveries
                 ORDER BY created_at DESC, delivery_id DESC
                 LIMIT $1"
            );
            tx.query(&sql, &[&limit]).await?
        }
    };
    Ok(rows.iter().map(delivery_from_row).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_delivery(state: DeliveryState) -> AgentDelivery {
        AgentDelivery {
            delivery_id: Uuid::nil(),
            decision_id: Uuid::nil(),
            target_agent: "beta".into(),
            sender_agent: "alpha".into(),
            message_id: "m1".into(),
            sender_conversation: None,
            agent_chat_conversation: Uuid::nil(),
            agent_chat_message_uid: "a2a:beta:m1".into(),
            target_conversation: None,
            target_turn_id: None,
            reply_to_decision_id: None,
            reply_to_delivery_id: None,
            thread_root_decision_id: Uuid::nil(),
            thread_key: None,
            round_trip_count: 1,
            decision: "pass".into(),
            decided_by: "rule:no_model_pass".into(),
            state,
            filed_target_kind: None,
            filed_target_id: None,
            hold_reason: None,
            target_timeline_line: "[intake] source=agent".into(),
            sender_timeline_line: None,
            delivered_at: (state != DeliveryState::Held).then_some(1_766_304_180), // 2025-12-21 08:03 UTC
            read_at: None,
            answered_by_delivery_id: None,
            answered_by_decision_id: None,
            answered_at: None,
            answer_text: None,
            created_at: 1_766_304_180,
        }
    }

    #[test]
    fn status_line_formats_delivered_read_answered_and_filed_targets() {
        let mut d = sample_delivery(DeliveryState::WokeSession);
        d.read_at = Some(1_766_304_240);
        d.answered_at = Some(1_766_304_300);
        d.answer_text = Some("Confirmed date A".into());
        assert_eq!(
            d.status_line("UTC"),
            "delivered at 08:03 (woke_session); read at 08:04; answered at 08:05: Confirmed date A"
        );
        assert_eq!(
            d.status_line("Asia/Seoul"),
            "delivered at 17:03 (woke_session); read at 17:04; answered at 17:05: Confirmed date A"
        );

        let goal_id = Uuid::parse_str("11111111-1111-4111-8111-000000000001").unwrap();
        let mut filed = sample_delivery(DeliveryState::Filed);
        filed.filed_target_kind = Some("goal".into());
        filed.filed_target_id = Some(goal_id);
        assert_eq!(
            filed.status_line("UTC"),
            format!("delivered at 08:03 (filed -> goal:{goal_id})")
        );

        let mut held = sample_delivery(DeliveryState::Held);
        held.hold_reason = Some("reached 3 round trips".into());
        assert_eq!(held.status_line("UTC"), "held: reached 3 round trips");
    }

    #[test]
    fn decision_label_uses_issue_30_format() {
        let id = Uuid::parse_str("11111111-1111-4111-8111-000000000001").unwrap();
        assert_eq!(
            decision_label(Route::AttachGoal, Some(id)),
            format!("attach:{id}")
        );
        assert_eq!(decision_label(Route::NewGoal, Some(id)), "new_goal");
        assert_eq!(decision_label(Route::OwnerTodo, Some(id)), "owner_todo");
        assert_eq!(decision_label(Route::Idea, Some(id)), "idea");
        assert_eq!(decision_label(Route::Aside, None), "aside");
        assert_eq!(decision_label(Route::Pass, Some(id)), "pass");
    }
}
