//! notice: one line the goal's agent tells the person, written as its notice (crate::work::notice_add). It is never a
//! to-do and never a card, and it sends no frame and writes no message.

use serde_json::{Value, json};

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::goal;
use crate::store::{AgentId, Store};
use crate::turn;
use crate::work::{self, Notice};

/// Every result is a notice id or one short refusal.
const BUDGET: usize = 200;

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, conversation) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.conversation,
    );
    tools.register(
        "notice",
        Entry {
            description: "Tell the person one line they should know and need not act on: something that happened in \
                this goal. It goes to their notices, never to a to-do or a card. A tier-2 decision you record with plan \
                is told by itself. For a decision that is theirs, use todo_open."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "line": {"type": "string", "description": "One sentence, in the person's language."}
                },
                "required": ["line"]
            }),
            step: Step::Other,
            preview: Box::new(|args| {
                let line = args["line"].as_str().unwrap_or_default();
                line.split_whitespace().collect::<Vec<_>>().join(" ")
            }),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, _| {
                let (store, agent) = (store.clone(), agent.clone());
                Box::pin(async move { tell(&store, &agent, conversation, &args).await })
            }),
        },
    );
}

async fn tell(store: &Store, agent: &AgentId, conversation: uuid::Uuid, args: &Value) -> Value {
    let line = args["line"].as_str().unwrap_or_default().trim();
    if line.is_empty() {
        return json!({"error": "a notice needs a line: one sentence for the person"});
    }
    if !crate::voice::checks::sole_sentence(line) {
        return json!({"error": "a notice is one line and one sentence"});
    }
    let written = store
        .scoped(agent, async |transaction| {
            let goal = goal::of_conversation(transaction, conversation).await?;
            work::notice_add(
                transaction,
                agent,
                Notice::Word(line),
                goal.map(|goal| goal.id.0),
            )
            .await
        })
        .await;
    match written {
        Ok(notice) => json!({"notice_id": notice.0}),
        Err(error) => json!({"error": turn::stored(error)}),
    }
}
