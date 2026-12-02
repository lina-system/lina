//! The scheduler's tick: each schedule that is on and due fires once, as one turn in its conversation.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::schedule::{ScheduleError, next_slot};
use crate::store::{Store, StoreError};
use crate::turn::{self, Opener, Turn};
use crate::work::{self, Due, Fire};

/// Fires every schedule due at `now` and returns the admitted turns, for the caller to run in their conversations'
/// queues. A schedule that fails is reported to stderr and left for the next tick; the others still fire.
pub async fn tick(store: &Store, now: DateTime<Utc>) -> Vec<Turn> {
    let due = match store
        .shared(async |transaction| work::schedules_due(transaction, now).await)
        .await
    {
        Ok(due) => due,
        Err(error) => {
            turn::report(&error);
            return Vec::new();
        }
    };
    let mut turns = Vec::new();
    for due in &due {
        let fire = match latest(due, now) {
            Ok(fire) => fire,
            Err(error) => {
                eprintln!("lina-core: schedule {}: {error}", due.schedule.0);
                continue;
            }
        };
        match fire_once(store, due, fire).await {
            Ok(Some(turn)) => turns.push(turn),
            Ok(None) => {}
            Err(error) => turn::report(&error),
        }
    }
    if !turns.is_empty() {
        store.appended();
    }
    turns
}

/// The latest slot due at `now`, counting the earlier due slots as missed, so downtime is caught up once.
fn latest(due: &Due, now: DateTime<Utc>) -> Result<Fire, ScheduleError> {
    let (mut slot, mut missed) = (due.next_due, 0);
    loop {
        let next = next_slot(&due.cron, &due.zone, slot)?;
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
            let Some(row) = turn::agent(transaction, &due.keeper).await? else {
                return Ok(None);
            };
            if !work::schedule_fire(transaction, due, fire).await? {
                return Ok(None);
            }
            let turn = turn::queue(
                transaction,
                &due.keeper,
                &row,
                due.conversation,
                fire.turn,
                Opener::Schedule,
                &due.prompt,
            )
            .await?;
            Ok(Some(turn))
        })
        .await
}
