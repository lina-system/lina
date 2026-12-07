//! Conversations that were there before the engine (docs/core/engine.md). Their lines are the engine's image of the
//! request the core would build for the conversation's next turn, so the engine opens it where the core left it; and a
//! message of theirs is found by search with the words it holds.

use chrono::DateTime;
use serde_json::{Map, Number, Value, json};
use uuid::Uuid;

use crate::model::Message;
use crate::store::{StoreError, Transaction};
use crate::turn::{self, Carried};

/// The conversation's kind, when it was made, its summary block when that holds nothing the store lost, the cut and
/// when the newest summary was made. Times are as the engine writes them, in UTC to the millisecond.
const CONVERSATION: &str = "SELECT c.kind, to_char(c.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'),
        CASE WHEN NOT c.stale THEN c.summary END, coalesce(c.after_turn, 0), c.stale,
        to_char(coalesce((SELECT max(s.made_at) FROM memory.summaries AS s WHERE s.conversation_id = c.conversation_id),
                         c.created_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')
    FROM memory.conversations AS c WHERE c.conversation_id = $1";

const HITS: &str = "SELECT ref FROM memory.search($1, NULL, NULL, 50)";

/// The id of the summary entry. A message entry's id is its row's id in hex, and no row has the id 0.
pub const SUMMARY_ID: &str = "00000000";
/// What the `lina` entry names a model of `open`: its API, and the provider of the first model in the table.
const API: &str = "openai-completions";
const PROVIDER: &str = "lina-0";
/// The most words of a message a search for it takes.
const TERMS: usize = 12;

pub struct Image {
    pub lines: Vec<String>,
    /// The lines start from the summary block.
    pub summary: bool,
    /// The conversation's block holds what the store has since lost, so it is left out.
    pub stale: bool,
    pub goal: bool,
    /// Tool calls whose stored arguments are not a JSON object, which the engine cannot hold: each goes as `{}`.
    pub emptied: usize,
}

/// The first line, which the engine keeps exactly 256 bytes with its newline so a title can overwrite it in place: the
/// one a new session gets, with no title.
pub fn title_slot(updated_at: &str) -> String {
    let slot = |pad: &str| {
        json!({"type": "title", "v": 1, "title": "", "updatedAt": updated_at, "pad": pad})
            .to_string()
    };
    slot(&" ".repeat(255 - slot("").len()))
}

/// The lines of the conversation's next request: the title slot and the header; for an app conversation the summary
/// block, when it has one the store still stands behind, and every message after it. A goal's turn carries only its
/// own rows, so a goal's next turn starts with no history and its lines with none. Every value comes from the store, so
/// the same rows give the same bytes.
pub async fn image(transaction: &Transaction<'_>, conversation: Uuid) -> Result<Image, StoreError> {
    let row = transaction
        .query_one(CONVERSATION, &[&conversation])
        .await?;
    let (kind, created, block, after, stale, summarised): (
        &str,
        &str,
        Option<String>,
        i64,
        bool,
        &str,
    ) = (
        row.get(0),
        row.get(1),
        row.get(2),
        row.get(3),
        row.get(4),
        row.get(5),
    );
    let goal = kind == "goal";
    // The header's folder: empty, so the engine stays in the folder it was started in, as with a new session.
    let header = json!({"type": "session", "version": 3, "id": conversation.to_string(), "timestamp": created, "cwd": ""});
    let mut image = Image {
        lines: vec![title_slot(created), header.to_string()],
        summary: false,
        stale,
        goal,
        emptied: 0,
    };
    if goal {
        return Ok(image);
    }
    let mut parent = None;
    let cut = match block {
        Some(block) => {
            // Nothing is kept from before it: the context is the summary, then the entries after it.
            image.lines.push(
                json!({"type": "compaction", "id": SUMMARY_ID, "parentId": null, "timestamp": summarised,
                       "summary": block, "firstKeptEntryId": "", "tokensBefore": 0})
                .to_string(),
            );
            image.summary = true;
            parent = Some(SUMMARY_ID.to_owned());
            after
        }
        None => 0,
    };
    for carried in turn::carried(transaction, conversation, cut).await? {
        let id = format!("{:08x}", carried.id);
        image
            .lines
            .push(entry(&id, parent.as_deref(), carried, &mut image.emptied).to_string());
        parent = Some(id);
    }
    Ok(image)
}

fn entry(id: &str, parent: Option<&str>, carried: Carried, emptied: &mut usize) -> Value {
    let at = (carried.ts * 1000.0).round() as i64;
    let text = |text: String| json!([{"type": "text", "text": text}]);
    let message = match carried.message {
        Message::User { content, .. } => {
            json!({"role": "user", "content": text(content), "timestamp": at})
        }
        Message::Assistant { content, calls } => {
            let stop = if calls.is_empty() { "stop" } else { "toolUse" };
            let mut parts: Vec<Value> = Vec::new();
            if !content.is_empty() {
                parts.push(json!({"type": "text", "text": content}));
            }
            for call in calls {
                let arguments = match serde_json::from_str(&call.arguments) {
                    Ok(Value::Object(object)) => as_parsed(Value::Object(object)),
                    _ => {
                        *emptied += 1;
                        json!({})
                    }
                };
                parts.push(json!({"type": "toolCall", "id": call.id, "name": call.name, "arguments": arguments}));
            }
            json!({"role": "assistant", "content": parts, "api": API, "provider": PROVIDER, "model": carried.model,
                   "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                             "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
                   "stopReason": stop, "timestamp": at})
        }
        Message::Tool { call, content, .. } => json!({"role": "toolResult", "toolCallId": call,
            "toolName": carried.tool.unwrap_or_default(), "content": text(content), "isError": false, "timestamp": at}),
    };
    let timestamp = DateTime::from_timestamp_millis(at)
        .expect("a stored time is within chrono's range")
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    json!({"type": "message", "id": id, "parentId": parent, "timestamp": timestamp, "message": message})
}

/// `value` as JavaScript holds it after parsing, so that the engine writes back the bytes it was given: keys that are
/// array indexes come first in ascending order, and numbers are written in JavaScript's shortest form.
fn as_parsed(value: Value) -> Value {
    match value {
        Value::Object(object) => {
            let (mut indexes, named): (Vec<_>, Vec<_>) = object
                .into_iter()
                .partition(|(key, _)| index(key).is_some());
            indexes.sort_by_key(|(key, _)| index(key));
            Value::Object(
                indexes
                    .into_iter()
                    .chain(named)
                    .map(|(key, value)| (key, as_parsed(value)))
                    .collect::<Map<_, _>>(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(as_parsed).collect()),
        Value::Number(number) => number_as_parsed(&number),
        other => other,
    }
}

/// A key JavaScript orders as an array index: a canonical integer below 2^32 - 1.
fn index(key: &str) -> Option<u32> {
    let number: u32 = key.parse().ok()?;
    (number != u32::MAX && number.to_string() == key).then_some(number)
}

fn number_as_parsed(number: &Number) -> Value {
    let Some(float) = number.as_f64().filter(|float| float.is_finite()) else {
        return Value::Null;
    };
    let text = if float == 0.0 {
        "0".to_owned()
    } else if (1e-6..1e21).contains(&float.abs()) {
        format!("{float}")
    } else {
        let text = format!("{float:e}");
        if text.contains("e-") {
            text
        } else {
            text.replacen('e', "e+", 1)
        }
    };
    serde_json::from_str(&text).expect("a formatted number parses")
}

/// The words a search for a message takes: its own first words, as the search tool splits a query. memory.search
/// matches each word inside the text and ranks a row holding more of them first, so the message itself holds every one.
pub fn terms(text: &str) -> Vec<&str> {
    text.split_whitespace().take(TERMS).collect()
}

/// Whether search, as the agent of `transaction` runs it, finds the message `uid` by its words.
pub async fn found(
    transaction: &Transaction<'_>,
    uid: &str,
    text: &str,
) -> Result<bool, StoreError> {
    let wanted = format!("msg:{uid}");
    let hits = transaction.query(HITS, &[&terms(text)]).await?;
    Ok(hits.iter().any(|hit| hit.get::<_, &str>(0) == wanted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_slot_is_255_bytes_without_its_newline() {
        assert_eq!(title_slot("2026-01-02T03:04:05.678Z").len(), 255);
    }

    #[test]
    fn arguments_are_held_as_javascript_parses_them() {
        let parsed = as_parsed(
            serde_json::from_str(r#"{"b":1.0,"10":2e0,"a":[1e21,1e-7,0.5,-0.0],"2":"x"}"#).unwrap(),
        );
        assert_eq!(
            parsed.to_string(),
            r#"{"2":"x","10":2,"b":1,"a":[1e+21,1e-7,0.5,0]}"#
        );
    }
}
