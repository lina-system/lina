//! Stored one-shot and lasting approval grants in `memory.call_grants`.

use uuid::Uuid;

use crate::store::{AgentId, StoreError, Transaction};

const GRANT: &str =
    "INSERT INTO memory.call_grants (agent_id, conversation_id, content_version, summary)
    VALUES ($1, $2, $3, $4)
    ON CONFLICT (conversation_id, content_version)
        DO UPDATE SET summary = excluded.summary, granted_at = now(), used_at = NULL";
const TAKE: &str = "UPDATE memory.call_grants SET used_at = now()
    WHERE conversation_id = $1 AND content_version = $2 AND summary = $3 AND used_at IS NULL";
const LASTS: &str = "SELECT count(*) FROM memory.call_grants WHERE conversation_id = $1 AND content_version = ANY($2)";

pub async fn grant(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    content_version: &str,
    summary: &str,
) -> Result<(), StoreError> {
    transaction
        .execute(
            GRANT,
            &[&agent.as_str(), &conversation, &content_version, &summary],
        )
        .await?;
    Ok(())
}

/// Consumes a grant only when the current summary matches what the person approved.
pub async fn take(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    content_version: &str,
    summary: &str,
) -> Result<bool, StoreError> {
    Ok(transaction
        .execute(TAKE, &[&conversation, &content_version, &summary])
        .await?
        == 1)
}

/// Lasting grants are never marked used and hold for the whole conversation.
pub async fn lasts(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    keys: &[String],
) -> Result<bool, StoreError> {
    let found: i64 = transaction
        .query_one(LASTS, &[&conversation, &keys])
        .await?
        .get(0);
    Ok(usize::try_from(found).is_ok_and(|n| n == keys.len()))
}
