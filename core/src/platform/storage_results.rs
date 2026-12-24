//! The last result of each storage backup the person runs and of each recorded storage check, part of the shared core
//! platform. It owns `public.storage_results`. A failure is one incident from the first bad result after a good one to
//! the next good one.

use std::time::SystemTime;

use chrono::{DateTime, Utc};

use crate::events;
use crate::goals::cards;
use crate::store::{StoreError, Transaction};
use crate::talk::{incident_open, incident_over};

const FAILING: &str =
    "SELECT failing_since FROM public.storage_results WHERE operation = $1 AND target = $2";
const GOOD: &str = "INSERT INTO public.storage_results (operation, target, good_at) VALUES ($1, $2, $3)
    ON CONFLICT (operation, target) DO UPDATE SET good_at = EXCLUDED.good_at, failing_since = NULL, code = NULL";
/// `$5`: the result shows a failure. One that shows none neither begins nor ends an incident.
const BAD: &str = "INSERT INTO public.storage_results AS r (operation, target, failed_at, code, failing_since)
    VALUES ($1, $2, $3, $4, CASE WHEN $5 THEN $3::timestamptz END)
    ON CONFLICT (operation, target) DO UPDATE SET failed_at = EXCLUDED.failed_at, code = EXCLUDED.code,
        failing_since = coalesce(r.failing_since, EXCLUDED.failing_since)
    RETURNING failing_since";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Backup,
    Check,
}

impl Operation {
    fn as_str(self) -> &'static str {
        match self {
            Self::Backup => "backup",
            Self::Check => "check",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Good,
    DumpFailed,
    BundleFailed,
    FolderFailed,
    /// The set was not finished for another reason, such as a file that could not be copied.
    SetFailed,
    /// The check found a row or a pointer with nothing behind it.
    Lost,
    /// The check could not look everywhere, so it shows neither a loss nor its absence.
    Unfinished,
}

impl Outcome {
    /// The stored code of a result that is not good.
    fn code(self) -> Option<&'static str> {
        match self {
            Self::Good => None,
            Self::DumpFailed => Some("dump_failed"),
            Self::BundleFailed => Some("bundle_failed"),
            Self::FolderFailed => Some("folder_failed"),
            Self::SetFailed => Some("set_failed"),
            Self::Lost => Some("lost"),
            Self::Unfinished => Some("unfinished"),
        }
    }

    /// What an incident says of it, for a result that shows a failure.
    fn failure(self) -> Option<&'static str> {
        match self {
            Self::Good | Self::Unfinished => None,
            Self::DumpFailed => Some("The database dump was not written."),
            Self::BundleFailed => Some("A repository could not be copied."),
            Self::FolderFailed => Some("The backup folder could not be written."),
            Self::SetFailed => Some("The backup was not finished."),
            Self::Lost => Some("Some stored records name files or commits that are missing."),
        }
    }
}

/// Whether `target` can name what is backed up or checked: a short name, so that no path or address is stored.
pub fn valid_target(target: &str) -> bool {
    (1..=64).contains(&target.len())
        && !target.starts_with('-')
        && target
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn key(operation: Operation, target: &str, since: SystemTime) -> String {
    let since = DateTime::<Utc>::from(since).timestamp_micros();
    format!("storage:{}:{target}:{since}", operation.as_str())
}

/// Keeps one result, and opens or closes its incident in the same transaction.
pub async fn record(
    tx: &Transaction<'_>,
    operation: Operation,
    target: &str,
    outcome: Outcome,
    at: SystemTime,
) -> Result<(), StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    let name = operation.as_str();
    let Some(code) = outcome.code() else {
        let was: Option<SystemTime> = tx
            .query_opt(FAILING, &[&name, &target])
            .await?
            .and_then(|row| row.get(0));
        tx.execute(GOOD, &[&name, &target, &at]).await?;
        if let Some(since) = was {
            incident_over(tx, &key(operation, target, since)).await?;
        }
        return Ok(());
    };
    let failure = outcome.failure();
    let since: Option<SystemTime> = tx
        .query_one(BAD, &[&name, &target, &at, &code, &failure.is_some()])
        .await?
        .get(0);
    if let Some(since) = since
        && let Some(failure) = failure
        && let Some(lina) = cards::keeper(tx).await?
    {
        let sentence = format!("The storage {name} \"{target}\" failed. {failure}");
        incident_open(tx, &lina, &key(operation, target, since), &sentence).await?;
    }
    Ok(())
}
