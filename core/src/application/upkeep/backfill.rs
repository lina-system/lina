//! `lina-core keep channels backfill` (lina#1911): brings the collector's stored messages from before an account was
//! connected into its rooms, newest first, no faster than the extract refiner's daily allowance takes them.

use deadpool_postgres::ClientWrapper;

use crate::channels::{IntakeError, backfill, intake};
use crate::goals::{cards, drive};
use crate::memory::people::{self, PeopleError};
use crate::memory::{keep, refine::extract};
use crate::store::{AgentId, StoreError, Transaction};

#[derive(Debug, thiserror::Error)]
pub enum BackfillError {
    #[error(transparent)]
    Intake(#[from] IntakeError),
    #[error(transparent)]
    People(#[from] PeopleError),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Store(#[from] StoreError),
}

#[derive(Default)]
pub struct Backfilled {
    pub wrote: u64,
    pub refused: usize,
    /// Earlier messages are left and wait for room in the daily allowance.
    pub paused: bool,
    /// Stored messages of connected channels that name another account, and that name none.
    pub unclaimed: (i64, i64),
}

/// Runs the import, proposes the people its senders may be, and says what it did, one line each. The command prints the
/// lines. The core calls this in its own process: a second process would be whatever program serves the core, which in a
/// test is the test itself.
pub async fn import(owner: &mut ClientWrapper) -> Result<String, BackfillError> {
    let done = run(owner).await?;
    if done.wrote > 0 {
        people::propose(owner).await?;
    }
    let rest = if done.paused {
        "the rest waits for room in the daily allowance"
    } else {
        "nothing older is left"
    };
    let mut said = format!(
        "lina-core: brought in {} earlier messages; {rest}\n",
        done.wrote
    );
    let (other, none) = done.unclaimed;
    if other + none > 0 {
        said.push_str(&format!(
            "lina-core: {other} stored messages name an account that is not connected and {none} name none; \
             they stay out\n"
        ));
    }
    if done.refused > 0 {
        said.push_str(&format!(
            "lina-core: {} earlier messages have no room, id or sender and stay out\n",
            done.refused
        ));
    }
    Ok(said)
}

pub async fn run(owner: &mut ClientWrapper) -> Result<Backfilled, BackfillError> {
    let mut done = Backfilled::default();
    // Each batch commits with the place it reached, so an interrupted run goes on from there.
    loop {
        let tx = owner.transaction().await?;
        let newest = keep::newest_stored(&tx).await?;
        tx.execute(intake::LOCK, &[]).await?;
        let Some(scan) = backfill::next(&tx, newest).await? else {
            done.unclaimed = keep::unclaimed(&tx, backfill::connected(&tx).await?).await?;
            return Ok(done);
        };
        let room = room(&tx).await?;
        if room <= 0 {
            done.paused = true;
            done.unclaimed = keep::unclaimed(&tx, backfill::connected(&tx).await?).await?;
            return Ok(done);
        }
        let take = room.min(backfill::BATCH);
        let batch = keep::earlier(&tx, &scan, take).await?;
        let last = i64::try_from(batch.len()).is_ok_and(|n| n < take);
        let wrote = backfill::store(&tx, &scan, batch, last).await?;
        tx.commit().await?;
        done.wrote += wrote.messages;
        done.refused += wrote.refused;
    }
}

/// How many more earlier messages today's calls can still refine beside those that already wait.
async fn room(tx: &Transaction<'_>) -> Result<i64, StoreError> {
    let keeper = cards::keeper(tx).await?.unwrap_or_else(|| AgentId::new(""));
    let zone = drive::zone_in_tx(tx, &keeper).await?;
    let left = extract::calls_left(tx, &zone).await?;
    Ok(left - backfill::waiting(tx, extract::DAILY_CALLS).await?)
}
