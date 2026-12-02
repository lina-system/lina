//! goal_open: a goal the person asked for in the conversation. It gets a conversation and a session of its own, which
//! plans it, hands out its tasks and reports back; no card is written at open.

use serde_json::json;

use super::{Entry, Needs, Sharing, Tools};
use crate::goal;
use crate::turn;

/// Every result is a goal id or one short refusal.
const BUDGET: usize = 1_000;

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent) = (needs.services.store.clone(), needs.agent.clone());
    tools.register(
        "goal_open",
        Entry {
            description: "Open a goal for work the person asks for that takes more than this conversation can do now: \
                several steps, a change to a repository, research, anything that needs workers. The goal gets a \
                session of its own that plans it into tasks, hands them out, checks the results and reports in this \
                conversation. Do not open a goal for a question you can answer now, and do not open a second goal \
                for work an open goal already holds: point the person's words at it with goal_tell."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string", "description": "A short title of the goal, as the person would name it"},
                    "direction": {"type": "string", "description": "What the person wants, with every requirement, preference and limit they gave, in their terms"}
                },
                "required": ["title", "direction"]
            }),
            preview: Box::new(|args| args["title"].as_str().unwrap_or_default().to_owned()),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _| {
                let (store, agent) = (store.clone(), agent.clone());
                Box::pin(async move {
                    let title = args["title"].as_str().unwrap_or_default().trim();
                    let Some(direction) = args["direction"].as_str() else {
                        return json!({"error": "goal_open needs a direction: what the person wants"});
                    };
                    if title.is_empty() {
                        return json!({"error": "goal_open needs a title"});
                    }
                    store
                        .scoped(&agent, async |transaction| {
                            let Some(row) = turn::agent(transaction, &agent).await? else {
                                return Ok(json!({"error": goal::UNSERVED}));
                            };
                            let id = goal::open(transaction, &agent, &row, title, direction).await?;
                            Ok(json!({
                                "goal": id.0,
                                "title": title,
                                "next": "The goal's own session plans it now and reports in this conversation."
                            }))
                        })
                        .await
                        .unwrap_or_else(|error| json!({"error": turn::stored(error)}))
                })
            }),
        },
    );
}
