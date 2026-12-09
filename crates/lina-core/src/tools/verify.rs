//! verify: the goal session's verdict on a run the core could not prove, or a retry of a task with a new brief. An
//! accepted run makes its task done, and the goal's item shows it; a retry is one more attempt, started by the goal's
//! agent (`StartedBy::Agent`), within the task's attempts and the goal's runs on their way.

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::drive::{self, LIMITS, Rejected};
use crate::events;
use crate::goal::{self, Goal};
use crate::store::{self, AgentId, StoreError, Transaction};
use crate::work::{self, NewRun, RunId, StartedBy, TaskId};

/// Every result is the task's number or one short refusal.
const BUDGET: usize = 1_000;

const UNVERIFIED: &str = "SELECT run_id FROM work.runs WHERE task_id = $1 AND state = 'unverified'";

/// A lost machine's run is no attempt of the task's.
const ATTEMPTS: &str = "SELECT count(*) FROM work.runs WHERE task_id = $1 AND cause <> 'lost'";

const TASK: &str = "SELECT brief, tool FROM work.tasks WHERE task_id = $1";

/// The task's last run, which a retry follows.
const LAST: &str =
    "SELECT state, cause, result FROM work.runs WHERE task_id = $1 ORDER BY attempt DESC LIMIT 1";

#[derive(Deserialize)]
struct Arguments {
    task: i32,
    verdict: Verdict,
    note: String,
    brief: Option<String>,
    line: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Verdict {
    Accept,
    Reject,
    Retry,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, conversation) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.conversation,
    );
    tools.register(
        "verify",
        Entry {
            description: "Verify a task's run that the core could not prove (its result says blocked, or it left no \
                readable RESULT.md), or retry a task. accept makes the task done; reject leaves it planned for you to \
                plan anew; retry rejects the run that waits, if any, and queues the task again with a better brief. \
                Read the run's result in the digest before you verify."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task": {"type": "integer", "description": "The task's number"},
                    "verdict": {"type": "string", "enum": ["accept", "reject", "retry"], "description": "accept when the run did what the task's done condition asks, reject when it did not, retry to run the task again"},
                    "note": {"type": "string", "description": "Why: the facts you verified by, kept with the run"},
                    "brief": {"type": "string", "description": "For retry: the new brief, with what the last run missed; left out, the task's own brief"},
                    "line": {"type": "string", "description": "One sentence on where the goal stands now, in the person's terms and language; name no tool, machine, path or command"}
                },
                "required": ["task", "verdict", "note"]
            }),
            step: Step::Goal,
            preview: Box::new(|args| {
                format!(
                    "task {} {}",
                    args["task"],
                    args["verdict"].as_str().unwrap_or_default()
                )
            }),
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
                        Err(error) => return json!({"error": format!("verify arguments: {error}")}),
                    };
                    store
                        .scoped(&agent, async |transaction| {
                            verify(transaction, &agent, conversation, &arguments).await
                        })
                        .await
                        .unwrap_or_else(|error| json!({"error": store::stored(error)}))
                })
            }),
        },
    );
}

async fn verify(
    transaction: &Transaction<'_>,
    agent: &AgentId,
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
    let unverified = transaction
        .query_opt(UNVERIFIED, &[&task.0])
        .await?
        .map(|row| RunId(row.get(0)));
    let verdict = match arguments.verdict {
        Verdict::Accept => work::Verdict::Accepted,
        Verdict::Reject => work::Verdict::Rejected,
        Verdict::Retry => {
            return retry(transaction, agent, &goal, task, unverified, arguments).await;
        }
    };
    let verified = match unverified {
        Some(run) => work::run_verdict(transaction, run, agent, verdict, &arguments.note).await?,
        None => false,
    };
    if !verified {
        return Ok(json!({"error": format!("task {n} has no run that waits for a verdict")}));
    }
    line(transaction, &goal, arguments).await?;
    Ok(json!({"verified": n}))
}

/// Rejects the run that waits for a verdict, if any, and queues the task's next attempt, started by the goal's agent.
async fn retry(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    goal: &Goal,
    task: TaskId,
    unverified: Option<RunId>,
    arguments: &Arguments,
) -> Result<Value, StoreError> {
    // The driver queues under this lock too, so the count of runs on their way holds until this commits.
    transaction.execute(events::LOCK, &[]).await?;
    let n = arguments.task;
    let attempts: i64 = transaction.query_one(ATTEMPTS, &[&task.0]).await?.get(0);
    if attempts >= LIMITS.attempts {
        return Ok(json!({"error": format!(
            "task {n} already had {} attempts: drop it, plan it anew, or ask the person",
            LIMITS.attempts
        )}));
    }
    if goal.state != "open" {
        return Ok(
            json!({"error": format!("the goal is {}: resume it with goal_set first", goal.state)}),
        );
    }
    let live = drive::live(transaction, goal.id).await?;
    if live >= LIMITS.live {
        return Ok(json!({"error": format!(
            "the goal has {live} runs on their way, the most at once: retry task {n} when one of them has ended; if \
             its run waits for your verdict, reject it now"
        )}));
    }
    if let Some(run) = unverified {
        work::run_verdict(
            transaction,
            run,
            agent,
            work::Verdict::Rejected,
            &arguments.note,
        )
        .await?;
    }
    let row = transaction.query_one(TASK, &[&task.0]).await?;
    let last = transaction.query_opt(LAST, &[&task.0]).await?;
    let rejected = last
        .as_ref()
        .filter(|last| last.get::<_, &str>(0) == "rejected")
        .map(|last| Rejected {
            cause: last.get(1),
            result: last.get(2),
        });
    let base = arguments.brief.as_deref().unwrap_or(row.get(0));
    let brief = drive::brief(transaction, task, base, rejected).await?;
    let new = NewRun {
        brief: &brief,
        started_by: StartedBy::Agent,
        tool: row.get(1),
    };
    if work::run_queue(transaction, task, new).await?.is_none() {
        return Ok(
            json!({"error": format!("task {n} has a run on its way, is handed to an agent or is no longer planned")}),
        );
    }
    line(transaction, goal, arguments).await?;
    Ok(json!({"queued": n}))
}

async fn line(
    transaction: &Transaction<'_>,
    goal: &Goal,
    arguments: &Arguments,
) -> Result<(), StoreError> {
    if let Some(line) = &arguments.line {
        work::line_set(transaction, goal.id.0, line).await?;
    }
    Ok(())
}
