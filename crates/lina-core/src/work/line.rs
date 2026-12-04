//! The one sentence an agent writes for the state of an item.

use uuid::Uuid;

use super::{GoalId, Kind, event, lock, touch};
use crate::store::{StoreError, Transaction};

/// A goal, a task and a to-do keep their line in their own table; at most one of the three holds the id.
const SET: &str = "WITH g AS (UPDATE work.goals SET line = $2 WHERE goal_id = $1 RETURNING 'goal' AS kind, goal_id),
         t AS (UPDATE work.tasks SET line = $2 WHERE task_id = $1 RETURNING 'task', goal_id),
         w AS (UPDATE work.todos SET line = $2 WHERE todo_id = $1 RETURNING 'todo', goal_id)
    SELECT * FROM g UNION ALL SELECT * FROM t UNION ALL SELECT * FROM w";

/// Writes the one sentence the agent wrote for the item's state; false when no goal, task or to-do has the id.
/// On a task, the same sentence is written onto the run that is `running`.
pub async fn line_set(
    transaction: &Transaction<'_>,
    item: Uuid,
    line: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction.query_opt(SET, &[&item, &line]).await? else {
        return Ok(false);
    };
    let kind = match row.get::<_, &str>(0) {
        "goal" => Kind::Goal,
        "task" => Kind::Task,
        "todo" => Kind::Todo,
        other => unreachable!("the statement returns no kind {other}"),
    };
    event(transaction, kind, item).await?;
    if let Some(goal) = row.get::<_, Option<Uuid>>(1) {
        touch(transaction, GoalId(goal)).await?;
    }
    if matches!(kind, Kind::Task) {
        transaction
            .execute(
                "UPDATE work.runs SET line = NULLIF($2, '')
                 WHERE task_id = $1 AND state = 'running'",
                &[&item, &line],
            )
            .await?;
    }
    Ok(true)
}
