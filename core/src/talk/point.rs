//! Messages that point (lina#1099): item cards and report messages.
//! A pointing message belongs to no turn, so no model request carries it.

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::picture::Picture;
use crate::outgoing::{self, NewOutgoing, OutgoingError};
use crate::store::{AgentId, StoreError, Transaction};
use crate::{events, goals};

const AGENT: &str = "SELECT agent_id FROM talk.conversations WHERE conversation_id = $1";
// Source is `core` because a pointing message belongs to no turn; ON CONFLICT handles messages_one_card.
const MESSAGE: &str = "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content, content_sha256, ts, native)
    VALUES ($1, 'core', $2, $3, $3, 'assistant', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(), $5) ON CONFLICT DO NOTHING";
const REPORT: &str = "INSERT INTO goals.reports (report_id, agent_id, title, summary, goal) VALUES ($1, $2, $3, $4, $5)";
const VERSION: &str = "INSERT INTO goals.report_versions (report_id, version, agent_id, title, summary, body, session_id) VALUES ($1, 1, $2, $3, $4, $5, $6)";
const CREATED: &str =
    "INSERT INTO public.events (source, kind, id) VALUES ('reports', 'created', $1)";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PointerKind {
    Item,
    Report,
    View,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pointer {
    pub kind: PointerKind,
    pub id: String,
    /// A view's title when its card was written. The card opens the view as it is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl Pointer {
    pub fn to(kind: PointerKind, id: String) -> Self {
        Self {
            kind,
            id,
            title: None,
        }
    }
}

pub struct NewReport<'a> {
    pub title: &'a str,
    pub summary: &'a str,
    pub body: &'a str,
    pub images: &'a [Picture],
    pub line: &'a str,
    pub item: Option<Uuid>,
}

pub struct Saved {
    pub report: String,
    pub message: String,
}

pub async fn card(
    tx: &Transaction<'_>,
    conversation: Uuid,
    item: Uuid,
    label: Option<&str>,
) -> Result<Option<String>, StoreError> {
    card_of(tx, conversation, item, None, label).await
}

/// [`card`] for a call of turn `asked_in`, preserving sort order before the person's message (crate::talk::history).
pub async fn card_asked_in(
    tx: &Transaction<'_>,
    conversation: Uuid,
    item: Uuid,
    asked_in: Uuid,
    label: Option<&str>,
) -> Result<Option<String>, StoreError> {
    card_of(tx, conversation, item, Some(asked_in), label).await
}

async fn card_of(
    tx: &Transaction<'_>,
    conv: Uuid,
    item: Uuid,
    asked_in: Option<Uuid>,
    label: Option<&str>,
) -> Result<Option<String>, StoreError> {
    let agent = lock_and_agent(tx, conv).await?;
    let ptr = Pointer::to(PointerKind::Item, item.to_string());
    insert(tx, &agent, conv, "", &ptr, asked_in, label).await
}

pub fn new_report_id() -> String {
    format!("rep_{}", &Uuid::new_v4().simple().to_string()[..12])
}

pub async fn report_save(
    tx: &Transaction<'_>,
    conversation: Uuid,
    report: &NewReport<'_>,
) -> Result<Saved, StoreError> {
    let id = new_report_id();
    report_save_with_id(tx, conversation, &id, report).await
}

pub async fn report_save_with_id(
    tx: &Transaction<'_>,
    conversation: Uuid,
    id: &str,
    report: &NewReport<'_>,
) -> Result<Saved, StoreError> {
    let agent = lock_and_agent(tx, conversation).await?;
    let id = id.to_owned();
    let (a, conv, item) = (
        agent.as_str(),
        conversation.to_string(),
        report.item.map(|i| i.to_string()),
    );
    tx.execute(REPORT, &[&id, &a, &report.title, &report.summary, &item])
        .await?;
    tx.execute(
        VERSION,
        &[&id, &a, &report.title, &report.summary, &report.body, &conv],
    )
    .await?;
    for (position, image) in (0_i32..).zip(report.images) {
        goals::report_image_add(tx, &id, &agent, position, image.media, &image.bytes).await?;
    }
    tx.execute(CREATED, &[&id]).await?;
    let once_key = format!("report:{id}");
    let out = outgoing::record(
        tx,
        NewOutgoing {
            agent: a,
            kind: outgoing::Kind::Report,
            purpose: Some(outgoing::Purpose::Answer),
            item_kind: Some("report"),
            item_id: Some(&id),
            title: report.title,
            body: report.summary,
            attention: None,
            due_at: None,
            deliver_after: None,
            once_key: Some(&once_key),
            blocking: false,
            irreversible_loss_on_wait: false,
            monitor_exceeded: false,
            failed_or_stopped_run: false,
        },
        outgoing::now_utc(),
        "UTC",
    )
    .await;
    if let Err(OutgoingError::Store(err)) = out {
        return Err(err);
    }
    let ptr = Pointer::to(PointerKind::Report, id.clone());
    let message = insert(tx, &agent, conversation, report.line, &ptr, None, None)
        .await?
        .expect("only a card meets messages_one_card");
    Ok(Saved {
        report: id,
        message,
    })
}

/// A message that points at a view (lina#26), with the agent's line on what the view is for.
pub async fn view_card(
    tx: &Transaction<'_>,
    conversation: Uuid,
    view: &str,
    title: &str,
    line: &str,
) -> Result<(String, Pointer), StoreError> {
    let agent = lock_and_agent(tx, conversation).await?;
    let ptr = Pointer {
        kind: PointerKind::View,
        id: view.to_owned(),
        title: Some(title.to_owned()),
    };
    let message = insert(tx, &agent, conversation, line, &ptr, None, None)
        .await?
        .expect("only a card of an item meets messages_one_card");
    Ok((message, ptr))
}

async fn lock_and_agent(tx: &Transaction<'_>, conv: Uuid) -> Result<AgentId, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    Ok(AgentId::new(
        tx.query_one(AGENT, &[&conv]).await?.get::<_, String>(0),
    ))
}

async fn insert(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conv: Uuid,
    content: &str,
    pointer: &Pointer,
    asked_in: Option<Uuid>,
    label: Option<&str>,
) -> Result<Option<String>, StoreError> {
    let uid = format!("core:{}:{}", agent.as_str(), Uuid::new_v4().simple());
    let mut native = json!({"ref": pointer});
    if let Some(turn) = asked_in {
        native["asked_in"] = json!(turn);
    }
    if let Some(label) = label {
        native["kind_label"] = json!(label);
    }
    let inserted = tx
        .execute(
            MESSAGE,
            &[
                &uid,
                &agent.as_str(),
                &conv.to_string(),
                &content,
                &Json(native),
            ],
        )
        .await?;
    if inserted == 0 {
        return Ok(None);
    }
    events::append(tx, agent).await?;
    Ok(Some(uid))
}
