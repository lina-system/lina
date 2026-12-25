//! Messages that point (lina#1099): item cards and report messages.
//! A pointing message belongs to no turn, so no model request carries it.

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::events;
use crate::store::{AgentId, StoreError, Transaction};

const AGENT: &str = "SELECT agent_id FROM talk.conversations WHERE conversation_id = $1";
// Source is `core` because a pointing message belongs to no turn; ON CONFLICT handles messages_one_card.
const MESSAGE: &str = "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content, content_sha256, ts, native)
    VALUES ($1, 'core', $2, $3, $3, 'assistant', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(), $5) ON CONFLICT DO NOTHING";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PointerKind {
    Item,
    Report,
    View,
    Monitor,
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

/// Posts the pointing message that links a report saved in turn `asked_in` into `conversation`.
pub async fn report_message(
    tx: &Transaction<'_>,
    conversation: Uuid,
    asked_in: Uuid,
    report_id: &str,
    line: &str,
) -> Result<String, StoreError> {
    let agent = lock_and_agent(tx, conversation).await?;
    let ptr = Pointer::to(PointerKind::Report, report_id.to_owned());
    Ok(
        insert(tx, &agent, conversation, line, &ptr, Some(asked_in), None)
            .await?
            .expect("only a card meets messages_one_card"),
    )
}

/// A message of turn `asked_in` that points at a view (lina#26), with the agent's line on what the view is for.
pub async fn view_card(
    tx: &Transaction<'_>,
    conversation: Uuid,
    asked_in: Uuid,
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
    let message = insert(tx, &agent, conversation, line, &ptr, Some(asked_in), None)
        .await?
        .expect("only a card of an item meets messages_one_card");
    Ok((message, ptr))
}

/// Posts the single crossing card for a structured monitor into its original conversation (lina#148).
/// Protected by `talk.messages_one_monitor_card`; returns `None` when a card already exists.
pub async fn monitor_card(
    tx: &Transaction<'_>,
    conversation: Uuid,
    routine_id: Uuid,
    name: &str,
    line: &str,
) -> Result<Option<String>, StoreError> {
    let agent = lock_and_agent(tx, conversation).await?;
    let ptr = Pointer {
        kind: PointerKind::Monitor,
        id: routine_id.to_string(),
        title: Some(name.to_owned()),
    };
    insert(tx, &agent, conversation, line, &ptr, None, None).await
}

/// Posts a single turnless core-worded message under a deterministic `uid` (lina#1772).
/// Returns `true` when inserted, `false` if already present.
pub async fn core_note(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    uid: &str,
    content: &str,
) -> Result<bool, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    let inserted = tx
        .execute(
            MESSAGE,
            &[
                &uid,
                &agent.as_str(),
                &conversation.to_string(),
                &content,
                &Json(json!({})),
            ],
        )
        .await?;
    if inserted == 0 {
        return Ok(false);
    }
    events::append(tx, agent).await?;
    Ok(true)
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
