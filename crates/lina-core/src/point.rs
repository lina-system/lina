//! Messages that point (build 5 contract design on lina#1099): a card is an assistant message with no text that points
//! at an item, and a report in the chat is an assistant message that points at a report and holds the agent's line on
//! what the person must do. These functions are their only writer. Like crate::work, each takes the caller's
//! transaction, scoped to the conversation's agent, and the caller calls [`Store::appended`] after commit. A pointing
//! message belongs to no turn, so no model request carries it.

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::events;
use crate::store::{AgentId, Store, StoreError, Transaction};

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

const AUTHOR: &str = "SELECT reports.author($1)";

/// The report with its newest version, whose title and summary are the report's own.
const READ: &str = "SELECT r.report_id, v.title, v.summary, r.agent_id, r.goal, r.private, r.version,
        floor(extract(epoch FROM r.created_at))::bigint, floor(extract(epoch FROM r.updated_at))::bigint, v.body
    FROM reports.report r JOIN reports.report_version v ON v.report_id = r.report_id AND v.version = r.version
    WHERE r.report_id = $1";

const VERSIONS: &str =
    "SELECT version, floor(extract(epoch FROM created_at))::bigint, title, summary
    FROM reports.report_version WHERE report_id = $1 ORDER BY version";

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

/// The contract's `Report` (docs/api/work-client.yaml) with its newest version shown. Times are epoch seconds.
#[derive(Serialize)]
pub struct Report {
    id: String,
    title: String,
    summary: String,
    agent: String,
    item_id: Option<String>,
    private: bool,
    version: i32,
    #[serde(rename = "createdAt")]
    created_at: i64,
    #[serde(rename = "updatedAt")]
    updated_at: i64,
    body: String,
    #[serde(rename = "shownVersion")]
    shown_version: i32,
    versions: Vec<Version>,
}

#[derive(Serialize)]
struct Version {
    version: i32,
    at: i64,
    title: String,
    summary: String,
}

/// Inserts the card of `item` in `conversation` once: its uid, or None when the card exists, and then nothing is
/// appended.
pub async fn card(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    item: Uuid,
) -> Result<Option<String>, StoreError> {
    transaction.execute(events::LOCK, &[]).await?;
    let agent = agent(transaction, conversation).await?;
    let pointer = Pointer {
        kind: PointerKind::Item,
        id: item.to_string(),
    };
    insert(transaction, &agent, conversation, "", &pointer).await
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
    let message = insert(transaction, &agent, conversation, report.line, &pointer)
        .await?
        .expect("only a card meets messages_one_card");
    Ok(Saved {
        report: id,
        message,
    })
}

/// The report with its newest version, or None when there is no such report. Report rows carry the agent policy, so
/// it asks who wrote the report and reads it with that agent's rights.
pub async fn report(store: &Store, id: &str) -> Result<Option<Report>, StoreError> {
    let author: Option<String> = store
        .shared(async |transaction| Ok(transaction.query_one(AUTHOR, &[&id]).await?.get(0)))
        .await?;
    let Some(author) = author else {
        return Ok(None);
    };
    store
        .scoped(&AgentId::new(author), async |transaction| {
            let Some(row) = transaction.query_opt(READ, &[&id]).await? else {
                return Ok(None);
            };
            let versions = transaction
                .query(VERSIONS, &[&id])
                .await?
                .iter()
                .map(|version| Version {
                    version: version.get(0),
                    at: version.get(1),
                    title: version.get(2),
                    summary: version.get(3),
                })
                .collect();
            Ok(Some(Report {
                id: row.get(0),
                title: row.get(1),
                summary: row.get(2),
                agent: row.get(3),
                item_id: row.get(4),
                private: row.get(5),
                version: row.get(6),
                created_at: row.get(7),
                updated_at: row.get(8),
                body: row.get(9),
                shown_version: row.get(6),
                versions,
            }))
        })
        .await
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
) -> Result<Option<String>, StoreError> {
    let uid = format!("core:{}:{}", agent.as_str(), Uuid::new_v4().simple());
    let native = Json(json!({"ref": pointer}));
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
