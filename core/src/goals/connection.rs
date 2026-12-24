//! A goal step that waits for a connection (lina#856): it starts once the goal's agent has read through the connection.
//! The wait is a to-do in the step's `held_by` (crate::goals::drive::task_held), which only the core ends.

use std::time::SystemTime;

use serde_json::json;
use uuid::Uuid;

use super::{
    EndedBy, GoalId, Kind, NewTodo, OpenedBy, TaskId, TodoId, event, lock, todo_close, todo_open,
};
use crate::outgoing;
use crate::permissions::mcp_oauth::{Version, checks};
use crate::store::{AgentId, StoreError, Transaction};

const OPEN: &str = "SELECT todo_id FROM goals.todos WHERE once_key = $1 AND state = 'open'";
/// A goal waits for a read by its own agent, since each agent signs in for itself. `$2` is [`named`].
const WAITING: &str = "SELECT w.todo_id FROM goals.todos w JOIN goals.goals g USING (goal_id)
    WHERE w.state = 'open' AND g.state = 'open' AND g.agent = $1
        AND w.once_key = 'connection:' || g.goal_id || ':' || $2
    ORDER BY w.created_at, w.todo_id";
const UNUSED: &str = "SELECT w.todo_id FROM goals.todos w
    WHERE w.goal_id = $1 AND w.state = 'open' AND starts_with(w.once_key, 'connection:')
        AND w.todo_id = ANY((SELECT held_by FROM goals.tasks WHERE task_id = $2)::uuid[])
        AND NOT EXISTS (SELECT FROM goals.tasks t WHERE t.state = 'planned' AND w.todo_id = ANY(t.held_by))";

/// A goal ends with an open wait only when the step it holds is skipped (crate::goals::steps).
const LEFT: &str = "SELECT todo_id FROM goals.todos
    WHERE goal_id = $1 AND state = 'open' AND starts_with(once_key, 'connection:')";
/// The waits that ended with the goal carry its time.
const BACK: &str =
    "UPDATE goals.todos SET state = 'open', ended_by = NULL, answer_source = NULL, state_at = now()
    WHERE goal_id = $1 AND state = 'done' AND ended_by = 'core' AND state_at = $2
        AND starts_with(once_key, 'connection:')
    RETURNING todo_id";

/// Reads `{route, account}` back from the key of a wait, `connection:<goal>:` before it.
macro_rules! named_in {
    ($key:literal) => {
        concat!("substr(", $key, ", 49)::jsonb")
    };
}
pub(super) use named_in;

/// The connection as the key of its wait ends with it.
fn named(route: &str, account: Option<&str>) -> String {
    json!({"route": route, "account": account}).to_string()
}

/// The open wait of `goal` for this connection, opened when the goal has none. The caller holds its steps on it. None
/// when `agent` has already read through the connection as it is `now`, which is None while it needs a sign-in.
pub async fn wait(
    tx: &Transaction<'_>,
    goal: GoalId,
    agent: &AgentId,
    route: &str,
    account: Option<&str>,
    now: Option<&Version>,
) -> Result<Option<TodoId>, StoreError> {
    // A read saves its check under this lock too: it is either seen here or finds the to-do opened below.
    lock(tx).await?;
    if let Some(now) = now
        && checks::read_works(tx, agent, route, now).await?
    {
        return Ok(None);
    }
    let key = format!("connection:{}:{}", goal.0, named(route, account));
    if let Some(row) = tx.query_opt(OPEN, &[&key]).await? {
        return Ok(Some(TodoId(row.get(0))));
    }
    let label = account.map(|name| format!(" (account {name})"));
    let what = format!(
        "Connect {route}{} for a waiting step",
        label.unwrap_or_default()
    );
    let new = NewTodo {
        goal: Some(goal),
        task: None,
        what: &what,
        why: "A step of this goal waits until I have read through this connection. Sign in if it needs one, then ask me to read from it. If the connection is gone, or its name or account label changed, ask me to drop the step.",
        recommend: "",
        material: "",
        once_key: Some(&key),
        options: &[],
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    let todo = todo_open(tx, agent, new)
        .await?
        .expect("the goal has no open wait for this connection under the event lock");
    Ok(Some(todo))
}

/// Ends the waits of `agent`'s open goals for this connection, after a read through it worked. A stopped goal goes on
/// waiting for a read made after it resumes.
pub(crate) async fn read(
    tx: &Transaction<'_>,
    agent: &AgentId,
    route: &str,
    account: Option<&str>,
) -> Result<(), StoreError> {
    lock(tx).await?;
    end(tx, WAITING, &[&agent.as_str(), &named(route, account)]).await
}

/// The open waits of `agent`'s open goals for this connection.
pub(crate) async fn waiting(
    tx: &Transaction<'_>,
    agent: &AgentId,
    route: &str,
    account: Option<&str>,
) -> Result<Vec<Uuid>, StoreError> {
    let rows = tx
        .query(WAITING, &[&agent.as_str(), &named(route, account)])
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// Ends the waits only the dropped `task` was held by, so none stays on the person's list for nothing.
pub(super) async fn dropped(
    tx: &Transaction<'_>,
    goal: GoalId,
    task: TaskId,
) -> Result<(), StoreError> {
    end(tx, UNUSED, &[&goal.0, &task.0]).await
}

/// Ends the waits a goal leaves when it ends, since no read counts for it any more.
pub(super) async fn goal_ended(tx: &Transaction<'_>, goal: GoalId) -> Result<(), StoreError> {
    end(tx, LEFT, &[&goal.0]).await
}

/// Opens the waits again that ended with the goal at `done_at`, so its steps do not start without a read.
pub(super) async fn goal_undone(
    tx: &Transaction<'_>,
    goal: GoalId,
    done_at: SystemTime,
) -> Result<(), StoreError> {
    for row in tx.query(BACK, &[&goal.0, &done_at]).await? {
        let todo: Uuid = row.get(0);
        outgoing::reopen_for_item(tx, "todo", &todo.to_string()).await?;
        event(tx, Kind::Todo, todo).await?;
    }
    Ok(())
}

async fn end(tx: &Transaction<'_>, sql: &str, params: super::Params<'_>) -> Result<(), StoreError> {
    for row in tx.query(sql, params).await? {
        let todo = TodoId(row.get::<_, Uuid>(0));
        todo_close(tx, todo, None, EndedBy::Core, None).await?;
    }
    Ok(())
}
