//! What a goal's turns saved for the person's words, read from what the store holds and never from the words
//! (lina#827). A plan change names the turn that saved it (`added_turn`, `dropped_turn`, `turn_id`, written in its own
//! transaction), so it either stands with that turn's id or was never saved. Any other call is known only by its row
//! in `talk.tool_calls`: one that ended `unknown`, or whose result the turn never kept, may or may not have run.
//!
//! An earlier attempt of a turn is a turn that read the same instruction: the message the turn reads, the message it
//! retries (`native.retry_of`, set only by the client), and each turn that message was told to before (`native.told`,
//! `native.tried`). Words alike in two messages link nothing.

use serde_json::{Value, json};
use uuid::Uuid;

use crate::store::{AgentId, StoreError, Transaction};

/// The turns of conversation `$3` that read the instruction turn `$2` reads, other than `$2`: the messages it reads,
/// the messages they retry back to the first, and every message that retries any of those (two retries of one message
/// sent together are one instruction); each read by its own turn or told to the goal's turns.
const EARLIER: &str = "WITH RECURSIVE up AS (
        SELECT m.message_id, m.native FROM talk.messages m
        WHERE m.agent_id = $1 AND m.role = 'user' AND m.speaker = 'owner'
            AND (m.turn_id = $2 OR m.native ->> 'told' = $2::text OR m.message_id = $4)
        UNION
        SELECT o.message_id, o.native FROM talk.messages o JOIN up u ON o.message_id = (u.native ->> 'retry_of')::bigint
        WHERE o.agent_id = $1),
    chain AS (
        SELECT m.message_id, m.turn_id, m.native FROM talk.messages m WHERE m.message_id IN (SELECT message_id FROM up)
        UNION
        SELECT d.message_id, d.turn_id, d.native FROM talk.messages d JOIN chain c ON (d.native ->> 'retry_of')::bigint = c.message_id
        WHERE d.agent_id = $1 AND d.role = 'user' AND d.speaker = 'owner')
    SELECT t.turn_id FROM talk.turns t
    WHERE t.agent_id = $1 AND t.turn_id <> $2 AND t.conversation_id = $3
        AND (t.turn_id IN (SELECT turn_id FROM chain)
            OR t.turn_id::text IN (SELECT native ->> 'told' FROM chain)
            OR t.turn_id::text IN (SELECT jsonb_array_elements_text(coalesce(native -> 'tried', '[]')) FROM chain))
    ORDER BY t.seq";
/// The conversation's turns since its last one that finished, which ended before they finished themselves.
const UNFINISHED: &str = "SELECT t.turn_id FROM talk.turns t
    WHERE t.conversation_id = $1 AND t.turn_id <> $2 AND t.state IN ('failed', 'interrupted')
        AND t.seq > coalesce((SELECT max(seq) FROM talk.turns WHERE conversation_id = $1 AND state = 'complete'), 0)
    ORDER BY t.seq";
const STATE: &str = "SELECT state FROM talk.turns WHERE turn_id = $1";
/// The person's messages a turn read: its own, and those told to it then or before.
const READ: &str = "SELECT message_id FROM talk.messages
    WHERE agent_id = $1 AND role = 'user' AND speaker = 'owner'
        AND (turn_id = $2 OR native ->> 'told' = $2::text OR coalesce(native -> 'tried', '[]') ? $2::text)
    ORDER BY message_id";
const ADDED: &str =
    "SELECT n, title FROM goals.tasks WHERE goal_id = $1 AND added_turn = $2 ORDER BY n";
const DROPPED: &str =
    "SELECT n FROM goals.tasks WHERE goal_id = $1 AND dropped_turn = $2 ORDER BY n";
const DECIDED: &str = "SELECT coalesce(sentence, data::text) FROM goals.decisions WHERE goal_id = $1 AND turn_id = $2 ORDER BY decision_id";
/// The turn's calls other than plan, whose changes the tables above hold, and the tools that only read.
const CALLS: &str = "SELECT c.tool_name, c.state,
        (SELECT r.content FROM talk.messages r WHERE r.turn_id = c.turn_id AND r.role = 'tool' AND r.tool_call_id = c.call_id
            ORDER BY r.message_id DESC LIMIT 1),
        (SELECT coalesce((r.native ->> 'failed')::boolean, false) FROM talk.messages r
            WHERE r.turn_id = c.turn_id AND r.role = 'tool' AND r.tool_call_id = c.call_id ORDER BY r.message_id DESC LIMIT 1)
    FROM talk.tool_calls c
    WHERE c.turn_id = $1 AND c.tool_name <> ALL($2)
    ORDER BY c.call_id";
/// Tools that change nothing, and plan, whose changes name their turn.
const NOT_CALLS: [&str; 6] = [
    "plan",
    "work_list",
    "open",
    "search",
    "skill_view",
    "skills_list",
];

/// What one turn saved, and the calls it made whose outcome the store cannot tell.
#[derive(Debug, Default)]
pub(crate) struct Saved {
    pub state: String,
    pub read: Vec<i64>,
    pub added: Vec<(i32, String)>,
    pub dropped: Vec<i32>,
    pub decided: Vec<String>,
    /// Calls that returned with no error. What they changed is theirs to say, not this record's.
    pub returned: Vec<String>,
    /// Calls that may or may not have run.
    pub unknown: Vec<String>,
}

pub(crate) async fn earlier(
    tx: &Transaction<'_>,
    agent: &AgentId,
    turn: Uuid,
    conversation: Uuid,
    retried: Option<i64>,
) -> Result<Vec<Uuid>, StoreError> {
    let rows = tx
        .query(EARLIER, &[&agent.as_str(), &turn, &conversation, &retried])
        .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

pub(crate) async fn unfinished(
    tx: &Transaction<'_>,
    conversation: Uuid,
    turn: Uuid,
) -> Result<Vec<Uuid>, StoreError> {
    let rows = tx.query(UNFINISHED, &[&conversation, &turn]).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

pub(crate) async fn saved(
    tx: &Transaction<'_>,
    agent: &AgentId,
    goal: Uuid,
    turn: Uuid,
) -> Result<Saved, StoreError> {
    let state = tx
        .query_opt(STATE, &[&turn])
        .await?
        .map(|r| r.get(0))
        .unwrap_or_default();
    let read = tx
        .query(READ, &[&agent.as_str(), &turn])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let added = tx
        .query(ADDED, &[&goal, &turn])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let dropped = tx
        .query(DROPPED, &[&goal, &turn])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let decided = tx
        .query(DECIDED, &[&goal, &turn])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let (mut returned, mut unknown) = (Vec::new(), Vec::new());
    for row in tx.query(CALLS, &[&turn, &NOT_CALLS.as_slice()]).await? {
        let (tool, state): (String, String) = (row.get(0), row.get(1));
        let (result, failed): (Option<String>, Option<bool>) = (row.get(2), row.get(3));
        match (state.as_str(), result) {
            ("done", Some(result)) if failed != Some(true) && !refused(&result) => {
                returned.push(tool)
            }
            ("done", Some(_)) => {}
            _ => unknown.push(tool),
        }
    }
    Ok(Saved {
        state,
        read,
        added,
        dropped,
        decided,
        returned,
        unknown,
    })
}

/// A call whose result is an error changed nothing (crate::host::Host::tool_call).
fn refused(result: &str) -> bool {
    serde_json::from_str::<Value>(result).is_ok_and(|v| v.get("error").is_some())
}

/// One line of the digest for an earlier turn: what of it stands, for the goal's session only.
pub(crate) fn line(saved: &Saved) -> String {
    let on = match saved.read.as_slice() {
        [] => "a turn".to_owned(),
        ids => format!(
            "the turn on {}",
            ids.iter()
                .map(|id| format!("message {id}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let mut parts = Vec::new();
    if !saved.added.is_empty() {
        let tasks: Vec<String> = saved
            .added
            .iter()
            .map(|(n, t)| format!("task {n} ({t})"))
            .collect();
        parts.push(format!("added {}", tasks.join(", ")));
    }
    if !saved.dropped.is_empty() {
        let tasks: Vec<String> = saved.dropped.iter().map(|n| format!("task {n}")).collect();
        parts.push(format!("dropped {}", tasks.join(", ")));
    }
    if !saved.decided.is_empty() {
        let said: Vec<String> = saved.decided.iter().map(|d| format!("\"{d}\"")).collect();
        parts.push(format!("decided {}", said.join(", ")));
    }
    if !saved.returned.is_empty() {
        parts.push(format!(
            "called {} with no error",
            saved.returned.join(", ")
        ));
    }
    let mut out = if parts.is_empty() {
        format!(
            "- {on}, {}: none of its calls changed anything",
            saved.state
        )
    } else {
        format!("- {on}, {}: {}", saved.state, parts.join("; "))
    };
    if !saved.unknown.is_empty() {
        out.push_str(&format!(
            "; not known whether {} ran: look at what it would have changed before you call it again",
            saved.unknown.join(", ")
        ));
    }
    out
}

/// The goal turns that read the instruction of message `$2`: that message, the messages it retries, and the messages
/// that retry any of them; each read by its own turn or told to a goal's turns.
const READERS: &str = "WITH RECURSIVE up AS (
        SELECT message_id, native FROM talk.messages WHERE agent_id = $1 AND message_id = $2
        UNION
        SELECT o.message_id, o.native FROM talk.messages o JOIN up u ON o.message_id = (u.native ->> 'retry_of')::bigint
        WHERE o.agent_id = $1),
    chain AS (
        SELECT m.message_id, m.turn_id, m.native FROM talk.messages m WHERE m.message_id IN (SELECT message_id FROM up)
        UNION
        SELECT d.message_id, d.turn_id, d.native FROM talk.messages d JOIN chain c ON (d.native ->> 'retry_of')::bigint = c.message_id
        WHERE d.agent_id = $1 AND d.role = 'user' AND d.speaker = 'owner')
    SELECT t.turn_id, g.goal_id FROM talk.turns t JOIN goals.goals g ON g.conversation_id = t.conversation_id
    WHERE t.agent_id = $1
        AND (t.turn_id IN (SELECT turn_id FROM chain)
            OR t.turn_id::text IN (SELECT native ->> 'told' FROM chain)
            OR t.turn_id::text IN (SELECT jsonb_array_elements_text(coalesce(native -> 'tried', '[]')) FROM chain))
    ORDER BY t.seq";
/// A task those turns added whose newest run was verified and keeps files.
const RESULTS: &str = "SELECT t.n, t.title, ARRAY(SELECT a.name FROM goals.artifacts a WHERE a.run_id = r.run_id ORDER BY a.name)
    FROM goals.tasks t CROSS JOIN LATERAL (SELECT run_id, state FROM goals.runs WHERE task_id = t.task_id ORDER BY attempt DESC LIMIT 1) r
    WHERE t.goal_id = $1 AND t.added_turn = ANY($2) AND r.state IN ('proven', 'accepted')
        AND EXISTS (SELECT FROM goals.artifacts a WHERE a.run_id = r.run_id)
    ORDER BY t.n";

/// What the person may read of their message's instruction once a goal's turn read it: whether each attempt was taken
/// and how it ended, the plan changes they saved in that goal, and the tasks among them whose newest run was verified
/// with its files. Saved is not done: a task is in `results` only when its run was verified and its files are kept.
/// `uncertain` says some call may or may not have run; no tool, argument or result is told.
pub(crate) async fn outcome(
    tx: &Transaction<'_>,
    agent: &AgentId,
    message: i64,
) -> Result<Option<Value>, StoreError> {
    let readers = tx.query(READERS, &[&agent.as_str(), &message]).await?;
    let Some(goal) = readers.first().map(|r| r.get::<_, Uuid>(1)) else {
        return Ok(None);
    };
    let turns: Vec<Uuid> = readers
        .iter()
        .filter(|r| r.get::<_, Uuid>(1) == goal)
        .map(|r| r.get(0))
        .collect();
    let (mut attempts, mut added, mut dropped, mut decided, mut uncertain) =
        (Vec::new(), Vec::new(), Vec::new(), 0, false);
    for turn in &turns {
        let s = saved(tx, agent, goal, *turn).await?;
        attempts.push(json!({"state": s.state}));
        added.extend(
            s.added
                .iter()
                .map(|(n, title)| json!({"n": n, "title": title})),
        );
        dropped.extend(s.dropped);
        decided += s.decided.len();
        uncertain |= !s.unknown.is_empty();
    }
    let results: Vec<Value> = tx
        .query(RESULTS, &[&goal, &turns])
        .await?
        .iter()
        .map(|r| json!({"n": r.get::<_, i32>(0), "title": r.get::<_, String>(1), "files": r.get::<_, Vec<String>>(2)}))
        .collect();
    Ok(Some(json!({
        "goal": goal,
        "attempts": attempts,
        "saved": {"added": added, "dropped": dropped, "decided": decided},
        "uncertain": uncertain,
        "results": results,
    })))
}
