//! An open goal the contract tests start from, in a conversation of kind goal.

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId};
use uuid::Uuid;

/// An open goal of `agent` in a new conversation of kind goal, which no core function makes yet, and that
/// conversation.
pub(crate) async fn goal(store: &Store, agent: &str, title: &str) -> (GoalId, Uuid) {
    let agent = AgentId::new(agent);
    let conversation: Uuid = store
        .scoped(&agent, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), $1, 'goal', 'You are a LINA agent.')
                     RETURNING conversation_id",
                    &[&agent.as_str()],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    let goal = store
        .shared(async |transaction| {
            work::goal_open(
                transaction,
                &agent,
                conversation,
                title,
                "do it",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap();
    (goal, conversation)
}
