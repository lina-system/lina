//! goal_set: the goal session stops, resumes or ends its goal. The record ends a goal only when every task is done or
//! dropped and every run has a verdict; the end is a card in the person's chat and a report in the goal's conversation,
//! in the same commit.

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Tools};
use crate::goal::{self, Goal};
use crate::point::{self, NewReport};
use crate::store::{AgentId, StoreError, Transaction};
use crate::turn;
use crate::work;

/// Every result is the goal's state or a refusal that lists what is left.
const BUDGET: usize = 4_000;

/// What keeps the goal from done: each planned task and each run with no verdict, in plan order.
const LEFT: &str = "SELECT n, 0, 'task ' || n || ' (' || title || ') is still planned'
    FROM work.tasks WHERE goal_id = $1 AND state = 'planned'
    UNION ALL
    SELECT t.n, r.attempt, 'run ' || r.attempt || ' of task ' || t.n || ' (' || t.title || ') is ' || r.state
        || ' and has no verdict'
    FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE t.goal_id = $1 AND r.state NOT IN ('proven', 'accepted', 'rejected', 'cancelled')
    ORDER BY 1, 2";

#[derive(Deserialize)]
struct Arguments {
    state: State,
    why: Option<String>,
    summary: Option<String>,
    #[serde(default)]
    worked: Vec<String>,
    #[serde(default)]
    failed: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Stopped,
    Open,
    Done,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, conversation) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.conversation,
    );
    tools.register(
        "goal_set",
        Entry {
            description: "Stop, resume or end the goal. stopped holds it with the reason and cancels its runs on the \
                way, open resumes a stopped goal, done ends it when every task is done or dropped and every run has a \
                verdict. The end is reported to the person: give a summary of what stands, and what worked and what \
                failed in how the goal went."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "state": {"type": "string", "enum": ["stopped", "open", "done"], "description": "The goal's new state"},
                    "why": {"type": "string", "description": "For stopped: why the goal stops"},
                    "summary": {"type": "string", "description": "For done: what stands now that the goal is done, as the person reads it"},
                    "worked": {"type": "array", "items": {"type": "string"}, "description": "For done: what worked in how the goal went, one line each"},
                    "failed": {"type": "array", "items": {"type": "string"}, "description": "For done: what failed or cost a redo, one line each"}
                },
                "required": ["state"]
            }),
            preview: Box::new(|args| args["state"].as_str().unwrap_or_default().to_owned()),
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
                        Err(error) => return json!({"error": format!("goal_set arguments: {error}")}),
                    };
                    let blank = |text: &Option<String>| text.as_deref().is_none_or(|text| text.trim().is_empty());
                    match arguments.state {
                        State::Stopped if blank(&arguments.why) => {
                            return json!({"error": "stopping the goal needs a why"});
                        }
                        State::Done if blank(&arguments.summary) => {
                            return json!({"error": "ending the goal needs a summary"});
                        }
                        _ => {}
                    }
                    store
                        .scoped(&agent, async |transaction| {
                            set(transaction, &agent, conversation, &arguments).await
                        })
                        .await
                        .unwrap_or_else(|error| json!({"error": turn::stored(error)}))
                })
            }),
        },
    );
}

async fn set(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    arguments: &Arguments,
) -> Result<Value, StoreError> {
    let Some(goal) = goal::of_conversation(transaction, conversation).await? else {
        return Ok(json!({"error": "this conversation holds no goal"}));
    };
    let (changed, state) = match arguments.state {
        State::Stopped => {
            let why = arguments.why.as_deref().unwrap_or_default().trim();
            (work::goal_stop(transaction, goal.id, why).await?, "stopped")
        }
        State::Open => (work::goal_resume(transaction, goal.id).await?, "open"),
        State::Done => return done(transaction, agent, &goal, arguments).await,
    };
    if !changed {
        return Ok(json!({"error": format!("the goal is {}", goal.state)}));
    }
    Ok(json!({"goal": state}))
}

/// Ends the goal with its retro, its card in the person's chat and its report; a refusal names what is left.
async fn done(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    goal: &Goal,
    arguments: &Arguments,
) -> Result<Value, StoreError> {
    let Some(chat) = goal::chat(transaction, agent).await? else {
        return Ok(json!({"error": goal::UNSERVED}));
    };
    if !work::goal_done(transaction, goal.id, &arguments.worked, &arguments.failed).await? {
        if goal.state != "open" {
            return Ok(json!({"error": format!("the goal is {}", goal.state)}));
        }
        let left: Vec<String> = transaction
            .query(LEFT, &[&goal.id.0])
            .await?
            .iter()
            .map(|row| row.get(2))
            .collect();
        return Ok(json!({"error": format!(
            "The goal is not done yet: {}. Judge each run that waits for a verdict, and finish or drop each planned \
             task first.",
            left.join("; ")
        )}));
    }
    point::card(transaction, chat, goal.id.0).await?;
    let summary = arguments.summary.as_deref().unwrap_or_default().trim();
    let title = format!("Goal done: {}", goal.title);
    let report = NewReport {
        title: &title,
        summary: &goal::one_line(summary),
        body: &body(summary, &arguments.worked, &arguments.failed),
        line: &title,
        item: Some(goal.id.0),
    };
    point::report_save(transaction, goal.conversation, &report).await?;
    Ok(json!({"goal": "done"}))
}

/// The summary, then what worked and what failed as lists; an empty list is left out.
fn body(summary: &str, worked: &[String], failed: &[String]) -> String {
    let mut body = summary.to_owned();
    for (heading, lines) in [("Worked", worked), ("Failed", failed)] {
        if !lines.is_empty() {
            let lines: Vec<String> = lines.iter().map(|line| format!("- {line}")).collect();
            body += &format!("\n\n## {heading}\n\n{}", lines.join("\n"));
        }
    }
    body
}
