//! Conversations that were there before the engine (docs/core/engine.md). Their lines are the engine's image of the
//! request the core would build for the conversation's next turn, so the engine opens it where the core left it; and a
//! message of theirs is found by search with the words it holds.

use chrono::DateTime;
use serde_json::{Map, Number, Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::model::{Call, Message, Part};
use crate::store::{StoreError, Transaction};

/// The conversation's kind, when it was made, its summary block when that holds nothing the store lost, the cut and
/// when the newest summary was made. Times are as the engine writes them, in UTC to the millisecond.
const CONVERSATION: &str = "SELECT c.kind, to_char(c.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'),
        CASE WHEN NOT c.stale THEN c.summary END, coalesce(c.after_turn, 0), c.stale,
        to_char(coalesce((SELECT max(s.made_at) FROM memory.summaries AS s WHERE s.conversation_id = c.conversation_id),
                         c.created_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')
    FROM memory.conversations AS c WHERE c.conversation_id = $1";

const HITS: &str = "SELECT ref FROM memory.search($1, NULL, NULL, 50)";

/// The id of the summary entry. A message entry's id is its row's id in hex, and no row has the id 0.
const SUMMARY_ID: &str = "00000000";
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
/// the same rows give the same bytes. With `running`, the seq of a turn that has started, the lines stop before it:
/// the engine hears that turn's messages as `say` frames.
pub async fn image(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    running: Option<i64>,
) -> Result<Image, StoreError> {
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
    for carried in carried(transaction, conversation, cut, running).await? {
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
        Message::User { content, parts } => {
            let content = if parts.is_empty() {
                text(content)
            } else {
                parts.into_iter().map(block).collect()
            };
            json!({"role": "user", "content": content, "timestamp": at})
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

/// A stored part as a block of the engine's user message.
fn block(part: Part) -> Value {
    match part {
        Part::Text { text } => json!({"type": "text", "text": text}),
        Part::ImageUrl { image_url } => image_block(&image_url.url),
    }
}

/// An image's data URL as a block of the engine's user message.
pub(crate) fn image_block(url: &str) -> Value {
    match url
        .strip_prefix("data:")
        .and_then(|url| url.split_once(";base64,"))
    {
        Some((mime, data)) => json!({"type": "image", "data": data, "mimeType": mime}),
        // Not the data URL the contract asks for, which the engine cannot hold.
        None => json!({"type": "text", "text": "[image]"}),
    }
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
    // Rust's own shortest form of a float can differ from JavaScript's in the last digit.
    serde_json::from_str(ryu_js::Buffer::new().format(float)).expect("a formatted number parses")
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

/// Every user row of the conversation, and every row of a complete or interrupted turn or of the running turn `$2`. A
/// turn that failed mid-round left a call row whose results may be missing, and a request that carries it fails; an
/// interrupted turn kept each result it stored, and a request drops its calls that have none (`answered`). A request
/// stops at its own turn: the message of a later turn that waits behind it is not in it. With no turn `$2` it is the
/// request of a next turn that has not started, every turn before it having ended. It starts after the cut `$4`: the
/// summary block stands for the turns up to it. A turn that stands alone (`$3`, a goal's) carries the rows of its own
/// turn only, whatever the cut. `ended` marks a row of a turn other than `$2`, whose tool results go out cut.
pub(crate) const TRANSCRIPT: &str = "SELECT messages.uid, messages.role, messages.content,
        extract(epoch FROM messages.ts)::float8 AS ts, messages.tool_calls, messages.tool_call_id,
        messages.native->'parts' AS parts, turns.turn_id IS DISTINCT FROM $2 AS ended,
        messages.message_id, messages.tool_name, turns.model, turns.seq
    FROM memory.messages JOIN memory.turns USING (turn_id)
    WHERE turns.conversation_id = $1
        AND (messages.role = 'user' OR turns.state IN ('complete', 'interrupted') OR turns.turn_id = $2)
        AND turns.seq <= coalesce((SELECT own.seq FROM memory.turns AS own WHERE own.turn_id = $2), turns.seq)
        AND CASE WHEN $3::boolean THEN turns.turn_id = $2 ELSE turns.seq > $4 END
    ORDER BY turns.seq, messages.message_id";

pub(crate) fn message(row: &Row) -> Message {
    let content = row.get("content");
    let parts = || {
        row.get::<_, Option<Json<Vec<Part>>>>("parts")
            .map_or_else(Vec::new, |Json(parts)| parts)
    };
    match row.get("role") {
        "user" => Message::User {
            content,
            parts: parts(),
        },
        "tool" => Message::Tool {
            call: row.get("tool_call_id"),
            content: if row.get("ended") {
                cut(content)
            } else {
                content
            },
            parts: parts(),
        },
        _ => Message::Assistant {
            content,
            calls: row
                .get::<_, Option<Json<Vec<Call>>>>("tool_calls")
                .map_or_else(Vec::new, |Json(calls)| calls),
        },
    }
}

/// The characters of an ended turn's tool result a request carries. A result over it was read in its own turn and
/// the reply holds what mattered, so later requests carry its start and a line to run the tool again. It is above the
/// block a result too large for its round already became (`tools::budget`, a 1,500-character preview and its saved
/// path), so that block and its path go out whole, and below the size of a web page or a long file.
const ENDED_RESULT: usize = 3_000;

/// The text a request carries of an ended turn's tool result: whole when it is within [`ENDED_RESULT`], else its
/// first characters and a line naming how many were left out. A function of the stored text alone, so every later
/// request sends the same bytes and the cached start of the conversation stays.
fn cut(content: String) -> String {
    let Some((end, _)) = content.char_indices().nth(ENDED_RESULT) else {
        return content;
    };
    let left = content[end..].chars().count();
    format!(
        "{}\n[{left} more characters of this result were left out once its turn ended; run the tool again to read them]",
        &content[..end]
    )
}

/// Keeps of each assistant message only the calls that the tool messages right after it answer, and drops one left
/// with no call and no text: a stopped turn stores no result for a call that only reads. A call pairs with the tool
/// messages that follow it, never with every id of the conversation, since a later round may send a call id again.
pub(crate) fn answered<T: AsMut<Message>>(messages: Vec<T>) -> Vec<T> {
    let mut kept = Vec::with_capacity(messages.len());
    // Walking backwards, the ids of the tool messages that directly follow the message at hand.
    let mut results = Vec::new();
    for mut item in messages.into_iter().rev() {
        match item.as_mut() {
            Message::Tool { call, .. } => results.push(call.clone()),
            Message::Assistant { content, calls } => {
                let asked = !calls.is_empty();
                calls.retain(|call| results.contains(&call.id));
                results.clear();
                if asked && calls.is_empty() && content.is_empty() {
                    continue;
                }
            }
            Message::User { .. } => results.clear(),
        }
        kept.push(item);
    }
    kept.reverse();
    kept
}

impl AsMut<Message> for Message {
    fn as_mut(&mut self) -> &mut Message {
        self
    }
}

/// A message of a conversation's next request, with the row it comes from: its id, its time in epoch seconds, the
/// model of its turn and the tool a result answers.
pub(crate) struct Carried {
    pub id: i64,
    pub ts: f64,
    pub model: String,
    pub tool: Option<String>,
    pub message: Message,
}

impl AsMut<Message> for Carried {
    fn as_mut(&mut self) -> &mut Message {
        &mut self.message
    }
}

/// What the next turn of an app conversation whose turns have all ended would carry after the cut `cut`, as
/// [`request`] builds it; with `running`, only the turns before that seq.
pub(crate) async fn carried(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    cut: i64,
    running: Option<i64>,
) -> Result<Vec<Carried>, StoreError> {
    let rows = transaction
        .query(TRANSCRIPT, &[&conversation, &None::<Uuid>, &false, &cut])
        .await?;
    Ok(answered(
        rows.iter()
            .filter(|row| running.is_none_or(|running| row.get::<_, i64>("seq") < running))
            .map(|row| Carried {
                id: row.get("message_id"),
                ts: row.get("ts"),
                model: row.get("model"),
                tool: row.get("tool_name"),
                message: message(row),
            })
            .collect(),
    ))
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
            serde_json::from_str(
                r#"{"b":1.0,"10":2e0,"a":[1e21,1e-7,0.5,-0.0,180993077732.82812],"2":"x"}"#,
            )
            .unwrap(),
        );
        assert_eq!(
            parsed.to_string(),
            r#"{"2":"x","10":2,"b":1,"a":[1e+21,1e-7,0.5,0,180993077732.82812]}"#
        );
    }
}
