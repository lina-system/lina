//! The files a run produced: a row of name, sha256 and size for each, written while the run runs. The bytes are staged
//! on disk (crate::artifacts); a row means they were uploaded with that hash. Once the forge holds them (crate::forge),
//! the row names the repository and the commit. A file is a draft until the person accepts it, on the Desk or by
//! marking its goal done; the core's verdict on the run accepts nothing.

use tokio_postgres::Row;
use uuid::Uuid;

use super::{Claim, GoalId, RunId, TaskId, lock};
use crate::forge;
use crate::store::{AgentId, StoreError, Transaction};

/// Only while the run is running and, when a claim is named, held by it; a second upload of a name replaces the row.
const ADD: &str = "INSERT INTO work.artifacts (run_id, name, sha256, bytes, large)
    SELECT run_id, $3, $4, $5, $6 FROM work.runs
    WHERE run_id = $1 AND state = 'running' AND ($2::uuid IS NULL OR claim = $2)
    ON CONFLICT (run_id, name) DO UPDATE SET sha256 = EXCLUDED.sha256, bytes = EXCLUDED.bytes,
      large = EXCLUDED.large";

const HELD: &str = "SELECT 1 FROM work.runs WHERE run_id = $1 AND claim = $2 AND state = 'running'";

const BLOB_USED: &str = "SELECT 1 FROM work.artifacts WHERE run_id = $1 AND sha256 = $2 LIMIT 1";

const ONE: &str = "SELECT a.sha256, a.bytes, a.commit, t.goal_id, a.repo, a.large
    FROM work.artifacts a JOIN work.runs r USING (run_id) JOIN work.tasks t USING (task_id)
    WHERE a.run_id = $1 AND a.name = $2";

/// A file of a proven or accepted run of one agent's goal, in the columns of ONE.
const KEPT: &str = "SELECT a.sha256, a.bytes, a.commit, t.goal_id, a.repo, a.large
    FROM work.artifacts a JOIN work.runs r USING (run_id) JOIN work.tasks t USING (task_id)
    JOIN work.goals g USING (goal_id)
    WHERE a.run_id = $1 AND a.name = $2 AND r.state IN ('proven', 'accepted') AND g.agent = $3";

/// The files of the last proven or accepted run of each task in `$1`'s `after`, by task number and name. Each row has
/// the task's number and title and the run, then the columns ONE reads.
const AFTER: &str =
    "SELECT d.n, d.title, a.run_id, a.name, a.sha256, a.bytes, a.commit, d.goal_id, a.repo, a.large
    FROM work.tasks t
    JOIN work.tasks d ON d.goal_id = t.goal_id AND d.n = ANY (t.after)
    JOIN LATERAL (SELECT run_id FROM work.runs r
                  WHERE r.task_id = d.task_id AND r.state IN ('proven', 'accepted')
                  ORDER BY r.attempt DESC LIMIT 1) r ON true
    JOIN work.artifacts a ON a.run_id = r.run_id
    WHERE t.task_id = $1
    ORDER BY d.n, a.name";

const AREAS: &str = "SELECT DISTINCT area FROM work.goals WHERE area IS NOT NULL ORDER BY area";

/// Repositories an area has had, including one the last goal has left, plus any area a goal names now.
pub const AREA_REPOS: &str = "SELECT area FROM work.area_repos
    UNION
    SELECT area FROM work.goals WHERE area IS NOT NULL AND area <> 'inbox' AND area <> 'brain'
    ORDER BY 1";

/// The rows of a name of a goal's runs whose repository is $1 ($4 for a goal with no area), oldest run first: nothing
/// moves `not_before` from the time the run was queued.
const LOOKUP: &str = "SELECT a.run_id, t.task_id, t.goal_id, a.commit, a.accepted_at IS NOT NULL
    FROM work.artifacts a JOIN work.runs r USING (run_id) JOIN work.tasks t USING (task_id)
    JOIN work.goals g USING (goal_id)
    WHERE coalesce(g.area, $4) = $1 AND t.goal_id = $2 AND a.name = $3
    ORDER BY r.not_before, r.run_id";

/// The rows LOOKUP reads; a row the person accepted keeps its first time.
const ACCEPT: &str = "UPDATE work.artifacts a SET accepted_at = now()
    FROM work.runs r JOIN work.tasks t USING (task_id) JOIN work.goals g USING (goal_id)
    WHERE a.run_id = r.run_id AND coalesce(g.area, $4) = $1 AND t.goal_id = $2 AND a.name = $3
      AND a.accepted_at IS NULL";

const ACCEPT_GOAL: &str = "UPDATE work.artifacts a SET accepted_at = now()
    FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE a.run_id = r.run_id AND t.goal_id = $1 AND a.accepted_at IS NULL";

/// A run that wrote a file of the Desk.
pub struct Touch {
    pub run: Uuid,
    pub task: Uuid,
    pub goal: Uuid,
    /// The forge commit that holds the file; None while it is only staged.
    pub commit: Option<String>,
    /// The person accepted the file: it is final, no longer a draft.
    pub accepted: bool,
}

/// One file of a run, and where its bytes are.
#[derive(Debug, PartialEq, Eq)]
pub struct Artifact {
    pub sha256: Vec<u8>,
    pub bytes: i64,
    /// The forge commit that holds the file; None while it is only staged.
    pub commit: Option<Commit>,
    /// The run's goal, whose folder holds the file (crate::forge).
    pub goal: Uuid,
    /// The bytes are an object of the large-file store (crate::large_files), never staged on the core.
    pub large: bool,
}

/// A file of a task that another task comes after.
#[derive(Debug, PartialEq, Eq)]
pub struct AfterRow {
    /// The task's number in its goal.
    pub task: i32,
    pub title: String,
    /// The run that uploaded it.
    pub run: RunId,
    pub name: String,
    pub artifact: Artifact,
}

/// A commit of a repository of the forge.
#[derive(Debug, PartialEq, Eq)]
pub struct Commit {
    pub repo: String,
    pub id: String,
}

/// Records the file of a running run, under `claim` when given; false when the run is not running or the claim does not
/// hold it. `large` says the bytes are an object of the large-file store. The row is not an event: no reader waits on a
/// run's files before its end.
pub async fn artifact_add(
    transaction: &Transaction<'_>,
    run: RunId,
    claim: Option<Claim>,
    name: &str,
    sha256: &[u8],
    bytes: i64,
    large: bool,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let added = transaction
        .execute(
            ADD,
            &[
                &run.0,
                &claim.map(|claim| claim.0),
                &name,
                &sha256,
                &bytes,
                &large,
            ],
        )
        .await?;
    Ok(added > 0)
}

/// Whether `claim` holds the run while it runs. A read: the large path asks it before it asks the store, and changes
/// the row only with [`artifact_add`].
pub async fn artifact_claim_holds(
    transaction: &Transaction<'_>,
    run: RunId,
    claim: Claim,
) -> Result<bool, StoreError> {
    Ok(transaction
        .query_opt(HELD, &[&run.0, &claim.0])
        .await?
        .is_some())
}

/// Whether any row of `run` names `sha256`.
pub async fn artifact_blob_used(
    transaction: &Transaction<'_>,
    run: RunId,
    sha256: &[u8],
) -> Result<bool, StoreError> {
    Ok(transaction
        .query_opt(BLOB_USED, &[&run.0, &sha256])
        .await?
        .is_some())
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

/// The area repositories removal, backup and the forge move still read, in name order.
pub async fn area_repos(transaction: &Transaction<'_>) -> Result<Vec<String>, StoreError> {
    Ok(transaction
        .query(AREA_REPOS, &[])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

/// The runs of `goal` that wrote the file `name` to the repository `repo`, oldest first.
pub async fn artifact_lookup(
    transaction: &Transaction<'_>,
    repo: &str,
    goal: Uuid,
    name: &str,
) -> Result<Vec<Touch>, StoreError> {
    Ok(transaction
        .query(LOOKUP, &[&repo, &goal, &name, &forge::INBOX])
        .await?
        .iter()
        .map(|row| Touch {
            run: row.get(0),
            task: row.get(1),
            goal: row.get(2),
            commit: row.get(3),
            accepted: row.get(4),
        })
        .collect())
}

/// The person accepts the file `name` of `goal`'s runs in the repository `repo`, the rows `artifact_lookup` reads.
pub async fn artifact_accept(
    transaction: &Transaction<'_>,
    repo: &str,
    goal: Uuid,
    name: &str,
) -> Result<(), StoreError> {
    lock(transaction).await?;
    transaction
        .execute(ACCEPT, &[&repo, &goal, &name, &forge::INBOX])
        .await?;
    Ok(())
}

/// The person accepts every file of the goal's runs, as marking the goal done does.
pub(super) async fn artifacts_accept(
    transaction: &Transaction<'_>,
    goal: GoalId,
) -> Result<(), StoreError> {
    lock(transaction).await?;
    transaction.execute(ACCEPT_GOAL, &[&goal.0]).await?;
    Ok(())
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
        .map(|row| artifact_at(&row, 0)))
}

/// The file `name` of the run when the run is proven or accepted and its goal is `agent`'s, else None. The work tables
/// carry no agent scope, so the rights to read a run's file are this condition.
pub async fn artifact_kept(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    run: RunId,
    name: &str,
) -> Result<Option<Artifact>, StoreError> {
    Ok(transaction
        .query_opt(KEPT, &[&run.0, &name, &agent.as_str()])
        .await?
        .map(|row| artifact_at(&row, 0)))
}

/// The files of the tasks `task` comes after, each from the last proven or accepted run of its task.
pub async fn artifacts_after(
    transaction: &Transaction<'_>,
    task: TaskId,
) -> Result<Vec<AfterRow>, StoreError> {
    Ok(transaction
        .query(AFTER, &[&task.0])
        .await?
        .iter()
        .map(|row| AfterRow {
            task: row.get(0),
            title: row.get(1),
            run: RunId(row.get(2)),
            name: row.get(3),
            artifact: artifact_at(row, 4),
        })
        .collect())
}

/// The artifact in the columns of ONE, starting at `at`.
fn artifact_at(row: &Row, at: usize) -> Artifact {
    Artifact {
        sha256: row.get(at),
        bytes: row.get(at + 1),
        commit: row
            .get::<_, Option<String>>(at + 4)
            .zip(row.get(at + 2))
            .map(|(repo, id)| Commit { repo, id }),
        goal: row.get(at + 3),
        large: row.get(at + 5),
    }
}
