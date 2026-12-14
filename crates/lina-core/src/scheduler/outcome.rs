use serde::Serialize;
use uuid::Uuid;

use super::{event, lock};
use crate::store::{AgentId, StoreError, Transaction};

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Quiet,
    Failed { reason: String },
}

const RECORD: &str = "UPDATE public.fires f SET outcome = $4, reason = $5
    FROM public.routines r
    WHERE r.routine_id = f.routine_id AND r.keeper = $1 AND r.conversation_id = $2
        AND f.turn_id = $3 AND f.outcome IS NULL AND r.job IS NULL
    RETURNING f.routine_id";

pub(crate) async fn record(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    turn: Uuid,
    outcome: &Outcome,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let (state, reason) = match outcome {
        Outcome::Quiet => ("quiet", None),
        Outcome::Failed { reason } => ("failed", Some(reason)),
    };
    let Some(row) = tx
        .query_opt(
            RECORD,
            &[&agent.as_str(), &conversation, &turn, &state, &reason],
        )
        .await?
    else {
        return Ok(false);
    };
    event(tx, row.get(0)).await?;
    Ok(true)
}
