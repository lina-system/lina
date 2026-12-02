//! A schedule is on or off and holds its next due slot; a fire records one slot with the turn it queued.

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::{Kind, ScheduleId, event, lock};
use crate::schedule::{ScheduleError, next_slot};
use crate::store::{AgentId, StoreError, Transaction};

const STORED: &str =
    "SELECT cron, zone, prompt, state = 'on' FROM work.schedules WHERE keeper = $1 AND name = $2";

/// An existing row keeps its id and its conversation.
const SET: &str = "INSERT INTO work.schedules AS s
        (schedule_id, keeper, conversation_id, name, cron, zone, prompt, state, next_due)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
    ON CONFLICT (keeper, name) DO UPDATE SET cron = excluded.cron, zone = excluded.zone,
        prompt = excluded.prompt, state = excluded.state, next_due = excluded.next_due,
        state_at = CASE WHEN s.state = excluded.state THEN s.state_at ELSE now() END
    RETURNING schedule_id";

const DUE: &str = "SELECT schedule_id, keeper, conversation_id, cron, zone, prompt, next_due
    FROM work.schedules WHERE state = 'on' AND next_due <= $1 ORDER BY next_due, schedule_id";

/// Only while the schedule is still on and still due at the slot the tick read.
const ADVANCE: &str = "UPDATE work.schedules SET next_due = $3
    WHERE schedule_id = $1 AND state = 'on' AND next_due = $2";

const FIRE: &str =
    "INSERT INTO work.fires (schedule_id, slot, missed, turn_id) VALUES ($1, $2, $3, $4)";

/// What `schedule_set` writes; a field left None keeps its stored value.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScheduleChange<'a> {
    pub cron: Option<&'a str>,
    pub zone: Option<&'a str>,
    pub prompt: Option<&'a str>,
    pub on: Option<bool>,
}

/// A schedule that is on and due.
#[derive(Clone, Debug)]
pub struct Due {
    pub schedule: ScheduleId,
    pub keeper: AgentId,
    pub conversation: Uuid,
    pub cron: String,
    pub zone: String,
    pub prompt: String,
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

/// Creates the keeper's schedule `name` in `conversation`, or changes it. Every set computes `next_due` from `now`,
/// so a schedule resumed after a pause does not fire for the slots it was off.
pub async fn schedule_set(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    conversation: Uuid,
    name: &str,
    change: ScheduleChange<'_>,
    now: DateTime<Utc>,
) -> Result<Result<ScheduleId, ScheduleError>, StoreError> {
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
        return Ok(Err(ScheduleError::Incomplete));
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
    event(transaction, Kind::Schedule, id).await?;
    Ok(Ok(ScheduleId(id)))
}

/// Every schedule that is on with `next_due <= now`, oldest first. A read: no lock, no event.
pub async fn schedules_due(
    transaction: &Transaction<'_>,
    now: DateTime<Utc>,
) -> Result<Vec<Due>, StoreError> {
    Ok(transaction
        .query(DUE, &[&SystemTime::from(now)])
        .await?
        .iter()
        .map(|row| Due {
            schedule: ScheduleId(row.get(0)),
            keeper: AgentId::new(row.get::<_, String>(1)),
            conversation: row.get(2),
            cron: row.get(3),
            zone: row.get(4),
            prompt: row.get(5),
            next_due: row.get::<_, SystemTime>(6).into(),
        })
        .collect())
}

/// Records the fire of `fire.slot` and moves `next_due` on, only while the schedule is still on and still due at
/// `due.next_due`; of two racing ticks one gets true. The primary key of `work.fires` refuses a second fire of a slot.
pub async fn schedule_fire(
    transaction: &Transaction<'_>,
    due: &Due,
    fire: Fire,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction
        .execute(
            ADVANCE,
            &[
                &due.schedule.0,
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
                &due.schedule.0,
                &SystemTime::from(fire.slot),
                &fire.missed,
                &fire.turn,
            ],
        )
        .await?;
    event(transaction, Kind::Schedule, due.schedule.0).await?;
    Ok(true)
}
