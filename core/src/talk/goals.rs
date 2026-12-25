//! The single named interface through which `goals` reaches `talk`.
//!
//! Keeps `talk.*` SQL, turn-queueing, digest-mode selection, and owner-chat posting inside `talk`
//! so `core/src/goals` never names `talk.` tables directly or reaches other `talk` submodules.

use std::collections::HashMap;
use std::time::SystemTime;

use serde_json::Value;
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::memory::briefing;
use crate::store::{AgentId, StoreError, Transaction};

pub(crate) use super::history::{
    RecentEntry, entries_before as history_entries_before, recent_entries as recent_history,
};
pub(crate) use super::input::Input;
pub(crate) use super::point::card as point_card;
pub(crate) use super::said::{Said as OwnerWords, answered_words};
pub(crate) use super::speech::speech;
pub(crate) use super::tool_calls::answered as question_answered;
pub(crate) use super::{
    Carried, Kind, Mode, NoticeOwed, Opener, Reference, Said, Turn, agent, app_conversation,
    carried, insert_carried, insert_message, insert_note, last_limited, last_past_limits,
    notice_say, notices_owed, owner_words, pending_owner_references, queue, queue_turn,
    queue_turn_with_model, required_agent, set_prompt_rules, stalls_quoted, uid, words,
};

const CREATE_GOAL_CONVERSATION: &str = "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules) VALUES ($1, $2, 'goal', $3, $4)";
const STORED_PROMPT: &str =
    "SELECT system_prompt, prompt_rules FROM talk.conversations WHERE conversation_id = $1";
const SET_RENDERED_PROMPT: &str = "UPDATE talk.conversations SET system_prompt = $2, prompt_rules = $3 WHERE conversation_id = $1";
const OWNER_ROWS: &str = "SELECT turn_id, message_id, coalesce(content, ''), forgotten_at IS NOT NULL FROM talk.messages
    WHERE (turn_id = ANY($1) OR message_id = ANY($2)) AND role = 'user' AND speaker = 'owner' ORDER BY message_id";
const SAID_IN: &str = "SELECT content FROM talk.messages
    WHERE agent_id = $1 AND conversation_id = $2 AND role = 'assistant' AND speaker = 'agent' AND forgotten_at IS NULL";
const OPENING_MESSAGE: &str = "SELECT m.message_id FROM talk.messages m
    WHERE m.agent_id = $1 AND m.role = 'user' AND m.speaker = 'owner'
      AND m.native -> 'opened' ? $2
    ORDER BY m.message_id DESC LIMIT 1";

// A message told again keeps each turn it was told to before in `tried` (crate::talk::attempts). One that a forget or a
// saved edit holds waits for a later turn: both take the message before the events lock, which a wake already holds.
const TAKE_SAID: &str = "WITH told AS (UPDATE talk.messages SET native = native || jsonb_build_object('told', $4::uuid)
        || CASE WHEN native ? 'told' THEN jsonb_build_object('tried', coalesce(native -> 'tried', '[]') || jsonb_build_array(native -> 'told')) ELSE '{}' END
    WHERE message_id IN (SELECT message_id FROM talk.messages
        WHERE messages.agent_id = $1 AND messages.role = 'user' AND messages.speaker = 'owner'
          AND messages.native #>> '{ref,id}' = $2 AND messages.conversation_id <> $3
          AND (NOT (messages.native ? 'told') OR EXISTS (SELECT FROM talk.turns
              WHERE turns.conversation_id = $3::uuid AND turns.turn_id::text = messages.native ->> 'told'
                AND turns.state IN ('failed', 'interrupted')))
        FOR NO KEY UPDATE SKIP LOCKED)
    RETURNING message_id, content, turn_id)
    SELECT told.message_id, told.content, outside.message_id, outside.content
    FROM told LEFT JOIN LATERAL (SELECT o.message_id, o.content FROM talk.messages o
        WHERE o.speaker = 'outside' AND o.native ?| array['forwarded', 'pasted']
            AND o.message_id = (SELECT min(n.message_id) FROM talk.messages n
                WHERE n.turn_id = told.turn_id AND n.message_id > told.message_id)) AS outside ON true
    ORDER BY told.message_id";
const SAID_FOR_TURN: &str = "SELECT m.message_id, m.content, outside.message_id, outside.content
    FROM talk.messages m LEFT JOIN LATERAL (SELECT o.message_id, o.content FROM talk.messages o
        WHERE o.speaker = 'outside' AND o.native ?| array['forwarded', 'pasted']
            AND o.message_id = (SELECT min(n.message_id) FROM talk.messages n
                WHERE n.turn_id = m.turn_id AND n.message_id > m.message_id)) AS outside ON true
    WHERE m.agent_id = $1 AND m.native ->> 'told' = $2::text
    ORDER BY m.message_id";

/// Interrupted turns wait for the next turn so owner stop doesn't re-wake; failed turns wake until last `$4` all failed/interrupted,
/// limited ones aside. Words told before wake nothing once the waits are spent (`$5`) or the goal was stopped after them (`$6`).
const HAS_UNTOLD: &str = concat!(
    "SELECT EXISTS (SELECT FROM talk.messages
    WHERE messages.agent_id = $1 AND messages.role = 'user' AND messages.speaker = 'owner'
      AND messages.native #>> '{ref,id}' = $2 AND messages.conversation_id <> $3
      AND (NOT (messages.native ? 'told') OR EXISTS (SELECT FROM talk.turns
          WHERE turns.conversation_id = $3::uuid AND turns.turn_id::text = messages.native ->> 'told'
            AND turns.state IN ('failed')))
      AND ($6::timestamptz IS NULL OR messages.ts >= $6)
      AND (NOT (messages.native ? 'told') OR NOT $5 AND (SELECT count(*) FROM (SELECT turns.state FROM talk.turns
          WHERE turns.conversation_id = $3::uuid AND NOT ",
    super::at_known_limit!("turns"),
    " ORDER BY turns.seq DESC LIMIT $4) AS last WHERE last.state IN ('failed', 'interrupted')) < $4))"
);

const LAST_TURN_START_EXCLUDING: &str = concat!(
    "SELECT coalesce(max(created_at) FILTER (WHERE NOT ",
    super::at_known_limit!("turns"),
    "), min(created_at)) FROM talk.turns WHERE conversation_id = $1 AND turn_id <> $2"
);
const LAST_NOTE_OR_TURN_EXCLUDING: &str = "SELECT coalesce(
        (SELECT max(ts) FROM talk.messages WHERE conversation_id = $1::uuid::text AND native ? 'note'),
        (SELECT created_at FROM talk.turns WHERE conversation_id = $1::uuid AND turn_id <> $2 ORDER BY seq DESC LIMIT 1)
    )";
const LAST_NOTE_SEEN: &str = "SELECT native #> '{note,goals}', native #> '{note,todos}'
    FROM talk.messages WHERE conversation_id = $1 AND native ? 'note' ORDER BY message_id DESC LIMIT 1";
const TURN_TIMES: &str = "SELECT
        coalesce(bool_or(state IN ('queued', 'running')), false),
        max(created_at),
        max(created_at) FILTER (WHERE state = 'complete'),
        max(coalesce(ended_at, created_at)),
        coalesce(max(seq), 0)::bigint,
        count(*),
        count(*) FILTER (WHERE state = 'complete'),
        count(*) FILTER (WHERE state IN ('failed', 'interrupted'))
    FROM talk.turns
    WHERE conversation_id = $1";
const CHANGED_CONVERSATIONS: &str = "SELECT p.conversation_id
    FROM unnest($1::uuid[], $2::bigint[], $3::bigint[], $4::bigint[], $5::bigint[])
        AS p(conversation_id, seen_seq, seen_total, seen_complete, seen_failed)
    LEFT JOIN (
        SELECT conversation_id,
               coalesce(bool_or(state IN ('queued', 'running')), false) AS pending,
               coalesce(max(seq), 0)::bigint AS seq,
               count(*) AS total,
               count(*) FILTER (WHERE state = 'complete') AS complete,
               count(*) FILTER (WHERE state IN ('failed', 'interrupted')) AS failed
        FROM talk.turns
        WHERE conversation_id = ANY($1)
        GROUP BY conversation_id
    ) t ON t.conversation_id = p.conversation_id
    WHERE coalesce(t.pending, false)
       OR coalesce(t.seq, 0) <> p.seen_seq
       OR coalesce(t.total, 0) <> p.seen_total
       OR coalesce(t.complete, 0) <> p.seen_complete
       OR coalesce(t.failed, 0) <> p.seen_failed";
const ANY_MESSAGE_TURN_COMPLETE: &str = "SELECT EXISTS (SELECT FROM talk.messages m
    JOIN talk.turns c ON c.turn_id = m.turn_id
    WHERE m.message_id = ANY($1)
      AND c.conversation_id = $2 AND c.state = 'complete')";
const FAILED_TRIES_SINCE: &str = concat!(
    "SELECT count(*) FROM talk.turns
    WHERE conversation_id = $1 AND created_at >= $2
      AND state IN ('failed', 'interrupted') AND NOT ",
    super::at_known_limit!("turns")
);
const LAST_FAILED_ERROR: &str = "SELECT error FROM talk.turns WHERE conversation_id = $1 AND state = 'failed' ORDER BY seq DESC LIMIT 1";
const AGENTS_WITH_OWED_NOTICES: &str =
    "SELECT DISTINCT agent FROM talk.notices WHERE sentence IS NULL ORDER BY agent";
const TURN_EXISTS: &str = "SELECT EXISTS (SELECT FROM talk.turns WHERE turn_id = $1)";
const FINISH_MESSAGES: &str = "SELECT content FROM talk.messages WHERE turn_id = (
        SELECT turn_id FROM talk.turns WHERE conversation_id = $1 AND state = 'complete'
            AND ($2::uuid IS NULL OR turn_id = $2) ORDER BY seq DESC LIMIT 1)
    AND role = 'assistant' AND content <> '' ORDER BY message_id";

/// Snapshot of a conversation's turns so the goal driver detects new or changed turns without scanning every goal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TurnStamp {
    pub seq: i64,
    pub total: i64,
    pub complete: i64,
    pub failed: i64,
}

/// Pending state and turn timestamps for a conversation (`PENDING` in `goals::drive`).
pub(crate) struct TurnTimes {
    pub pending: bool,
    pub last_turn: Option<SystemTime>,
    pub last_complete: Option<SystemTime>,
    pub last_ended: Option<SystemTime>,
    pub stamp: TurnStamp,
}

/// Marks `turn` as running in explicit goal mode starting from `digest`.
pub(crate) fn set_goal_digest(turn: &mut Turn, digest: String) {
    turn.mode = Mode::Goal { digest };
}

/// Writes an owner message steered into a running goal turn.
pub(crate) async fn insert_owner_steer(
    tx: &Transaction<'_>,
    turn: &Turn,
    message: &str,
    input: &Input,
    timezone: &str,
    item: Option<Uuid>,
) -> Result<String, StoreError> {
    insert_message(
        tx,
        turn,
        message,
        timezone,
        Said::Owner(input),
        super::pointing(item),
    )
    .await
}

pub(crate) async fn create_conversation(
    tx: &Transaction<'_>,
    agent: &AgentId,
    (system, rules): (String, Vec<briefing::RuleReceipt>),
) -> Result<Uuid, StoreError> {
    let rules_json = serde_json::to_value(&rules).expect("rule receipts serialize");
    let conv = Uuid::new_v4();
    tx.execute(
        CREATE_GOAL_CONVERSATION,
        &[&conv, &agent.as_str(), &system, &rules_json],
    )
    .await?;
    Ok(conv)
}

/// What the agent itself has said in `conversation`.
pub(crate) async fn said_in(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
) -> Result<Vec<String>, StoreError> {
    let params: [&(dyn tokio_postgres::types::ToSql + Sync); 2] =
        [&agent.as_str(), &conversation.to_string()];
    let rows = tx.query(SAID_IN, &params).await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

pub(crate) async fn stored_prompt(
    tx: &Transaction<'_>,
    conversation: Uuid,
) -> Result<(String, Value), StoreError> {
    let row = tx.query_one(STORED_PROMPT, &[&conversation]).await?;
    Ok((row.get(0), row.get(1)))
}

pub(crate) async fn set_rendered_prompt(
    tx: &Transaction<'_>,
    conversation: Uuid,
    system: &str,
    receipts: &[briefing::RuleReceipt],
) -> Result<(), StoreError> {
    let rules_json = serde_json::to_value(receipts).expect("rule receipts serialize");
    tx.execute(SET_RENDERED_PROMPT, &[&conversation, &system, &rules_json])
        .await?;
    Ok(())
}

pub(crate) async fn opening_message_id(
    tx: &Transaction<'_>,
    agent: &AgentId,
    goal_id: Uuid,
) -> Result<Option<i64>, StoreError> {
    Ok(tx
        .query_opt(OPENING_MESSAGE, &[&agent.as_str(), &goal_id.to_string()])
        .await?
        .map(|row| row.get(0)))
}

/// A message of the person, whose content is empty once it is forgotten.
pub(crate) struct OwnerRow {
    pub turn: Option<Uuid>,
    pub message: i64,
    pub content: String,
    pub forgotten: bool,
}

/// The person's messages of these turns, and these messages.
pub(crate) async fn owner_rows(
    tx: &Transaction<'_>,
    turns: &[Uuid],
    messages: &[i64],
) -> Result<Vec<OwnerRow>, StoreError> {
    Ok(tx
        .query(OWNER_ROWS, &[&turns, &messages])
        .await?
        .iter()
        .map(|r| OwnerRow {
            turn: r.get(0),
            message: r.get(1),
            content: r.get(2),
            forgotten: r.get(3),
        })
        .collect())
}

/// What the person said about a goal in another conversation.
pub(crate) struct Told {
    pub message: i64,
    pub content: String,
    /// The message that holds the text the person forwarded or pasted with it, and its quoted block.
    pub outside: Option<(i64, String)>,
}

fn told(rows: &[Row]) -> Vec<Told> {
    rows.iter()
        .map(|r| Told {
            message: r.get(0),
            content: r.get(1),
            outside: r.get::<_, Option<i64>>(2).zip(r.get(3)),
        })
        .collect()
}

pub(crate) async fn take_said(
    tx: &Transaction<'_>,
    agent: &AgentId,
    goal_id: &str,
    conversation: &str,
    turn: Uuid,
) -> Result<Vec<Told>, StoreError> {
    let rows = tx
        .query(
            TAKE_SAID,
            &[&agent.as_str(), &goal_id, &conversation, &turn],
        )
        .await?;
    Ok(told(&rows))
}

pub(crate) async fn said_for_turn(
    tx: &Transaction<'_>,
    agent: &AgentId,
    turn: Uuid,
) -> Result<Vec<Told>, StoreError> {
    let rows = tx
        .query(SAID_FOR_TURN, &[&agent.as_str(), &turn.to_string()])
        .await?;
    Ok(told(&rows))
}

pub(crate) async fn has_untold(
    tx: &Transaction<'_>,
    agent: &AgentId,
    goal_id: &str,
    conversation: &str,
    tries: i64,
    spent: bool,
    since: Option<SystemTime>,
) -> Result<bool, StoreError> {
    let params: &[&(dyn tokio_postgres::types::ToSql + Sync)] = &[
        &agent.as_str(),
        &goal_id,
        &conversation,
        &tries,
        &spent,
        &since,
    ];
    Ok(tx.query_one(HAS_UNTOLD, params).await?.get(0))
}

pub(crate) async fn last_turn_start_excluding(
    tx: &Transaction<'_>,
    conversation: Uuid,
    turn: Uuid,
) -> Result<Option<SystemTime>, StoreError> {
    Ok(tx
        .query_one(LAST_TURN_START_EXCLUDING, &[&conversation, &turn])
        .await?
        .get(0))
}

pub(crate) async fn last_note_or_turn_excluding(
    tx: &Transaction<'_>,
    conversation: Uuid,
    turn: Uuid,
) -> Result<Option<SystemTime>, StoreError> {
    Ok(tx
        .query_one(LAST_NOTE_OR_TURN_EXCLUDING, &[&conversation, &turn])
        .await?
        .get(0))
}

pub(crate) async fn last_note_seen(
    tx: &Transaction<'_>,
    conversation: Uuid,
) -> Result<(HashMap<String, String>, HashMap<String, String>), StoreError> {
    let seen = tx
        .query_opt(LAST_NOTE_SEEN, &[&conversation.to_string()])
        .await?;
    let col = |i| {
        seen.as_ref()
            .and_then(|r| r.get::<_, Option<Json<HashMap<String, String>>>>(i))
            .map_or_else(HashMap::new, |Json(s)| s)
    };
    Ok((col(0), col(1)))
}

pub(crate) async fn turn_times(
    tx: &Transaction<'_>,
    conversation: Uuid,
) -> Result<TurnTimes, StoreError> {
    let row = tx.query_one(TURN_TIMES, &[&conversation]).await?;
    Ok(TurnTimes {
        pending: row.get(0),
        last_turn: row.get(1),
        last_complete: row.get(2),
        last_ended: row.get(3),
        stamp: TurnStamp {
            seq: row.get(4),
            total: row.get(5),
            complete: row.get(6),
            failed: row.get(7),
        },
    })
}

/// Returns conversations that have a pending turn or no longer match their recorded [`TurnStamp`].
pub(crate) async fn changed_conversations(
    tx: &Transaction<'_>,
    seen: &[(Uuid, TurnStamp)],
) -> Result<Vec<Uuid>, StoreError> {
    if seen.is_empty() {
        return Ok(Vec::new());
    }
    let conversations: Vec<Uuid> = seen.iter().map(|(c, _)| *c).collect();
    let seqs: Vec<i64> = seen.iter().map(|(_, s)| s.seq).collect();
    let totals: Vec<i64> = seen.iter().map(|(_, s)| s.total).collect();
    let completes: Vec<i64> = seen.iter().map(|(_, s)| s.complete).collect();
    let faileds: Vec<i64> = seen.iter().map(|(_, s)| s.failed).collect();
    Ok(tx
        .query(
            CHANGED_CONVERSATIONS,
            &[&conversations, &seqs, &totals, &completes, &faileds],
        )
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}

pub(crate) async fn any_message_turn_complete(
    tx: &Transaction<'_>,
    conversation: Uuid,
    message_ids: &[i64],
) -> Result<bool, StoreError> {
    if message_ids.is_empty() {
        return Ok(false);
    }
    Ok(tx
        .query_one(ANY_MESSAGE_TURN_COMPLETE, &[&message_ids, &conversation])
        .await?
        .get(0))
}

pub(crate) async fn failed_tries_since(
    tx: &Transaction<'_>,
    conversation: Uuid,
    since: SystemTime,
) -> Result<i64, StoreError> {
    Ok(tx
        .query_one(FAILED_TRIES_SINCE, &[&conversation, &since])
        .await?
        .get(0))
}

pub(crate) async fn last_failed_error(
    tx: &Transaction<'_>,
    conversation: Uuid,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_opt(LAST_FAILED_ERROR, &[&conversation])
        .await?
        .and_then(|r| r.get(0)))
}

pub(crate) async fn agents_with_owed_notices(
    tx: &Transaction<'_>,
) -> Result<Vec<String>, StoreError> {
    Ok(tx
        .query(AGENTS_WITH_OWED_NOTICES, &[])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

pub(crate) async fn turn_exists(tx: &Transaction<'_>, turn: Uuid) -> Result<bool, StoreError> {
    Ok(tx.query_one(TURN_EXISTS, &[&turn]).await?.get(0))
}

pub(crate) async fn finish_messages(
    tx: &Transaction<'_>,
    conversation: Uuid,
    turn: Option<Uuid>,
) -> Result<Vec<String>, StoreError> {
    Ok(tx
        .query(FINISH_MESSAGES, &[&conversation, &turn])
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}
