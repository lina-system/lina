//! `lina-core keep channels backfill` (lina#1911): brings the collector's stored messages from before an account was
//! connected into its rooms, newest first, no faster than the extract refiner's daily allowance takes them.

use std::fmt;

use tokio_postgres::error::DbError;

use crate::channels::{IntakeError, backfill, intake};
use crate::goals::{cards, drive};
use crate::memory::people::{self, PeopleError};
use crate::memory::{keep, refine::extract};
use crate::store::{AgentId, OwnerStore, StoreError, Transaction};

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

impl BackfillError {
    /// What went wrong, for the log. A database error gives its code and message, never its detail, which can hold a
    /// row's values.
    pub fn cause(&self) -> String {
        std::iter::successors(Some(self as &(dyn std::error::Error + 'static)), |error| {
            error.source()
        })
        .find_map(|error| error.downcast_ref::<DbError>())
        .map_or_else(
            || self.to_string(),
            |db| format!("{}: {}", db.code().code(), db.message()),
        )
    }
}

#[derive(Default)]
pub struct Backfilled {
    pub wrote: u64,
    pub refused: usize,
    /// Earlier messages are left and wait for room in the daily allowance.
    pub paused: bool,
}

impl fmt::Display for Backfilled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rest = if self.paused {
            "the rest waits for room in the daily allowance"
        } else {
            "nothing older is left"
        };
        write!(f, "brought in {} earlier messages; {rest}", self.wrote)?;
        if self.refused > 0 {
            write!(
                f,
                "; {} have no usable room, id or sender and stay out",
                self.refused
            )?;
        }
        Ok(())
    }
}

/// Imports what today's calls have room for, then proposes the people the senders may be. The core calls this in its own
/// process: a second process would be whatever program serves the core, which in a test is the test itself. Each batch
/// takes a connection of its own, so a long import leaves the pool to others in between, and commits with the place it
/// reached, so an interrupted run goes on from there.
pub async fn import(owner: &OwnerStore) -> Result<Backfilled, BackfillError> {
    let mut done = Backfilled::default();
    loop {
        let mut client = owner.client().await?;
        let tx = client.transaction().await?;
        let newest = keep::newest_stored(&tx).await?;
        tx.execute(intake::LOCK, &[]).await?;
        let unfinished = backfill::unfinished(&tx, newest).await?;
        if unfinished.is_empty() {
            break;
        }
        let room = room(&tx).await?;
        if room <= 0 {
            done.paused = true;
            break;
        }
        let mut scans = Vec::with_capacity(unfinished.len());
        for scan in unfinished {
            let batch = keep::earlier(&tx, &scan, backfill::BATCH).await?;
            scans.push((scan, batch));
        }
        let wrote = backfill::store(&tx, scans, room).await?;
        tx.commit().await?;
        done.wrote += wrote.messages;
        done.refused += wrote.refused;
    }
    if done.wrote > 0 {
        people::propose(&mut *owner.client().await?).await?;
    }
    Ok(done)
}

/// Stored messages of connected channels that name another account or none, by source and name. Reads every such message, so
/// only the command asks, and without the import's locks.
pub async fn unclaimed(
    owner: &OwnerStore,
) -> Result<Vec<(String, Option<String>, i64)>, BackfillError> {
    let mut client = owner.client().await?;
    let tx = client.transaction().await?;
    Ok(keep::unclaimed(&tx, backfill::connected(&tx).await?).await?)
}

/// How many more earlier messages today's calls can still refine beside those that already wait.
async fn room(tx: &Transaction<'_>) -> Result<i64, StoreError> {
    let keeper = cards::keeper(tx).await?.unwrap_or_else(|| AgentId::new(""));
    let zone = drive::zone_in_tx(tx, &keeper).await?;
    let left = extract::calls_left(tx, &zone).await?;
    Ok(left - backfill::waiting(tx, extract::DAILY_CALLS).await?)
}
