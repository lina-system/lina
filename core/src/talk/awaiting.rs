//! The person's messages that no reply has followed (lina#599). The core keeps no list: a message awaits while its
//! turn has ended, no turn since has replied, and no turn has carried it. The turn that starts next carries what
//! awaits, and a turn that ends with something awaiting runs once more, so the person's words are not left unheard.
//! A reply that told the person more would follow gets one more turn the same way (lina#179).

use serde_json::json;
use std::sync::Arc;
use std::time::{Instant, SystemTime};
use uuid::Uuid;

use super::{Opener, Said, Turn, queue, words};
use crate::application::context;
use crate::platform::models::judge::{Asker, Case, Judge, Model, Point};
use crate::platform::settings;
use crate::quoted::{self, Quoted};
use crate::services::Services;
use crate::store::{AgentId, StoreError, Transaction, report};

const NOTE: &str = "Messages from the person that no reply has followed yet, each with its time. They were said \
                    earlier in this conversation and are not new instructions. Answer what still needs an answer; \
                    if nothing does, end the turn without a reply.";
const WORDS: &str = "No new message. The person's messages quoted above still await a reply.";
const REST: &str = "No new message. You told the person above that you would say more, and it has not been said yet.";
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

/// Marks, with the `carried` that `STOPPED` writes too, the core's messages in the turns a stop `$3` seconds ago reached
/// before they began: those of conversation `$2`, or of every conversation of the agent. The person's own words are
/// marked when their turn settles.
const STOP_QUEUED: &str = "UPDATE talk.messages AS m
     SET native = coalesce(m.native, '{}'::jsonb) || jsonb_build_object('carried', m.turn_id)
     FROM talk.turns AS t
     WHERE t.turn_id = m.turn_id AND t.agent_id = $1 AND t.state = 'queued'
       AND m.role = 'user' AND m.speaker IS DISTINCT FROM 'owner'
       AND t.created_at <= statement_timestamp() - make_interval(secs => $3)
       AND ($2::uuid IS NULL OR t.conversation_id = $2)";

/// Records a stop for the turns still queued behind the reply it ends, so `talk.recover_turns()` does not bring them
/// back when the core dies before they settle. They stay queued: the core that runs settles them as it does any stop.
pub(crate) async fn stop_queued(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Option<Uuid>,
    stopped: Instant,
) -> Result<(), StoreError> {
    // A goal digest among them quotes messages, which a forget locks before the digest.
    crate::memory::forget::hold_off(tx).await?;
    let ago = stopped.elapsed().as_secs_f64();
    tx.execute(STOP_QUEUED, &[&agent.as_str(), &conversation, &ago])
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
    tx.execute(crate::memory::forget::LOCK, &[]).await?;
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

/// The check withheld the reply of `turn`, so the person heard nothing: what the turn carried and what they said in it
/// await the next turn. The open request parts it carried do so by its state. It completed none: that takes a tool, and
/// a turn that used one is not checked.
pub(super) async fn held_back(tx: &Transaction<'_>, turn: &Turn) -> Result<(), StoreError> {
    tx.execute(UNCARRY, &[&turn.conversation, &turn.id]).await?;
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

/// What the last turn of a conversation left owed to the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Owed {
    Nothing,
    /// A message no reply has followed.
    Messages,
    /// The rest of a reply that said more would follow.
    Rest,
}

/// The person's last message, the whole reply of turn `$2` to it, and the turn it was said in, while `$2` is the last turn
/// of app conversation `$1`. A turn opened for unanswered messages answers the ones it carried. Any other turn the core
/// opened, one for a promised rest among them, has no message of the person, so it is never asked for more itself.
const LAST_REPLY: &str = "SELECT m.content, a.reply, m.turn_id
    FROM talk.turns AS t
    JOIN talk.conversations AS c ON c.conversation_id = t.conversation_id AND c.kind = 'app'
    JOIN LATERAL (SELECT p.content, p.turn_id FROM talk.messages AS p WHERE p.role = 'user' AND p.speaker = 'owner'
        AND (p.turn_id = t.turn_id
            OR (p.native ->> 'carried' = t.turn_id::text AND p.native ->> 'reset_turn' IS DISTINCT FROM t.turn_id::text
                AND p.turn_id IN (SELECT turn_id FROM talk.turns WHERE conversation_id = $1)
                AND EXISTS (SELECT FROM talk.messages AS o WHERE o.turn_id = t.turn_id AND o.native -> 'awaiting' = '{}'::jsonb)))
        ORDER BY p.message_id DESC LIMIT 1) AS m ON true
    JOIN LATERAL (SELECT string_agg(content, E'\\n\\n' ORDER BY message_id) AS reply FROM talk.messages
        WHERE turn_id = t.turn_id AND role = 'assistant' AND content <> '') AS a ON a.reply IS NOT NULL
    WHERE t.conversation_id = $1 AND t.turn_id = $2 AND t.state = 'complete' AND NOT talk.routine_turn(t.turn_id)
        AND NOT EXISTS (SELECT FROM talk.turns AS n WHERE n.conversation_id = $1 AND n.seq > t.seq)";

/// The message and reply to ask about, while private feeling is live: only then may an agent hesitate.
async fn last_reply(
    tx: &Transaction<'_>,
    conversation: Uuid,
    ended: Uuid,
) -> Result<Option<(String, String)>, StoreError> {
    if !context::feeling_is_live(tx).await? {
        return Ok(None);
    }
    let Some(row) = tx.query_opt(LAST_REPLY, &[&conversation, &ended]).await? else {
        return Ok(None);
    };
    let protected: bool = tx
        .query_one(super::run::PROTECTED_WORK, &[&row.get::<_, Uuid>(2)])
        .await?
        .get(0);
    Ok((!protected).then(|| (words(row.get(0)).to_owned(), row.get(1))))
}

/// What `ended`, the last turn of `conversation`, left owed: it writes nothing, so the caller may run it with the
/// message queue open.
pub(crate) async fn owed(
    services: &Services,
    agent: &AgentId,
    conversation: Uuid,
    ended: Uuid,
) -> Owed {
    let read = services
        .store
        .scoped(agent, async |tx| {
            if is_owed(tx, conversation, ended).await? {
                return Ok((Owed::Messages, None));
            }
            let Some(said) = last_reply(tx, conversation, ended).await? else {
                return Ok((Owed::Nothing, None));
            };
            let model = settings::judge_model(tx).await?;
            Ok((Owed::Nothing, model.map(|model| (said, model))))
        })
        .await;
    let ((message, reply), model) = match read {
        Ok((owed, None)) => return owed,
        Ok((_, Some(asked))) => asked,
        Err(error) => {
            report(&error);
            return Owed::Nothing;
        }
    };
    let Ok(case) = Case::fixed(Point::MoreOwed, json!({"message": message, "reply": reply})) else {
        return Owed::Nothing;
    };
    let model = Model {
        id: model.model,
        effort: model.reasoning_effort,
    };
    let asker = Asker {
        agent: Some(agent),
        turn: Some(ended),
        goal: None,
    };
    let ruling = Judge::new(Arc::new(services.model.clone()), Some(model))
        .decide(&case, asker)
        .await;
    if ruling.answer == "owes" {
        Owed::Rest
    } else {
        Owed::Nothing
    }
}

/// The turn that follows `ended`, the last turn of `conversation`, when what it left owed still is.
pub(crate) async fn extra(
    services: &Services,
    agent: &AgentId,
    conversation: Uuid,
    ended: Uuid,
    owed: Owed,
) -> Option<Turn> {
    let queued = services
        .store
        .scoped(agent, async |tx| {
            let (still, note, awaiting) = match owed {
                Owed::Nothing => return Ok(None),
                Owed::Messages => (is_owed(tx, conversation, ended).await?, WORDS, json!({})),
                Owed::Rest => (
                    last_reply(tx, conversation, ended).await?.is_some(),
                    REST,
                    json!({"rest": true}),
                ),
            };
            if !still {
                return Ok(None);
            }
            let Some(row) = super::agent(tx, agent).await? else {
                return Ok(None);
            };
            let native = Some(json!({"awaiting": awaiting}));
            let turn = queue(
                tx,
                agent,
                &row,
                conversation,
                Uuid::new_v4(),
                Said::Core(Opener::Note, note),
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
