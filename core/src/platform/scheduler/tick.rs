//! Routine tick: fires due routines once into their conversations or core jobs, and starts the due checks of duties.

use chrono::{DateTime, Utc};
use std::time::SystemTime;
use uuid::Uuid;

use crate::goals;
use crate::scheduler::cron::next_slot;
use crate::scheduler::{self, Check, Due, Fire, Job, RoutineKind};
use crate::store::{self, AgentId, Store, StoreError, Transaction};
use crate::talk::{self, Opener, Said, Turn};

#[derive(Default)]
pub struct Batch {
    pub turns: Vec<Turn>,
    pub checks: Vec<Check>,
    pub duties: Vec<goals::DutyCheck>,
}

enum Dispatch {
    Turn(Turn),
    Check(Box<Check>),
}

pub async fn tick(store: &Store, now: DateTime<Utc>) -> Batch {
    let mut batch = Batch::default();
    let _ = shared_or(store, async |tx| {
        scheduler::end_expired_monitors(tx, now).await
    })
    .await;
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
        if d.kind == RoutineKind::FollowUp {
            if let Some(turn) = scoped_or(store, &d.keeper, async |tx| {
                fire_follow_up(tx, &d, now).await
            })
            .await
            {
                batch.turns.push(turn);
            }
            continue;
        }
        let promised_due = d
            .promised_report_at
            .filter(|at| d.promised_reported_at.is_none() && *at <= now);
        let slot_due = d.next_due <= now
            && (d.kind != RoutineKind::Monitor
                || (d.state == "watching" && d.monitor_deadline.is_some_and(|dl| dl > now)));
        if let Some(promised_at) = promised_due {
            let fire = if slot_due {
                let Some(cron) = d.cron.as_deref() else {
                    continue;
                };
                let Some(fire) = latest(d.routine.0, cron, &d.zone, d.next_due, now) else {
                    continue;
                };
                Some(fire)
            } else {
                None
            };
            if let Some(turn) = scoped_or(store, &d.keeper, async |tx| {
                fire_promised(tx, &d, promised_at, fire, now).await
            })
            .await
            {
                batch.turns.push(turn);
            }
            continue;
        }
        let Some(cron) = d.cron.as_deref() else {
            continue;
        };
        let Some(fire) = latest(d.routine.0, cron, &d.zone, d.next_due, now) else {
            continue;
        };
        match scoped_or(store, &d.keeper, async |tx| fire_once(tx, &d, fire).await).await {
            Some(Dispatch::Turn(turn)) => batch.turns.push(turn),
            Some(Dispatch::Check(check)) => batch.checks.push(*check),
            None => {}
        }
    }
    batch.duties = goals::duties_tick(store, now).await;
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
    let first = slot;
    let mut missed = 0;
    loop {
        match next_slot(cron, zone, slot) {
            Ok(next) if next > now => {
                let (gap_from, gap_to) = if missed > 0 {
                    (Some(first), Some(slot))
                } else {
                    (None, None)
                };
                return Some(Fire {
                    at: now,
                    slot,
                    missed,
                    gap_from,
                    gap_to,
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

/// Atomically evaluates any linked target closure against the original due time, then either
/// drops the follow-up or transitions it to `fired` and queues its single turn.
async fn fire_follow_up(
    tx: &Transaction<'_>,
    due: &Due,
    now: DateTime<Utc>,
) -> Result<Option<Turn>, StoreError> {
    super::lock(tx).await?;
    let Some(row) = talk::agent(tx, &due.keeper).await? else {
        return Ok(None);
    };
    if let (Some(kind), Some(id)) = (due.target_kind, due.target_id) {
        match goals::follow_up::target_status(tx, &due.keeper, kind.as_str(), id).await? {
            None => {
                super::routine::drop_follow_up(tx, due, None).await?;
                return Ok(None);
            }
            Some(Some(closed_at)) if closed_at <= due.next_due => {
                super::routine::drop_follow_up(tx, due, Some(closed_at)).await?;
                return Ok(None);
            }
            Some(_) => {}
        }
    }
    let Some(new_rev) = super::routine::claim_follow_up(tx, due).await? else {
        return Ok(None);
    };
    if due.target_kind == Some(super::TargetKind::Task) {
        super::routine::record_follow_up_outgoing(
            tx,
            &due.keeper,
            due.routine.0,
            due.revision,
            &due.name,
            &due.prompt,
            due.next_due,
            &due.zone,
            now,
        )
        .await?;
    }
    let turn = Uuid::new_v4();
    tx.execute(
        "INSERT INTO public.fires (routine_id, slot, missed, turn_id, fired_at, dispatch, routine_revision)
         VALUES ($1, $2, 0, $3, $4, 'queued', $5)",
        &[
            &due.routine.0,
            &SystemTime::from(due.next_due),
            &turn,
            &SystemTime::from(now),
            &new_rev,
        ],
    )
    .await?;
    Ok(Some(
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
    ))
}

/// Delivers a routine or monitor's preserved `promised_report_at` once, bypassing `recent()` and
/// any `check_script` so interval adjustments never drop or delay the promised report.
async fn fire_promised(
    tx: &Transaction<'_>,
    due: &Due,
    promised_at: DateTime<Utc>,
    slot_fire: Option<Fire>,
    now: DateTime<Utc>,
) -> Result<Option<Turn>, StoreError> {
    let Some(row) = talk::agent(tx, &due.keeper).await? else {
        return Ok(None);
    };
    let claimed = match slot_fire {
        Some(fire) => super::routine::claim_with_promised(tx, due, fire).await?,
        None => super::routine::claim_promised_only(tx, due, now).await?,
    };
    if !claimed {
        return Ok(None);
    }
    let fire = slot_fire.unwrap_or(Fire {
        at: now,
        slot: promised_at,
        missed: 0,
        gap_from: None,
        gap_to: None,
        next_due: due.next_due,
    });
    let prompt = match &due.builtin_check {
        Some(check) if due.stop_condition.is_none() => {
            super::builtin::fire(tx, due, fire, check).await?;
            return Ok(None);
        }
        Some(check) => {
            let line =
                super::builtin::evaluate(tx, &due.keeper, &due.name, check, &due.zone, fire.at)
                    .await?;
            format!("Built-in check result: {line}\n{}", due.promised_prompt)
        }
        None => due.promised_prompt.clone(),
    };
    let turn = Uuid::new_v4();
    let gap_from = fire.gap_from.map(SystemTime::from);
    let gap_to = fire.gap_to.map(SystemTime::from);
    tx.execute(
        "INSERT INTO public.fires (routine_id, slot, missed, gap_from, gap_to, turn_id, fired_at, dispatch, routine_revision)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'queued', $8)",
        &[
            &due.routine.0,
            &SystemTime::from(fire.slot),
            &fire.missed,
            &gap_from,
            &gap_to,
            &turn,
            &SystemTime::from(fire.at),
            &due.revision,
        ],
    )
    .await?;
    Ok(Some(
        talk::queue(
            tx,
            &due.keeper,
            &row,
            due.conversation,
            turn,
            Said::Core(Opener::Routine, &prompt),
            Some(serde_json::json!({"promised_report": true})),
        )
        .await?,
    ))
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
    let prompt = match &due.builtin_check {
        Some(check) if due.stop_condition.is_none() => {
            super::builtin::fire(tx, due, fire, check).await?;
            return Ok(None);
        }
        Some(check) => {
            let line =
                super::builtin::evaluate(tx, &due.keeper, &due.name, check, &due.zone, fire.at)
                    .await?;
            format!("Built-in check result: {line}\n{}", due.prompt)
        }
        None => due.prompt.clone(),
    };
    if let Some(name) = &due.check_script {
        return Ok(Some(Dispatch::Check(Box::new(
            Check::claim(tx, due, fire, name).await?,
        ))));
    }
    let turn = Uuid::new_v4();
    let gap_from = fire.gap_from.map(SystemTime::from);
    let gap_to = fire.gap_to.map(SystemTime::from);
    tx.execute(
        "INSERT INTO public.fires (routine_id, slot, missed, gap_from, gap_to, turn_id, fired_at, dispatch, routine_revision)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'queued', $8)",
        &[
            &due.routine.0,
            &SystemTime::from(fire.slot),
            &fire.missed,
            &gap_from,
            &gap_to,
            &turn,
            &SystemTime::from(fire.at),
            &due.revision,
        ],
    )
    .await?;
    Ok(Some(Dispatch::Turn(
        talk::queue(
            tx,
            &due.keeper,
            &row,
            due.conversation,
            turn,
            Said::Core(Opener::Routine, &prompt),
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
