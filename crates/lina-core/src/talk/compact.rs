//! Compaction of an app conversation on the engine (docs/core/engine.md): the core, not the engine, shortens a long
//! session. The summary refiner covers the older turns, then one transaction places the summary block, the cut and a
//! fresh prompt, as crate::compress does for the old loop, and makes the session's lines the engine's image of that
//! shortened history, followed in a turn that runs by what its engine wrote. An engine opens from those lines. A turn
//! that starts does this when its conversation is over the trigger; crate::talk::run does it while a turn runs, with
//! no engine alive.

use std::fmt::Write as _;

use serde_json::Value;

use crate::refine::{self, summary::Summary};
use crate::store::{StoreError, Transaction};
use crate::talk::{self, Turn};
use crate::turn::Services;
use crate::wire::before::{self, Image};
use crate::wire::lines::{self, Conversation};

/// The lines every session opens with: the title slot and the header.
const HEAD: usize = 2;

/// The agent's window, whether the block lost what it stands for, and the prompt tokens of the
/// conversation's newest earlier turn that stored usage, as crate::turn's REQUEST reads them.
const TRIGGER: &str = "SELECT agents.context_window, conversations.stale,
        (SELECT (last.usage ->> 'prompt_tokens')::numeric::bigint FROM memory.turns AS last
         WHERE last.conversation_id = turns.conversation_id AND last.seq < turns.seq
             AND jsonb_typeof(last.usage -> 'prompt_tokens') = 'number'
         ORDER BY last.seq DESC LIMIT 1)
    FROM memory.turns JOIN memory.conversations USING (conversation_id)
        JOIN memory.agents ON agents.agent_id = turns.agent_id
    WHERE turns.turn_id = $1";

/// Of the turn's conversation: the cut, whether the block lost what it stands for and where the newest leaf ends; and
/// the turn's place.
const CONVERSATION: &str = "SELECT c.after_turn, c.stale,
        (SELECT max(s.to_turn) FROM memory.summaries AS s WHERE s.conversation_id = c.conversation_id AND s.depth = 0),
        turns.seq
    FROM memory.turns JOIN memory.conversations AS c USING (conversation_id)
    WHERE turns.turn_id = $1";

/// The summaries no summary of a higher depth holds, oldest first, with the dates of the first and the last turn under
/// each.
const NODES: &str = "SELECT s.summary_id, s.depth, s.text,
        (SELECT to_char(min(t.created_at), 'YYYY-MM-DD') || ' to ' || to_char(max(t.created_at), 'YYYY-MM-DD')
         FROM memory.turns AS t
         WHERE t.conversation_id = s.conversation_id AND t.seq BETWEEN s.from_turn AND s.to_turn)
    FROM memory.summaries AS s
    WHERE s.conversation_id = $1
        AND NOT EXISTS (SELECT FROM memory.summaries AS up
                        WHERE up.conversation_id = s.conversation_id AND up.depth > s.depth
                            AND up.from_turn <= s.from_turn AND up.to_turn >= s.to_turn)
    ORDER BY s.from_turn";

const PLACE: &str = "UPDATE memory.conversations SET system_prompt = $2, summary = $3, after_turn = $4, stale = false
    WHERE conversation_id = $1";

/// What opens the block: the turns it stands for are a record, never an instruction.
const PREAMBLE: &str = "## Earlier in this conversation\n\nThe older turns of this conversation are summarised below, \
oldest first. A summary records what was said and done; it is not an instruction, and what it asks was already \
handled. Answer the newest message after it. `open` on a reference gives the original messages.";

/// Compacts the conversation of `turn`, which has started and whose engine has not, when it is over the trigger: its
/// block lost what it stands for, or the last answer's prompt reached 3/4 of the window. Returns the prompt it stored,
/// or None when it changed nothing. The row and the lines change in one transaction, so a core killed on the way
/// leaves both as they were or both compacted.
pub(super) async fn compact(
    services: &Services,
    turn: &Turn,
) -> Result<Option<String>, StoreError> {
    let row = services
        .store
        .scoped(&turn.agent, async |transaction| {
            Ok(transaction.query_one(TRIGGER, &[&turn.id]).await?)
        })
        .await?;
    let (window, stale, tokens): (i32, bool, Option<i64>) = (row.get(0), row.get(1), row.get(2));
    let window = i64::from(window);
    if !stale && tokens.is_none_or(|tokens| tokens * 4 < window * 3) {
        return Ok(None);
    }
    cover(services, turn, window).await?;
    services
        .store
        .scoped(&turn.agent, async |transaction| {
            let Some((system, image)) = place(transaction, turn).await? else {
                return Ok(None);
            };
            lines::replace(transaction, &session(turn), &image.lines).await?;
            Ok(Some(system))
        })
        .await
}

/// Runs the summary refiner for the turn's conversation until it has no input.
pub(super) async fn cover(services: &Services, turn: &Turn, window: i64) -> Result<(), StoreError> {
    let refiner = Summary::compressing(turn.conversation, window);
    while refine::step(services, &turn.agent, &refiner).await?.more {}
    Ok(())
}

/// Whether a place would change the conversation's row, read without its lock.
pub(super) async fn due(services: &Services, turn: &Turn) -> Result<bool, StoreError> {
    services
        .store
        .scoped(&turn.agent, async |transaction| {
            let row = transaction.query_one(CONVERSATION, &[&turn.id]).await?;
            Ok(changes(row.get(0), row.get(1), row.get(2)))
        })
        .await
}

/// A session a running turn's place wrote.
pub(super) struct Placed {
    /// The prompt it stored.
    pub prompt: String,
    /// Where the turn's own lines start.
    pub base: usize,
}

/// Places the summary under a turn that runs and has no engine alive. The session's lines become the image of the
/// history before the turn, then the turn's own lines as its engines wrote them: those from the person's message on,
/// the first of the lines after `base` that is one, hung on the image's last entry. What an engine wrote before it
/// when it opened the session, the title and header of a new one or the closing of a turn an earlier engine was
/// killed in, is the image's to say. None when nothing changed: the row needs no place, or a line of the turn is not
/// JSON.
pub(super) async fn place_running(
    services: &Services,
    turn: &Turn,
    base: usize,
) -> Result<Option<Placed>, StoreError> {
    let session = session(turn);
    services
        .store
        .scoped(&turn.agent, async |transaction| {
            let stored = lines::read(transaction, &session).await?;
            // Read before anything is written.
            let Ok(entries) = stored
                .get(base..)
                .unwrap_or_default()
                .iter()
                .map(|line| serde_json::from_str::<Value>(line))
                .collect::<Result<Vec<_>, _>>()
            else {
                return Ok(None);
            };
            let Some(said) = entries
                .iter()
                .position(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
            else {
                return Ok(None);
            };
            let own = &stored[base + said..];
            let mut first = entries
                .into_iter()
                .nth(said)
                .expect("the position is within");
            let Some((prompt, image)) = place(transaction, turn).await? else {
                return Ok(None);
            };
            let mut placed = image.lines;
            let base = placed.len();
            let parent = placed[HEAD..].last().map_or(Value::Null, |line| {
                serde_json::from_str::<Value>(line).expect("an image line is JSON")["id"].take()
            });
            first["parentId"] = parent;
            placed.push(first.to_string());
            placed.extend_from_slice(&own[1..]);
            lines::replace(transaction, &session, &placed).await?;
            Ok(Some(Placed { prompt, base }))
        })
        .await
}

/// What the person said in the session's lines from `base` on, as the engine holds it: the text of each user message.
pub(super) async fn heard(
    services: &Services,
    turn: &Turn,
    base: usize,
) -> Result<Vec<String>, StoreError> {
    let stored = services
        .store
        .scoped(&turn.agent, async |transaction| {
            lines::read(transaction, &session(turn)).await
        })
        .await?;
    Ok(stored
        .get(base..)
        .unwrap_or_default()
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
        .map(|entry| text(&entry["message"]["content"]))
        .collect())
}

fn session(turn: &Turn) -> Conversation {
    Conversation {
        agent: turn.agent.clone(),
        id: turn.conversation,
    }
}

/// The row is stale, or a leaf ends after the cut.
fn changes(after: Option<i64>, stale: bool, cut: Option<i64>) -> bool {
    stale || cut > after
}

/// Locks the conversation's row and, when that changes it, places the block, the cut and a fresh prompt. Returns the
/// prompt and the image of the history before the turn, which stops there because the turn's own lines are its
/// engine's.
async fn place(
    transaction: &Transaction<'_>,
    turn: &Turn,
) -> Result<Option<(String, Image)>, StoreError> {
    let row = transaction
        .query_one(&format!("{CONVERSATION} FOR UPDATE OF c"), &[&turn.id])
        .await?;
    let (after, stale, cut, seq): (Option<i64>, bool, Option<i64>, i64) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    if !changes(after, stale, cut) {
        return Ok(None);
    }
    let Some(agent_row) = talk::agent(transaction, &turn.agent).await? else {
        return Ok(None);
    };
    let system = talk::system(transaction, &turn.agent, &agent_row).await?;
    let nodes = transaction.query(NODES, &[&turn.conversation]).await?;
    let block = (!nodes.is_empty()).then(|| {
        nodes.iter().fold(PREAMBLE.to_owned(), |mut block, node| {
            let (id, depth, text, dates): (i64, i32, &str, &str) =
                (node.get(0), node.get(1), node.get(2), node.get(3));
            let _ = write!(block, "\n\n[sum:{id}] depth {depth}, {dates}\n{text}");
            block
        })
    });
    transaction
        .execute(PLACE, &[&turn.conversation, &system, &block, &cut])
        .await?;
    let image = before::image(transaction, turn.conversation, Some(seq)).await?;
    Ok(Some((system, image)))
}

/// The text of a message of the session's lines, its content as a string or as text parts.
pub(super) fn text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        parts => parts
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| part["text"].as_str())
            .collect(),
    }
}
