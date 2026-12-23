//! What the store records of one time a routine was due (lina#1764), for the `recorded_failure` tool: codes and
//! references. A failure's reason in words stays in its row; the read only says that there is one. A time names the turn
//! it queued, and no other time.

use std::time::SystemTime;

use tokio_postgres::Row;
use uuid::Uuid;

use crate::store::{AgentId, StoreError, Transaction};

const TIME: &str = "SELECT r.cron, r.zone, f.outcome, f.dispatch, f.reason IS NOT NULL, f.missed, f.gap_from, f.gap_to, f.turn_id,
        f.fired_at
    FROM public.fires f JOIN public.routines r USING (routine_id)
    WHERE r.keeper = $1 AND r.conversation_id = ANY($2) AND f.routine_id = $3 AND f.slot = $4";
const OF_TURN: &str =
    "SELECT f.routine_id, f.slot FROM public.fires f JOIN public.routines r USING (routine_id)
    WHERE r.keeper = $1 AND f.turn_id = $2";
const RECENT: &str = "SELECT f.routine_id, f.slot, coalesce(q.ended_at, f.fired_at), f.turn_id
    FROM public.fires f JOIN public.routines r USING (routine_id)
        LEFT JOIN unnest($4::uuid[], $5::timestamptz[]) AS q(turn_id, ended_at) ON q.turn_id = f.turn_id
    WHERE r.keeper = $1 AND r.conversation_id = ANY($2)
      AND (q.turn_id IS NOT NULL
           OR f.fired_at > now() - make_interval(days => $3) AND (f.outcome = 'failed' OR f.missed > 0))
    ORDER BY 3 DESC LIMIT $6";

pub(crate) struct RecordedTime {
    /// The schedule, null for an entry that does not repeat, and its time zone.
    pub(crate) cron: Option<String>,
    pub(crate) zone: String,
    pub(crate) outcome: Option<String>,
    /// How far the core took this time; null on a row from before it was kept.
    pub(crate) dispatch: Option<String>,
    /// The row also holds a reason in words.
    pub(crate) words: bool,
    /// How many due times passed without a run, and from when to when.
    pub(crate) missed: i32,
    pub(crate) gap: Option<(SystemTime, SystemTime)>,
    pub(crate) turn: Option<Uuid>,
    pub(crate) at: SystemTime,
}

/// A routine and the time it was due, which together name one row.
pub(crate) type Slot = (Uuid, SystemTime);

/// One due time of a routine `agent` keeps in one of `conversations`, those the transaction's person may read.
pub(crate) async fn time(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversations: &[Uuid],
    (routine, slot): Slot,
) -> Result<Option<RecordedTime>, StoreError> {
    let row = tx
        .query_opt(TIME, &[&agent.as_str(), &conversations, &routine, &slot])
        .await?;
    Ok(row.map(|row| RecordedTime {
        cron: row.get(0),
        zone: row.get(1),
        outcome: row.get(2),
        dispatch: row.get(3),
        words: row.get(4),
        missed: row.get(5),
        gap: row.get::<_, Option<SystemTime>>(6).zip(row.get(7)),
        turn: row.get(8),
        at: row.get(9),
    }))
}

pub(crate) async fn time_of_turn(
    tx: &Transaction<'_>,
    agent: &AgentId,
    turn: Uuid,
) -> Result<Option<Slot>, StoreError> {
    let row = tx.query_opt(OF_TURN, &[&agent.as_str(), &turn]).await?;
    Ok(row.map(|row| (row.get(0), row.get(1))))
}

/// The newest `limit` due times that queued one of `turns`, or that failed or stand for missed ones in the last `days`.
/// Each has the turn it queued, and the time `turns` gives that turn or else when the core handled it.
pub(crate) async fn recent_times(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversations: &[Uuid],
    turns: &[(Uuid, SystemTime)],
    days: i32,
    limit: i64,
) -> Result<Vec<(Slot, SystemTime, Option<Uuid>)>, StoreError> {
    let (turns, ended): (Vec<Uuid>, Vec<SystemTime>) = turns.iter().copied().unzip();
    let params: super::Params<'_> = &[
        &agent.as_str(),
        &conversations,
        &days,
        &turns,
        &ended,
        &limit,
    ];
    let rows: Vec<Row> = tx.query(RECENT, params).await?;
    Ok(rows
        .iter()
        .map(|r| ((r.get(0), r.get(1)), r.get(2), r.get(3)))
        .collect())
}
