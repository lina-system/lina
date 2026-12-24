//! The scheduler, part of the shared core platform (ARCHITECTURE.md, core domain rules): routines (on/off schedules
//! and core jobs), their cron slots, and the tick that fires them. It owns `public.routines` and `public.fires`, and
//! reaches a domain only through that domain's code.

mod builtin;
mod check;
pub mod cron;
mod outcome;
pub(crate) mod period;
pub(crate) mod recorded;
mod routine;
pub(crate) mod script;
pub mod tick;

use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, ToSql};
use uuid::Uuid;

use crate::events;
use crate::store::{StoreError, Transaction};

pub use builtin::{BuiltinCheck, record_turn_failure};
pub(crate) use check::pending;
pub use check::{Check, recover};
pub use outcome::{Outcome, Recorded, record};
pub(crate) use routine::is_routine_turn;
pub use routine::{
    Automation, Direction, Due, EndOutcome, EndReason, EndRequest, Fire, Fired, FollowUpGate,
    FollowUpInfo, Job, JobDue, ManualRun, Move, ReadingOutcome, RoutineChange, RoutineKind,
    TargetKind, automation, automations, cancel_waiting_follow_up, end_check, end_expired_monitors,
    follow_up, follow_up_dispatch_gate, follow_up_once_key, follow_ups, job_fire, jobs_due,
    parse_follow_up_once_key, record_external_wait, record_reading, reschedule_follow_up,
    routine_id_by_name, routine_move, routine_run, routine_run_or_report, routine_set,
    routine_undo, routines_due,
};
pub use script::{Decision, supervised_check, supervised_duty_check};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoutineId(pub Uuid);

/// A routine change reaches clients as before the scheduler left the goals domain: source `goals`, kind `routine`
/// (`ChangeEvent` in contracts/openapi/platform.yaml).
const EVENT: &str = "INSERT INTO public.events (source, kind, id) VALUES ('goals', 'routine', $1)";

type Params<'a> = &'a [&'a (dyn ToSql + Sync)];

/// Writers queue on the events lock before any row write, as every domain writer does, so they never deadlock on
/// lock order and `seq` order is commit order.
async fn lock(tx: &Transaction<'_>) -> Result<(), StoreError> {
    exec(tx, events::LOCK, &[]).await
}

async fn event(tx: &Transaction<'_>, id: Uuid) -> Result<(), StoreError> {
    exec(tx, EVENT, &[&id.to_string()]).await
}

async fn exec(tx: &Transaction<'_>, sql: &str, params: Params<'_>) -> Result<(), StoreError> {
    tx.execute(sql, params).await?;
    Ok(())
}

async fn exec_hit(tx: &Transaction<'_>, sql: &str, params: Params<'_>) -> Result<bool, StoreError> {
    Ok(tx.execute(sql, params).await? > 0)
}

async fn query_col<T: for<'a> FromSql<'a>>(
    tx: &Transaction<'_>,
    sql: &str,
    params: Params<'_>,
) -> Result<T, StoreError> {
    Ok(tx.query_one(sql, params).await?.get(0))
}

async fn query_map<T>(
    tx: &Transaction<'_>,
    sql: &str,
    params: Params<'_>,
    f: impl FnMut(&Row) -> T,
) -> Result<Vec<T>, StoreError> {
    Ok(tx.query(sql, params).await?.iter().map(f).collect())
}
