//! Pressure and an operator drain revoke the same assignment, never the attempt.
use super::{Kind, RunId, acts, emit, lock};
use crate::nodes::MachineId;
use crate::store::{StoreError, Transaction};
use uuid::Uuid;

pub enum Reason<'a> {
    Pressure(&'a [Uuid]),
    Drain,
}

pub struct Displaced {
    pub run: Uuid,
    pub staged: Vec<Vec<u8>>,
}

pub async fn newest(
    tx: &Transaction<'_>,
    machine: MachineId,
    reason: Reason<'_>,
) -> Result<Option<Displaced>, StoreError> {
    lock(tx).await?;
    let (cause, claims) = match reason {
        Reason::Pressure(claims) => ("pressure", Some(claims)),
        Reason::Drain => ("drain", None),
    };
    const MOVE: &str = "WITH victim AS (
            SELECT r.run_id,r.claim,t.goal_id
            FROM goals.runs r JOIN goals.tasks t USING(task_id)
            WHERE r.state='running' AND r.node_id=$1 AND r.claim IS NOT NULL
              AND ($2::uuid[] IS NULL OR (r.reservation IS NOT NULL AND r.claim=ANY($2)))
              AND NOT EXISTS (SELECT FROM goals.end_reports e WHERE e.run_id=r.run_id
                              AND e.claim=r.claim AND e.state='pending')
            ORDER BY (r.started_by='person' OR coalesce(r.tool='shell',false)),r.state_at DESC,r.run_id
            LIMIT 1 FOR UPDATE OF r)
         UPDATE goals.runs r SET state='queued',state_at=now(),not_before=now()+interval '5 seconds',
            requeue_reason=$3,requeue_count=r.requeue_count+1,requeue_from=r.node_id,
            node_id=NULL,gpu=NULL,reservation=NULL,claim=NULL,lease_until=NULL,
            start_accepted=false,runtime_offer=NULL,restored_claim=NULL,resume_pins=NULL,delivered_rules=NULL
         FROM victim v WHERE r.run_id=v.run_id AND r.claim=v.claim AND r.state='running'
         RETURNING r.run_id,v.goal_id,ARRAY(SELECT DISTINCT a.sha256 FROM goals.artifacts a
            WHERE a.run_id=r.run_id AND a.commit IS NULL AND NOT a.large)";
    let Some(row) = tx.query_opt(MOVE, &[&machine.0, &claims, &cause]).await? else {
        return Ok(None);
    };
    let run = row.get(0);
    acts::started_to_unknown(tx, RunId(run)).await?;
    emit(tx, Kind::Run, run, Some(row.get(1))).await?;
    Ok(Some(Displaced {
        run,
        staged: row.get(2),
    }))
}
