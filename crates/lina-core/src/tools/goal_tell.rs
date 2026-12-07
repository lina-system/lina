//! goal_tell: points the person's words in this turn at one of the agent's goals, whose session reads them at its next
//! step or its next wake, and again if that turn failed or was interrupted. It writes no message: the person's own row
//! carries the pointer.

use serde_json::json;
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::store;

/// Every result is a goal title or a refusal that lists the agent's goals.
const BUDGET: usize = 4_000;

const GOAL: &str =
    "SELECT title FROM work.goals WHERE goal_id = $1 AND agent = $2 AND state <> 'done'";

const GOALS: &str = "SELECT goal_id::text || ' ' || title FROM work.goals
    WHERE agent = $1 AND state <> 'done'
    ORDER BY created_at, goal_id";

/// The person's latest words in the turn: its opening message or its last steer. A pointer moves no state, so it takes
/// no events lock; one that pointed elsewhere before is read again by its new goal.
const POINT: &str = "UPDATE memory.messages
    SET native = (coalesce(native, '{}') - 'told')
        || jsonb_build_object('ref', jsonb_build_object('kind', 'item', 'id', $2::text))
    WHERE message_id = (SELECT message_id FROM memory.messages
                        WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
                        ORDER BY message_id DESC LIMIT 1)";

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, id) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.turn.id,
    );
    tools.register(
        "goal_tell",
        Entry {
            description: "Pass what the person just said to one of your open or stopped goals. Use it when their \
                message is about a goal you already have (a change of direction, an answer, a new wish): the goal's \
                own session reads their words at its next step. When they have already answered what the goal needs, \
                pass that decision as decided, so the session records it and opens no to-do for it. Nothing is \
                written to the chat."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "goal": {"type": "string", "description": "The goal's id, as goal_open returned it or your goals' note names it"}
                },
                "required": ["goal"]
            }),
            step: Step::Goal,
            preview: Box::new(|args| args["goal"].as_str().unwrap_or_default().to_owned()),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, _| {
                let (store, agent) = (store.clone(), agent.clone());
                Box::pin(async move {
                    let goal = args["goal"]
                        .as_str()
                        .and_then(|goal| Uuid::parse_str(goal.trim()).ok());
                    store
                        .scoped(&agent, async |transaction| {
                            let title = match goal {
                                Some(goal) => transaction
                                    .query_opt(GOAL, &[&goal, &agent.as_str()])
                                    .await?
                                    .map(|row| row.get::<_, String>(0)),
                                None => None,
                            };
                            let (Some(goal), Some(title)) = (goal, title) else {
                                let goals: Vec<String> = transaction
                                    .query(GOALS, &[&agent.as_str()])
                                    .await?
                                    .iter()
                                    .map(|row| row.get(0))
                                    .collect();
                                let error = if goals.is_empty() {
                                    "You have no open or stopped goal. Open one with goal_open.".to_owned()
                                } else {
                                    format!(
                                        "No open or stopped goal of yours has that id. Your goals:\n{}",
                                        goals.join("\n")
                                    )
                                };
                                return Ok(json!({"error": error}));
                            };
                            if transaction
                                .execute(POINT, &[&id, &goal.to_string()])
                                .await?
                                == 0
                            {
                                return Ok(json!({"error": "This turn holds no message of the person's to pass on."}));
                            }
                            Ok(json!({"told": title}))
                        })
                        .await
                        .unwrap_or_else(|error| json!({"error": store::stored(error)}))
                })
            }),
        },
    );
}
