//! wait_open: a to-do on the person, kept by this agent and recorded only with its reason and a recommendation. In a
//! goal's conversation it names the goal, and the task when one is given. Its card goes to the person's chat either
//! way, in the same commit.

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Tools};
use crate::goal;
use crate::point;
use crate::store::{AgentId, StoreError, Transaction};
use crate::turn::{self, Kind};
use crate::work::{self, NewWait};

/// Every result is a to-do id or one short refusal.
const BUDGET: usize = 1_000;

#[derive(Deserialize)]
struct Arguments {
    what: String,
    why: String,
    recommend: String,
    #[serde(default)]
    options: Vec<String>,
    due: Option<String>,
    #[serde(default)]
    material: String,
    task: Option<i32>,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, conversation) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.conversation,
    );
    let mut parameters = json!({
        "type": "object",
        "properties": {
            "what": {"type": "string", "description": "What the person must do or decide, as one short line"},
            "why": {"type": "string", "description": "Why it is needed: what waits on it"},
            "recommend": {"type": "string", "description": "Your recommendation; one of options when options are given"},
            "options": {"type": "array", "items": {"type": "string"}, "description": "The answers you offer, for a decision; leave out for a plain to-do"},
            "due": {"type": "string", "description": "The date it is due, YYYY-MM-DD"},
            "material": {"type": "string", "description": "What the person needs at hand to answer: the facts, links, drafts"}
        },
        "required": ["what", "why", "recommend"]
    });
    if needs.kind == Kind::Goal {
        parameters["properties"]["task"] = json!({"type": "integer", "description": "The number of the task that waits on it; it does not start until the to-do is done"});
    }
    tools.register(
        "wait_open",
        Entry {
            description: "Put a to-do on the person: a decision, an answer or an action only they can give. It is the \
                only way to ask the person something that outlives this turn. Always give the reason and your \
                recommendation."
                .to_owned(),
            parameters,
            preview: Box::new(|args| args["what"].as_str().unwrap_or_default().to_owned()),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _| {
                let (store, agent) = (store.clone(), agent.clone());
                Box::pin(async move {
                    let arguments = match serde_json::from_value::<Arguments>(args) {
                        Ok(arguments) => arguments,
                        Err(error) => return json!({"error": format!("wait_open arguments: {error}")}),
                    };
                    let due = match checked(&arguments) {
                        Ok(due) => due,
                        Err(refusal) => return json!({"error": refusal}),
                    };
                    store
                        .scoped(&agent, async |transaction| {
                            open(transaction, &agent, conversation, &arguments, due).await
                        })
                        .await
                        .unwrap_or_else(|error| json!({"error": turn::stored(error)}))
                })
            }),
        },
    );
}

/// The due date, or the refusal of arguments the record would not take.
fn checked(arguments: &Arguments) -> Result<Option<NaiveDate>, String> {
    if [&arguments.what, &arguments.why, &arguments.recommend]
        .iter()
        .any(|text| text.trim().is_empty())
    {
        return Err(
            "a to-do needs what, why and recommend: it is recorded only with its reason and your recommendation"
                .to_owned(),
        );
    }
    if !arguments.options.is_empty() && !arguments.options.contains(&arguments.recommend) {
        return Err("recommend must be one of the options".to_owned());
    }
    arguments
        .due
        .as_deref()
        .map(|due| {
            due.parse::<NaiveDate>()
                .map_err(|_| format!("due '{due}' is not a date of the form YYYY-MM-DD"))
        })
        .transpose()
}

async fn open(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    arguments: &Arguments,
    due: Option<NaiveDate>,
) -> Result<Value, StoreError> {
    let Some(chat) = goal::chat(transaction, agent).await? else {
        return Ok(json!({"error": goal::UNSERVED}));
    };
    let goal = goal::of_conversation(transaction, conversation).await?;
    let task = match (&goal, arguments.task) {
        (Some(goal), Some(n)) => match goal::task(transaction, goal.id, n).await? {
            Some(task) => Some(task),
            None => return Ok(json!({"error": format!("the goal has no task {n}")})),
        },
        _ => None,
    };
    let new = NewWait {
        goal: goal.as_ref().map(|goal| goal.id),
        task,
        what: &arguments.what,
        why: &arguments.why,
        recommend: &arguments.recommend,
        material: &arguments.material,
        awaited: None,
        once_key: None,
        options: &arguments.options,
        due,
    };
    let wait = work::wait_open(transaction, agent, new)
        .await?
        .expect("a to-do with no once key always opens");
    point::card(transaction, chat, wait.0).await?;
    Ok(json!({"todo": wait.0}))
}
