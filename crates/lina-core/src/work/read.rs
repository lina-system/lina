//! Reads of the record's views. They write nothing and take no lock.

use std::time::SystemTime;

use uuid::Uuid;

use super::{GoalId, TaskId, WaitId};
use crate::store::{AgentId, StoreError, Transaction};

const STAND: &str = "SELECT reading, detail, since FROM work.goal_stand WHERE goal_id = $1";

const PERSON_WAITS: &str =
    "SELECT wait_id, keeper, what, why, recommend, material, awaited, goal_id, task_id,
        created_at
    FROM work.person_waits";

/// Where a goal stands, read from its rows (W6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// The owner has the move.
    Running,
    /// Something else has the move: a run, a check, a reviewer, a wait.
    Waiting,
    Stopped,
    /// The owner has the move and three wakes in a row changed nothing.
    Stuck,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stand {
    pub reading: Reading,
    /// What the owner has to do, or one line for each thing pending, or the reason a goal stopped.
    pub detail: Vec<String>,
    /// The goal's last change.
    pub since: SystemTime,
}

/// One of the person's to-dos.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonWait {
    pub wait: WaitId,
    pub keeper: AgentId,
    pub what: String,
    pub why: String,
    pub recommend: String,
    pub material: String,
    pub awaited: String,
    pub goal: Option<GoalId>,
    pub task: Option<TaskId>,
    pub created_at: SystemTime,
}

/// The goal's reading, or None when there is no such goal.
pub async fn stand(
    transaction: &Transaction<'_>,
    goal: GoalId,
) -> Result<Option<Stand>, StoreError> {
    let Some(row) = transaction.query_opt(STAND, &[&goal.0]).await? else {
        return Ok(None);
    };
    let reading = match row.get::<_, &str>(0) {
        "running" => Reading::Running,
        "waiting" => Reading::Waiting,
        "stopped" => Reading::Stopped,
        "stuck" => Reading::Stuck,
        "done" => Reading::Done,
        other => unreachable!("work.goal_stand has no reading {other}"),
    };
    Ok(Some(Stand {
        reading,
        detail: row.get(1),
        since: row.get(2),
    }))
}

/// Every open wait, by keeper and then oldest first.
pub async fn person_waits(transaction: &Transaction<'_>) -> Result<Vec<PersonWait>, StoreError> {
    let rows = transaction.query(PERSON_WAITS, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| PersonWait {
            wait: WaitId(row.get(0)),
            keeper: AgentId::new(row.get::<_, String>(1)),
            what: row.get(2),
            why: row.get(3),
            recommend: row.get(4),
            material: row.get(5),
            awaited: row.get(6),
            goal: row.get::<_, Option<Uuid>>(7).map(GoalId),
            task: row.get::<_, Option<Uuid>>(8).map(TaskId),
            created_at: row.get(9),
        })
        .collect())
}
