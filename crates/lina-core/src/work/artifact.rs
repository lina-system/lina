//! The files a run produced: a row of name, sha256 and size for each, written while the run runs. The bytes are staged
//! on disk (crate::artifacts); a row means they were uploaded with that hash.

use super::{Claim, RunId, lock};
use crate::store::{StoreError, Transaction};

/// Only while the run is running and, when a claim is named, held by it; a second upload of a name replaces the row.
const ADD: &str = "INSERT INTO work.artifacts (run_id, name, sha256, bytes)
    SELECT run_id, $3, $4, $5 FROM work.runs
    WHERE run_id = $1 AND state = 'running' AND ($2::uuid IS NULL OR claim = $2)
    ON CONFLICT (run_id, name) DO UPDATE SET sha256 = EXCLUDED.sha256, bytes = EXCLUDED.bytes";

const ONE: &str = "SELECT sha256, bytes FROM work.artifacts WHERE run_id = $1 AND name = $2";

/// Records the file of a running run, under `claim` when given; false when the run is not running or the claim does not
/// hold it. The row is not an event: no reader waits on a run's files before its end.
pub async fn artifact_add(
    transaction: &Transaction<'_>,
    run: RunId,
    claim: Option<Claim>,
    name: &str,
    sha256: &[u8],
    bytes: i64,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let added = transaction
        .execute(
            ADD,
            &[&run.0, &claim.map(|claim| claim.0), &name, &sha256, &bytes],
        )
        .await?;
    Ok(added > 0)
}

/// The file's sha256 and size, or None when the run uploaded none of this name.
pub async fn artifact(
    transaction: &Transaction<'_>,
    run: RunId,
    name: &str,
) -> Result<Option<(Vec<u8>, i64)>, StoreError> {
    Ok(transaction
        .query_opt(ONE, &[&run.0, &name])
        .await?
        .map(|row| (row.get(0), row.get(1))))
}
