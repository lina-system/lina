//! A goal is open, stopped or done; its own changes set `changed_at` in the same statement.

use uuid::Uuid;

use super::{GoalId, Kind, RunId, artifact, event, lock, run};
use crate::store::{AgentId, StoreError, Transaction};

const OPEN: &str =
    "INSERT INTO work.goals (goal_id, agent, conversation_id, title, direction, area)
    VALUES ($1, $2, $3, $4, $5, $6)";

const STOP: &str =
    "UPDATE work.goals SET state = 'stopped', state_why = $2, state_at = now(), changed_at = now(),
        wake_tries = 0
    WHERE goal_id = $1 AND state = 'open'";

const LIVE_RUNS: &str = "SELECT r.run_id FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE t.goal_id = $1 AND r.state IN ('queued','running') ORDER BY t.n";

/// A resumed goal starts a fresh budget of wakes.
const RESUME: &str =
    "UPDATE work.goals SET state = 'open', state_why = '', state_at = now(), changed_at = now(),
        wake_tries = 0, wakes = 0
    WHERE goal_id = $1 AND state = 'stopped'";

const DECIDE: &str =
    "UPDATE work.goals SET decided = decided || $2, changed_at = now(), wake_tries = 0
    WHERE goal_id = $1 AND state = 'open'";

const DONE: &str = "UPDATE work.goals g SET state = 'done', state_at = now(), changed_at = now(), wake_tries = 0
    WHERE g.goal_id = $1 AND g.state = 'open'
      AND NOT EXISTS (SELECT FROM work.tasks t WHERE t.goal_id = g.goal_id AND t.state = 'planned')
      AND NOT EXISTS (SELECT FROM work.runs r JOIN work.tasks t USING (task_id)
                      WHERE t.goal_id = g.goal_id AND r.state NOT IN ('proven','accepted','rejected','cancelled'))";

const AREA: &str = "UPDATE work.goals SET area = $2, changed_at = now(), wake_tries = 0
    WHERE goal_id = $1 AND state = 'open' AND area IS NULL";

const RETRO: &str = "INSERT INTO work.retros (goal_id, worked, failed) VALUES ($1, $2, $3)";

const KNOWN: &str = "SELECT FROM work.goals WHERE goal_id = $1";

const WAKE: &str = "UPDATE work.goals SET wake_tries = wake_tries + 1, wakes = wakes + 1
    WHERE goal_id = $1 AND state = 'open'";

/// A new open goal of `agent` in `conversation`, a conversation of kind `goal` the caller made.
pub async fn goal_open(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    title: &str,
    direction: &str,
    area: Option<&str>,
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
            ],
        )
        .await?;
    event(transaction, Kind::Goal, goal.0).await?;
    Ok(goal)
}

/// Stops an open goal with the reason and cancels its queued and running runs.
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

/// Gives an open goal with no area this area; false when the goal is not open or has one. The core then moves the
/// goal's files from the inbox repository to the area's (crate::forge::drive).
pub async fn goal_area(
    transaction: &Transaction<'_>,
    goal: GoalId,
    area: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction.execute(AREA, &[&goal.0, &area]).await? == 0 {
        return Ok(false);
    }
    event(transaction, Kind::Goal, goal.0).await?;
    Ok(true)
}

/// Appends the decided lines of the goal's agent to an open goal.
pub async fn goal_decide(
    transaction: &Transaction<'_>,
    goal: GoalId,
    lines: &[String],
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction.execute(DECIDE, &[&goal.0, &lines]).await? == 0 {
        return Ok(false);
    }
    event(transaction, Kind::Goal, goal.0).await?;
    Ok(true)
}

/// Ends an open goal with its retro; refused while a task is planned or a run has no verdict.
pub async fn goal_done(
    transaction: &Transaction<'_>,
    goal: GoalId,
    worked: &[String],
    failed: &[String],
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction.execute(DONE, &[&goal.0]).await? == 0 {
        return Ok(false);
    }
    transaction
        .execute(RETRO, &[&goal.0, &worked, &failed])
        .await?;
    event(transaction, Kind::Goal, goal.0).await?;
    Ok(true)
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
    if goal_done(transaction, goal, &[], &[]).await? {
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
