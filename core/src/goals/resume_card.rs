//! The card that asks the person whether a stopped goal goes on. Only their own tap on it resumes the goal.

use std::time::SystemTime;

use serde_json::json;
use uuid::Uuid;

use super::{EndedBy, GoalId, NewTodo, OpenedBy, TodoId, exists, lock, query_opt_col};
use crate::intake::{GroundsCheck, check_stored_resume_grounds};
use crate::permissions::ask::todo::{APPROVE, REJECT};
use crate::permissions::floor::GOAL_RESUME;
use crate::store::{AgentId, StoreError, Transaction};

/// A card's once key names the goal and the stop it asks about, so a card of an earlier stop resumes no later one.
macro_rules! stop_key {
    () => {
        "'resume:' || g.goal_id || ':' || (extract(epoch FROM g.state_at) * 1000000)::bigint"
    };
}
const STOPPED: &str = concat!(
    "SELECT g.agent, g.title, ",
    stop_key!(),
    " FROM goals.goals g WHERE g.goal_id = $1 AND g.state = 'stopped'"
);
const OPEN: &str = "SELECT todo_id FROM goals.todos WHERE once_key = $1 AND state = 'open'";
const DECLINED: &str = concat!(
    "SELECT max(w.state_at) FROM goals.goals g JOIN goals.todos w ON w.once_key = ",
    stop_key!(),
    " WHERE g.goal_id = $1 AND g.state = 'stopped'
      AND w.state = 'done' AND w.ended_by = 'person' AND w.answer = 'reject'
      AND NOT EXISTS (SELECT FROM goals.todos o WHERE o.once_key = w.once_key AND o.state = 'open')"
);
const IS_CARD: &str =
    "SELECT FROM goals.todos WHERE todo_id = $1 AND starts_with(once_key, 'resume:')";
const ANSWERED: &str = concat!(
    "SELECT g.goal_id, w.answer = 'approve', g.state = 'stopped' AND w.once_key = ",
    stop_key!(),
    " FROM goals.todos w JOIN goals.goals g ON g.goal_id = w.goal_id WHERE w.todo_id = $1"
);
const OPEN_OF_GOAL: &str =
    "SELECT todo_id FROM goals.todos WHERE state = 'open' AND starts_with(once_key, $1)";

/// Opens the card for the goal's current stop, or finds the open one. `None` when the goal is not stopped.
pub async fn ask(tx: &Transaction<'_>, goal: GoalId) -> Result<Option<TodoId>, StoreError> {
    lock(tx).await?;
    let Some(stopped) = tx.query_opt(STOPPED, &[&goal.0]).await? else {
        return Ok(None);
    };
    let key: &str = stopped.get(2);
    if let Some(open) = query_opt_col::<Uuid>(tx, OPEN, &[&key]).await? {
        return Ok(Some(TodoId(open)));
    }
    let text = format!("Resume the goal \"{}\"?", stopped.get::<_, &str>(1));
    let todo = super::todo_open(
        tx,
        &AgentId::new(stopped.get::<_, &str>(0)),
        NewTodo {
            goal: Some(goal),
            task: None,
            what: &text,
            why: "",
            recommend: "",
            material: "",
            once_key: Some(key),
            options: &[REJECT.to_owned(), APPROVE.to_owned()],
            due: None,
            judgement: true,
            held: false,
            opened_by: OpenedBy::Agent,
        },
    )
    .await?
    .expect("the stop has no open card under the event lock");
    super::todo_approval(tx, todo, GOAL_RESUME, &json!({"target": text})).await?;
    Ok(Some(todo))
}

/// When the person last chose to leave the goal's current stop as it is, unless they are being asked again.
pub(crate) async fn declined(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Option<SystemTime>, StoreError> {
    lock(tx).await?;
    super::query_col(tx, DECLINED, &[&goal.0]).await
}

pub(crate) async fn is_card(tx: &Transaction<'_>, todo: TodoId) -> Result<bool, StoreError> {
    exists(tx, IS_CARD, &[&todo.0]).await
}

/// Acts on the person's answer, in the transaction that ended the card. When their yes no longer resumes the goal, the
/// card's line says why.
pub(crate) async fn answered(tx: &Transaction<'_>, todo: TodoId) -> Result<(), StoreError> {
    let row = tx.query_one(ANSWERED, &[&todo.0]).await?;
    let (approved, this_stop): (bool, bool) = (row.get(1), row.get(2));
    if !approved {
        return Ok(());
    }
    let goal = GoalId(row.get(0));
    let line = if !this_stop {
        "Not resumed: this card asked about an earlier stop.".to_owned()
    } else if super::goal_resume(tx, goal).await? {
        return Ok(());
    } else if let GroundsCheck::Invalid { reason, .. } =
        check_stored_resume_grounds(tx, goal).await?
    {
        format!("Not resumed: {reason}.")
    } else {
        "Not resumed: what the goal rests on changed.".to_owned()
    };
    super::todo_line(tx, todo, &line).await?;
    Ok(())
}

/// Closes the goal's open card once the goal goes on without it.
pub(super) async fn close(tx: &Transaction<'_>, goal: GoalId) -> Result<(), StoreError> {
    for row in tx
        .query(OPEN_OF_GOAL, &[&format!("resume:{}:", goal.0)])
        .await?
    {
        let note = Some("The goal went on without this card.");
        super::todo_close(tx, TodoId(row.get(0)), None, EndedBy::Core, note).await?;
    }
    Ok(())
}
