//! What a person corrected about how an agent read or did something, one row of `memory.corrections` each. The row
//! policy of the table keeps every agent to its own rows.

use serde_json::Value;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::store::{StoreError, Transaction};

pub(crate) async fn declined(
    tx: &Transaction<'_>,
    conversation: Uuid,
    decision: i64,
    approval: Option<&Value>,
    what: &str,
) -> Result<(), StoreError> {
    let card = approval.unwrap_or(&Value::Null);
    let action = card["code"].as_str().unwrap_or("approval");
    let target = card["target"].as_str().unwrap_or(what);
    tx.execute("INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, decision_id, about, detail)
        VALUES (gen_random_uuid(), public.lina_current_agent(), $1, $2, 'card', $3)",
        &[&conversation, &decision, &Json(serde_json::json!({"action":action,"target":target}))]).await?;
    Ok(())
}

const RESORT: &str = "UPDATE memory.corrections SET detail = jsonb_set(detail, '{to}', $2::jsonb)
    WHERE about = 'sorting' AND message_uid = ANY($1)";

const SORTING: &str = "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail)
    VALUES (gen_random_uuid(), public.lina_current_agent(), $1, $2, $3, 'sorting', $4)";

const AREA: &str = "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail)
    VALUES (gen_random_uuid(), public.lina_current_agent(), $1, $2, $3, 'work', $4)
    ON CONFLICT (agent_id, message_uid) WHERE about = 'work'
    DO UPDATE SET detail = memory.corrections.detail || excluded.detail";

const STYLE: &str = "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail, reason)
    VALUES (gen_random_uuid(), public.lina_current_agent(), $1, $2, $3, 'style', $4, $5)
    ON CONFLICT (agent_id, message_uid) WHERE about = 'style'
    DO UPDATE SET detail = memory.corrections.detail || excluded.detail,
                  reason = CASE WHEN btrim(excluded.reason) <> '' THEN excluded.reason ELSE memory.corrections.reason END
    RETURNING correction_id";

const RECENT: &str = "SELECT correction_id::text, said, detail FROM memory.corrections
    WHERE about = 'sorting' ORDER BY at DESC, correction_id DESC LIMIT 5";

/// A correction of how a request was sorted.
pub(crate) struct Sorting {
    pub id: String,
    pub said: String,
    pub detail: Value,
}

/// Changes what the person meant in the correction one of `messages` holds. False when none holds one.
pub(crate) async fn resort(
    tx: &Transaction<'_>,
    messages: &[String],
    to: &Value,
) -> Result<bool, StoreError> {
    Ok(tx.execute(RESORT, &[&messages, &Json(to)]).await? > 0)
}

pub(crate) async fn add_sorting(
    tx: &Transaction<'_>,
    conversation: Uuid,
    message: &str,
    said: &str,
    detail: &Value,
) -> Result<(), StoreError> {
    tx.execute(SORTING, &[&conversation, &message, &said, &Json(detail)])
        .await?;
    Ok(())
}

/// Records an intent correction written to an area's Brain page under `about = 'work'`, merging
/// area metadata into any existing row for the same owner message.
pub(crate) async fn add_area(
    tx: &Transaction<'_>,
    conversation: Uuid,
    message: &str,
    said: &str,
    detail: &Value,
) -> Result<(), StoreError> {
    tx.execute(AREA, &[&conversation, &message, &said, &Json(detail)])
        .await?;
    Ok(())
}

/// Records a correction of how the agent talked under `about = 'style'` and returns its id.
pub(crate) async fn add_style(
    tx: &Transaction<'_>,
    conversation: Uuid,
    message: &str,
    said: &str,
    detail: &Value,
    reason: &str,
) -> Result<Uuid, StoreError> {
    let row = tx
        .query_one(
            STYLE,
            &[&conversation, &message, &said, &Json(detail), &reason],
        )
        .await?;
    Ok(row.get(0))
}

/// The agent's five newest corrections of sorting, newest first.
pub(crate) async fn recent_sorting(tx: &Transaction<'_>) -> Result<Vec<Sorting>, StoreError> {
    let rows = tx.query(RECENT, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| {
            let Json(detail) = row.get(2);
            Sorting {
                id: row.get(0),
                said: row.get(1),
                detail,
            }
        })
        .collect())
}
