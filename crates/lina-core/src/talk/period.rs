use super::{CONVERSATION, Turn};
use crate::store::{AgentId, StoreError, Transaction};
use uuid::Uuid;

pub(crate) async fn app_matches(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: Uuid,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_opt(CONVERSATION, &[&agent.as_str()])
        .await?
        .is_some_and(|r| r.get::<_, Uuid>(0) == id))
}

pub(crate) async fn lock_queued(tx: &Transaction<'_>, turn: &Turn) -> Result<bool, StoreError> {
    let sql = "SELECT FROM talk.turns WHERE turn_id=$1 AND state='queued' AND agent_id=$2 AND conversation_id=$3 FOR UPDATE";
    Ok(tx
        .query_opt(sql, &[&turn.id, &turn.agent.as_str(), &turn.conversation])
        .await?
        .is_some())
}

pub(crate) async fn lock_idle(
    tx: &Transaction<'_>,
    conversation: Uuid,
) -> Result<bool, StoreError> {
    let free = "SELECT FROM talk.conversations c WHERE c.conversation_id=$1 AND NOT EXISTS (SELECT FROM talk.turns t WHERE t.conversation_id=c.conversation_id AND t.state IN ('running','queued')) FOR UPDATE SKIP LOCKED";

    Ok(tx.query_opt(free, &[&conversation]).await?.is_some())
}
