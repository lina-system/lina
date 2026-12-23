//! What the store records of a turn that failed, was stopped or left a write unsettled (lina#1764), for the
//! `recorded_failure` tool: codes and references, never a text of the turn. A turn names an earlier one only through
//! the marks its messages carry: the instruction both read (crate::talk::attempts), or the limit reset that queued it.

use std::time::SystemTime;

use tokio_postgres::Row;
use uuid::Uuid;

use super::attempts;
use crate::store::{AgentId, StoreError, Transaction};

/// The person's stop marks each message they sent in the turn as carried by that same turn (crate::talk::awaiting). A
/// turn the core found unfinished when it started has that mark only when the person was editing its message: the core
/// then cancels the edit after it ended the turn (crate::talk::queued_edit), and a stop cancels it before.
const TURN: &str = "SELECT t.turn_id, t.conversation_id, c.kind, t.state, t.cause, t.resets_at,
        coalesce(t.ended_at, t.created_at),
        (SELECT m.uid FROM talk.messages m WHERE m.turn_id = t.turn_id AND m.role = 'user' AND m.speaker = 'owner'
            ORDER BY m.message_id LIMIT 1),
        t.state = 'interrupted' AND EXISTS (SELECT FROM talk.messages m WHERE m.turn_id = t.turn_id
            AND m.role = 'user' AND m.speaker = 'owner' AND m.native ->> 'carried' = t.turn_id::text)
            AND NOT EXISTS (SELECT FROM talk.queued_edits e WHERE e.turn_id = t.turn_id AND e.state = 'cancelled'
                AND e.finished_at >= t.ended_at),
        t.cause IS NULL AND t.error IS NOT NULL
    FROM talk.turns t JOIN talk.conversations c USING (conversation_id, agent_id)
    WHERE t.turn_id = $1 AND t.agent_id = $2";

/// How a writing call `k` that did not succeed ended, null for any other call. A call that asked the person did not run
/// yet and is no failure. Its result is under the id the model gave it, which an approved call's row keeps apart.
macro_rules! unsettled {
    () => {
        "CASE WHEN NOT k.writes OR k.question IS NOT NULL THEN NULL
             WHEN k.state = 'unknown' AND k.dispatch = 'not_sent' THEN 'not_sent'
             WHEN k.state = 'unknown' THEN 'outcome_unknown'
             WHEN (SELECT coalesce((r.native ->> 'failed')::boolean, false) FROM talk.messages r
                 WHERE r.turn_id = k.turn_id AND r.role = 'tool' AND r.tool_call_id = coalesce(k.request_ref, k.call_id)
                 ORDER BY r.message_id DESC LIMIT 1) THEN 'failed' END"
    };
}
/// A tool's name can come from the model, so only one shaped like a name is read back.
const CALLS: &str = concat!(
    "SELECT * FROM (SELECT CASE WHEN k.tool_name ~ '^[A-Za-z][A-Za-z0-9_.-]{0,63}$' THEN k.tool_name END, ",
    unsettled!(),
    " AS ended FROM talk.tool_calls k WHERE k.conversation_id = $1 AND k.turn_id = $2 ORDER BY k.call_id) AS calls
    WHERE ended IS NOT NULL"
);
const RECENT: &str = concat!(
    "SELECT t.turn_id, coalesce(t.ended_at, t.created_at)
    FROM talk.turns t JOIN talk.conversations c USING (conversation_id, agent_id)
    WHERE t.agent_id = $1 AND t.created_at > now() - make_interval(days => $2)
      AND (t.state IN ('failed', 'interrupted')
           OR t.turn_id IN (SELECT k.turn_id FROM talk.tool_calls k WHERE k.agent_id = $1 AND ",
    unsettled!(),
    " IS NOT NULL))
    ORDER BY 2 DESC LIMIT $3"
);
/// The last turn before `$3` among `$2`, the turns that read its instruction.
const LAST_BEFORE: &str = "SELECT t.turn_id FROM talk.turns t
    WHERE t.turn_id = ANY($2) AND t.agent_id = $1
      AND t.seq < (SELECT seq FROM talk.turns WHERE turn_id = $3)
    ORDER BY t.seq DESC LIMIT 1";
/// The turn a usage limit ended, whose reset queued turn `$2`.
const RESET_OF: &str = "SELECT t.turn_id FROM talk.turns t JOIN talk.messages m USING (turn_id)
    WHERE t.conversation_id = $1 AND t.resets_at IS NOT NULL AND m.native ->> 'reset_turn' = $2::uuid::text";
const CONVERSATIONS: &str = "SELECT conversation_id FROM talk.conversations WHERE agent_id = $1";

pub(crate) struct RecordedTurn {
    pub(crate) turn: Uuid,
    pub(crate) conversation: Uuid,
    pub(crate) kind: String,
    pub(crate) state: String,
    pub(crate) cause: Option<String>,
    pub(crate) stopped: bool,
    /// Why it failed is only in words: its own, or the result of a write that failed in a turn that finished or still runs.
    pub(crate) words: bool,
    pub(crate) resets: Option<SystemTime>,
    pub(crate) at: SystemTime,
    pub(crate) message: Option<String>,
    /// The writing calls that did not succeed: the tool, and `failed`, `not_sent` or `outcome_unknown`.
    pub(crate) calls: Vec<(Option<String>, String)>,
}

impl RecordedTurn {
    /// Whether it failed, was stopped, or finished with a write that did not succeed.
    pub(crate) fn failed(&self) -> bool {
        matches!(self.state.as_str(), "failed" | "interrupted") || !self.calls.is_empty()
    }
}

/// The link that names an earlier turn.
#[derive(Clone, Copy)]
pub(crate) enum TurnLink {
    SameInstruction,
    LimitReset,
}

pub(crate) async fn turn(
    tx: &Transaction<'_>,
    agent: &AgentId,
    turn: Uuid,
) -> Result<Option<RecordedTurn>, StoreError> {
    let Some(row) = tx.query_opt(TURN, &[&turn, &agent.as_str()]).await? else {
        return Ok(None);
    };
    let conversation: Uuid = row.get(1);
    let stopped: bool = row.get(8);
    let cause = if stopped {
        Some("stopped_by_person".to_owned())
    } else {
        row.get(4)
    };
    let calls = tx.query(CALLS, &[&conversation, &turn]).await?;
    let calls: Vec<(Option<String>, String)> = calls.iter().map(|r| (r.get(0), r.get(1))).collect();
    let state: String = row.get(3);
    let ended_early = matches!(state.as_str(), "failed" | "interrupted");
    let refused = !ended_early && calls.iter().any(|(_, ended)| ended == "failed");
    Ok(Some(RecordedTurn {
        turn,
        conversation,
        kind: row.get(2),
        state,
        cause,
        stopped,
        words: row.get::<_, bool>(9) || refused,
        resets: row.get(5),
        at: row.get(6),
        message: row.get(7),
        calls,
    }))
}

/// The turn right before `of` that read the same instruction, or the turn whose limit reset queued it. None for a turn
/// the person stopped: their stop needs no earlier turn to explain it.
pub(crate) async fn earlier(
    tx: &Transaction<'_>,
    agent: &AgentId,
    of: &RecordedTurn,
) -> Result<Option<(TurnLink, Uuid)>, StoreError> {
    if of.stopped {
        return Ok(None);
    }
    let same = attempts::earlier(tx, agent, of.turn, of.conversation).await?;
    let before = tx
        .query_opt(LAST_BEFORE, &[&agent.as_str(), &same, &of.turn])
        .await?;
    if let Some(row) = before {
        return Ok(Some((TurnLink::SameInstruction, row.get(0))));
    }
    let reset = tx
        .query_opt(RESET_OF, &[&of.conversation, &of.turn])
        .await?;
    Ok(reset.map(|row| (TurnLink::LimitReset, row.get(0))))
}

/// The newest `limit` turns of the last `days` that have something to say here, each with its time.
pub(crate) async fn recent(
    tx: &Transaction<'_>,
    agent: &AgentId,
    days: i32,
    limit: i64,
) -> Result<Vec<(Uuid, SystemTime)>, StoreError> {
    let rows = tx.query(RECENT, &[&agent.as_str(), &days, &limit]).await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

/// The agent's conversations the transaction's person may read.
pub(crate) async fn conversations(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Vec<Uuid>, StoreError> {
    let rows: Vec<Row> = tx.query(CONVERSATIONS, &[&agent.as_str()]).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}
