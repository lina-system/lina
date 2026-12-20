//! Routine tick: fires due routines once into their conversations or core jobs.

use chrono::{DateTime, Utc};
use std::time::SystemTime;
use uuid::Uuid;

use crate::scheduler::cron::next_slot;
use crate::scheduler::{self, Check, Due, Fire, Job};
use crate::store::{self, AgentId, Store, StoreError, Transaction};
use crate::talk::{self, Opener, Said, Turn};

#[derive(Default)]
pub struct Batch {
    pub turns: Vec<Turn>,
    pub checks: Vec<Check>,
}

enum Dispatch {
    Turn(Turn),
    Check(Check),
}

pub async fn tick(store: &Store, now: DateTime<Utc>) -> Batch {
    let mut batch = Batch::default();
    match scheduler::recover(store).await {
        Ok(turns) => batch.turns = turns,
        Err(error) => store::report(&error),
    }
    for agent in shared_or(store, crate::world::agent::with_model).await {
        if let Some(turn) = scoped_or(store, &agent, async |tx| {
            talk::awaiting::reset(tx, &agent, now.into()).await
        })
        .await
        {
            batch.turns.push(turn);
        }
    }
    for d in shared_or(store, async |tx| scheduler::routines_due(tx, now).await).await {
        let Some(fire) = latest(d.routine.0, &d.cron, &d.zone, d.next_due, now) else {
            continue;
        };
        match scoped_or(store, &d.keeper, async |tx| fire_once(tx, &d, fire).await).await {
            Some(Dispatch::Turn(turn)) => batch.turns.push(turn),
            Some(Dispatch::Check(check)) => batch.checks.push(check),
            None => {}
        }
    }
    batch
}

pub async fn jobs(store: &Store, now: DateTime<Utc>) -> Vec<Job> {
    let mut jobs = Vec::new();
    for d in shared_or(store, async |tx| scheduler::jobs_due(tx, now).await).await {
        let Some(fire) = latest(d.routine.0, &d.cron, &d.zone, d.next_due, now) else {
            continue;
        };
        if shared_or(store, async |tx| {
            scheduler::job_fire(tx, &d, fire.next_due).await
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
                    at: now,
                    slot,
                    missed,
                    next_due: next,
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

/// Moves `next_due` (taking the events lock before the conversation lock, as every domain change does) and queues
/// the turn.
async fn fire_once(
    tx: &Transaction<'_>,
    due: &Due,
    fire: Fire,
) -> Result<Option<Dispatch>, StoreError> {
    let Some(row) = talk::agent(tx, &due.keeper).await? else {
        return Ok(None);
    };
    if !super::routine::claim(tx, due, fire).await? {
        return Ok(None);
    }
    if let Some(name) = &due.check_script {
        return Ok(Some(Dispatch::Check(
            Check::claim(tx, due, fire, name).await?,
        )));
    }
    let turn = Uuid::new_v4();
    tx.execute("INSERT INTO public.fires (routine_id, slot, missed, turn_id, fired_at, dispatch, routine_revision)
        VALUES ($1, $2, $3, $4, $5, 'queued', $6)", &[&due.routine.0, &SystemTime::from(fire.slot), &fire.missed, &turn, &SystemTime::from(fire.at), &due.revision]).await?;
    Ok(Some(Dispatch::Turn(
        talk::queue(
            tx,
            &due.keeper,
            &row,
            due.conversation,
            turn,
            Said::Core(Opener::Routine, &due.prompt),
            None,
        )
        .await?,
    )))
}

/// A store failure is reported and the tick goes on: the next tick finds the routine due again.
async fn shared_or<T: Default>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<T, StoreError>,
) -> T {
    store.shared(work).await.unwrap_or_else(|e| {
        store::report(&e);
        T::default()
    })
}

async fn scoped_or<T: Default>(
    store: &Store,
    agent: &AgentId,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<T, StoreError>,
) -> T {
    store.scoped(agent, work).await.unwrap_or_else(|e| {
        store::report(&e);
        T::default()
    })
}
