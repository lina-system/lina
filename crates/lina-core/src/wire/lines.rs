//! The core's copy of a session's lines (docs/core/engine.md): one row of `memory.session_lines` for each line the
//! engine sent, and the message rows the lines say. A session is named by its agent and its conversation. The three
//! operations run in the caller's transaction, so a line and the rows derived from it commit together.

use serde_json::Value;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::model::Call;
use crate::split::{Piece, Splitter};
use crate::store::{AgentId, StoreError, Transaction};

/// The session a line belongs to.
#[derive(Clone, Debug)]
pub struct Conversation {
    pub agent: AgentId,
    pub id: Uuid,
}

/// The turn the engine writes a session's lines in, which their message rows belong to.
#[derive(Clone, Copy, Debug)]
pub struct Rows {
    pub turn: Uuid,
    /// The person opened the turn in their conversation with the agent, so a blank line between two blocks of an
    /// answer ends a bubble (crate::split), as it does on the stream.
    pub blank: bool,
    /// The session keeps no lines (crate::wire::kept::start_fresh), so the next turn of the conversation is a new
    /// session whose lines may repeat an id: the rows are named within the turn ([`named`]).
    pub fresh: bool,
}

impl Rows {
    /// The turn the row names are within, when the session keeps no lines.
    pub fn scope(&self) -> Option<Uuid> {
        self.fresh.then_some(self.turn)
    }
}

/// The id [`uid`] takes for the id [`derive`] gave, within `scope` when there is one.
pub fn named(scope: Option<Uuid>, id: &str) -> String {
    match scope {
        Some(turn) => format!("{}:{id}", turn.simple()),
        None => id.to_owned(),
    }
}

/// A message row a line says. With the conversation, `id` and `bubble` name the row (see [`uid`]), so a line sent
/// again adds no second one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Derived {
    /// One bubble of an answer. `id` is the message's `timestamp`, the number the engine's pieces name it by, else the
    /// line's own id.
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
        /// The result is an error (`isError`). The row does not keep it; the stream shows it.
        failed: bool,
    },
}

/// The message rows of one line: an assistant message with text or tool calls, and a tool result. The person's words
/// and every other line say none: the core stores the person's words when it sends them. With `blank`, an answer's
/// text is cut into bubbles as the stream cuts it (crate::split), its calls on the last; an answer with calls and no
/// bubble is one empty row. Without, the text is one row.
///
/// An answer that ended in an error says its text alone: its calls did not run, so neither they nor the results the
/// engine closes them with are rows. A retried answer asks for them again.
pub fn derive(line: &str, blank: Option<bool>) -> Vec<Derived> {
    let Ok(entry) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let (Some("message"), Some(id), Some(message)) = (
        entry["type"].as_str(),
        entry["id"].as_str(),
        entry.get("message"),
    ) else {
        return Vec::new();
    };
    let id = id.to_owned();
    let parts = message["content"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let text = || {
        let texts: Vec<&str> = match &message["content"] {
            Value::String(text) => vec![text],
            _ => parts
                .iter()
                .filter(|part| part["type"] == "text")
                .filter_map(|part| part["text"].as_str())
                .collect(),
        };
        // A NUL escaped in the JSON is a real one once decoded, and no text column holds it.
        texts.join("\n").replace('\0', "")
    };
    match message["role"].as_str() {
        Some("assistant") => {
            let failed = message["stopReason"] == "error";
            let calls: Vec<Call> = parts
                .iter()
                .filter(|part| !failed && part["type"] == "toolCall")
                .filter_map(|part| {
                    Some(Call {
                        id: part["id"].as_str()?.to_owned(),
                        name: part["name"].as_str()?.to_owned(),
                        arguments: part["arguments"].to_string(),
                    })
                })
                .collect();
            let id = message["timestamp"]
                .as_u64()
                .map_or(id, |timestamp| timestamp.to_string());
            let content = text();
            let mut bubbles = match blank {
                Some(blank) => bubbles(&content, blank, !calls.is_empty()),
                None if content.is_empty() => Vec::new(),
                None => vec![content],
            };
            if bubbles.is_empty() {
                if calls.is_empty() {
                    return Vec::new();
                }
                bubbles.push(String::new());
            }
            let last = bubbles.len() - 1;
            bubbles
                .into_iter()
                .enumerate()
                .map(|(bubble, content)| Derived::Assistant {
                    id: id.clone(),
                    bubble,
                    content,
                    calls: if bubble == last {
                        calls.clone()
                    } else {
                        Vec::new()
                    },
                })
                .collect()
        }
        Some("toolResult") => {
            if message["details"]["source"] == "assistant_stop_error" {
                return Vec::new();
            }
            let (Some(call_id), Some(name)) =
                (message["toolCallId"].as_str(), message["toolName"].as_str())
            else {
                return Vec::new();
            };
            vec![Derived::Tool {
                id,
                call_id: call_id.to_owned(),
                name: name.to_owned(),
                content: text(),
                failed: message["isError"].as_bool().unwrap_or(false),
            }]
        }
        _ => Vec::new(),
    }
}

/// The bubbles the stream cuts `text` into, fed whole.
fn bubbles(text: &str, blank: bool, calls: bool) -> Vec<String> {
    let mut splitter = Splitter::new(blank);
    let mut pieces = splitter.push(text);
    pieces.extend(splitter.finish(calls));
    let mut bubbles: Vec<String> = Vec::new();
    for piece in pieces {
        match piece {
            Piece::Start => bubbles.push(String::new()),
            Piece::Text(text) => bubbles
                .last_mut()
                .expect("the splitter starts a bubble before its text")
                .push_str(&text),
        }
    }
    bubbles
}

const COUNT: &str =
    "SELECT count(*), coalesce(sum(octet_length(line) + 1) FILTER (WHERE seq < $2), 0)::bigint
    FROM memory.session_lines WHERE conversation_id = $1";

const APPEND: &str = "INSERT INTO memory.session_lines (agent_id, conversation_id, seq, line)
    VALUES ($1, $2, (SELECT coalesce(max(seq) + 1, 0) FROM memory.session_lines WHERE conversation_id = $2), $3)";

const TRUNCATE: &str = "DELETE FROM memory.session_lines WHERE conversation_id = $1 AND seq >= $2";

const INSERT: &str = "INSERT INTO memory.session_lines (agent_id, conversation_id, seq, line)
    SELECT $1, $2, $3 + t.n - 1, t.line FROM unnest($4::text[]) WITH ORDINALITY AS t(line, n)";

const SEED: &str = "INSERT INTO memory.session_lines (agent_id, conversation_id, seq, line)
    SELECT $1, $2, t.n - 1, t.line FROM unnest($3::text[]) WITH ORDINALITY AS t(line, n)
    WHERE NOT EXISTS (SELECT FROM memory.session_lines WHERE conversation_id = $2)";

const READ: &str = "SELECT line FROM memory.session_lines WHERE conversation_id = $1 ORDER BY seq";

const ASSISTANT: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, scope, content, content_sha256, ts, tool_calls)
    VALUES ($1, 'agent', $2, $3, $3, $6, 'assistant', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(),
            $5)
    ON CONFLICT (uid) DO NOTHING";

const TOOL: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, scope, content, content_sha256, ts, tool_call_id, tool_name)
    VALUES ($1, 'agent', $2, $3, $3, $7, 'tool', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(),
            $5, $6)
    ON CONFLICT (uid) DO NOTHING";

/// A message row is named as the core names its own, `agent:<agent>:...`, by the conversation, the id [`derive`] gives
/// it and its place among the rows of that id: an answer's bubble, from 0. The stream names a bubble the same way
/// before its line is written (crate::talk::run).
pub fn uid(agent: &AgentId, conversation: Uuid, id: &str, index: usize) -> String {
    format!(
        "agent:{}:{}:{id}:{index}",
        agent.as_str(),
        conversation.simple()
    )
}

/// The rows carry the turn the engine wrote the lines in, when the caller runs one.
pub(crate) async fn derived(
    transaction: &Transaction<'_>,
    session: &Conversation,
    rows: Option<Rows>,
    lines: &[String],
) -> Result<(), StoreError> {
    // As the core's own rows write it: the hyphenated text, which every query on the conversation filters by.
    let conversation = session.id.to_string();
    let agent = session.agent.as_str();
    let turn = rows.map(|rows| rows.turn);
    let blank = rows.map(|rows| rows.blank);
    let scope = rows.and_then(|rows| rows.scope());
    for row in lines.iter().flat_map(|line| derive(line, blank)) {
        match row {
            Derived::Assistant {
                id,
                bubble,
                content,
                calls,
            } => {
                let calls = (!calls.is_empty()).then_some(Json(calls));
                transaction
                    .execute(
                        ASSISTANT,
                        &[
                            &uid(&session.agent, session.id, &named(scope, &id), bubble),
                            &agent,
                            &conversation,
                            &content,
                            &calls,
                            &turn,
                        ],
                    )
                    .await?;
            }
            Derived::Tool {
                id,
                call_id,
                name,
                content,
                failed: _,
            } => {
                transaction
                    .execute(
                        TOOL,
                        &[
                            &uid(&session.agent, session.id, &named(scope, &id), 0),
                            &agent,
                            &conversation,
                            &content,
                            &call_id,
                            &name,
                            &turn,
                        ],
                    )
                    .await?;
            }
        }
    }
    Ok(())
}

/// Keeps `line` after the last one, with the message rows it says, of the turn when one runs.
pub async fn append(
    transaction: &Transaction<'_>,
    session: &Conversation,
    rows: Option<Rows>,
    line: &str,
) -> Result<(), StoreError> {
    transaction
        .execute(APPEND, &[&session.agent.as_str(), &session.id, &line])
        .await?;
    derived(
        transaction,
        session,
        rows,
        std::slice::from_ref(&line.to_owned()),
    )
    .await
}

/// Whether a `rewrite` was applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    Applied,
    /// `from` is beyond the lines held, or the session after the change would not be `size` bytes. Nothing changed.
    Size,
}

/// Replaces every line from `from` on with `lines`, and adds the message rows they say, of the turn when one runs. A
/// message row already there stays as it is: a rewrite never deletes or changes one. The size is checked before
/// anything is written, which leaves the rows as they were without a rollback.
pub async fn rewrite(
    transaction: &Transaction<'_>,
    session: &Conversation,
    rows: Option<Rows>,
    from: u64,
    lines: &[String],
    size: u64,
) -> Result<Fit, StoreError> {
    let Ok(from) = i64::try_from(from) else {
        return Ok(Fit::Size);
    };
    let held = transaction.query_one(COUNT, &[&session.id, &from]).await?;
    let (count, kept): (i64, i64) = (held.get(0), held.get(1));
    let added: u64 = lines.iter().map(|line| line.len() as u64 + 1).sum();
    if from > count
        || u64::try_from(kept)
            .ok()
            .and_then(|kept| kept.checked_add(added))
            != Some(size)
    {
        return Ok(Fit::Size);
    }
    transaction.execute(TRUNCATE, &[&session.id, &from]).await?;
    transaction
        .execute(
            INSERT,
            &[&session.agent.as_str(), &session.id, &from, &lines],
        )
        .await?;
    derived(transaction, session, rows, lines).await?;
    Ok(Fit::Applied)
}

/// Keeps `lines` after the last one. Like [`seed`] it adds no message row: they say messages whose rows are already
/// there, that the session lacks (crate::talk::run::carry).
pub(crate) async fn carry(
    transaction: &Transaction<'_>,
    session: &Conversation,
    lines: &[String],
) -> Result<(), StoreError> {
    for line in lines {
        transaction
            .execute(APPEND, &[&session.agent.as_str(), &session.id, line])
            .await?;
    }
    Ok(())
}

/// Writes `lines` as the whole session when it has no line yet. Unlike [`append`] and [`rewrite`] it adds no message
/// row: these are the lines of a conversation from before the engine, whose message rows are already there, and a
/// row derived again would be a second copy under a new uid. False, with nothing written, when the session has a line.
pub async fn seed(
    transaction: &Transaction<'_>,
    session: &Conversation,
    lines: &[String],
) -> Result<bool, StoreError> {
    let written = transaction
        .execute(SEED, &[&session.agent.as_str(), &session.id, &lines])
        .await?;
    Ok(written > 0)
}

/// Makes `lines` the whole session, in place of every line it held. Like [`seed`] it adds no message row: the lines are
/// the core's own image of rows that are already there (crate::talk::compact).
pub async fn replace(
    transaction: &Transaction<'_>,
    session: &Conversation,
    lines: &[String],
) -> Result<(), StoreError> {
    transaction
        .execute(TRUNCATE, &[&session.id, &0_i64])
        .await?;
    transaction
        .execute(
            INSERT,
            &[&session.agent.as_str(), &session.id, &0_i64, &lines],
        )
        .await?;
    Ok(())
}

/// How many lines the session holds.
pub(crate) async fn count(
    transaction: &Transaction<'_>,
    session: &Conversation,
) -> Result<usize, StoreError> {
    let row = transaction.query_one(COUNT, &[&session.id, &0_i64]).await?;
    Ok(usize::try_from(row.get::<_, i64>(0)).expect("a count is not negative"))
}

/// The lines of the session in order: what a reopened session sends before `open`.
pub async fn read(
    transaction: &Transaction<'_>,
    session: &Conversation,
) -> Result<Vec<String>, StoreError> {
    let rows = transaction.query(READ, &[&session.id]).await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}
