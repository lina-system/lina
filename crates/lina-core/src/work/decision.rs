//! A decision of a goal: one sentence or the data of a write the core made, who made it, for a choice its tier, and for
//! an agent's tier-3 choice what it rests on. A row never changes.

use super::{GoalId, Kind, TodoId, event, lock, touch};
use crate::store::{StoreError, Transaction};

/// The row's agent is the goal's.
const ADD: &str =
    "INSERT INTO work.decisions (goal_id, agent, sentence, data, origin, tier, todo_id, message_id, why)
    SELECT goal_id, agent, $2, $3, $4, $5, $6, $7, $8 FROM work.goals WHERE goal_id = $1";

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

/// What a decision holds: the sentence of the model or the person, or the data of a write the core made.
#[derive(Clone, Copy, Debug)]
pub enum Content<'a> {
    Sentence(&'a str),
    Data(&'a serde_json::Value),
}

#[derive(Clone, Copy, Debug)]
pub struct Decision<'a> {
    pub content: Content<'a>,
    pub origin: Origin,
    /// 1, 2 or 3 of a choice.
    pub tier: Option<i16>,
    /// The to-do whose answer it is.
    pub todo: Option<TodoId>,
    /// The person's message it comes from.
    pub message: Option<i64>,
    /// What an agent's tier-3 choice rests on and what changes if it is wrong, in one or two sentences.
    pub why: Option<&'a str>,
}

/// Records one decision of the goal, which marks the goal changed.
pub async fn decision_add(
    transaction: &Transaction<'_>,
    goal: GoalId,
    decision: Decision<'_>,
) -> Result<(), StoreError> {
    let (sentence, data) = match decision.content {
        Content::Sentence(sentence) => (Some(sentence), None),
        Content::Data(data) => (None, Some(data)),
    };
    lock(transaction).await?;
    transaction
        .execute(
            ADD,
            &[
                &goal.0,
                &sentence,
                &data,
                &decision.origin.as_str(),
                &decision.tier,
                &decision.todo.map(|todo| todo.0),
                &decision.message,
                &decision.why,
            ],
        )
        .await?;
    touch(transaction, goal).await?;
    event(transaction, Kind::Goal, goal.0).await
}
