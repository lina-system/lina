//! Messages that point (build 5 contract design on lina#1099): a card is an assistant message with no text that points
//! at an item, and a report in the chat is an assistant message that points at a report and holds the agent's line on
//! what the person must do. These functions are their only writer. Like crate::work, each takes the caller's
//! transaction, scoped to the conversation's agent, and the store wakes the events sockets after it. A pointing message
//! belongs to no turn, so no model request carries it.

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::events;
use crate::store::{AgentId, StoreError, Transaction};

const AGENT: &str = "SELECT agent_id FROM memory.conversations WHERE conversation_id = $1";

/// A second card for one item in one conversation meets messages_one_card and inserts nothing. The source is core
/// because the Python text collection and the agent rename take rows of source agent with no turn, and a pointing
/// message has no state.db to hold it.
const MESSAGE: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, role, scope,
                                 content, content_sha256, ts, native)
    VALUES ($1, 'core', $2, $3, $3, 'assistant', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(),
            $5)
    ON CONFLICT DO NOTHING";

const REPORT: &str = "INSERT INTO reports.report (report_id, agent_id, title, summary, goal)
    VALUES ($1, $2, $3, $4, $5)";

const VERSION: &str =
    "INSERT INTO reports.report_version (report_id, version, agent_id, title, summary, body, session_id)
    VALUES ($1, 1, $2, $3, $4, $5, $6)";

const CREATED: &str =
    "INSERT INTO memory.events (source, kind, id) VALUES ('reports', 'created', $1)";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PointerKind {
    Item,
    Report,
}

/// What a message points at: the contract's `MessageRef`, stored under the message's `native.ref`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pointer {
    pub kind: PointerKind,
    pub id: String,
}

pub struct NewReport<'a> {
    pub title: &'a str,
    pub summary: &'a str,
    /// Markdown.
    pub body: &'a str,
    /// The agent's line on what the person must do; the pointing message's content.
    pub line: &'a str,
    pub item: Option<Uuid>,
}

/// A saved report's id and the uid of the message that points at it.
pub struct Saved {
    pub report: String,
    pub message: String,
}

/// Inserts the card of `item` in `conversation` once: its uid, or None when the card exists, and then nothing is
/// appended.
pub async fn card(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    item: Uuid,
) -> Result<Option<String>, StoreError> {
    card_of(transaction, conversation, item, None).await
}

/// [`card`] for a call of the turn `asked_in`. The message keeps the turn, so the history lists the card in that
/// turn's place: on the engine the card is stored before the answer that carries the call, and would otherwise sort
/// before the person's message (crate::talk::history).
pub async fn card_asked_in(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    item: Uuid,
    asked_in: Uuid,
) -> Result<Option<String>, StoreError> {
    card_of(transaction, conversation, item, Some(asked_in)).await
}

async fn card_of(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    item: Uuid,
    asked_in: Option<Uuid>,
) -> Result<Option<String>, StoreError> {
    transaction.execute(events::LOCK, &[]).await?;
    let agent = agent(transaction, conversation).await?;
    let pointer = Pointer {
        kind: PointerKind::Item,
        id: item.to_string(),
    };
    insert(transaction, &agent, conversation, "", &pointer, asked_in).await
}

/// Writes a new report, its first version, the message in `conversation` that points at it, and their events.
pub async fn report_save(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    report: &NewReport<'_>,
) -> Result<Saved, StoreError> {
    transaction.execute(events::LOCK, &[]).await?;
    let agent = agent(transaction, conversation).await?;
    let id = format!("rep_{}", &Uuid::new_v4().simple().to_string()[..12]);
    let item = report.item.map(|item| item.to_string());
    transaction
        .execute(
            REPORT,
            &[&id, &agent.as_str(), &report.title, &report.summary, &item],
        )
        .await?;
    transaction
        .execute(
            VERSION,
            &[
                &id,
                &agent.as_str(),
                &report.title,
                &report.summary,
                &report.body,
                &conversation.to_string(),
            ],
        )
        .await?;
    transaction.execute(CREATED, &[&id]).await?;
    let pointer = Pointer {
        kind: PointerKind::Report,
        id: id.clone(),
    };
    let message = insert(
        transaction,
        &agent,
        conversation,
        report.line,
        &pointer,
        None,
    )
    .await?
    .expect("only a card meets messages_one_card");
    Ok(Saved {
        report: id,
        message,
    })
}

async fn agent(transaction: &Transaction<'_>, conversation: Uuid) -> Result<AgentId, StoreError> {
    let row = transaction.query_one(AGENT, &[&conversation]).await?;
    Ok(AgentId::new(row.get::<_, String>(0)))
}

/// Inserts one pointing message and appends its talk event: its uid, or None when the store already holds it.
async fn insert(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    content: &str,
    pointer: &Pointer,
    asked_in: Option<Uuid>,
) -> Result<Option<String>, StoreError> {
    let uid = format!("core:{}:{}", agent.as_str(), Uuid::new_v4().simple());
    let mut native = json!({"ref": pointer});
    if let Some(turn) = asked_in {
        native["asked_in"] = json!(turn);
    }
    let native = Json(native);
    let inserted = transaction
        .execute(
            MESSAGE,
            &[
                &uid,
                &agent.as_str(),
                &conversation.to_string(),
                &content,
                &native,
            ],
        )
        .await?;
    if inserted == 0 {
        return Ok(None);
    }
    events::append(transaction, agent).await?;
    Ok(Some(uid))
}
