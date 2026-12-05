//! A routine is on or off and holds its next due slot; a fire records one slot with the turn it queued. A routine
//! that runs a job of the core has no keeper, conversation or prompt, and its fire leaves no fire row and no event.

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::{Kind, RoutineId, event, lock};
use crate::routine::{RoutineError, next_slot};
use crate::store::{AgentId, StoreError, Transaction};

const STORED: &str =
    "SELECT cron, zone, prompt, state = 'on' FROM work.routines WHERE keeper = $1 AND name = $2";

/// An existing row keeps its id and its conversation.
const SET: &str = "INSERT INTO work.routines AS s
        (routine_id, keeper, conversation_id, name, cron, zone, prompt, state, next_due)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
    ON CONFLICT (keeper, name) DO UPDATE SET cron = excluded.cron, zone = excluded.zone,
        prompt = excluded.prompt, state = excluded.state, next_due = excluded.next_due,
        state_at = CASE WHEN s.state = excluded.state THEN s.state_at ELSE now() END
    RETURNING routine_id";

const DUE: &str = "SELECT routine_id, keeper, conversation_id, cron, zone, prompt, next_due
    FROM work.routines WHERE job IS NULL AND state = 'on' AND next_due <= $1 ORDER BY next_due, routine_id";

const JOBS_DUE: &str = "SELECT routine_id, job, cron, zone, next_due
    FROM work.routines WHERE job IS NOT NULL AND state = 'on' AND next_due <= $1 ORDER BY next_due, routine_id";

/// Only while the routine is still on and still due at the slot the tick read.
const ADVANCE: &str = "UPDATE work.routines SET next_due = $3
    WHERE routine_id = $1 AND state = 'on' AND next_due = $2";

const FIRE: &str =
    "INSERT INTO work.fires (routine_id, slot, missed, turn_id) VALUES ($1, $2, $3, $4)";

/// What `routine_set` writes; a field left None keeps its stored value.
#[derive(Clone, Copy, Debug, Default)]
pub struct RoutineChange<'a> {
    pub cron: Option<&'a str>,
    pub zone: Option<&'a str>,
    pub prompt: Option<&'a str>,
    pub on: Option<bool>,
}

/// A routine that is on and due.
#[derive(Clone, Debug)]
pub struct Due {
    pub routine: RoutineId,
    pub keeper: AgentId,
    pub conversation: Uuid,
    pub cron: String,
    pub zone: String,
    pub prompt: String,
    pub next_due: DateTime<Utc>,
}

/// A job of the core that a routine runs instead of a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    /// `lina-core keep` on the spool `serve --spool` names.
    Keep,
    /// The nightly batch of the refine loop.
    Nightly,
}

/// A routine of a job that is on and due.
#[derive(Clone, Debug)]
pub struct JobDue {
    pub routine: RoutineId,
    pub job: Job,
    pub cron: String,
    pub zone: String,
    pub next_due: DateTime<Utc>,
}

/// One fire: the latest due slot, the earlier due slots it passes over, the first slot after it, and its turn.
#[derive(Clone, Copy, Debug)]
pub struct Fire {
    pub slot: DateTime<Utc>,
    pub missed: i32,
    pub next_due: DateTime<Utc>,
    pub turn: Uuid,
}

/// Creates the keeper's routine `name` in `conversation`, or changes it. Every set computes `next_due` from `now`,
/// so a routine resumed after a pause does not fire for the slots it was off.
pub async fn routine_set(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    conversation: Uuid,
    name: &str,
    change: RoutineChange<'_>,
    now: DateTime<Utc>,
) -> Result<Result<RoutineId, RoutineError>, StoreError> {
    lock(transaction).await?;
    let stored = transaction
        .query_opt(STORED, &[&keeper.as_str(), &name])
        .await?;
    let field = |given: Option<&str>, column: usize| {
        given
            .map(str::to_owned)
            .or_else(|| stored.as_ref().map(|row| row.get(column)))
    };
    let (Some(cron), Some(zone), Some(prompt)) = (
        field(change.cron, 0),
        field(change.zone, 1),
        field(change.prompt, 2),
    ) else {
        return Ok(Err(RoutineError::Incomplete));
    };
    let on = change
        .on
        .or_else(|| stored.as_ref().map(|row| row.get(3)))
        .unwrap_or(true);
    let next_due = match next_slot(&cron, &zone, now) {
        Ok(next_due) => next_due,
        Err(error) => return Ok(Err(error)),
    };
    let state = if on { "on" } else { "off" };
    let id: Uuid = transaction
        .query_one(
            SET,
            &[
                &Uuid::new_v4(),
                &keeper.as_str(),
                &conversation,
                &name,
                &cron,
                &zone,
                &prompt,
                &state,
                &SystemTime::from(next_due),
            ],
        )
        .await?
        .get(0);
    event(transaction, Kind::Routine, id).await?;
    Ok(Ok(RoutineId(id)))
}

/// Every routine that is on with `next_due <= now`, oldest first. A read: no lock, no event.
pub async fn routines_due(
    transaction: &Transaction<'_>,
    now: DateTime<Utc>,
) -> Result<Vec<Due>, StoreError> {
    Ok(transaction
        .query(DUE, &[&SystemTime::from(now)])
        .await?
        .iter()
        .map(|row| Due {
            routine: RoutineId(row.get(0)),
            keeper: AgentId::new(row.get::<_, String>(1)),
            conversation: row.get(2),
            cron: row.get(3),
            zone: row.get(4),
            prompt: row.get(5),
            next_due: row.get::<_, SystemTime>(6).into(),
        })
        .collect())
}

/// Every routine of a job that is on with `next_due <= now`, oldest first. A read: no lock, no event.
pub async fn jobs_due(
    transaction: &Transaction<'_>,
    now: DateTime<Utc>,
) -> Result<Vec<JobDue>, StoreError> {
    Ok(transaction
        .query(JOBS_DUE, &[&SystemTime::from(now)])
        .await?
        .iter()
        .filter_map(|row| {
            let job = match row.get::<_, &str>(1) {
                "keep" => Job::Keep,
                "nightly" => Job::Nightly,
                _ => return None,
            };
            Some(JobDue {
                routine: RoutineId(row.get(0)),
                job,
                cron: row.get(2),
                zone: row.get(3),
                next_due: row.get::<_, SystemTime>(4).into(),
            })
        })
        .collect())
}

/// Records the fire of `fire.slot` and moves `next_due` on, only while the routine is still on and still due at
/// `due.next_due`; of two racing ticks one gets true. The primary key of `work.fires` refuses a second fire of a slot.
pub async fn routine_fire(
    transaction: &Transaction<'_>,
    due: &Due,
    fire: Fire,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction
        .execute(
            ADVANCE,
            &[
                &due.routine.0,
                &SystemTime::from(due.next_due),
                &SystemTime::from(fire.next_due),
            ],
        )
        .await?
        == 0
    {
        return Ok(false);
    }
    transaction
        .execute(
            FIRE,
            &[
                &due.routine.0,
                &SystemTime::from(fire.slot),
                &fire.missed,
                &fire.turn,
            ],
        )
        .await?;
    event(transaction, Kind::Routine, due.routine.0).await?;
    Ok(true)
}

/// Moves a job's `next_due` on with the same guard; of two racing ticks one gets true. A job starts no turn and is
/// not the person's work, so it writes no fire row and no event.
pub async fn job_fire(
    transaction: &Transaction<'_>,
    due: &JobDue,
    next_due: DateTime<Utc>,
) -> Result<bool, StoreError> {
    let moved = transaction
        .execute(
            ADVANCE,
            &[
                &due.routine.0,
                &SystemTime::from(due.next_due),
                &SystemTime::from(next_due),
            ],
        )
        .await?;
    Ok(moved == 1)
}
