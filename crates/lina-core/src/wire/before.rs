//! Conversations that were there before the engine (docs/core/engine.md). Their lines are the engine's image of the
//! request the core would build for the conversation's next turn, so the engine opens it where the core left it; and a
//! message of theirs is found by search with the words it holds.

use chrono::DateTime;
use serde_json::{Number, Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::model::{Call, Message, Part};
use crate::store::{StoreError, Transaction};

const CONVERSATION: &str = "SELECT c.kind, to_char(c.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'),
        CASE WHEN NOT c.stale THEN c.summary END, coalesce(c.after_turn, 0), c.stale,
        to_char(coalesce((SELECT max(s.made_at) FROM talk.summaries AS s WHERE s.conversation_id = c.conversation_id),
                         c.created_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')
    FROM talk.conversations AS c WHERE c.conversation_id = $1";
const HITS: &str = "SELECT ref FROM memory.search($1, NULL, NULL, 50)";
const SUMMARY_ID: &str = "00000000";
const API: &str = "openai-completions";
const PROVIDER: &str = "lina-0";
const TERMS: usize = 12;
/// Characters kept from an ended turn's tool result (above `tools::budget` 1,500 preview + path, below long pages/files).
const ENDED_RESULT: usize = 3_000;

pub struct Image {
    pub lines: Vec<String>,
    pub summary: bool,
    pub stale: bool,
    pub goal: bool,
    /// Tool calls whose stored arguments are not a JSON object, replaced with `{}`.
    pub emptied: usize,
}

/// First line kept at exactly 256 bytes (with newline) so a title can overwrite it in place.
pub fn title_slot(updated_at: &str) -> String {
    let slot = |pad: &str| {
        json!({"type": "title", "v": 1, "title": "", "updatedAt": updated_at, "pad": pad})
            .to_string()
    };
    slot(&" ".repeat(255 - slot("").len()))
}

/// Lines for the conversation's next request (`running` excludes that seq and later, sent as `say` frames).
/// Goal turns carry only their own rows, so a goal's next turn starts empty.
pub async fn image(
    tx: &Transaction<'_>,
    conversation: Uuid,
    running: Option<i64>,
) -> Result<Image, StoreError> {
    let row = tx.query_one(CONVERSATION, &[&conversation]).await?;
    let (created, block, after): (&str, Option<String>, i64) = (row.get(1), row.get(2), row.get(3));
    let (stale, summarised): (bool, &str) = (row.get(4), row.get(5));
    let goal = row.get::<_, &str>(0) == "goal";
    // Empty cwd keeps the engine in the folder it was started in, matching a fresh session.
    let header = json!({"type": "session", "version": 3, "id": conversation.to_string(), "timestamp": created, "cwd": ""});
    let mut img = Image {
        lines: vec![title_slot(created), header.to_string()],
        summary: false,
        stale,
        goal,
        emptied: 0,
    };
    if goal {
        return Ok(img);
    }
    let mut parent = None;
    let cut = match block {
        Some(summary) => {
            img.lines.push(
                json!({"type": "compaction", "id": SUMMARY_ID, "parentId": null, "timestamp": summarised,
                       "summary": summary, "firstKeptEntryId": "", "tokensBefore": 0})
                .to_string(),
            );
            img.summary = true;
            parent = Some(SUMMARY_ID.to_owned());
            after
        }
        None => 0,
    };
    for c in carried(tx, conversation, cut, running).await? {
        let id = format!("{:08x}", c.id);
        img.lines
            .push(entry(&id, parent.as_deref(), c, &mut img.emptied).to_string());
        parent = Some(id);
    }
    Ok(img)
}

#[rustfmt::skip]
fn entry(id: &str, parent: Option<&str>, carried: Carried, emptied: &mut usize) -> Value {
    let at = (carried.ts * 1000.0).round() as i64;
    let text = |t: String| json!([{"type": "text", "text": t}]);
    let message = match carried.message {
        Message::User { content, parts } => {
            let content = if parts.is_empty() { text(content) } else { parts.into_iter().map(block).collect() };
            json!({"role": "user", "content": content, "timestamp": at})
        }
        Message::Assistant { content, calls } => {
            let stop = if calls.is_empty() { "stop" } else { "toolUse" };
            let mut parts: Vec<Value> = (!content.is_empty()).then(|| json!({"type": "text", "text": content})).into_iter().collect();
            for call in calls {
                let args = match serde_json::from_str(&call.arguments) {
                    Ok(Value::Object(obj)) => as_parsed(Value::Object(obj)),
                    _ => { *emptied += 1; json!({}) }
                };
                parts.push(json!({"type": "toolCall", "id": call.id, "name": call.name, "arguments": args}));
            }
            assistant(parts, &carried.model, stop, at)
        }
        Message::Tool { call, content, .. } => json!({
            "role": "toolResult", "toolCallId": call, "toolName": carried.tool.unwrap_or_default(),
            "content": text(content), "isError": false, "timestamp": at
        }),
    };
    let ts = DateTime::from_timestamp_millis(at).expect("stored time in range").format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    json!({"type": "message", "id": id, "parentId": parent, "timestamp": ts, "message": message})
}

/// An assistant message as the engine stores one, for an answer the core writes itself.
#[rustfmt::skip]
pub(crate) fn assistant(parts: Vec<Value>, model: &str, stop: &str, at: i64) -> Value {
    json!({"role": "assistant", "content": parts, "api": API, "provider": PROVIDER, "model": model,
           "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                     "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
           "stopReason": stop, "timestamp": at})
}

fn block(part: Part) -> Value {
    match part {
        Part::Text { text } => json!({"type": "text", "text": text}),
        Part::ImageUrl { image_url } => image_block(&image_url.url),
    }
}

pub(crate) fn image_block(url: &str) -> Value {
    match url
        .strip_prefix("data:")
        .and_then(|u| u.split_once(";base64,"))
    {
        Some((mime, data)) => json!({"type": "image", "data": data, "mimeType": mime}),
        None => json!({"type": "text", "text": "[image]"}),
    }
}

/// Re-order keys and format numbers as JS `JSON.parse`/`JSON.stringify` does so the engine writes identical bytes back.
fn as_parsed(value: Value) -> Value {
    let idx = |k: &str| {
        k.parse::<u32>()
            .ok()
            .filter(|&n| n != u32::MAX && n.to_string() == k)
    };
    match value {
        Value::Object(obj) => {
            let (mut indexes, named): (Vec<_>, Vec<_>) =
                obj.into_iter().partition(|(k, _)| idx(k).is_some());
            indexes.sort_by_key(|(k, _)| idx(k));
            Value::Object(
                indexes
                    .into_iter()
                    .chain(named)
                    .map(|(k, v)| (k, as_parsed(v)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(as_parsed).collect()),
        Value::Number(n) => number_as_parsed(&n),
        other => other,
    }
}

fn number_as_parsed(number: &Number) -> Value {
    let Some(float) = number.as_f64().filter(|f| f.is_finite()) else {
        return Value::Null;
    };
    // Rust's shortest float formatting can differ from JS in the last digit.
    serde_json::from_str(ryu_js::Buffer::new().format(float)).expect("formatted number parses")
}

pub fn terms(text: &str) -> Vec<&str> {
    text.split_whitespace().take(TERMS).collect()
}

pub async fn found(tx: &Transaction<'_>, uid: &str, text: &str) -> Result<bool, StoreError> {
    let wanted = format!("msg:{uid}");
    let hits = tx.query(HITS, &[&terms(text)]).await?;
    Ok(hits.iter().any(|hit| hit.get::<_, &str>(0) == wanted))
}

/// User rows and complete/interrupted turns (or running turn `$2`) up to `$2`'s seq, after cut `$4` (or `$2` alone if `$3`).
pub(crate) const TRANSCRIPT: &str = "SELECT messages.uid, messages.role, messages.content,
        extract(epoch FROM messages.ts)::float8 AS ts, messages.tool_calls, messages.tool_call_id,
        messages.native->'parts' AS parts, turns.turn_id IS DISTINCT FROM $2 AS ended,
        messages.message_id, messages.tool_name, turns.model, turns.seq
    FROM talk.messages JOIN talk.turns USING (turn_id)
    WHERE turns.conversation_id = $1
        AND (messages.role = 'user' OR turns.state IN ('complete', 'interrupted') OR turns.turn_id = $2)
        AND turns.seq <= coalesce((SELECT own.seq FROM talk.turns AS own WHERE own.turn_id = $2), turns.seq)
        AND CASE WHEN $3::boolean THEN turns.turn_id = $2 ELSE turns.seq > $4 END
    ORDER BY turns.seq, messages.message_id";

pub(crate) fn message(row: &Row) -> Message {
    let content = row.get("content");
    let parts = || {
        row.get::<_, Option<Json<Vec<Part>>>>("parts")
            .map_or_else(Vec::new, |Json(p)| p)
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
                .map_or_else(Vec::new, |Json(c)| c),
        },
    }
}

/// Deterministic cut of an ended turn's tool result so the cached conversation prefix remains stable across requests.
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

/// Retain only tool calls answered by immediately following tool messages; drop assistant messages left empty.
pub(crate) fn answered<T: AsMut<Message>>(messages: Vec<T>) -> Vec<T> {
    let (mut kept, mut results) = (Vec::with_capacity(messages.len()), Vec::new());
    for mut item in messages.into_iter().rev() {
        match item.as_mut() {
            Message::Tool { call, .. } => results.push(call.clone()),
            Message::Assistant { content, calls } => {
                let asked = !calls.is_empty();
                calls.retain(|c| results.contains(&c.id));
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

pub(crate) async fn carried(
    tx: &Transaction<'_>,
    conversation: Uuid,
    cut: i64,
    running: Option<i64>,
) -> Result<Vec<Carried>, StoreError> {
    let rows = tx
        .query(TRANSCRIPT, &[&conversation, &None::<Uuid>, &false, &cut])
        .await?;
    Ok(answered(
        rows.iter()
            .filter(|r| running.is_none_or(|seq| r.get::<_, i64>("seq") < seq))
            .map(|r| Carried {
                id: r.get("message_id"),
                ts: r.get("ts"),
                model: r.get("model"),
                tool: r.get("tool_name"),
                message: message(r),
            })
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[rustfmt::skip]
    fn title_slot_and_js_argument_order() {
        assert_eq!(title_slot("2026-01-02T03:04:05.678Z").len(), 255);
        let parsed = as_parsed(serde_json::from_str(r#"{"b":1.0,"10":2e0,"a":[1e21,1e-7,0.5,-0.0,180993077732.82812],"2":"x"}"#).unwrap());
        assert_eq!(parsed.to_string(), r#"{"2":"x","10":2,"b":1,"a":[1e+21,1e-7,0.5,0,180993077732.82812]}"#);
    }
}
