//! The files a run produced: a row of name, sha256 and size for each, written while the run runs. The bytes are staged
//! on disk (crate::artifacts); a row means they were uploaded with that hash. Once the forge holds them (crate::forge),
//! the row names the commit.

use uuid::Uuid;

use super::{Claim, RunId, lock};
use crate::store::{StoreError, Transaction};

/// Only while the run is running and, when a claim is named, held by it; a second upload of a name replaces the row.
const ADD: &str = "INSERT INTO work.artifacts (run_id, name, sha256, bytes)
    SELECT run_id, $3, $4, $5 FROM work.runs
    WHERE run_id = $1 AND state = 'running' AND ($2::uuid IS NULL OR claim = $2)
    ON CONFLICT (run_id, name) DO UPDATE SET sha256 = EXCLUDED.sha256, bytes = EXCLUDED.bytes";

const ONE: &str = "SELECT a.sha256, a.bytes, a.commit, t.goal_id, g.area
    FROM work.artifacts a JOIN work.runs r USING (run_id) JOIN work.tasks t USING (task_id)
    JOIN work.goals g USING (goal_id)
    WHERE a.run_id = $1 AND a.name = $2";

const AREAS: &str = "SELECT DISTINCT area FROM work.goals WHERE area IS NOT NULL ORDER BY area";

/// One file of a run, and where its bytes are.
#[derive(Debug, PartialEq, Eq)]
pub struct Artifact {
    pub sha256: Vec<u8>,
    pub bytes: i64,
    /// The forge commit that holds the file; None while it is only staged.
    pub commit: Option<String>,
    /// The run's goal and its area, which place the file on the forge (crate::forge).
    pub goal: Uuid,
    pub area: Option<String>,
}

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

/// The areas some goal names, in name order: with the inbox, the Desk's repositories (crate::forge).
pub async fn areas(transaction: &Transaction<'_>) -> Result<Vec<String>, StoreError> {
    Ok(transaction
        .query(AREAS, &[])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

/// The file of this name, or None when the run uploaded none.
pub async fn artifact(
    transaction: &Transaction<'_>,
    run: RunId,
    name: &str,
) -> Result<Option<Artifact>, StoreError> {
    Ok(transaction
        .query_opt(ONE, &[&run.0, &name])
        .await?
        .map(|row| Artifact {
            sha256: row.get(0),
            bytes: row.get(1),
            commit: row.get(2),
            goal: row.get(3),
            area: row.get(4),
        }))
}
