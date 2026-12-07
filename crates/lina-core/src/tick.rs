//! The routines' tick: each routine that is on and due fires once, as one turn in its conversation, or as one run of
//! its job of the core.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::routine::{RoutineError, next_slot};
use crate::store::{self, Store, StoreError};
use crate::talk::{self, Opener, Turn};
use crate::work::{self, Due, Fire, Job, JobDue};

/// Fires every routine due at `now` and returns the admitted turns, for the caller to run in their conversations'
/// queues. A routine that fails is reported to stderr and left for the next tick; the others still fire.
pub async fn tick(store: &Store, now: DateTime<Utc>) -> Vec<Turn> {
    let due = match store
        .shared(async |transaction| work::routines_due(transaction, now).await)
        .await
    {
        Ok(due) => due,
        Err(error) => {
            store::report(&error);
            return Vec::new();
        }
    };
    let mut turns = Vec::new();
    for due in &due {
        let fire = match latest(&due.cron, &due.zone, due.next_due, now) {
            Ok(fire) => fire,
            Err(error) => {
                eprintln!("lina-core: routine {}: {error}", due.routine.0);
                continue;
            }
        };
        match fire_once(store, due, fire).await {
            Ok(Some(turn)) => turns.push(turn),
            Ok(None) => {}
            Err(error) => store::report(&error),
        }
    }
    turns
}

/// Fires every routine of a job due at `now` and returns the jobs, for the caller to run. As in [`tick`], a routine
/// that fails is reported and left for the next tick.
pub async fn jobs(store: &Store, now: DateTime<Utc>) -> Vec<Job> {
    let due = match store
        .shared(async |transaction| work::jobs_due(transaction, now).await)
        .await
    {
        Ok(due) => due,
        Err(error) => {
            store::report(&error);
            return Vec::new();
        }
    };
    let mut jobs = Vec::new();
    for due in &due {
        match latest(&due.cron, &due.zone, due.next_due, now) {
            Ok(fire) => match fire_job(store, due, fire).await {
                Ok(true) => jobs.push(due.job),
                Ok(false) => {}
                Err(error) => store::report(&error),
            },
            Err(error) => eprintln!("lina-core: routine {}: {error}", due.routine.0),
        }
    }
    jobs
}

async fn fire_job(store: &Store, due: &JobDue, fire: Fire) -> Result<bool, StoreError> {
    store
        .shared(async |transaction| work::job_fire(transaction, due, fire.next_due).await)
        .await
}

/// The latest slot due at `now`, counting the earlier due slots as missed, so downtime is caught up once.
fn latest(
    cron: &str,
    zone: &str,
    next_due: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Fire, RoutineError> {
    let (mut slot, mut missed) = (next_due, 0);
    loop {
        let next = next_slot(cron, zone, slot)?;
        if next > now {
            return Ok(Fire {
                slot,
                missed,
                next_due: next,
                turn: Uuid::new_v4(),
            });
        }
        slot = next;
        missed += 1;
    }
}

/// One transaction: the guarded move of `next_due` with the fire row, then the queued turn. The events lock the move
/// takes comes before the conversation's row lock, as in every work change, so the two never deadlock.
async fn fire_once(store: &Store, due: &Due, fire: Fire) -> Result<Option<Turn>, StoreError> {
    store
        .scoped(&due.keeper, async |transaction| {
            let Some(row) = talk::agent(transaction, &due.keeper).await? else {
                return Ok(None);
            };
            if !work::routine_fire(transaction, due, fire).await? {
                return Ok(None);
            }
            let turn = talk::queue(
                transaction,
                &due.keeper,
                &row,
                due.conversation,
                fire.turn,
                Opener::Routine,
                &due.prompt,
                &[],
                None,
            )
            .await?;
            Ok(Some(turn))
        })
        .await
}
