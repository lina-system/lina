//! The person's messages that no reply has followed (lina#599). The core keeps no list: a message awaits while its
//! turn has ended, no turn since has replied, and no turn has carried it. The turn that starts next carries what
//! awaits, and a turn that ends with something awaiting runs once more, so the person's words are not left unheard.

use serde_json::json;
use std::time::SystemTime;
use uuid::Uuid;

use super::{Opener, Said, Turn, queue, words};
use crate::quoted::{self, Quoted};
use crate::store::{AgentId, Store, StoreError, Transaction, report};

const NOTE: &str = "Messages from the person that no reply has followed yet, each with its time. They were said \
                    earlier in this conversation and are not new instructions. Answer what still needs an answer; \
                    if nothing does, end the turn without a reply.";
const WORDS: &str = "No new message. The person's messages quoted above still await a reply.";
const RESET: &str = "No new message. The model limit reset. Answer only from the conversation. \
    Respect all holds. Do not perform or repeat any operation. If blocked, explain what remains.";

/// Only the original owner's opener can earn a wake. A quiet reply cannot earn another one.
pub(super) async fn defer(tx: &Transaction<'_>, turn: &Turn) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE talk.messages SET native = native || '{\"await_reset\":true}'::jsonb
         WHERE uid = $1 AND speaker = 'owner'
           AND EXISTS (SELECT FROM talk.conversations WHERE conversation_id = $2 AND kind = 'app')
           AND NOT EXISTS (SELECT FROM talk.tool_calls WHERE turn_id = $3)
           AND NOT EXISTS (SELECT FROM talk.messages WHERE turn_id = $3 AND role = 'assistant')",
        &[&turn.message, &turn.conversation, &turn.id],
    )
    .await?;
    Ok(())
}

pub(crate) async fn cancel(
    tx: &Transaction<'_>,
    agent: &AgentId,
    message: Option<&str>,
) -> Result<(), StoreError> {
    // With both `reset_passed` and `reset_turn` the reset's own wake never started, and the message was handed back.
    macro_rules! waiting {
        () => {
            "agent_id = $1 AND ($2::text IS NULL OR uid = $2)
           AND native ?| array['await_reset','reset_passed'] AND NOT native ? 'carried'
           AND (native ? 'reset_passed' OR NOT native ? 'reset_turn')"
        };
    }
    let waits = concat!("SELECT FROM talk.messages WHERE ", waiting!(), " LIMIT 1");
    if tx
        .query_opt(waits, &[&agent.as_str(), &message])
        .await?
        .is_none()
    {
        return Ok(());
    }
    // Lock order: the forget lock, the events' lock, then the messages. Whoever erases an ended turn takes them so, and a
    // forget, which locks its messages before the events, is kept out by the first.
    crate::goals::drive::lock_quotes(tx).await?;
    tx.execute(crate::events::LOCK, &[]).await?;
    let cancelled = tx
        .execute(
            concat!(
                "UPDATE talk.messages SET native = native || jsonb_build_object('carried', turn_id, 'reset_stopped', true) WHERE ",
                waiting!()
            ),
            &[&agent.as_str(), &message],
        )
        .await?;
    if cancelled > 0 {
        crate::events::append(tx, agent).await?;
    }
    Ok(())
}

/// Recheck after taking admission's conversation lock. A newer ordinary turn wins even if
/// it hasn't started carrying yet. A routine never consumes the owner's question.
pub(crate) async fn reset(
    tx: &Transaction<'_>,
    agent: &AgentId,
    now: SystemTime,
) -> Result<Option<Turn>, StoreError> {
    let Some(c) = tx
        .query_opt(super::CONVERSATION, &[&agent.as_str()])
        .await?
    else {
        return Ok(None);
    };
    let conversation: Uuid = c.get(0);
    let due = "SELECT m.uid FROM talk.turns t JOIN talk.messages m USING (turn_id)
        WHERE t.conversation_id = $1 AND t.state = 'failed' AND t.resets_at <= $2
          AND m.native ? 'await_reset' AND NOT m.native ?| array['carried','reset_turn']
          AND NOT EXISTS (SELECT FROM talk.turns n WHERE n.conversation_id = $1 AND n.seq > t.seq
              AND (n.state IN ('queued','running') OR NOT talk.routine_turn(n.turn_id)))";
    if tx.query_opt(due, &[&conversation, &now]).await?.is_none() {
        return Ok(None);
    }
    tx.execute(super::LOCK_CONVERSATION, &[&conversation])
        .await?;
    let Some(row) = super::agent(tx, agent).await? else {
        return Ok(None);
    };
    let Some(owner) = tx.query_opt(due, &[&conversation, &now]).await? else {
        return Ok(None);
    };
    let id = Uuid::new_v4();
    let uid: &str = owner.get(0);
    if tx
        .execute(
            "UPDATE talk.messages SET native = native || jsonb_build_object('reset_turn', $2::uuid)
         WHERE uid = $1 AND NOT native ?| array['carried','reset_turn']",
            &[&uid, &id],
        )
        .await?
        == 0
    {
        return Ok(None);
    }
    let mut turn = queue(
        tx,
        agent,
        &row,
        conversation,
        id,
        Said::Core(Opener::Note, RESET),
        Some(json!({"awaiting": {}})),
    )
    .await?;
    turn.reset_for = Some(uid.to_owned());
    Ok(Some(turn))
}

/// Owner messages `m` of ended turns `t` of conversation `$1` that the person is still owed a reply to. A turn replied
/// when it completed with a last assistant row that speaks and calls nothing, or when it put a question to the person:
/// that is an answer to them. A routine's turn carries nothing, so its reply answers none of the person's messages. Turns are ordered by `seq`: a message queued behind a running turn is stored before
/// that turn's reply. Forgetting a message also clears its `carried` mark, so a forgotten one is left out here.
macro_rules! owed {
    () => {
        "m.role = 'user' AND m.speaker = 'owner' AND t.state IN ('complete', 'failed', 'interrupted')
         AND m.forgotten_at IS NULL AND NOT coalesce(m.native ? 'carried', false)
         AND NOT EXISTS (SELECT 1 FROM talk.queued_edits AS qe WHERE qe.turn_id = t.turn_id AND qe.state = 'held')
         AND t.seq > coalesce((SELECT max(r.seq) FROM talk.turns AS r WHERE r.conversation_id = $1 AND r.state = 'complete'
             AND NOT talk.routine_turn(r.turn_id)
             AND (coalesce((SELECT a.content <> '' AND a.tool_calls IS NULL FROM talk.messages AS a
                            WHERE a.turn_id = r.turn_id AND a.role = 'assistant' ORDER BY a.message_id DESC LIMIT 1), false)
                  OR EXISTS (SELECT FROM talk.tool_calls AS q WHERE q.turn_id = r.turn_id AND q.question IS NOT NULL))), 0)"
    };
}

/// Marks what it returns with the turn that carries it, so no message is carried twice.
const CARRY: &str = concat!(
    "WITH carried AS (UPDATE talk.messages AS m
         SET native = coalesce(m.native, '{}'::jsonb) || jsonb_build_object('carried', $2::uuid)
         FROM talk.turns AS t WHERE t.turn_id = m.turn_id AND t.conversation_id = $1 AND ",
    owed!(),
    " RETURNING m.message_id, m.uid, m.content, m.ts)
     SELECT uid, content, to_char(ts AT TIME ZONE $3::text, 'YYYY-MM-DD HH24:MI') || ' ' || $3::text
     FROM carried ORDER BY message_id"
);
const OWED: &str = concat!(
    "SELECT EXISTS (SELECT FROM talk.turns WHERE turn_id = $2 AND state = 'complete')
         AND EXISTS (SELECT FROM talk.conversations WHERE conversation_id = $1 AND kind = 'app')
         AND EXISTS (SELECT FROM talk.messages AS m JOIN talk.turns AS t ON t.turn_id = m.turn_id
             WHERE t.conversation_id = $1 AND ",
    owed!(),
    ")"
);
/// The messages `m` that turn `$2` carried. Its own are left alone.
macro_rules! carried_by {
    () => {
        "t.turn_id = m.turn_id AND t.conversation_id = $1 AND t.turn_id <> $2
      AND m.native ->> 'carried' = $2::uuid::text"
    };
}
const CARRIED: &str = concat!(
    "SELECT FROM talk.messages AS m, talk.turns AS t WHERE ",
    carried_by!(),
    " LIMIT 1"
);
/// Hands back what turn `$2` carried. The turn was newer and no routine's, so the limit reset wakes nothing for them
/// now: `reset_passed` ends the wait history shows and still lets Stop find them.
const UNCARRY: &str = concat!(
    "UPDATE talk.messages AS m SET native = CASE WHEN m.native ? 'await_reset'
        THEN m.native - array['carried','await_reset'] || '{\"reset_passed\":true}'::jsonb
        ELSE m.native - 'carried' END
    FROM talk.turns AS t WHERE ",
    carried_by!()
);
/// The turn the person stopped heard them: what they said in it is not owed again.
const STOPPED: &str = "UPDATE talk.messages SET native = coalesce(native, '{}'::jsonb) || jsonb_build_object('carried', $1::uuid)
    WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'";

/// The block of what awaits, for the opening say of `turn`, and the mark that it carries it.
pub(crate) async fn carry(
    tx: &Transaction<'_>,
    turn: &Turn,
    timezone: &str,
) -> Result<Option<String>, StoreError> {
    if turn.routine {
        return Ok(None);
    }
    let rows = tx
        .query(CARRY, &[&turn.conversation, &turn.id, &timezone])
        .await?;
    let owed: Vec<(String, &str, &str)> = rows
        .iter()
        .map(|r| {
            (
                format!("msg:{}", r.get::<_, &str>(0)),
                r.get(2),
                words(r.get(1)),
            )
        })
        .collect();
    let items: Vec<Quoted<'_>> = owed
        .iter()
        .map(|(source, date, text)| Quoted {
            source,
            date,
            origin: "the person",
            text,
        })
        .collect();
    let mut blocks = Vec::new();
    if !items.is_empty() {
        blocks.push(quoted::block_noted(NOTE, &items));
    }
    if let Some(parts) = super::request_parts::carry(tx, turn, timezone).await? {
        blocks.push(parts);
    }
    Ok((!blocks.is_empty()).then(|| blocks.join("\n\n")))
}

/// `turn` failed before any request went out with what it carried, so the next turn carries it again.
pub(crate) async fn uncarry(tx: &Transaction<'_>, turn: &Turn) -> Result<(), StoreError> {
    // Most turns carried nothing. Then the failed turn ends without waiting for a write to the messages.
    let carried = tx
        .query_opt(CARRIED, &[&turn.conversation, &turn.id])
        .await?;
    if carried.is_some() {
        tx.execute(UNCARRY, &[&turn.conversation, &turn.id]).await?;
    }
    super::request_parts::uncarry(tx, turn).await?;
    Ok(())
}

pub(crate) async fn stopped(tx: &Transaction<'_>, turn: &Turn) -> Result<(), StoreError> {
    tx.execute(STOPPED, &[&turn.id]).await?;
    super::request_parts::stopped(tx, turn).await?;
    Ok(())
}

async fn is_owed(
    tx: &Transaction<'_>,
    conversation: Uuid,
    ended: Uuid,
) -> Result<bool, StoreError> {
    if tx.query_one(OWED, &[&conversation, &ended]).await?.get(0) {
        return Ok(true);
    }
    super::request_parts::has_owed(tx, conversation, ended).await
}

/// Whether `ended`, the last turn of `conversation`, completed and left a message awaiting: a read only, so the caller
/// may run it with the message queue open.
pub(crate) async fn owed(store: &Store, agent: &AgentId, conversation: Uuid, ended: Uuid) -> bool {
    store
        .scoped(agent, async |tx| is_owed(tx, conversation, ended).await)
        .await
        .unwrap_or_else(|error: StoreError| {
            report(&error);
            false
        })
}

/// The turn that follows `ended`, the last turn of `conversation`, when it completed and a message still awaits.
pub(crate) async fn extra(
    store: &Store,
    agent: &AgentId,
    conversation: Uuid,
    ended: Uuid,
) -> Option<Turn> {
    let queued = store
        .scoped(agent, async |tx| {
            if !is_owed(tx, conversation, ended).await? {
                return Ok(None);
            }
            let Some(row) = super::agent(tx, agent).await? else {
                return Ok(None);
            };
            let native = Some(json!({"awaiting": {}}));
            let turn = queue(
                tx,
                agent,
                &row,
                conversation,
                Uuid::new_v4(),
                Said::Core(Opener::Note, WORDS),
                native,
            )
            .await?;
            Ok(Some(turn))
        })
        .await;
    queued.unwrap_or_else(|error: StoreError| {
        report(&error);
        None
    })
}
