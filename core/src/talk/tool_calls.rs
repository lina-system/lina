//! SQL access for `talk.tool_calls` and the turn/question queries tied to it.

use std::time::SystemTime;

use serde_json::Value;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::goals;
use crate::permissions::ask::{
    Act,
    todo::{Key, Kind},
};
use crate::store::{StoreError, Transaction};

/// The tools whose calls carry the person's words, so a forget empties their arguments: `talk.keeping_tools()` in the store.
pub const KEEPING_TOOLS: [&str; 2] = ["remember", "rule"];

/// A call id comes from the model. For mutating calls, an insert conflict grants no execution right.
const STAGE: &str = "INSERT INTO talk.tool_calls
        (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch, request_ref, act_id)
    VALUES ($1, $2, $3, $4, 'staged', $5, $6, $7, $8, $9)
    ON CONFLICT DO NOTHING
    RETURNING call_id";

const STAGE_APPROVED: &str = "INSERT INTO talk.tool_calls
        (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch, request_ref)
    VALUES ($1, CASE WHEN EXISTS (
        SELECT FROM talk.tool_calls WHERE conversation_id = $1 AND call_id = $2 AND turn_id <> $4
            AND question ->> 'version' = $6 AND question ->> 'kind' = 'approval'
        ) THEN $2 || ':' || $4::uuid::text ELSE $2 END, $3, $4, 'staged', $5, $7,
        CASE WHEN $7 THEN 'unknown' ELSE 'not_sent' END, $2)
    ON CONFLICT DO NOTHING
    RETURNING call_id";

/// What the call asked the person, with the content version its to-do is keyed by ([`answered`]).
/// A call of the engine's own tools has no row yet and gets one that is done: it did not run. The time is the
/// statement's, never before the creation of the to-do that was open for it.
const QUESTION: &str = "INSERT INTO talk.tool_calls AS calls
        (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch, question, asked_at)
    VALUES ($1, $2, $3, $4, 'done', $5, $6, 'not_sent', $7, clock_timestamp())
    ON CONFLICT (conversation_id, call_id)
        DO UPDATE SET question = excluded.question, asked_at = excluded.asked_at
        WHERE calls.turn_id = excluded.turn_id";

const DONE: &str = "UPDATE talk.tool_calls SET state = 'done'
    WHERE conversation_id = $1 AND call_id = $2 AND turn_id = $3 AND state = 'staged'";

const UNSTAGE: &str = "DELETE FROM talk.tool_calls
    WHERE conversation_id = $1 AND call_id = $2 AND turn_id = $3 AND state = 'staged'";

/// Monotonic dispatch transition: once `sent` is recorded, neither a refusal nor a lost reply downgrades it.
const DISPATCH: &str = "UPDATE talk.tool_calls
    SET dispatch = CASE WHEN dispatch = 'sent' THEN 'sent' ELSE $4 END
    WHERE conversation_id = $1 AND call_id = $2 AND turn_id = $3 AND state = 'staged'";

const AGENT_OF: &str =
    "SELECT agent_id FROM talk.tool_calls WHERE conversation_id = $1 AND call_id = $2";

/// The act a clarification question named, from the question on its call's row.
const ACT: &str = "SELECT question -> 'act' FROM talk.tool_calls
    WHERE conversation_id = $1 AND question ->> 'version' = $2 AND question ? 'act'
    ORDER BY asked_at DESC LIMIT 1";

const ASKED_IN: &str =
    "SELECT DISTINCT conversation_id, question ->> 'kind', question ->> 'version'
    FROM talk.tool_calls WHERE turn_id = $1 AND question IS NOT NULL AND answered_at IS NULL";

const WITHDRAWN: &str = "SELECT calls.question ->> 'what'
    FROM talk.turns AS mine
        JOIN talk.turns AS stopped ON stopped.conversation_id = mine.conversation_id
            AND stopped.seq < mine.seq AND stopped.state = 'interrupted'
        JOIN talk.tool_calls AS calls ON calls.turn_id = stopped.turn_id
    WHERE mine.turn_id = $1 AND calls.question IS NOT NULL AND calls.answered_at IS NULL
        AND NOT EXISTS (SELECT FROM talk.turns AS later
            WHERE later.conversation_id = mine.conversation_id AND later.seq > stopped.seq
                AND later.seq < mine.seq AND later.state <> 'interrupted')
    ORDER BY stopped.seq, calls.asked_at, calls.call_id";

const KEEPING_OPEN: &str = "SELECT WHERE talk.calls_open($1) OR EXISTS (SELECT FROM talk.tool_calls
    WHERE turn_id = $1 AND state = 'staged' AND tool_name = ANY($2))";

/// Takes the forget lock when `turn` still holds a call that keeps something without a result: the store takes it when
/// that result is stored or the turn ends, when this transaction may already hold rows or the events lock that a running
/// forget waits for.
pub(crate) async fn lock_forgets(tx: &Transaction<'_>, turn: Uuid) -> Result<(), StoreError> {
    if tx
        .query_opt(KEEPING_OPEN, &[&turn, &&KEEPING_TOOLS[..]])
        .await?
        .is_some()
    {
        tx.execute(crate::memory::forget::LOCK, &[]).await?;
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "maps the staged talk.tool_calls row columns directly"
)]
pub(crate) async fn stage(
    tx: &Transaction<'_>,
    conversation: Uuid,
    call_id: &str,
    agent: &str,
    turn: Uuid,
    tool_name: &str,
    writes: bool,
    dispatch: &str,
    request_ref: &str,
    act_id: Option<Uuid>,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_opt(
            STAGE,
            &[
                &conversation,
                &call_id,
                &agent,
                &turn,
                &tool_name,
                &writes,
                &dispatch,
                &request_ref,
                &act_id,
            ],
        )
        .await?
        .map(|r| r.get(0)))
}

#[expect(
    clippy::too_many_arguments,
    reason = "maps the approved staged talk.tool_calls row columns directly"
)]
pub(crate) async fn stage_approved(
    tx: &Transaction<'_>,
    conversation: Uuid,
    call_id: &str,
    agent: &str,
    turn: Uuid,
    tool_name: &str,
    version: &str,
    writes: bool,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_opt(
            STAGE_APPROVED,
            &[
                &conversation,
                &call_id,
                &agent,
                &turn,
                &tool_name,
                &version,
                &writes,
            ],
        )
        .await?
        .map(|r| r.get(0)))
}

#[expect(
    clippy::too_many_arguments,
    reason = "maps the talk.tool_calls question columns directly"
)]
pub(crate) async fn record_question(
    tx: &Transaction<'_>,
    conversation: Uuid,
    call_id: &str,
    agent: &str,
    turn: Uuid,
    tool_name: &str,
    writes: bool,
    question: &Value,
) -> Result<(), StoreError> {
    tx.execute(
        QUESTION,
        &[
            &conversation,
            &call_id,
            &agent,
            &turn,
            &tool_name,
            &writes,
            &Json(question),
        ],
    )
    .await?;
    Ok(())
}

/// `$3` is NULL for a secret answer, which is never stored, and empty for a reply without words, which later words replace.
const ANSWERED: &str = "UPDATE talk.tool_calls SET answer = $3, answered_at = $5
    WHERE conversation_id = $1 AND question ->> 'version' = $2 AND asked_at >= $4
        AND (answered_at IS NULL OR answer = '')";

pub(crate) async fn answered(
    tx: &Transaction<'_>,
    conversation: Uuid,
    content_version: &str,
    answer: Option<&str>,
    made: SystemTime,
    ended: SystemTime,
) -> Result<(), StoreError> {
    tx.execute(
        ANSWERED,
        &[&conversation, &content_version, &answer, &made, &ended],
    )
    .await?;
    Ok(())
}

pub(crate) async fn mark_done(
    tx: &Transaction<'_>,
    conversation: Uuid,
    call_id: &str,
    turn: Uuid,
) -> Result<u64, StoreError> {
    Ok(tx.execute(DONE, &[&conversation, &call_id, &turn]).await?)
}

/// Removes the row of a call that was never let run, so its id is free again. False when it is no longer staged.
pub(crate) async fn unstage(
    tx: &Transaction<'_>,
    conversation: Uuid,
    call_id: &str,
    turn: Uuid,
) -> Result<bool, StoreError> {
    Ok(tx
        .execute(UNSTAGE, &[&conversation, &call_id, &turn])
        .await?
        > 0)
}

pub(crate) async fn record_dispatch(
    tx: &Transaction<'_>,
    conversation: Uuid,
    call_id: &str,
    turn: Uuid,
    dispatch: &str,
) -> Result<(), StoreError> {
    tx.execute(DISPATCH, &[&conversation, &call_id, &turn, &dispatch])
        .await?;
    Ok(())
}

pub async fn agent_of(
    tx: &Transaction<'_>,
    conversation: Uuid,
    call_id: &str,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_opt(AGENT_OF, &[&conversation, &call_id])
        .await?
        .map(|r| r.get(0)))
}

/// The conversation and the act of a clarification that names one. Reads as the agent that asked.
pub(crate) async fn named_act(
    tx: &Transaction<'_>,
    key: Option<&Key>,
) -> Result<Option<(Uuid, Act)>, StoreError> {
    let Some(Key::Question {
        kind: Kind::Clarify,
        conversation,
        content_version,
        secret: None,
    }) = key
    else {
        return Ok(None);
    };
    let row = tx.query_opt(ACT, &[conversation, content_version]).await?;
    let act = row.and_then(|r| serde_json::from_value(r.get(0)).ok());
    Ok(act.map(|act| (*conversation, act)))
}

/// Closes open to-dos from an interrupted turn so later answers cannot fire or grant.
pub(crate) async fn withdraw(tx: &Transaction<'_>, turn: Uuid) -> Result<(), StoreError> {
    for asked in tx.query(ASKED_IN, &[&turn]).await? {
        let (conv, kind, version): (Uuid, &str, &str) = (asked.get(0), asked.get(1), asked.get(2));
        let once_key = format!("question:{conv}:{kind}:{version}");
        for todo in goals::todos_raised(tx, &once_key).await? {
            goals::todo_close(tx, todo, None, goals::EndedBy::Core, None).await?;
        }
    }
    Ok(())
}

pub(crate) async fn withdrawn(
    tx: &Transaction<'_>,
    turn: Uuid,
) -> Result<Option<String>, StoreError> {
    let asked = tx.query(WITHDRAWN, &[&turn]).await?;
    if asked.is_empty() {
        return Ok(None);
    }
    let mut note = "The person stopped the turn while these questions were open, so they are withdrawn, no answer \
                    to them will come, and their calls did not run. Do not ask them again unless the person brings \
                    them up:"
        .to_owned();
    for row in &asked {
        note.push_str("\n- ");
        note.push_str(row.get(0));
    }
    Ok(Some(note))
}
