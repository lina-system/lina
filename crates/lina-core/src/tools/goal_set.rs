//! goal_set: the goal session stops, resumes, ends or renames its goal. The record ends a goal only when every task is done or
//! dropped and every run has a verdict. The end writes no words of its own: the goal's item reads done with the session's
//! line, the finish report is the session's own, written before, and each tier-3 decision the agent made becomes one
//! judgement to-do with a card in the agent's chat.

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::goal_open::unknown_area;
use super::{Entry, Needs, Sharing, Step, Tools};
use crate::ask::todo::{CHANGE, KEEP};
use crate::goal::{self, Goal};
use crate::point;
use crate::store::{StoreError, Transaction};
use crate::turn;
use crate::work::{self, GoalId};

/// Every result is the goal's state or a refusal that lists what is left.
const BUDGET: usize = 4_000;

const NOW: &str = "SELECT area FROM work.goals WHERE goal_id = $1";

/// Decisions the agent made on the person's ground, with what each rests on, in the order they were recorded. A row with
/// no sentence has nothing to quote; one recorded before lina#1836 rests on nothing.
const GROUND: &str = "SELECT decision_id, sentence, coalesce(why, '') FROM work.decisions
    WHERE goal_id = $1 AND origin = 'agent' AND tier = 3 AND sentence IS NOT NULL
    ORDER BY decision_id";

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
    #[serde(default)]
    state: Option<State>,
    title: Option<String>,
    area: Option<String>,
    why: Option<String>,
    line: Option<String>,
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
            description: "Stop, resume or end the goal, or give it a new title. stopped holds it with the reason and \
                cancels its runs on the way, open resumes a stopped goal, done ends it when every task is done or \
                dropped and every run has a verdict. title is the goal's new title, and the earlier title stays. \
                One of the person's areas, by its exact name. Leave it out when you do not know one: the goal stays in the inbox. It sets or changes this open goal's area. \
                Before done, write your finish report to the person yourself; done takes your one line on what now \
                stands, and what worked and what failed in how the goal went."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "state": {"type": "string", "enum": ["stopped", "open", "done"], "description": "The goal's new state"},
                    "title": {"type": "string", "description": "The goal's new title. The earlier title stays."},
                    "area": {"type": "string", "description": "One of the person's areas, by its exact name. Leave it out when you do not know one: the goal stays in the inbox. It sets or changes this open goal's area."},
                    "why": {"type": "string", "description": "For stopped: why the goal stops"},
                    "line": {"type": "string", "description": "For done: one sentence for the person on what now stands"},
                    "worked": {"type": "array", "items": {"type": "string"}, "description": "For done: what worked in how the goal went, one line each"},
                    "failed": {"type": "array", "items": {"type": "string"}, "description": "For done: what failed or cost a redo, one line each"}
                },
                "required": []
            }),
            step: Step::Goal,
            preview: Box::new(|args| {
                args["state"]
                    .as_str()
                    .or_else(|| args["title"].as_str())
                    .or_else(|| args["area"].as_str())
                    .unwrap_or_default()
                    .to_owned()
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
                    let mut arguments = match serde_json::from_value::<Arguments>(args) {
                        Ok(arguments) => arguments,
                        Err(error) => return json!({"error": format!("goal_set arguments: {error}")}),
                    };
                    if let Some(title) = arguments.title.as_mut() {
                        let trimmed = title.trim();
                        if trimmed.is_empty() {
                            return json!({"error": "goal_set needs a title"});
                        }
                        *title = trimmed.to_owned();
                    }
                    if let Some(area) = arguments.area.as_mut() {
                        let trimmed = area.trim();
                        if trimmed.is_empty() {
                            return json!({"error": "goal_set needs an area"});
                        }
                        *area = trimmed.to_owned();
                    }
                    if arguments.state.is_none()
                        && arguments.title.is_none()
                        && arguments.area.is_none()
                    {
                        return json!({"error": "goal_set needs a state, a title, or an area"});
                    }
                    let blank = |text: &Option<String>| text.as_deref().is_none_or(|text| text.trim().is_empty());
                    match arguments.state {
                        Some(State::Stopped) if blank(&arguments.why) => {
                            return json!({"error": "stopping the goal needs a why"});
                        }
                        Some(State::Done) if blank(&arguments.line) => {
                            return json!({"error": "ending the goal needs a line: one sentence for the person on what now stands"});
                        }
                        _ => {}
                    }
                    store
                        .scoped(&agent, async |transaction| {
                            set(transaction, conversation, &arguments).await
                        })
                        .await
                        .unwrap_or_else(|error| json!({"error": turn::stored(error)}))
                })
            }),
        },
    );
}

async fn area_now(
    transaction: &Transaction<'_>,
    goal: GoalId,
) -> Result<Option<String>, StoreError> {
    Ok(transaction.query_one(NOW, &[&goal.0]).await?.get(0))
}

/// A refusal, and the call has written nothing. None when the call may write.
async fn refused(
    transaction: &Transaction<'_>,
    goal: &Goal,
    arguments: &Arguments,
) -> Result<Option<Value>, StoreError> {
    if let Some(area) = arguments.area.as_deref() {
        let known = work::area_repos(transaction).await?;
        if !known.iter().any(|one| one == area) {
            return Ok(Some(json!({"error": unknown_area(area, &known)})));
        }
        let current = area_now(transaction, goal.id).await?;
        if current.as_deref() != Some(area) && goal.state != "open" {
            return Ok(Some(
                json!({"error": format!("the goal is {}", goal.state)}),
            ));
        }
    }
    match &arguments.state {
        Some(State::Stopped) if goal.state != "open" => Ok(Some(
            json!({"error": format!("the goal is {}", goal.state)}),
        )),
        Some(State::Open) if goal.state != "stopped" => Ok(Some(
            json!({"error": format!("the goal is {}", goal.state)}),
        )),
        Some(State::Done) => cannot_end(transaction, goal).await,
        _ => Ok(None),
    }
}

/// Why the goal cannot end, or none when [`work::goal_done`] would take it.
async fn cannot_end(
    transaction: &Transaction<'_>,
    goal: &Goal,
) -> Result<Option<Value>, StoreError> {
    if goal.state != "open" {
        return Ok(Some(
            json!({"error": format!("the goal is {}", goal.state)}),
        ));
    }
    let left: Vec<String> = transaction
        .query(LEFT, &[&goal.id.0])
        .await?
        .iter()
        .map(|row| row.get(2))
        .collect();
    if left.is_empty() {
        return Ok(None);
    }
    Ok(Some(json!({"error": format!(
        "The goal is not done yet: {}. Verify each run that waits for a verdict, and finish or drop each planned \
         task first.",
        left.join("; ")
    )})))
}

async fn set(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    arguments: &Arguments,
) -> Result<Value, StoreError> {
    let Some(goal) = goal::of_conversation(transaction, conversation).await? else {
        return Ok(json!({"error": "this conversation holds no goal"}));
    };
    // A refused area or state writes nothing, so a title in the same call stays too.
    if let Some(error) = refused(transaction, &goal, arguments).await? {
        return Ok(error);
    }
    let mut answer = json!({});
    if let Some(area) = arguments.area.as_deref() {
        let current = area_now(transaction, goal.id).await?;
        if current.as_deref() != Some(area) && !work::goal_area(transaction, goal.id, area).await? {
            return Ok(json!({"error": format!("the goal is {}", goal.state)}));
        }
        answer["area"] = json!(area);
    }
    match &arguments.state {
        Some(State::Stopped) => {
            let why = arguments.why.as_deref().unwrap_or_default().trim();
            if !work::goal_stop(transaction, goal.id, why).await? {
                return Ok(json!({"error": format!("the goal is {}", goal.state)}));
            }
            answer["goal"] = json!("stopped");
        }
        Some(State::Open) => {
            if !work::goal_resume(transaction, goal.id).await? {
                return Ok(json!({"error": format!("the goal is {}", goal.state)}));
            }
            answer["goal"] = json!("open");
        }
        Some(State::Done) => {
            let ended = done(transaction, &goal, arguments).await?;
            if ended.get("error").is_some() {
                return Ok(ended);
            }
            answer["goal"] = json!("done");
        }
        None => {}
    }
    if let Some(title) = arguments.title.as_deref() {
        work::goal_rename(transaction, goal.id, title).await?;
        answer["title"] = json!(title);
    }
    Ok(answer)
}

/// Ends the goal with its retro and the session's line on it; a refusal names what is left.
async fn done(
    transaction: &Transaction<'_>,
    goal: &Goal,
    arguments: &Arguments,
) -> Result<Value, StoreError> {
    if let Some(error) = cannot_end(transaction, goal).await? {
        return Ok(error);
    }
    let line = goal::one_line(arguments.line.as_deref().unwrap_or_default());
    if !work::goal_done(
        transaction,
        goal.id,
        Some(&line),
        &arguments.worked,
        &arguments.failed,
    )
    .await?
    {
        if let Some(error) = cannot_end(transaction, goal).await? {
            return Ok(error);
        }
        return Ok(json!({"error": format!("the goal is {}", goal.state)}));
    }
    ground(transaction, goal).await?;
    Ok(json!({"goal": "done"}))
}

/// Opens one judgement to-do for each tier-3 decision the agent made, quoting it, with what it rests on as its reason.
/// An open to-do already holding that decision's key stays, with the card it has. The card goes in the agent's app
/// conversation.
async fn ground(transaction: &Transaction<'_>, goal: &Goal) -> Result<(), StoreError> {
    let chat = goal::chat(transaction, &goal.agent).await?;
    let options = [KEEP.to_owned(), CHANGE.to_owned()];
    for row in transaction.query(GROUND, &[&goal.id.0]).await? {
        let id: i64 = row.get(0);
        let sentence: String = row.get(1);
        let why: String = row.get(2);
        let once_key = format!("decision:{id}");
        let new = work::NewTodo {
            goal: Some(goal.id),
            task: None,
            what: &sentence,
            why: &why,
            recommend: KEEP,
            material: "",
            once_key: Some(&once_key),
            options: &options,
            due: None,
            judgement: true,
            held: false,
            opened_by: work::OpenedBy::Agent,
        };
        let Some(todo) = work::todo_open(transaction, &goal.agent, new).await? else {
            continue;
        };
        if let Some(chat) = chat {
            point::card(transaction, chat, todo.0).await?;
        }
    }
    Ok(())
}
