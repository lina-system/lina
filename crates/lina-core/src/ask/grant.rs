//! The approvals the person gave on a question's to-do, as rows of `memory.call_grants`, so that a call asked about in
//! one engine process runs in a later one, after a restart too. A grant lets its call through once and is never
//! deleted: taking it marks it used.

use uuid::Uuid;

use crate::store::{AgentId, StoreError, Transaction};

/// A later approve of the same call gives it again, for the summary that to-do showed.
const GRANT: &str =
    "INSERT INTO memory.call_grants (agent_id, conversation_id, content_version, summary)
    VALUES ($1, $2, $3, $4)
    ON CONFLICT (conversation_id, content_version)
        DO UPDATE SET summary = excluded.summary, granted_at = now(), used_at = NULL";

const TAKE: &str = "UPDATE memory.call_grants SET used_at = now()
    WHERE conversation_id = $1 AND content_version = $2 AND summary = $3 AND used_at IS NULL";

/// Lets the call of `conversation` with `content_version` run once without asking, while its summary is `summary`,
/// the one the person approved on its to-do.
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

/// Uses up the grant of this call when there is one for the summary its question shows now: a summary may say what
/// the call finds, as a write says create or overwrite, and the person approved what they saw.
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

const LASTS: &str = "SELECT count(*) FROM memory.call_grants WHERE conversation_id = $1 AND content_version = ANY($2)";

/// Whether the person gave every grant of `keys` (crate::policy::lasting_keys) in this conversation. They are not used
/// up: they last until the conversation ends.
pub async fn lasts(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    keys: &[String],
) -> Result<bool, StoreError> {
    let found: i64 = transaction
        .query_one(LASTS, &[&conversation, &keys])
        .await?
        .get(0);
    Ok(usize::try_from(found).is_ok_and(|found| found == keys.len()))
}
