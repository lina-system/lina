//! Stored one-shot and lasting approval grants in `permissions.call_grants`.

use uuid::Uuid;

use crate::store::{AgentId, StoreError, Transaction};

const GRANT: &str =
    "INSERT INTO permissions.call_grants (agent_id, conversation_id, content_version, summary)
    VALUES ($1, $2, $3, $4)
    ON CONFLICT (conversation_id, content_version)
        DO UPDATE SET summary = excluded.summary, granted_at = now(), used_at = NULL";
const TAKE: &str = "UPDATE permissions.call_grants SET used_at = now()
    WHERE conversation_id = $1 AND content_version = $2 AND summary = $3 AND used_at IS NULL";
const LASTS: &str = "SELECT count(*) FROM permissions.call_grants WHERE conversation_id = $1 AND content_version = ANY($2)";

pub async fn grant(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conv: Uuid,
    version: &str,
    summary: &str,
) -> Result<(), StoreError> {
    tx.execute(GRANT, &[&agent.as_str(), &conv, &version, &summary])
        .await?;
    Ok(())
}

/// Consumes a grant only when the current summary matches what the person approved.
pub async fn take(
    tx: &Transaction<'_>,
    conv: Uuid,
    version: &str,
    summary: &str,
) -> Result<bool, StoreError> {
    Ok(tx.execute(TAKE, &[&conv, &version, &summary]).await? == 1)
}

/// Lasting grants are never marked used and hold for the whole conversation.
pub async fn lasts(tx: &Transaction<'_>, conv: Uuid, keys: &[String]) -> Result<bool, StoreError> {
    let found: i64 = tx.query_one(LASTS, &[&conv, &keys]).await?.get(0);
    Ok(usize::try_from(found).is_ok_and(|n| n == keys.len()))
}
