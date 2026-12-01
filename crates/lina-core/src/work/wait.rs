//! A wait is what a character waits for, on the person or on an outside party: open until someone ends it.

use uuid::Uuid;

use super::{GoalId, Kind, TaskId, WaitId, event, lock, touch};
use crate::store::{AgentId, StoreError, Transaction};

/// A wait on a task belongs to the task's goal, whatever goal the caller named; the conflict on waits_once refuses a
/// second open wait with its key.
const OPEN: &str = "INSERT INTO work.waits (wait_id, keeper, goal_id, task_id, what, why, recommend, material,
                                           awaited, once_key)
    VALUES ($1, $2, coalesce((SELECT goal_id FROM work.tasks WHERE task_id = $4), $3), $4, $5, $6, $7, $8, $9, $10)
    ON CONFLICT (once_key) WHERE state = 'open' DO NOTHING
    RETURNING goal_id";

const CLOSE: &str =
    "UPDATE work.waits SET state = 'done', answer = $2, ended_by = $3, state_at = now()
    WHERE wait_id = $1 AND state = 'open'
    RETURNING goal_id";

#[derive(Clone, Copy, Debug)]
pub struct NewWait<'a> {
    pub goal: Option<GoalId>,
    pub task: Option<TaskId>,
    pub what: &'a str,
    pub why: &'a str,
    pub recommend: &'a str,
    pub material: &'a str,
    /// Who is awaited: the person when None, else an outside party the person tracks.
    pub awaited: Option<&'a str>,
    /// The core's key for a wait it raises, so it never holds two open for one cause.
    pub once_key: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndedBy {
    Person,
    Agent,
    Core,
}

impl EndedBy {
    fn as_str(self) -> &'static str {
        match self {
            EndedBy::Person => "person",
            EndedBy::Agent => "agent",
            EndedBy::Core => "core",
        }
    }
}

/// Opens a wait kept by `keeper`; None when an open wait already holds its `once_key`.
pub async fn wait_open(
    transaction: &Transaction<'_>,
    keeper: &AgentId,
    new: NewWait<'_>,
) -> Result<Option<WaitId>, StoreError> {
    lock(transaction).await?;
    let wait = WaitId(Uuid::new_v4());
    let Some(row) = transaction
        .query_opt(
            OPEN,
            &[
                &wait.0,
                &keeper.as_str(),
                &new.goal.map(|goal| goal.0),
                &new.task.map(|task| task.0),
                &new.what,
                &new.why,
                &new.recommend,
                &new.material,
                &new.awaited.unwrap_or("person"),
                &new.once_key,
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    event(transaction, Kind::Wait, wait.0).await?;
    if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
        touch(transaction, GoalId(goal)).await?;
    }
    Ok(Some(wait))
}

/// Ends an open wait with the answer and who ended it.
pub async fn wait_close(
    transaction: &Transaction<'_>,
    wait: WaitId,
    answer: &str,
    ended_by: EndedBy,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction
        .query_opt(CLOSE, &[&wait.0, &answer, &ended_by.as_str()])
        .await?
    else {
        return Ok(false);
    };
    event(transaction, Kind::Wait, wait.0).await?;
    if let Some(goal) = row.get::<_, Option<Uuid>>(0) {
        touch(transaction, GoalId(goal)).await?;
    }
    Ok(true)
}
