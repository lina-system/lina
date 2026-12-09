//! A goal is open, stopped or done; its own changes set `changed_at` in the same statement.

use uuid::Uuid;

use super::{GoalId, Kind, RunId, TaskId, artifact, event, lock, run, touch};
use crate::store::{AgentId, StoreError, Transaction};

const OPEN: &str =
    "INSERT INTO work.goals (goal_id, agent, conversation_id, title, direction, area, purpose)
    VALUES ($1, $2, $3, $4, $5, $6, $7)";

/// Part of the opening, so the goal's open event covers it.
const LINK: &str = "UPDATE work.goals SET task_id = $2 WHERE goal_id = $1";

/// One statement, so the insert of the title the goal leaves and the update of the title it has now share a snapshot.
const RENAME: &str = "WITH old AS (
        SELECT goal_id, title FROM work.goals WHERE goal_id = $1 AND title IS DISTINCT FROM $2),
    kept AS (
        INSERT INTO work.goal_titles (goal_id, n, title)
        SELECT goal_id, coalesce((SELECT max(n) FROM work.goal_titles WHERE goal_id = old.goal_id), 0) + 1, title
        FROM old
        RETURNING goal_id),
    renamed AS (
        UPDATE work.goals AS g SET title = $2, changed_at = now(), wake_tries = 0
        FROM old WHERE g.goal_id = old.goal_id
        RETURNING g.goal_id)
    SELECT renamed.goal_id FROM renamed JOIN kept ON kept.goal_id = renamed.goal_id";

const STOP: &str =
    "UPDATE work.goals SET state = 'stopped', state_why = $2, state_at = now(), changed_at = now(),
        wake_tries = 0
    WHERE goal_id = $1 AND state = 'open'";

/// The goal that waits for a linked goal: the one whose planned task it carries.
const FIRST: &str = "SELECT t.goal_id FROM work.goals g JOIN work.tasks t USING (task_id)
    WHERE g.goal_id = $1 AND t.state = 'planned'";

/// The open linked goals of the goal's planned handed tasks.
const PARTS: &str = "SELECT g.goal_id FROM work.goals g JOIN work.tasks t USING (task_id)
    WHERE t.goal_id = $1 AND t.state = 'planned' AND g.state = 'open' ORDER BY t.n";

const LIVE_RUNS: &str = "SELECT r.run_id FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE t.goal_id = $1 AND r.state IN ('queued','running') ORDER BY t.n";

/// A resumed goal starts a fresh budget of wakes.
const RESUME: &str =
    "UPDATE work.goals SET state = 'open', state_why = '', state_at = now(), changed_at = now(),
        wake_tries = 0, wakes = 0
    WHERE goal_id = $1 AND state = 'stopped'";

const DONE: &str = "UPDATE work.goals g SET state = 'done', state_why = $3, line = coalesce($2, g.line),
        state_at = now(), changed_at = now(), wake_tries = 0
    WHERE g.goal_id = $1 AND g.state = 'open'
      AND NOT EXISTS (SELECT FROM work.tasks t WHERE t.goal_id = g.goal_id AND t.state = 'planned')
      AND NOT EXISTS (SELECT FROM work.runs r JOIN work.tasks t USING (task_id)
                      WHERE t.goal_id = g.goal_id AND r.state NOT IN ('proven','accepted','rejected','cancelled'))";

/// The task a done linked goal carried is done, with that goal's line.
const HAND_BACK: &str = "UPDATE work.tasks t SET state = 'done', state_at = now(), line = g.line
    FROM work.goals g
    WHERE g.goal_id = $1 AND t.task_id = g.task_id AND t.state = 'planned'
    RETURNING t.task_id, t.goal_id";

const AREA: &str = "UPDATE work.goals SET area = $2, changed_at = now(), wake_tries = 0
    WHERE goal_id = $1 AND state = 'open' AND area IS DISTINCT FROM $2";

const RETRO: &str = "INSERT INTO work.retros (goal_id, worked, failed) VALUES ($1, $2, $3)";

const KNOWN: &str = "SELECT FROM work.goals WHERE goal_id = $1";

const WAKE: &str = "UPDATE work.goals SET wake_tries = wake_tries + 1, wakes = wakes + 1
    WHERE goal_id = $1 AND state = 'open'";

/// The title each goal has now. The Desk names a goal's folder from this, so a rename shows on the next tree read.
/// `work.goal_titles` keeps the titles a goal leaves.
const FOLDERS: &str =
    "SELECT goal_id, title, area, floor(extract(epoch FROM created_at))::bigint, state = 'done'
    FROM work.goals";

/// A new open goal of `agent` in `conversation`, a conversation of kind `goal` the caller made.
pub async fn goal_open(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    title: &str,
    direction: &str,
    area: Option<&str>,
    purpose: Option<&str>,
) -> Result<GoalId, StoreError> {
    lock(transaction).await?;
    let goal = GoalId(Uuid::new_v4());
    transaction
        .execute(
            OPEN,
            &[
                &goal.0,
                &agent.as_str(),
                &conversation,
                &title,
                &direction,
                &area,
                &purpose,
            ],
        )
        .await?;
    if let Some(area) = area {
        remember(transaction, area).await?;
    }
    event(transaction, Kind::Goal, goal.0).await?;
    Ok(goal)
}

/// Gives the goal this title and keeps the one it leaves. False when the goal is missing or already has this title,
/// and then nothing is written.
pub async fn goal_rename(
    transaction: &Transaction<'_>,
    goal: GoalId,
    title: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction
        .query_opt(RENAME, &[&goal.0, &title])
        .await?
        .is_none()
    {
        return Ok(false);
    }
    event(transaction, Kind::Goal, goal.0).await?;
    Ok(true)
}

/// Makes a goal the linked goal of the handed task, in the transaction that opened it.
pub(crate) async fn goal_link(
    transaction: &Transaction<'_>,
    goal: GoalId,
    task: TaskId,
) -> Result<(), StoreError> {
    transaction.execute(LINK, &[&goal.0, &task.0]).await?;
    Ok(())
}

/// Stops an open goal with the reason, cancels its queued and running runs and stops the linked goals of its planned
/// handed tasks with the same reason, and theirs in turn. The stop of a linked goal changes the first goal, whose agent
/// then has the move.
pub async fn goal_stop(
    transaction: &Transaction<'_>,
    goal: GoalId,
    why: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction.execute(STOP, &[&goal.0, &why]).await? == 0 {
        return Ok(false);
    }
    event(transaction, Kind::Goal, goal.0).await?;
    for row in transaction.query(LIVE_RUNS, &[&goal.0]).await? {
        run::cancel(transaction, RunId(row.get(0))).await?;
    }
    for row in transaction.query(PARTS, &[&goal.0]).await? {
        Box::pin(goal_stop(transaction, GoalId(row.get(0)), why)).await?;
    }
    for row in transaction.query(FIRST, &[&goal.0]).await? {
        touch(transaction, GoalId(row.get(0))).await?;
    }
    Ok(true)
}

pub async fn goal_resume(transaction: &Transaction<'_>, goal: GoalId) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction.execute(RESUME, &[&goal.0]).await? == 0 {
        return Ok(false);
    }
    event(transaction, Kind::Goal, goal.0).await?;
    Ok(true)
}

/// Whether `name` is a single repository segment for a goal's area: not empty, not a reserved Desk repository
/// (`inbox` or `brain`), no leading `.` or `-`, and no path separator, URL delimiter, whitespace, or control byte.
pub fn valid_area(name: &str) -> bool {
    if name.is_empty()
        || name == crate::forge::INBOX
        || name == crate::forge::BRAIN
        || name.starts_with('.')
        || name.starts_with('-')
    {
        return false;
    }
    !name.chars().any(|ch| {
        matches!(ch, '/' | '\\' | '\0' | '?' | '#' | ':') || ch.is_whitespace() || ch.is_control()
    })
}

/// Gives an open goal this area, or changes the area it already has. False when the area is neither valid nor
/// `inbox`, or when the goal is not open or already has this area, and then nothing is written. The core then moves
/// the goal's files from the repository they are in (the inbox, or the previous area) to the new area's
/// (crate::forge::drive).
pub async fn goal_area(
    transaction: &Transaction<'_>,
    goal: GoalId,
    area: &str,
) -> Result<bool, StoreError> {
    if area != crate::forge::INBOX && !valid_area(area) {
        return Ok(false);
    }
    lock(transaction).await?;
    if transaction.execute(AREA, &[&goal.0, &area]).await? == 0 {
        return Ok(false);
    }
    remember(transaction, area).await?;
    event(transaction, Kind::Goal, goal.0).await?;
    Ok(true)
}

/// Keeps `area` in the repository inventory. `inbox`, `brain`, and invalid names are not areas.
async fn remember(transaction: &Transaction<'_>, area: &str) -> Result<(), StoreError> {
    if !valid_area(area) {
        return Ok(());
    }
    transaction
        .execute(
            "INSERT INTO work.area_repos (area) VALUES ($1) ON CONFLICT DO NOTHING",
            &[&area],
        )
        .await?;
    Ok(())
}

/// Ends an open goal with its retro and, when given, its line; refused while a task is planned or a run has no
/// verdict. A linked goal's end makes the task it carries done in the same commit, so the first goal's agent has the
/// move, also when the person marks it done.
pub async fn goal_done(
    transaction: &Transaction<'_>,
    goal: GoalId,
    line: Option<&str>,
    worked: &[String],
    failed: &[String],
) -> Result<bool, StoreError> {
    end(transaction, goal, line, "", worked, failed).await
}

/// [`goal_done`], with `why` saying who ended the goal: `person`, whose own end no turn tells them (crate::goal_end),
/// else empty.
async fn end(
    transaction: &Transaction<'_>,
    goal: GoalId,
    line: Option<&str>,
    why: &str,
    worked: &[String],
    failed: &[String],
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction.execute(DONE, &[&goal.0, &line, &why]).await? == 0 {
        return Ok(false);
    }
    transaction
        .execute(RETRO, &[&goal.0, &worked, &failed])
        .await?;
    event(transaction, Kind::Goal, goal.0).await?;
    for row in transaction.query(HAND_BACK, &[&goal.0]).await? {
        event(transaction, Kind::Task, row.get(0)).await?;
        touch(transaction, GoalId(row.get(1))).await?;
    }
    Ok(true)
}

/// What giving a goal an area did.
#[derive(Debug, PartialEq, Eq)]
pub enum AreaSet {
    Changed,
    /// The goal already had this area, so nothing was written.
    Unchanged,
    /// No goal has the id.
    Unknown,
    /// The goal is not open, and the area would change.
    NotOpen,
    /// The area is not a valid single repository name.
    Invalid,
}

const CURRENT_AREA: &str = "SELECT area FROM work.goals WHERE goal_id = $1";

/// The person gives the goal this area. [`goal_area`] writes it. The same area writes nothing. A goal that is not
/// open keeps the area it has.
pub async fn goal_area_by_person(
    transaction: &Transaction<'_>,
    goal: GoalId,
    area: &str,
) -> Result<AreaSet, StoreError> {
    if !valid_area(area) {
        return Ok(AreaSet::Invalid);
    }
    if goal_area(transaction, goal, area).await? {
        return Ok(AreaSet::Changed);
    }
    let Some(row) = transaction.query_opt(CURRENT_AREA, &[&goal.0]).await? else {
        return Ok(AreaSet::Unknown);
    };
    let current: Option<String> = row.get(0);
    if current.as_deref() == Some(area) {
        return Ok(AreaSet::Unchanged);
    }
    // The update matches only an open goal whose area differs, so a known goal that remains is not open.
    Ok(AreaSet::NotOpen)
}

/// What the person's renaming a goal did.
#[derive(Debug, PartialEq, Eq)]
pub enum Renamed {
    Changed,
    /// The goal already had this title, so nothing was written.
    Unchanged,
    /// No goal has the id.
    Unknown,
}

/// The person gives the goal this title. [`goal_rename`] writes it.
pub async fn goal_rename_by_person(
    transaction: &Transaction<'_>,
    goal: GoalId,
    title: &str,
) -> Result<Renamed, StoreError> {
    if goal_rename(transaction, goal, title).await? {
        return Ok(Renamed::Changed);
    }
    let known = transaction.query_opt(KNOWN, &[&goal.0]).await?.is_some();
    Ok(if known {
        Renamed::Unchanged
    } else {
        Renamed::Unknown
    })
}

/// What the person's marking a goal done did.
#[derive(Debug, PartialEq, Eq)]
pub enum Marked {
    Done,
    /// No goal has the id.
    Unknown,
    /// The goal is not open, or `goal_done` refuses it.
    Refused,
}

/// The person marks an open goal done, with no retro, and so accepts every file of its runs (lina#1519); an agent's
/// `goal_done` accepts none.
pub async fn goal_done_by_person(
    transaction: &Transaction<'_>,
    goal: GoalId,
) -> Result<Marked, StoreError> {
    if end(transaction, goal, None, "person", &[], &[]).await? {
        artifact::artifacts_accept(transaction, goal).await?;
        return Ok(Marked::Done);
    }
    let known = transaction.query_opt(KNOWN, &[&goal.0]).await?.is_some();
    Ok(if known {
        Marked::Refused
    } else {
        Marked::Unknown
    })
}

/// A goal as its folder on the Desk shows it (lina#1918). The folder's path is the goal's id, so it stays when the
/// goal is renamed or moves to another area.
pub struct GoalFolder {
    pub goal: Uuid,
    /// The title it has now.
    pub title: String,
    pub area: Option<String>,
    /// Unix epoch seconds of the goal's opening, which is its start.
    pub started_at: i64,
    pub done: bool,
}

/// Every goal's folder.
pub async fn goal_folders(transaction: &Transaction<'_>) -> Result<Vec<GoalFolder>, StoreError> {
    Ok(transaction
        .query(FOLDERS, &[])
        .await?
        .iter()
        .map(|row| GoalFolder {
            goal: row.get(0),
            title: row.get(1),
            area: row.get(2),
            started_at: row.get(3),
            done: row.get(4),
        })
        .collect())
}

/// Counts one wake of an open goal's agent. It leaves `changed_at` alone, so three wakes in a row that changed nothing
/// read as stuck.
pub async fn goal_wake(transaction: &Transaction<'_>, goal: GoalId) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction.execute(WAKE, &[&goal.0]).await? == 0 {
        return Ok(false);
    }
    event(transaction, Kind::Goal, goal.0).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_area_accepts_single_segments_and_rejects_unsafe_names() {
        for name in ["work", "client-acme", "업무", "v1.0", "acme_2"] {
            assert!(valid_area(name), "{name:?}");
        }
        for name in [
            "",
            "inbox",
            "brain",
            ".",
            "..",
            ".hidden",
            "-flag",
            "--upload-pack=x",
            "a/b",
            "a\\b",
            "a\0b",
            "a?b",
            "a#b",
            "a:b",
            "a b",
            "a\tb",
            "a\nb",
            "a\x1bb",
            "a\x7fb",
        ] {
            assert!(!valid_area(name), "{name:?}");
        }
    }
}
