//! The core's copy of a session's lines (docs/core/engine.md): one row of `talk.session_lines` for each line the
//! engine sent, and the message rows the lines say, committed together in the caller's transaction.

use std::collections::HashMap;

use serde_json::{Value, json};
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::model::Call;
use crate::permissions::redact;
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::frames::{Found, Page};
use crate::talk::lists;
use crate::talk::split::{self, Cut, Splitter};

#[derive(Clone, Debug)]
pub struct Conversation {
    pub agent: AgentId,
    pub id: Uuid,
}

#[derive(Clone, Copy, Debug)]
pub struct Rows {
    pub turn: Uuid,
    pub cut: Cut,
    /// Fresh sessions do not persist lines, so row ids are scoped to `turn` to avoid collisions across turns.
    pub fresh: bool,
}

impl Rows {
    pub fn scope(&self) -> Option<Uuid> {
        self.fresh.then_some(self.turn)
    }
}

pub fn named(scope: Option<Uuid>, id: &str) -> String {
    match scope {
        Some(turn) => format!("{}:{id}", turn.simple()),
        None => id.to_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Derived {
    Assistant {
        id: String,
        bubble: usize,
        content: String,
        calls: Vec<Call>,
    },
    Tool {
        id: String,
        call_id: String,
        name: String,
        content: String,
        failed: bool,
        found: Option<Found>,
        cutoff: Option<Value>,
    },
}

fn cutoff_provenance(details: &Value) -> Option<Value> {
    let mut map = serde_json::Map::new();
    if let Some(source) = details["source"].as_str()
        && matches!(
            source,
            "cutoff"
                | "assistant_stop_error"
                | "assistant_stop_aborted"
                | "assistant_stop_skipped"
                | "assistant_stop_length"
                | "interrupt_skipped"
        )
    {
        map.insert("source".into(), Value::String(source.to_owned()));
    }
    for key in ["synthetic", "__synthetic", "__interrupted"] {
        if details[key] == true {
            map.insert(key.into(), Value::Bool(true));
        }
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

/// The most pages a step keeps of what it found, and of each page's title and address.
const FOUND_PAGES: usize = 3;
const TITLE_CHARS: usize = 200;
const URL_CHARS: usize = 500;

/// The pages a web search or a page read found, from its result's details (lina#686), masked like other tool output.
/// A page read has no title, so it keeps the address it landed on only when that is not the one it asked for.
/// The full result stays in the line and the core's read of it; the model is sent neither this nor the details.
fn found(name: &str, details: &Value) -> Option<Found> {
    let page = |title: Option<&str>, url: &str| {
        let shown = |text: &str, most: usize| {
            let text: String = text
                .chars()
                .filter(|c| !c.is_control())
                .take(most)
                .collect();
            redact::file_content(
                &redact::key_blocks(&redact::url_credentials(text.trim())),
                false,
            )
        };
        let url = shown(url, URL_CHARS);
        let title = title
            .map(|t| shown(t, TITLE_CHARS))
            .filter(|t| !t.is_empty());
        (!url.is_empty()).then_some(Page { title, url })
    };
    let pages: Vec<Page> = match name {
        "web_search" => details["response"]["sources"]
            .as_array()?
            .iter()
            .filter_map(|s| page(s["title"].as_str(), s["url"].as_str()?))
            .take(FOUND_PAGES)
            .collect(),
        "read" if details["kind"] == "url" => {
            let (asked, landed) = (details["url"].as_str()?, details["finalUrl"].as_str()?);
            if asked.trim_end_matches('/') == landed.trim_end_matches('/') {
                return None;
            }
            Vec::from_iter(page(None, landed))
        }
        _ => return None,
    };
    (!pages.is_empty()).then_some(Found { pages })
}

/// Derive assistant/tool message rows from one session line. An answer ending in an error emits text only
/// because its calls did not run; a retried answer asks for them again.
#[rustfmt::skip]
pub fn derive(line: &str, cut: Option<Cut>) -> Vec<Derived> {
    let Ok(entry) = serde_json::from_str::<Value>(line) else { return Vec::new(); };
    let (Some("message"), Some(id), Some(msg)) = (entry["type"].as_str(), entry["id"].as_str(), entry.get("message")) else {
        return Vec::new();
    };
    let parts = msg["content"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let content = {
        let pieces: Vec<&str> = match &msg["content"] {
            Value::String(s) => vec![s],
            _ => parts.iter().filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect(),
        };
        // A NUL escaped in JSON is real once decoded, and no text column holds it.
        pieces.join("\n").replace('\0', "")
    };
    match msg["role"].as_str() {
        Some("assistant") => {
            let failed = msg["stopReason"] == "error";
            let calls: Vec<Call> = parts
                .iter()
                .filter(|p| !failed && p["type"] == "toolCall")
                .filter_map(|p| Some(Call {
                    id: p["id"].as_str()?.to_owned(),
                    name: p["name"].as_str()?.to_owned(),
                    arguments: p["arguments"].to_string(),
                }))
                .collect();
            let id = msg["timestamp"].as_u64().map_or_else(|| id.to_owned(), |ts| ts.to_string());
            let mut bubbles = match cut {
                Some(cut) => {
                    let mut splitter = Splitter::new(cut);
                    let mut pieces = splitter.push(&content);
                    pieces.extend(splitter.finish(!calls.is_empty()));
                    split::collect(pieces)
                }
                None if content.is_empty() => Vec::new(),
                None => vec![content],
            };
            if bubbles.is_empty() {
                if calls.is_empty() { return Vec::new(); }
                bubbles.push(String::new());
            }
            let last = bubbles.len() - 1;
            bubbles.into_iter().enumerate().map(|(bubble, content)| Derived::Assistant {
                id: id.clone(), bubble, content, calls: if bubble == last { calls.clone() } else { Vec::new() },
            }).collect()
        }
        Some("toolResult") if msg["details"]["source"] != "assistant_stop_error" => {
            let (Some(call_id), Some(name)) = (msg["toolCallId"].as_str(), msg["toolName"].as_str()) else { return Vec::new(); };
            let failed = msg["isError"].as_bool().unwrap_or(false);
            let found = if failed { None } else { found(name, &msg["details"]) };
            let cutoff = cutoff_provenance(&msg["details"]);
            vec![Derived::Tool { id: id.to_owned(), call_id: call_id.to_owned(), name: name.to_owned(), content, failed, found, cutoff }]
        }
        _ => Vec::new(),
    }
}

const COUNT: &str =
    "SELECT count(*), coalesce(sum(octet_length(line) + 1) FILTER (WHERE seq < $2), 0)::bigint
    FROM talk.session_lines WHERE conversation_id = $1";
const APPEND: &str = "INSERT INTO talk.session_lines (agent_id, conversation_id, seq, line)
    VALUES ($1, $2, (SELECT coalesce(max(seq) + 1, 0) FROM talk.session_lines WHERE conversation_id = $2), $3)";
const TRUNCATE: &str = "DELETE FROM talk.session_lines WHERE conversation_id = $1 AND seq >= $2";
const INSERT: &str = "INSERT INTO talk.session_lines (agent_id, conversation_id, seq, line)
    SELECT $1, $2, $3 + t.n - 1, t.line FROM unnest($4::text[]) WITH ORDINALITY AS t(line, n)";
const EMPTY_CALLS: &str = "SELECT talk.empty_call_lines($1)";
const SEED: &str = "INSERT INTO talk.session_lines (agent_id, conversation_id, seq, line)
    SELECT $1, $2, t.n - 1, t.line FROM unnest($3::text[]) WITH ORDINALITY AS t(line, n)
    WHERE NOT EXISTS (SELECT FROM talk.session_lines WHERE conversation_id = $2)";
const READ: &str = "SELECT line FROM talk.session_lines WHERE conversation_id = $1 AND seq >= $2::bigint ORDER BY seq";
const ASSISTANT: &str = "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
        role, scope, content, content_sha256, ts, tool_calls)
    VALUES ($1, 'agent', $2, $3, $3, $6, 'assistant', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(), $5)
    ON CONFLICT (uid) DO NOTHING";
/// A tool's result; `native.failed` when the engine said the call failed, so the history shows it failed, and
/// `native.found` with what a web search or a page read found (lina#686).
const TOOL: &str = "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
        role, scope, content, content_sha256, ts, tool_call_id, tool_name, native)
    VALUES ($1, 'agent', $2, $3, $3, $7, 'tool', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(), $5, $6, $8)
    ON CONFLICT (uid) DO NOTHING";

const HELD_TOOLS: &[&str] = &["report", "view", "notice"];

/// Returns true when `line` carries non-empty assistant text or a delivery tool call
/// (`report`, `view`, `notice`) whose arguments may contain user-visible reply text (lina#1953).
pub(crate) fn triggers_hold(line: &str) -> bool {
    derive(line, None).iter().any(|row| match row {
        Derived::Assistant { content, calls, .. } => {
            !content.is_empty()
                || calls
                    .iter()
                    .any(|call| HELD_TOOLS.contains(&call.name.as_str()))
        }
        Derived::Tool { .. } => false,
    })
}

/// Whether an answer's line calls a tool.
pub(crate) fn starts_work(line: &str) -> bool {
    derive(line, None)
        .iter()
        .any(|row| matches!(row, Derived::Assistant { calls, .. } if !calls.is_empty()))
}

/// An answer's line without what it says: of one that calls tools the rest stays, of any other nothing.
pub(crate) fn without_words(line: &str) -> String {
    let Ok(mut entry) = serde_json::from_str::<Value>(line) else {
        return line.to_owned();
    };
    let message = &mut entry["message"];
    if message["role"] != "assistant" {
        return line.to_owned();
    }
    let works = starts_work(line);
    let parts = message["content"].as_array().cloned().unwrap_or_default();
    let kept = parts
        .into_iter()
        .filter(|part| works && part["type"] != "text")
        .collect();
    message["content"] = Value::Array(kept);
    entry.to_string()
}

pub(crate) fn is_tool_result(line: &str) -> bool {
    derive(line, None)
        .iter()
        .any(|row| matches!(row, Derived::Tool { .. }))
}

/// The call and the tool whose result `line` is.
pub(crate) fn result_of(line: &str) -> Option<(String, String)> {
    if !line.contains("\"toolResult\"") {
        return None;
    }
    let entry: Value = serde_json::from_str(line).ok()?;
    let message = &entry["message"];
    (message["role"] == "toolResult").then_some(())?;
    Some((
        message["toolCallId"].as_str()?.to_owned(),
        message["toolName"].as_str()?.to_owned(),
    ))
}

/// The engine's id of the answer a line ends: its message's `timestamp`, which its `piece` frames carry.
pub(crate) fn answer(entry: &Value) -> Option<String> {
    let message = &entry["message"];
    message["timestamp"]
        .as_u64()
        .filter(|_| message["role"] == "assistant")
        .map(|at| at.to_string())
}

/// An answer's line with its text cut to the part `sent` holds for it, none when it holds none, keeping its other parts:
/// text the engine wrote beyond what was sent (the rest of the answer, or its own note on text it shortened) goes.
/// `None` when the line ends no answer or nothing is cut.
pub(crate) fn cut_to_sent(line: &str, sent: &HashMap<String, String>) -> Option<String> {
    let mut entry: Value = serde_json::from_str(line).ok()?;
    let sent = sent.get(&answer(&entry)?).map_or("", String::as_str);
    let message = &mut entry["message"];
    let parts = message["content"].as_array().cloned().unwrap_or_default();
    let is_text = |p: &Value| p["type"] == "text";
    let now: Vec<&str> = parts
        .iter()
        .filter(|p| is_text(p))
        .filter_map(|p| p["text"].as_str())
        .collect();
    let now = now.join("\n").replace('\0', "");
    let same = now
        .char_indices()
        .zip(sent.chars())
        .find(|((_, a), b)| a != b)
        .map_or(now.len().min(sent.len()), |((at, _), _)| at);
    if same == now.len() {
        return None;
    }
    let at = parts.iter().position(is_text).unwrap_or(0);
    let mut kept: Vec<Value> = parts.into_iter().filter(|p| !is_text(p)).collect();
    if same > 0 {
        kept.insert(
            at.min(kept.len()),
            json!({"type": "text", "text": &now[..same]}),
        );
    }
    message["content"] = Value::Array(kept);
    Some(entry.to_string())
}

pub fn uid(agent: &AgentId, conversation: Uuid, id: &str, index: usize) -> String {
    format!(
        "agent:{}:{}:{id}:{index}",
        agent.as_str(),
        conversation.simple()
    )
}

/// The first bubble of an answer carries the text of all its bubbles, as the person sees them: one message each.
fn with_shown(rows: Vec<Derived>) -> Vec<(Derived, Option<Vec<String>>)> {
    let bubbles: Vec<String> = rows
        .iter()
        .filter_map(|row| match row {
            Derived::Assistant { content, .. } => Some(content.clone()),
            Derived::Tool { .. } => None,
        })
        .collect();
    let mut shown = Some(bubbles);
    rows.into_iter().map(|row| (row, shown.take())).collect()
}

#[rustfmt::skip]
pub(crate) async fn derived(tx: &Transaction<'_>, session: &Conversation, rows: Option<Rows>, lines: &[String]) -> Result<(), StoreError> {
    // Conversation queries filter by hyphenated UUID text, matching core message rows.
    let (conv, agent, turn) = (session.id.to_string(), session.agent.as_str(), rows.map(|r| r.turn));
    let (cut, scope) = (rows.map(|r| r.cut), rows.and_then(|r| r.scope()));
    let row_uid = |id: &str, idx| uid(&session.agent, session.id, &named(scope, id), idx);
    for row in lines.iter().flat_map(|line| with_shown(derive(line, cut))) {
        match row {
            (Derived::Assistant { id, bubble, content, calls }, shown) => {
                let (u, calls) = (row_uid(&id, bubble), (!calls.is_empty()).then_some(Json(calls)));
                let added = tx.execute(ASSISTANT, &[&u, &agent, &conv, &content, &calls, &turn]).await? == 1;
                if added && let (Some(shown), Some(turn)) = (shown, turn) {
                    let shown: Vec<_> = shown.into_iter().enumerate().map(|(n, text)| (row_uid(&id, n), text)).collect();
                    lists::sent(tx, &session.agent, session.id, turn, shown).await?;
                }
            }
            (Derived::Tool { id, call_id, name, content, failed, found, cutoff }, _) => {
                let u = row_uid(&id, 0);
                let native = (failed || found.is_some() || cutoff.is_some()).then(|| {
                    let mut native = match cutoff {
                        Some(Value::Object(map)) => map,
                        _ => serde_json::Map::new(),
                    };
                    if failed { native.insert("failed".into(), Value::Bool(true)); }
                    if let Some(found) = found { native.insert("found".into(), serde_json::json!(found)); }
                    Json(Value::Object(native))
                });
                tx.execute(TOOL, &[&u, &agent, &conv, &content, &call_id, &name, &turn, &native]).await?;
            }
        }
    }
    Ok(())
}

pub async fn append(
    tx: &Transaction<'_>,
    session: &Conversation,
    rows: Option<Rows>,
    line: &str,
) -> Result<(), StoreError> {
    tx.execute(APPEND, &[&session.agent.as_str(), &session.id, &line])
        .await?;
    derived(tx, session, rows, std::slice::from_ref(&line.to_owned())).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[rustfmt::skip]
pub enum Fit { Applied, Size }

/// Replace lines from `from` onwards if the resulting size matches `size`, keeping existing message rows intact.
pub async fn rewrite(
    tx: &Transaction<'_>,
    session: &Conversation,
    rows: Option<Rows>,
    from: u64,
    lines: &[String],
    size: u64,
) -> Result<Fit, StoreError> {
    let Ok(from) = i64::try_from(from) else {
        return Ok(Fit::Size);
    };
    let held = tx.query_one(COUNT, &[&session.id, &from]).await?;
    let (count, kept): (i64, i64) = (held.get(0), held.get(1));
    let added: u64 = lines.iter().map(|line| line.len() as u64 + 1).sum();
    if from > count || u64::try_from(kept).ok().and_then(|k| k.checked_add(added)) != Some(size) {
        return Ok(Fit::Size);
    }
    tx.execute(crate::memory::forget::LOCK, &[]).await?;
    replace_from(tx, session, from, lines).await?;
    derived(tx, session, rows, lines).await?;
    Ok(Fit::Applied)
}

async fn replace_from(
    tx: &Transaction<'_>,
    session: &Conversation,
    from: i64,
    lines: &[String],
) -> Result<(), StoreError> {
    tx.execute(TRUNCATE, &[&session.id, &from]).await?;
    tx.execute(
        INSERT,
        &[&session.agent.as_str(), &session.id, &from, &lines],
    )
    .await?;
    // The engine, or a read before a forget, can still hold the arguments of a call the forget emptied.
    tx.execute(EMPTY_CALLS, &[&session.id]).await?;
    Ok(())
}

pub(crate) async fn carry(
    tx: &Transaction<'_>,
    session: &Conversation,
    lines: &[String],
) -> Result<(), StoreError> {
    for line in lines {
        tx.execute(APPEND, &[&session.agent.as_str(), &session.id, line])
            .await?;
    }
    Ok(())
}

/// Seed `lines` only if the session is empty, adding no message rows (they already exist).
pub async fn seed(
    tx: &Transaction<'_>,
    session: &Conversation,
    lines: &[String],
) -> Result<bool, StoreError> {
    Ok(tx
        .execute(SEED, &[&session.agent.as_str(), &session.id, &lines])
        .await?
        > 0)
}

/// Replace the entire session with `lines`, adding no message rows (they already exist).
pub async fn replace(
    tx: &Transaction<'_>,
    session: &Conversation,
    lines: &[String],
) -> Result<(), StoreError> {
    replace_from(tx, session, 0, lines).await
}

pub(crate) async fn count(
    tx: &Transaction<'_>,
    session: &Conversation,
) -> Result<usize, StoreError> {
    let row = tx.query_one(COUNT, &[&session.id, &0_i64]).await?;
    Ok(usize::try_from(row.get::<_, i64>(0)).expect("a count is not negative"))
}

pub async fn read(tx: &Transaction<'_>, session: &Conversation) -> Result<Vec<String>, StoreError> {
    read_from(tx, session, 0).await
}

pub(crate) async fn read_from(
    tx: &Transaction<'_>,
    session: &Conversation,
    base: usize,
) -> Result<Vec<String>, StoreError> {
    let base = i64::try_from(base).expect("a journal offset fits in a database sequence");
    let rows = tx.query(READ, &[&session.id, &base]).await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// Non-outcome tool evidence already recorded in `talk.messages` for a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToolEvidence {
    Failed(String),
    HasResult,
    None,
}

// Mirrors 0291_routine_quiet_drafts.sql's lateral match so retried call ids resolve to their latest call.
const TOOL_EVIDENCE: &str = "SELECT call.name,
        coalesce((result.native ->> 'failed')::boolean, false) AS failed
    FROM talk.messages AS made
        CROSS JOIN LATERAL jsonb_array_elements(made.tool_calls) WITH ORDINALITY AS c (value, n)
        CROSS JOIN LATERAL (SELECT c.value ->> 'id' AS id, c.value -> 'function' ->> 'name' AS name) AS call
        LEFT JOIN LATERAL (SELECT t.message_id, t.native FROM talk.messages AS t
            WHERE t.turn_id = $1 AND t.role = 'tool' AND t.tool_call_id = call.id
                AND t.message_id > made.message_id
                AND NOT EXISTS (SELECT FROM talk.messages AS again
                    WHERE again.turn_id = $1 AND again.role = 'assistant'
                        AND again.message_id > made.message_id AND again.message_id < t.message_id
                        AND again.tool_calls @> jsonb_build_array(jsonb_build_object('id', call.id)))
            ORDER BY t.message_id LIMIT 1) AS result ON true
    WHERE made.turn_id = $1 AND made.role = 'assistant' AND jsonb_typeof(made.tool_calls) = 'array'
        AND call.name IS DISTINCT FROM 'routine_no_update'
        AND call.name IS DISTINCT FROM 'routine_report_failure'
        AND call.name IS DISTINCT FROM 'monitor_report_reading'
        AND result.message_id IS NOT NULL
    ORDER BY failed DESC, made.message_id, c.n
    LIMIT 1";

fn safe_tool_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

pub(crate) async fn tool_evidence(
    tx: &Transaction<'_>,
    turn: Uuid,
) -> Result<ToolEvidence, StoreError> {
    let Some(row) = tx.query_opt(TOOL_EVIDENCE, &[&turn]).await? else {
        return Ok(ToolEvidence::None);
    };
    let failed: bool = row.get(1);
    if !failed {
        return Ok(ToolEvidence::HasResult);
    }
    let name: Option<&str> = row.get(0);
    let subject = match name {
        Some(n) if safe_tool_name(n) => format!("The {n} call"),
        _ => "A call".to_owned(),
    };
    Ok(ToolEvidence::Failed(format!("{subject} failed.")))
}
