//! What the store records of one time a routine was due (lina#1764), for the `recorded_failure` tool: codes and
//! references. A failure's reason in words stays in its row; the read only says that there is one. A time names the turn
//! it queued, and no other time.

use std::time::SystemTime;

use tokio_postgres::Row;
use uuid::Uuid;

use crate::store::{AgentId, StoreError, Transaction};

const TIME: &str = "SELECT r.name, f.outcome, f.dispatch, f.reason IS NOT NULL, f.missed, f.gap_from, f.gap_to, f.turn_id,
        f.fired_at
    FROM public.fires f JOIN public.routines r USING (routine_id)
    WHERE r.keeper = $1 AND r.conversation_id = ANY($2) AND f.routine_id = $3 AND f.slot = $4";
const OF_TURN: &str =
    "SELECT f.routine_id, f.slot FROM public.fires f JOIN public.routines r USING (routine_id)
    WHERE r.keeper = $1 AND f.turn_id = $2";
const RECENT: &str = "SELECT f.routine_id, f.slot, f.fired_at, f.turn_id
    FROM public.fires f JOIN public.routines r USING (routine_id)
    WHERE r.keeper = $1 AND r.conversation_id = ANY($2) AND f.fired_at > now() - make_interval(days => $3)
      AND (f.outcome = 'failed' OR f.missed > 0 OR f.turn_id = ANY($4))
    ORDER BY f.fired_at DESC LIMIT $5";

pub(crate) struct RecordedTime {
    pub(crate) name: String,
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
        name: row.get(0),
        outcome: row.get(1),
        dispatch: row.get(2),
        words: row.get(3),
        missed: row.get(4),
        gap: row.get::<_, Option<SystemTime>>(5).zip(row.get(6)),
        turn: row.get(7),
        at: row.get(8),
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

/// The newest `limit` due times of the last `days` that failed, stand for missed ones, or queued one of `turns`, each
/// with when the core handled it and the turn it queued.
pub(crate) async fn recent_times(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversations: &[Uuid],
    turns: &[Uuid],
    days: i32,
    limit: i64,
) -> Result<Vec<(Slot, SystemTime, Option<Uuid>)>, StoreError> {
    let params: super::Params<'_> = &[&agent.as_str(), &conversations, &days, &turns, &limit];
    let rows: Vec<Row> = tx.query(RECENT, params).await?;
    Ok(rows
        .iter()
        .map(|r| ((r.get(0), r.get(1)), r.get(2), r.get(3)))
        .collect())
}
