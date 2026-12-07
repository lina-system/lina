//! Compaction of an app conversation on the engine (docs/core/engine.md): the core, not the engine, shortens a long
//! session. When a turn starts on a conversation over the trigger, the summary refiner covers its older turns, then one
//! transaction places the summary block, the cut and a fresh prompt, as crate::compress does for the old loop, and makes
//! the session's lines the engine's image of that shortened history. The engine opens from those lines.

use std::fmt::Write as _;

use crate::refine::{self, summary::Summary};
use crate::store::StoreError;
use crate::talk::{self, Turn};
use crate::turn::Services;
use crate::wire::before;
use crate::wire::lines::{self, Conversation};

/// The turn's place, the agent's window, whether the block lost what it stands for, and the prompt tokens of the
/// conversation's newest earlier turn that stored usage, as crate::turn's REQUEST reads them.
const TRIGGER: &str = "SELECT turns.seq, agents.context_window, conversations.stale,
        (SELECT (last.usage ->> 'prompt_tokens')::numeric::bigint FROM memory.turns AS last
         WHERE last.conversation_id = turns.conversation_id AND last.seq < turns.seq
             AND jsonb_typeof(last.usage -> 'prompt_tokens') = 'number'
         ORDER BY last.seq DESC LIMIT 1)
    FROM memory.turns JOIN memory.conversations USING (conversation_id)
        JOIN memory.agents ON agents.agent_id = turns.agent_id
    WHERE turns.turn_id = $1";

/// The conversation's row, locked, and where the newest leaf ends.
const CONVERSATION: &str = "SELECT c.after_turn, c.stale,
        (SELECT max(s.to_turn) FROM memory.summaries AS s WHERE s.conversation_id = c.conversation_id AND s.depth = 0)
    FROM memory.conversations AS c WHERE c.conversation_id = $1 FOR UPDATE";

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
    let (seq, window, stale, tokens): (i64, i32, bool, Option<i64>) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    let window = i64::from(window);
    if !stale && tokens.is_none_or(|tokens| tokens * 4 < window * 3) {
        return Ok(None);
    }
    let refiner = Summary::compressing(turn.conversation, window);
    while refine::step(services, &turn.agent, &refiner).await?.more {}
    services
        .store
        .scoped(&turn.agent, async |transaction| {
            let row = transaction
                .query_one(CONVERSATION, &[&turn.conversation])
                .await?;
            let (after, stale, cut): (Option<i64>, bool, Option<i64>) =
                (row.get(0), row.get(1), row.get(2));
            if !stale && cut <= after {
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
            let session = Conversation {
                agent: turn.agent.clone(),
                id: turn.conversation,
            };
            lines::replace(transaction, &session, &image.lines).await?;
            Ok(Some(system))
        })
        .await
}
