//! plan: the goal session's change of its plan. It adds tasks, drops planned ones with the reason, records decided
//! lines and the session's line on the goal, in one commit. When tasks were added or dropped, the plan as the rows now
//! hold it is a report in the goal's conversation, written in the same commit.

use serde::Deserialize;
use serde_json::{Value, json};
use tokio_postgres::Row;
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Tools};
use crate::goal;
use crate::point::{self, NewReport};
use crate::store::{StoreError, Transaction};
use crate::turn;
use crate::work::{self, NewTask, TaskKind};

/// Every result is the added tasks' numbers and titles, or one short refusal.
const BUDGET: usize = 4_000;

/// The plan after the change, in order, as the work view words each task's state.
const PLAN: &str = "SELECT t.task_id, t.n, t.title, t.done_when, i.state, t.state_why
    FROM work.tasks t JOIN work.items i ON i.item_id = t.task_id
    WHERE t.goal_id = $1
    ORDER BY t.n";

const DECIDED: &str = "SELECT decided FROM work.goals WHERE goal_id = $1";

#[derive(Deserialize)]
struct Arguments {
    #[serde(default)]
    add: Vec<Add>,
    #[serde(default)]
    drop: Vec<Removal>,
    #[serde(default)]
    decided: Vec<String>,
    line: Option<String>,
}

#[derive(Deserialize)]
struct Add {
    title: String,
    done_when: String,
    kind: AddKind,
    repo: Option<String>,
    base: Option<String>,
    brief: String,
    tool: Option<String>,
    #[serde(default)]
    after: Vec<i32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum AddKind {
    Code,
    Other,
}

#[derive(Deserialize)]
struct Removal {
    task: i32,
    why: String,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, conversation) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.conversation,
    );
    tools.register(
        "plan",
        Entry {
            description: "Change the goal's plan: add tasks, drop planned ones, record what is decided, and set your \
                one line on where the goal stands. Plan in stages: add what can start now, and plan the next stage \
                when you are woken with nothing pending. A task starts by itself once every task in its `after` is \
                done. Give at least one of add, drop, decided or line."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "add": {
                        "type": "array",
                        "description": "New tasks, numbered after the goal's last one in this order",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": {"type": "string", "description": "A short title of the task"},
                                "done_when": {"type": "string", "description": "What a check can decide the task by, e.g. 'the tests in the pull request pass' or 'RESULT.md names report.md, which lists five vendors'"},
                                "kind": {"type": "string", "enum": ["code", "other"], "description": "'code' for commits on a branch of a repository, judged by its forge; 'other' for anything else, proven by the RESULT.md of its run and the files it names"},
                                "repo": {"type": "string", "description": "The repository of a code task, e.g. 'owner/name'"},
                                "base": {"type": "string", "description": "The branch a code task starts from; the default branch when left out"},
                                "brief": {"type": "string", "description": "Everything the worker needs, since it reads nothing else: what to do, where, and what to leave"},
                                "tool": {"type": "string", "description": "The coding tool that must run it, e.g. 'claude'; 'subagent' for a short look-up; left out, the machine that takes it chooses"},
                                "after": {"type": "array", "items": {"type": "integer"}, "description": "The numbers of the tasks that must be done first"}
                            },
                            "required": ["title", "done_when", "kind", "brief"]
                        }
                    },
                    "drop": {
                        "type": "array",
                        "description": "Planned tasks to drop; a dropped task never runs, and its run on the way is cancelled",
                        "items": {
                            "type": "object",
                            "properties": {
                                "task": {"type": "integer", "description": "The task's number"},
                                "why": {"type": "string", "description": "Why it is dropped"}
                            },
                            "required": ["task", "why"]
                        }
                    },
                    "decided": {"type": "array", "items": {"type": "string"}, "description": "Lines on what is now decided, one fact each, kept for every later turn"},
                    "line": {"type": "string", "description": "Your one sentence on where the goal stands, which the person sees on it"}
                }
            }),
            preview: Box::new(|args| {
                let count = |key: &str| args[key].as_array().map_or(0, Vec::len);
                format!("+{} -{}", count("add"), count("drop"))
            }),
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
                        Err(error) => return json!({"error": format!("plan arguments: {error}")}),
                    };
                    let add = match tasks(&arguments.add) {
                        Ok(add) => add,
                        Err(refusal) => return json!({"error": refusal}),
                    };
                    if let Some(refusal) = refused(&arguments) {
                        return json!({"error": refusal});
                    }
                    store
                        .scoped(&agent, async |transaction| {
                            change(transaction, conversation, &arguments, &add).await
                        })
                        .await
                        .unwrap_or_else(|error| json!({"error": turn::stored(error)}))
                })
            }),
        },
    );
}

/// Applies the change in one commit and, when tasks were added or dropped, writes the plan as a report in the goal's
/// conversation. Returns the added tasks with their numbers.
async fn change(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    arguments: &Arguments,
    add: &[NewTask],
) -> Result<Value, StoreError> {
    let Some(goal) = goal::of_conversation(transaction, conversation).await? else {
        return Ok(json!({"error": "this conversation holds no goal"}));
    };
    if goal.state != "open" {
        return Ok(
            json!({"error": format!("the goal is {}: resume it with goal_set first", goal.state)}),
        );
    }
    let mut dropped = Vec::new();
    for removal in &arguments.drop {
        let Some(task) = goal::task(transaction, goal.id, removal.task).await? else {
            return Ok(json!({"error": format!("the goal has no task {}", removal.task)}));
        };
        dropped.push((task, removal.why.as_str()));
    }
    let added = work::plan_change(transaction, goal.id, add, &dropped).await?;
    if !arguments.decided.is_empty() {
        work::goal_decide(transaction, goal.id, &arguments.decided).await?;
    }
    if let Some(line) = &arguments.line {
        work::line_set(transaction, goal.id.0, line).await?;
    }
    let plan = transaction.query(PLAN, &[&goal.id.0]).await?;
    let new = |row: &&Row| added.iter().any(|task| task.0 == row.get::<_, Uuid>(0));
    if !add.is_empty() || !dropped.is_empty() {
        let decided: Vec<String> = transaction.query_one(DECIDED, &[&goal.id.0]).await?.get(0);
        // A plan is set when every task it holds is new.
        let set = plan.len() == added.len();
        let summary = if set {
            format!("{} tasks, first: {}", plan.len(), title(&plan[0]))
        } else {
            let added: Vec<&str> = plan.iter().filter(new).map(title).collect();
            let dropped: Vec<&str> = plan
                .iter()
                .filter(|row| {
                    arguments
                        .drop
                        .iter()
                        .any(|removal| removal.task == row.get::<_, i32>(1))
                })
                .map(title)
                .collect();
            changes(&added, &dropped)
        };
        let report = NewReport {
            title: &format!("Plan: {}", goal.title),
            summary: &goal::one_line(&summary),
            body: &body(&plan, &decided),
            line: if set {
                "The plan is set."
            } else {
                "The plan changed."
            },
            item: Some(goal.id.0),
        };
        point::report_save(transaction, goal.conversation, &report).await?;
    }
    let tasks: Vec<Value> = plan
        .iter()
        .filter(new)
        .map(|row| json!({"n": row.get::<_, i32>(1), "title": title(row)}))
        .collect();
    Ok(json!({"tasks": tasks}))
}

/// The new tasks the table takes, or the refusal of the first it would not.
fn tasks(add: &[Add]) -> Result<Vec<NewTask>, String> {
    add.iter()
        .map(|task| {
            if task.title.trim().is_empty() || task.done_when.trim().is_empty() {
                return Err("every task needs a title and a done_when".to_owned());
            }
            let kind = match (&task.kind, &task.repo) {
                (AddKind::Code, Some(repo)) => TaskKind::Code {
                    repo: repo.clone(),
                    base: task.base.clone(),
                },
                (AddKind::Code, None) => {
                    return Err(format!("the code task '{}' needs a repo", task.title));
                }
                (AddKind::Other, _) => TaskKind::Other { doer: None },
            };
            Ok(NewTask {
                title: task.title.clone(),
                done_when: task.done_when.clone(),
                kind,
                brief: task.brief.clone(),
                skills: Vec::new(),
                tool: task.tool.clone(),
                reviewer: None,
                after: task.after.clone(),
            })
        })
        .collect()
}

/// Why the arguments change nothing the table takes, if they do not.
fn refused(arguments: &Arguments) -> Option<&'static str> {
    if arguments.add.is_empty()
        && arguments.drop.is_empty()
        && arguments.decided.is_empty()
        && arguments.line.is_none()
    {
        return Some("plan needs at least one of add, drop, decided or line");
    }
    arguments
        .drop
        .iter()
        .any(|removal| removal.why.trim().is_empty())
        .then_some("every dropped task needs a why")
}

fn title(row: &Row) -> &str {
    row.get(2)
}

/// One line on a change to a plan that already stood: the titles added, then the titles dropped.
fn changes(added: &[&str], dropped: &[&str]) -> String {
    match (added.is_empty(), dropped.is_empty()) {
        (false, true) => format!("Added: {}", added.join(", ")),
        (true, false) => format!("Dropped: {}", dropped.join(", ")),
        _ => format!(
            "Added: {}; dropped: {}",
            added.join(", "),
            dropped.join(", ")
        ),
    }
}

/// The whole plan in markdown: each task in order with its state and done condition, a dropped one with its reason,
/// then what is decided. Titles only, never ids.
fn body(plan: &[Row], decided: &[String]) -> String {
    let tasks: Vec<String> = plan
        .iter()
        .map(|row| {
            let (n, done_when, state, why): (i32, &str, &str, &str) =
                (row.get(1), row.get(3), row.get(4), row.get(5));
            let title = title(row);
            if state == "dropped" {
                format!("{n}. {title}: dropped. Why: {why}")
            } else {
                format!(
                    "{n}. {title}: {}. Done when: {done_when}",
                    state.replace('_', " ")
                )
            }
        })
        .collect();
    let mut body = format!("## Tasks\n\n{}", tasks.join("\n"));
    if !decided.is_empty() {
        let decided: Vec<String> = decided.iter().map(|line| format!("- {line}")).collect();
        body += &format!("\n\n## Decided\n\n{}", decided.join("\n"));
    }
    body
}
