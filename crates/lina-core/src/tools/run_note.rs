//! run_note: words the goal session passes to the worker of a task's running run (crate::work::run_note). The run goes
//! on and keeps its claim, and no message is written.

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::goal;
use crate::store::{StoreError, Transaction};
use crate::turn;
use crate::work::{self, Noted, RunId};

/// Every result is the task's number or one short refusal.
const BUDGET: usize = 1_000;

const RUNNING: &str = "SELECT run_id FROM work.runs WHERE task_id = $1 AND state = 'running'";

#[derive(Deserialize)]
struct Arguments {
    task: i32,
    words: String,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, conversation) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.conversation,
    );
    tools.register(
        "run_note",
        Entry {
            description: "Pass a note to the worker of a task's running run, which takes it at its next step while \
                the run goes on. It is for words that do not change the task; a task whose words change it is dropped \
                and added again."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task": {"type": "integer", "description": "The task's number"},
                    "words": {"type": "string", "description": "The note, as the worker reads it"}
                },
                "required": ["task", "words"]
            }),
            step: Step::Goal,
            preview: Box::new(|args| format!("task {}", args["task"])),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, _| {
                let (store, agent) = (store.clone(), agent.clone());
                Box::pin(async move {
                    let arguments = match serde_json::from_value::<Arguments>(args) {
                        Ok(arguments) => arguments,
                        Err(error) => {
                            return json!({"error": format!("run_note arguments: {error}")});
                        }
                    };
                    store
                        .scoped(&agent, async |transaction| {
                            note(transaction, conversation, &arguments).await
                        })
                        .await
                        .unwrap_or_else(|error| json!({"error": turn::stored(error)}))
                })
            }),
        },
    );
}

async fn note(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    arguments: &Arguments,
) -> Result<Value, StoreError> {
    let n = arguments.task;
    let Some(goal) = goal::of_conversation(transaction, conversation).await? else {
        return Ok(json!({"error": "this conversation holds no goal"}));
    };
    let Some(task) = goal::task(transaction, goal.id, n).await? else {
        return Ok(json!({"error": format!("the goal has no task {n}")}));
    };
    let noted = match transaction.query_opt(RUNNING, &[&task.0]).await? {
        Some(row) => work::run_note(transaction, RunId(row.get(0)), &arguments.words).await?,
        None => Noted::NotRunning,
    };
    Ok(match noted {
        Noted::Left => json!({"noted": n}),
        Noted::NotRunning => json!({"error": format!("task {n} has no running run")}),
        Noted::NoNotes(tool) => json!({"error": format!(
            "the tool {tool} cannot take a note while it runs: to change the work, drop task {n} and add it again"
        )}),
    })
}
