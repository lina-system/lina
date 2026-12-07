//! The core's copy of a session's lines (docs/core/engine.md): one row of `memory.session_lines` for each line the
//! engine sent, and the message rows the lines say. A session is named by its agent and its conversation. The three
//! operations run in the caller's transaction, so a line and the rows derived from it commit together.

use serde_json::Value;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::model::Call;
use crate::store::{AgentId, StoreError, Transaction};

/// The session a line belongs to.
#[derive(Clone, Debug)]
pub struct Conversation {
    pub agent: AgentId,
    pub id: Uuid,
}

/// A message row a line says. `id` is the line's own id: with the conversation it names the row, so a line sent
/// again adds no second one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Derived {
    Assistant {
        id: String,
        content: String,
        calls: Vec<Call>,
    },
    Tool {
        id: String,
        call_id: String,
        name: String,
        content: String,
    },
}

/// The message rows of one line: an assistant message with text or tool calls, and a tool result. The person's words
/// and every other line say none: the core stores the person's words when it sends them.
pub fn derive(line: &str) -> Vec<Derived> {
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
            let calls: Vec<Call> = parts
                .iter()
                .filter(|part| part["type"] == "toolCall")
                .filter_map(|part| {
                    Some(Call {
                        id: part["id"].as_str()?.to_owned(),
                        name: part["name"].as_str()?.to_owned(),
                        arguments: part["arguments"].to_string(),
                    })
                })
                .collect();
            let content = text();
            if content.is_empty() && calls.is_empty() {
                return Vec::new();
            }
            vec![Derived::Assistant { id, content, calls }]
        }
        Some("toolResult") => {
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
            }]
        }
        _ => Vec::new(),
    }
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

/// A message row is named as the core names its own, `agent:<agent>:...`, by the conversation, the line's own id and
/// the row's place among the rows of that line, so a line can later stand behind several rows.
fn uid(agent: &AgentId, conversation: Uuid, id: &str, index: usize) -> String {
    format!(
        "agent:{}:{}:{id}:{index}",
        agent.as_str(),
        conversation.simple()
    )
}

/// The rows carry `turn`, the turn the engine wrote the lines in, when the caller runs one.
async fn derived(
    transaction: &Transaction<'_>,
    session: &Conversation,
    turn: Option<Uuid>,
    lines: &[String],
) -> Result<(), StoreError> {
    // As the core's own rows write it: the hyphenated text, which every query on the conversation filters by.
    let conversation = session.id.to_string();
    let agent = session.agent.as_str();
    for (index, row) in lines
        .iter()
        .flat_map(|line| derive(line).into_iter().enumerate())
    {
        match row {
            Derived::Assistant { id, content, calls } => {
                let calls = (!calls.is_empty()).then_some(Json(calls));
                transaction
                    .execute(
                        ASSISTANT,
                        &[
                            &uid(&session.agent, session.id, &id, index),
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
            } => {
                transaction
                    .execute(
                        TOOL,
                        &[
                            &uid(&session.agent, session.id, &id, index),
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

/// Keeps `line` after the last one, with the message rows it says, of `turn` when one runs.
pub async fn append(
    transaction: &Transaction<'_>,
    session: &Conversation,
    turn: Option<Uuid>,
    line: &str,
) -> Result<(), StoreError> {
    transaction
        .execute(APPEND, &[&session.agent.as_str(), &session.id, &line])
        .await?;
    derived(
        transaction,
        session,
        turn,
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

/// Replaces every line from `from` on with `lines`, and adds the message rows they say, of `turn` when one runs. A
/// message row already there
/// stays as it is: a rewrite never deletes or changes one. The size is checked before anything is written, which
/// leaves the rows as they were without a rollback.
pub async fn rewrite(
    transaction: &Transaction<'_>,
    session: &Conversation,
    turn: Option<Uuid>,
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
    derived(transaction, session, turn, lines).await?;
    Ok(Fit::Applied)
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

/// The lines of the session in order: what a reopened session sends before `open`.
pub async fn read(
    transaction: &Transaction<'_>,
    session: &Conversation,
) -> Result<Vec<String>, StoreError> {
    let rows = transaction.query(READ, &[&session.id]).await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}
