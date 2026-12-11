//! Routine tick: fires due routines once into their conversations or core jobs.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::goals::cron::next_slot;
use crate::goals::drive::{scoped_or, shared_or};
use crate::goals::{self, Due, Fire, Job};
use crate::store::{Store, StoreError, Transaction};
use crate::talk::{self, Opener, Turn};

pub async fn tick(store: &Store, now: DateTime<Utc>) -> Vec<Turn> {
    let mut turns = Vec::new();
    for d in shared_or(store, async |tx| goals::routines_due(tx, now).await).await {
        let Some(fire) = latest(d.routine.0, &d.cron, &d.zone, d.next_due, now) else {
            continue;
        };
        turns.extend(scoped_or(store, &d.keeper, async |tx| fire_once(tx, &d, fire).await).await);
    }
    turns
}

pub async fn jobs(store: &Store, now: DateTime<Utc>) -> Vec<Job> {
    let mut jobs = Vec::new();
    for d in shared_or(store, async |tx| goals::jobs_due(tx, now).await).await {
        let Some(fire) = latest(d.routine.0, &d.cron, &d.zone, d.next_due, now) else {
            continue;
        };
        if shared_or(store, async |tx| {
            goals::job_fire(tx, &d, fire.next_due).await
        })
        .await
        {
            jobs.push(d.job);
        }
    }
    jobs
}

/// Latest due slot at `now`, counting earlier slots as missed so downtime catches up once.
fn latest(
    routine: Uuid,
    cron: &str,
    zone: &str,
    mut slot: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<Fire> {
    let mut missed = 0;
    loop {
        match next_slot(cron, zone, slot) {
            Ok(next) if next > now => {
                return Some(Fire {
                    slot,
                    missed,
                    next_due: next,
                    turn: Uuid::new_v4(),
                });
            }
            Ok(next) => {
                slot = next;
                missed += 1;
            }
            Err(error) => {
                eprintln!("lina-core: routine {routine}: {error}");
                return None;
            }
        }
    }
}

/// Moves `next_due` (taking events lock before conversation lock, matching every goals change) and queues the turn.
async fn fire_once(
    tx: &Transaction<'_>,
    due: &Due,
    fire: Fire,
) -> Result<Option<Turn>, StoreError> {
    let Some(row) = talk::agent(tx, &due.keeper).await? else {
        return Ok(None);
    };
    if !goals::routine_fire(tx, due, fire).await? {
        return Ok(None);
    }
    Ok(Some(
        talk::queue(
            tx,
            &due.keeper,
            &row,
            due.conversation,
            fire.turn,
            Opener::Routine,
            &due.prompt,
            &[],
            None,
        )
        .await?,
    ))
}
