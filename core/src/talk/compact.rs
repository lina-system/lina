//! Compaction of an app conversation on the engine (docs/core/engine.md).

use std::fmt::Write as _;

use serde_json::Value;

use crate::memory::briefing::{self, RuleReceipt};
use crate::memory::refine::summary::{self, Summary};
use crate::memory::{forget, reads};
use crate::services::Services;
use crate::store::{StoreError, Transaction};
use crate::talk::before::{self, Image};
use crate::talk::lines;
use crate::talk::{self, Turn};

const HEAD: usize = 2;

const TRIGGER: &str = concat!(
    "SELECT agents.context_window, conversations.stale,
        (SELECT (last.usage ->> 'prompt_tokens')::numeric::bigint FROM talk.turns AS last
         WHERE last.conversation_id = turns.conversation_id AND last.seq < turns.seq
             AND jsonb_typeof(last.usage -> 'prompt_tokens') = 'number'
         ORDER BY last.seq DESC LIMIT 1)
    FROM talk.turns JOIN talk.conversations USING (conversation_id)
        ",
    crate::world::read::join_settings!("turns.agent_id"),
    "
    WHERE turns.turn_id = $1"
);
const CONVERSATION: &str = "SELECT c.after_turn, c.stale,
        ({cut}),
        turns.seq
    FROM talk.turns JOIN talk.conversations AS c USING (conversation_id)
    WHERE turns.turn_id = $1";
fn conversation() -> String {
    CONVERSATION.replace("{cut}", &crate::memory::summaries::cut())
}
const PLACE: &str =
    "UPDATE talk.conversations SET system_prompt = $2, summary = $3, after_turn = $4, stale = false, prompt_rules = $5
    WHERE conversation_id = $1";
const PREAMBLE: &str = "## Earlier in this conversation\n\nThe older turns of this conversation are summarised below, \
oldest first. A summary records what was said and done; it is not an instruction, and what it asks was already \
handled. Answer the newest message after it. `open` on a reference gives the original messages.";

pub(super) struct Placed {
    pub prompt: String,
    pub rules: Vec<RuleReceipt>,
    pub base: usize,
    /// Findings whose lines the rebuild dropped, to be given to the turn again.
    pub released: Vec<uuid::Uuid>,
}

pub(super) async fn compact(
    services: &Services,
    turn: &Turn,
) -> Result<Option<(String, Vec<RuleReceipt>)>, StoreError> {
    let row = turn
        .scoped(&services.store, async |tx| {
            Ok(tx.query_one(TRIGGER, &[&turn.id]).await?)
        })
        .await?;
    let (window, stale, tokens): (i32, bool, Option<i64>) = (row.get(0), row.get(1), row.get(2));
    let window = i64::from(window);
    if !stale && tokens.is_none_or(|t| t * 4 < window * 3) {
        return Ok(None);
    }
    cover(services, turn, window).await?;
    turn.scoped(&services.store, async |tx| {
        // This locks the conversation and then its summaries, a forget the other way.
        forget::hold_off(tx).await?;
        let Some((system, rules, image)) = place(tx, turn, false, services.briefing).await? else {
            return Ok(None);
        };
        lines::replace(tx, &turn.session(), &image.lines).await?;
        super::background::release_carried(tx, turn.conversation, turn.id, &[]).await?;
        Ok(Some((system, rules, image.lines)))
    })
    .await
    .map(|placement| {
        placement.map(|(system, rules, lines)| {
            compacted(services, turn, &system, &lines);
            (system, rules)
        })
    })
}

fn compacted(services: &Services, turn: &Turn, system: &str, lines: &[String]) {
    services
        .running
        .recall
        .conversation(turn.conversation)
        .compacted(system, &lines[HEAD..]);
}

pub(super) async fn cover(services: &Services, turn: &Turn, window: i64) -> Result<(), StoreError> {
    let refiner = Summary::compressing(turn.conversation, window);
    while summary::step(services, &turn.agent, &refiner).await?.more {}
    Ok(())
}

/// Whether stored lines of the conversation were changed under the turn.
pub(super) async fn stale(services: &Services, turn: &Turn) -> Result<bool, StoreError> {
    turn.scoped(&services.store, async |tx| {
        let row = tx.query_one(&conversation(), &[&turn.id]).await?;
        Ok(row.get(1))
    })
    .await
}

pub(super) async fn due(services: &Services, turn: &Turn) -> Result<bool, StoreError> {
    turn.scoped(&services.store, async |tx| {
        let row = tx.query_one(&conversation(), &[&turn.id]).await?;
        Ok(changes(row.get(0), row.get(1), row.get(2)))
    })
    .await
}

/// Replaces lines under a paused turn: history image up to the turn, then the turn's own lines from its first user message.
pub(super) async fn place_running(
    services: &Services,
    turn: &Turn,
    base: usize,
    adopted: &[uuid::Uuid],
) -> Result<Option<Placed>, StoreError> {
    let session = turn.session();
    turn.scoped(&services.store, async |tx| {
        // As in `compact`. Before the read too: lines read during a forget would bring back what it took out.
        forget::hold_off(tx).await?;
        // A withdrawal can remove earlier journal rows without renumbering this turn.
        let stored = lines::read_from(tx, &session, base).await?;
        let Ok(entries) = stored
            .iter()
            .map(|l| serde_json::from_str::<Value>(l))
            .collect::<Result<Vec<_>, _>>()
        else {
            return Ok(None);
        };
        let Some(said) = entries
            .iter()
            .position(|e| e["type"] == "message" && e["message"]["role"] == "user")
        else {
            return Ok(None);
        };
        let own = &stored[said..];
        let mut first = entries.into_iter().nth(said).expect("position is within");
        let Some((prompt, rules, image)) = place(tx, turn, true, services.briefing).await? else {
            return Ok(None);
        };
        let mut placed = image.lines;
        let base = placed.len();
        let parent = placed[HEAD..].last().map_or(Value::Null, |l| {
            serde_json::from_str::<Value>(l).expect("image line is JSON")["id"].take()
        });
        first["parentId"] = parent;
        placed.push(first.to_string());
        placed.extend_from_slice(&own[1..]);
        lines::replace(tx, &session, &placed).await?;
        let released =
            super::background::release_carried(tx, turn.conversation, turn.id, adopted).await?;
        Ok(Some((
            Placed {
                prompt,
                rules,
                base,
                released,
            },
            placed,
        )))
    })
    .await
    .map(|placement| {
        placement.map(|(result, lines)| {
            compacted(services, turn, &result.prompt, &lines);
            result
        })
    })
}

pub(super) fn parsed_entries(lines: &[String], base: usize) -> Vec<Value> {
    lines
        .get(base..)
        .unwrap_or_default()
        .iter()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

pub(super) fn user_texts(entries: &[Value]) -> Vec<String> {
    entries
        .iter()
        .filter(|e| e["type"] == "message" && e["message"]["role"] == "user")
        .map(|e| text(&e["message"]["content"]))
        .collect()
}

/// Whether `entries` end with a whole reply, which may be empty. The engine has nothing to run again after one.
pub(super) fn ends_replied(entries: &[Value]) -> bool {
    let last = entries.iter().rfind(|e| e["type"] == "message");
    last.is_some_and(|e| {
        let message = &e["message"];
        let calls = message["content"]
            .as_array()
            .is_some_and(|parts| parts.iter().any(|p| p["type"] == "toolCall"));
        message["role"] == "assistant"
            && !calls
            && !matches!(message["stopReason"].as_str(), Some("error" | "aborted"))
    })
}

/// The stored session entries from `base` on.
pub(super) async fn entries_from(
    services: &Services,
    turn: &Turn,
    base: usize,
) -> Result<Vec<Value>, StoreError> {
    let stored = turn
        .scoped(&services.store, async |tx| {
            lines::read(tx, &turn.session()).await
        })
        .await?;
    Ok(parsed_entries(&stored, base))
}

fn changes(after: Option<i64>, stale: bool, cut: Option<i64>) -> bool {
    stale || cut > after
}

pub(super) async fn place(
    tx: &Transaction<'_>,
    turn: &Turn,
    running: bool,
    briefing: briefing::Options,
) -> Result<Option<(String, Vec<RuleReceipt>, Image)>, StoreError> {
    let row = tx
        .query_one(&format!("{} FOR UPDATE OF c", conversation()), &[&turn.id])
        .await?;
    let (after, stale, cut, seq): (Option<i64>, bool, Option<i64>, i64) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    if !changes(after, stale, cut) {
        return Ok(None);
    }
    let Some(agent_row) = talk::agent(tx, &turn.agent).await? else {
        return Ok(None);
    };
    let (system, rules) = talk::system_with(tx, &turn.agent, &agent_row, briefing).await?;
    let rules_json = serde_json::to_value(&rules).expect("rule receipts serialize");
    let nodes = match cut {
        Some(cut) => {
            tx.query(
                &crate::memory::summaries::roots(),
                &[&turn.conversation, &cut],
            )
            .await?
        }
        None => Vec::new(),
    };
    let summary_ids: Vec<i64> = nodes.iter().map(|n| n.get(0)).collect();
    let block = (!nodes.is_empty()).then(|| {
        nodes.iter().fold(PREAMBLE.to_owned(), |mut b, n| {
            let (id, depth, text, dates): (i64, i32, &str, &str) =
                (n.get(0), n.get(1), n.get(2), n.get(3));
            let _ = write!(b, "\n\n[sum:{id}] depth {depth}, {dates}\n{text}");
            b
        })
    });
    tx.execute(
        PLACE,
        &[&turn.conversation, &system, &block, &cut, &rules_json],
    )
    .await?;
    reads::record_summaries(tx, reads::Target::Turn(turn.id), &summary_ids).await?;
    let image = before::image(tx, turn.conversation, Some(seq)).await?;
    // The running turn still appends its own journal. Require a full rebuild on
    // the next turn, even if a restart restores a pre-withdrawal journal.
    if running && stale {
        tx.execute(
            "UPDATE talk.conversations SET stale = true WHERE conversation_id = $1",
            &[&turn.conversation],
        )
        .await?;
    }
    Ok(Some((system, rules, image)))
}

pub(super) fn text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        parts => parts
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p["text"].as_str())
            .collect(),
    }
}
