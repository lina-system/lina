//! A routine is on or off and holds its next due slot; a fire records one slot with the turn it queued. A removed
//! routine stays as a row, so its fires keep their reference, and every read and the tick skip it. A routine that runs
//! a job of the core has no keeper, conversation or prompt, and its fire leaves no fire row and no event.

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use super::{Kind, RoutineId, event, lock};
use crate::routine::{RoutineError, next_slot};
use crate::store::{AgentId, StoreError, Transaction};

const STORED: &str = "SELECT cron, zone, prompt, state = 'on' FROM work.routines
    WHERE keeper = $1 AND name = $2 AND state <> 'removed'";

/// An existing row keeps its id and its conversation. A removed row is not one: its name is free again.
const SET: &str = "INSERT INTO work.routines AS s
        (routine_id, keeper, conversation_id, name, cron, zone, prompt, state, next_due)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
    ON CONFLICT (keeper, name) WHERE state <> 'removed' DO UPDATE SET cron = excluded.cron, zone = excluded.zone,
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

const PAUSE: &str = "UPDATE work.routines SET state = 'off', state_at = now()
    WHERE routine_id = $1 AND keeper = $2 AND state = 'on'";

const RESUME_SCHEDULE: &str =
    "SELECT cron, zone FROM work.routines WHERE routine_id = $1 AND keeper = $2 AND state = 'off'";

const RESUME: &str = "UPDATE work.routines SET state = 'on', state_at = now(), next_due = $3
    WHERE routine_id = $1 AND keeper = $2 AND state = 'off'";

const REMOVE: &str = "UPDATE work.routines SET state = 'removed', state_at = now()
    WHERE routine_id = $1 AND keeper = $2 AND state IN ('on', 'off')";

/// The fire row of a run now, which leaves `next_due` alone, and the routine's conversation and prompt for its turn.
const RUN: &str = "WITH live AS (
        SELECT routine_id, conversation_id, prompt FROM work.routines
        WHERE routine_id = $1 AND keeper = $2 AND state <> 'removed'),
    fired AS (
        INSERT INTO work.fires (routine_id, slot, missed, turn_id)
        SELECT routine_id, $3::timestamptz, 0, $4::uuid FROM live)
    SELECT conversation_id, prompt FROM live";

/// A keeper's routines that are not removed, by name; `$2` narrows them to one.
const AUTOMATIONS: &str = "SELECT routine_id, name, cron || ' ' || zone, state,
        CASE WHEN state = 'on' THEN extract(epoch FROM next_due)::bigint END
    FROM work.routines
    WHERE keeper = $1 AND state <> 'removed' AND ($2::uuid IS NULL OR routine_id = $2)
    ORDER BY name, routine_id";

const AUTOMATION_FIRES: &str =
    "SELECT routine_id, extract(epoch FROM slot)::bigint, missed, turn_id,
        extract(epoch FROM fired_at)::bigint
    FROM (SELECT *, row_number() OVER (PARTITION BY routine_id ORDER BY slot DESC) AS n
          FROM work.fires WHERE routine_id = ANY($1)) AS ranked
    WHERE n <= 10 ORDER BY routine_id, n";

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

/// A state move of a routine, from the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    /// On to off.
    Pause,
    /// Off to on, due at the first slot after now.
    Resume,
    /// On or off to removed; the fires stay.
    Remove,
}

/// One fire of an automation, in epoch seconds.
#[derive(Clone, Debug, Serialize)]
pub struct Fired {
    pub slot: i64,
    pub missed: i32,
    pub turn: Uuid,
    pub at: i64,
}

/// A routine as the app lists it. `kind` is always `routine` until monitors join (lina#1905).
#[derive(Clone, Debug, Serialize)]
pub struct Automation {
    pub id: Uuid,
    pub kind: &'static str,
    pub name: String,
    /// The cron expression and the zone, as `0 9 * * * Asia/Seoul`.
    pub when: String,
    /// `on` or `off`.
    pub state: String,
    /// Epoch seconds; None while the routine is off.
    pub next_run: Option<i64>,
    /// The last ten fires, newest first.
    pub fires: Vec<Fired>,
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

/// Moves the keeper's routine `id` from the state the move leaves; from any other state, or for another keeper's
/// routine, it changes nothing and returns false. A resumed routine is due at the first slot after `now`, so no slot
/// of the pause fires.
pub async fn routine_move(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    id: RoutineId,
    change: Move,
    now: DateTime<Utc>,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let keeper = keeper.as_str();
    let moved = match change {
        Move::Pause => transaction.execute(PAUSE, &[&id.0, &keeper]).await?,
        Move::Remove => transaction.execute(REMOVE, &[&id.0, &keeper]).await?,
        Move::Resume => {
            let Some(stored) = transaction
                .query_opt(RESUME_SCHEDULE, &[&id.0, &keeper])
                .await?
            else {
                return Ok(false);
            };
            // `routine_set` checked the schedule when it stored it, and it is the only writer of a keeper's.
            let next_due = next_slot(stored.get(0), stored.get(1), now)
                .expect("a stored routine's schedule was checked when it was set");
            transaction
                .execute(RESUME, &[&id.0, &keeper, &SystemTime::from(next_due)])
                .await?
        }
    };
    if moved == 0 {
        return Ok(false);
    }
    event(transaction, Kind::Routine, id.0).await?;
    Ok(true)
}

/// Fires the keeper's routine `id` now, on or off: one fire row for the slot `now` that names `turn`, and no change
/// to `next_due`. Returns the conversation and prompt for the caller to queue the turn in. None for a routine that is
/// removed, a job, or another keeper's.
pub async fn routine_run(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    id: RoutineId,
    turn: Uuid,
    now: DateTime<Utc>,
) -> Result<Option<(Uuid, String)>, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction
        .query_opt(
            RUN,
            &[&id.0, &keeper.as_str(), &SystemTime::from(now), &turn],
        )
        .await?
    else {
        return Ok(None);
    };
    event(transaction, Kind::Routine, id.0).await?;
    Ok(Some((row.get(0), row.get(1))))
}

/// The keeper's routines that are not removed, by name. A read: no lock, no event. Core jobs have no keeper, so they
/// are never here.
pub async fn automations(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
) -> Result<Vec<Automation>, StoreError> {
    read(transaction, keeper, None).await
}

/// One of the keeper's routines that is not removed.
pub async fn automation(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    id: RoutineId,
) -> Result<Option<Automation>, StoreError> {
    Ok(read(transaction, keeper, Some(id.0)).await?.pop())
}

async fn read(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    id: Option<Uuid>,
) -> Result<Vec<Automation>, StoreError> {
    let mut automations: Vec<Automation> = transaction
        .query(AUTOMATIONS, &[&keeper.as_str(), &id])
        .await?
        .iter()
        .map(|row| Automation {
            id: row.get(0),
            kind: "routine",
            name: row.get(1),
            when: row.get(2),
            state: row.get(3),
            next_run: row.get(4),
            fires: Vec::new(),
        })
        .collect();
    let ids: Vec<Uuid> = automations.iter().map(|automation| automation.id).collect();
    for row in transaction.query(AUTOMATION_FIRES, &[&ids]).await? {
        let id: Uuid = row.get(0);
        if let Some(automation) = automations.iter_mut().find(|found| found.id == id) {
            automation.fires.push(Fired {
                slot: row.get(1),
                missed: row.get(2),
                turn: row.get(3),
                at: row.get(4),
            });
        }
    }
    Ok(automations)
}
