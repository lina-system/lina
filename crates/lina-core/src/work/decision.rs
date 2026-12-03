//! A decision of a goal: one sentence, who made it and, for a choice, its tier. A row never changes.

use super::{GoalId, Kind, TodoId, event, lock, touch};
use crate::store::{StoreError, Transaction};

/// The row's agent is the goal's.
const ADD: &str =
    "INSERT INTO work.decisions (goal_id, agent, sentence, origin, tier, todo_id, message_id)
    SELECT goal_id, agent, $2, $3, $4, $5, $6 FROM work.goals WHERE goal_id = $1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Person,
    Agent,
}

impl Origin {
    fn as_str(self) -> &'static str {
        match self {
            Origin::Person => "person",
            Origin::Agent => "agent",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Decision<'a> {
    pub sentence: &'a str,
    pub origin: Origin,
    /// 1, 2 or 3 of a choice.
    pub tier: Option<i16>,
    /// The to-do whose answer it is.
    pub todo: Option<TodoId>,
    /// The person's message it comes from.
    pub message: Option<i64>,
}

/// Records one decision of the goal, which marks the goal changed.
pub async fn decision_add(
    transaction: &Transaction<'_>,
    goal: GoalId,
    decision: Decision<'_>,
) -> Result<(), StoreError> {
    lock(transaction).await?;
    transaction
        .execute(
            ADD,
            &[
                &goal.0,
                &decision.sentence,
                &decision.origin.as_str(),
                &decision.tier,
                &decision.todo.map(|todo| todo.0),
                &decision.message,
            ],
        )
        .await?;
    touch(transaction, goal).await?;
    event(transaction, Kind::Goal, goal.0).await
}
