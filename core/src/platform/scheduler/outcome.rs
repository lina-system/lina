use serde::Serialize;
use uuid::Uuid;

use super::{event, lock};
use crate::store::{AgentId, StoreError, Transaction};

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Quiet,
    SkippedByCheck,
    Reported,
    Failed { reason: String },
}

/// What a routine turn's report did to its run.
pub enum Recorded {
    Taken,
    /// A quiet request after a failure: the draft stays hidden and the failure stands.
    Hidden,
    /// The turn has no run to report on, or the run already has this kind of report.
    Refused,
}

/// A quiet request hides the run's draft. The result is settled when the turn ends (talk.routine_settle, 0291).
const ASK_QUIET: &str = "UPDATE public.fires f SET quiet = true
    FROM public.routines r
    WHERE r.routine_id = f.routine_id AND r.keeper = $1 AND r.conversation_id = $2
        AND f.turn_id = $3 AND NOT f.quiet AND r.job IS NULL
    RETURNING f.routine_id, f.outcome IS NULL";
const FAIL: &str = "UPDATE public.fires f SET outcome = 'failed', reason = $4
    FROM public.routines r
    WHERE r.routine_id = f.routine_id AND r.keeper = $1 AND r.conversation_id = $2
        AND f.turn_id = $3 AND f.outcome IS NULL AND f.reading_crossed IS DISTINCT FROM true AND r.job IS NULL
    RETURNING f.routine_id, true";

pub async fn record(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    turn: Uuid,
    outcome: &Outcome,
) -> Result<Recorded, StoreError> {
    lock(tx).await?;
    let agent = agent.as_str();
    let row = match outcome {
        Outcome::SkippedByCheck | Outcome::Reported => return Ok(Recorded::Refused),
        Outcome::Quiet => {
            if crate::talk::is_promised_report_turn(tx, turn).await? {
                return Ok(Recorded::Refused);
            }
            tx.query_opt(ASK_QUIET, &[&agent, &conversation, &turn])
                .await?
        }
        Outcome::Failed { reason } => {
            tx.query_opt(FAIL, &[&agent, &conversation, &turn, reason])
                .await?
        }
    };
    let Some(row) = row else {
        return Ok(Recorded::Refused);
    };
    event(tx, row.get(0)).await?;
    Ok(if row.get(1) {
        Recorded::Taken
    } else {
        Recorded::Hidden
    })
}
