//! todo_close: ends an open to-do this agent keeps, with the answer, as the agent's: on the person's word in the
//! conversation, or on clear evidence that it is settled.

use serde_json::json;
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Tools};
use crate::turn;
use crate::work::{self, EndedBy, TodoId};

/// Every result is a to-do id or one short refusal.
const BUDGET: usize = 1_000;

const KEEPER: &str = "SELECT FROM work.todos WHERE todo_id = $1 AND keeper = $2";

const NOT_KEPT: &str = "no open to-do you keep has that id";

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent) = (needs.services.store.clone(), needs.agent.clone());
    tools.register(
        "todo_close",
        Entry {
            description: "End an open to-do you keep, with its answer: when the person gave it in the conversation, \
                or when it is settled on clear evidence. The answer is one line: what was decided or done."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "todo": {"type": "string", "description": "The to-do's id"},
                    "answer": {"type": "string", "description": "What was decided or done, in one line"}
                },
                "required": ["todo", "answer"]
            }),
            preview: Box::new(|args| args["todo"].as_str().unwrap_or_default().to_owned()),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, _| {
                let (store, agent) = (store.clone(), agent.clone());
                Box::pin(async move {
                    let Some(answer) = args["answer"].as_str() else {
                        return json!({"error": "todo_close needs an answer"});
                    };
                    let Some(todo) = args["todo"]
                        .as_str()
                        .and_then(|todo| Uuid::parse_str(todo.trim()).ok())
                    else {
                        return json!({"error": NOT_KEPT});
                    };
                    store
                        .scoped(&agent, async |transaction| {
                            let kept = transaction
                                .query_opt(KEEPER, &[&todo, &agent.as_str()])
                                .await?
                                .is_some();
                            // The close is guarded by state, so of two calls on one to-do only the first closes it.
                            if !kept || !work::todo_close(transaction, TodoId(todo), answer, EndedBy::Agent).await? {
                                return Ok(json!({"error": NOT_KEPT}));
                            }
                            Ok(json!({"closed": todo}))
                        })
                        .await
                        .unwrap_or_else(|error| json!({"error": turn::stored(error)}))
                })
            }),
        },
    );
}
