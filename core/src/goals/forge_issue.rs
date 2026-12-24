//! The Forge issue of a code task (lina#1138): one number in its repository, whichever runs, branches or agents work on
//! it. The task stays the only work record: whether the issue is open and what it depends on are read from the task.

use uuid::Uuid;

use super::{Kind, TaskId, event, exec, lock, query_opt_col};
use crate::store::{StoreError, Transaction};

const REPO: &str = "SELECT repo FROM goals.tasks WHERE task_id = $1";
/// Rows are never deleted, so the next number was never given out before.
const NUMBER: &str = "INSERT INTO goals.forge_issues (task_id, repo, number)
    SELECT $1, $2, coalesce(max(number), 0) + 1 FROM goals.forge_issues WHERE repo = $2
    ON CONFLICT (task_id) DO NOTHING";
const EDIT: &str =
    "UPDATE goals.forge_issues SET external_ref = nullif(coalesce($2, external_ref), ''),
        milestone = nullif(coalesce($3, milestone), ''), labels = coalesce($4, labels)
    WHERE task_id = $1";

/// A field left out stays as it is; an empty one is cleared.
#[derive(Clone, Copy, Debug, Default)]
pub struct IssueEdit<'a> {
    pub external_ref: Option<&'a str>,
    pub milestone: Option<&'a str>,
    pub labels: Option<&'a [String]>,
}

/// The repository a task names, as it names it; the outer `None` for an unknown task.
pub async fn task_repo(
    tx: &Transaction<'_>,
    task: TaskId,
) -> Result<Option<Option<String>>, StoreError> {
    query_opt_col(tx, REPO, &[&task.0]).await
}

/// Gives `task` its number in `repo` unless it has one. The caller holds the goals lock.
pub(super) async fn number(tx: &Transaction<'_>, task: Uuid, repo: &str) -> Result<(), StoreError> {
    exec(tx, NUMBER, &[&task, &repo]).await
}

pub async fn forge_issue(
    tx: &Transaction<'_>,
    task: TaskId,
    repo: &str,
    edit: IssueEdit<'_>,
) -> Result<(), StoreError> {
    lock(tx).await?;
    number(tx, task.0, repo).await?;
    exec(
        tx,
        EDIT,
        &[&task.0, &edit.external_ref, &edit.milestone, &edit.labels],
    )
    .await?;
    event(tx, Kind::Task, task.0).await
}
