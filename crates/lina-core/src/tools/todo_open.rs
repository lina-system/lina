//! todo_open: a to-do on the person, kept by this agent and recorded only with its reason and a recommendation. In a
//! goal's conversation it names the goal, and the task when one is given. Its card goes to the person's chat either
//! way, in the same commit, and streams with the turn when the turn is in that chat. An agent that already keeps an open
//! to-do with the same choices opens nothing until the call says which it is: `same_as` that to-do, or `different`.
//! The same decision is one card for a goal and its agent: a goal's call makes a to-do of no goal the goal's, on its
//! task, and a judgement call makes it a judgement. Named from another goal or task, it is a row of its own whose
//! answer ends both. A to-do that asks the person to edit a file or a setting on a machine is refused: a worker
//! that lacks a permission is the keeper's to mend. A to-do that asks the person to turn a work machine on and
//! connect it is refused: a queued run no joined machine can take already says so on its line.

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Tools};
use crate::goal;
use crate::point::{self, Pointer, PointerKind};
use crate::store::{AgentId, StoreError, Transaction};
use crate::turn::{self, Kind};
use crate::work::{self, Held, NewTodo, Same, TodoId};

/// Every result is a to-do id, the to-dos held, or one short refusal.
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
    #[serde(default)]
    judgement: bool,
    same_as: Option<String>,
    #[serde(default)]
    different: bool,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, conversation, frames) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.conversation,
        needs.frames.clone(),
    );
    let mut parameters = json!({
        "type": "object",
        "properties": {
            "what": {"type": "string", "description": "What the person must do or decide, as one short line"},
            "why": {"type": "string", "description": "Why it is needed: what waits on it"},
            "recommend": {"type": "string", "description": "Your recommendation; one of options when options are given"},
            "options": {"type": "array", "items": {"type": "string"}, "description": "The answers you offer, for a decision; leave out for a plain to-do"},
            "due": {"type": "string", "description": "The date it is due, YYYY-MM-DD"},
            "material": {"type": "string", "description": "What the person needs at hand to answer: the facts, links, drafts"},
            "judgement": {"type": "boolean", "description": "True for a decision on the person's ground: money, people outside, anything that cannot be undone, what a thing is"},
            "same_as": {"type": "string", "description": "The id of an open to-do you already keep that is this same decision, when the call told you of it"},
            "different": {"type": "boolean", "description": "True when you already keep an open to-do with these choices and this one is another decision"}
        },
        "required": ["what", "why", "recommend"]
    });
    if needs.kind == Kind::Goal {
        parameters["properties"]["task"] = json!({"type": "integer", "description": "The number of the task that waits on it; it does not start until the to-do is done"});
    }
    tools.register(
        "todo_open",
        Entry {
            description: "Put a to-do on the person: a decision, an answer or an action only they can give. It is the \
                only way to ask the person something that outlives this turn. Always give the reason and your \
                recommendation. A decision you already keep open with the same choices is not opened again until you say \
                which it is. Tell the person the recommendation as your own, with its reason, or not at all, never \
                as something this tool asked for. Never ask the person to edit a file or a setting on a machine. A \
                worker that lacks a permission is yours to mend. Never ask the person to turn a work machine on and \
                connect it: a queued run no joined machine can take already says so on its line."
                .to_owned(),
            parameters,
            preview: Box::new(|args| args["what"].as_str().unwrap_or_default().to_owned()),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, _| {
                let (store, agent, frames) = (store.clone(), agent.clone(), frames.clone());
                Box::pin(async move {
                    let arguments = match serde_json::from_value::<Arguments>(args) {
                        Ok(arguments) => arguments,
                        Err(error) => return json!({"error": format!("todo_open arguments: {error}")}),
                    };
                    let due = match checked(&arguments) {
                        Ok(due) => due,
                        Err(refusal) => return json!({"error": refusal}),
                    };
                    let opened = store
                        .scoped(&agent, async |transaction| {
                            open(transaction, &agent, conversation, &arguments, due).await
                        })
                        .await;
                    let (result, streamed) = match opened {
                        Ok(opened) => opened,
                        Err(error) => return json!({"error": turn::stored(error)}),
                    };
                    if let Some((card, pointer)) = streamed {
                        turn::pointed(&frames, card, pointer, "");
                    }
                    result
                })
            }),
        },
    );
}

/// What `todo_open` answers when the to-do would ask the person to edit a file or a setting on a machine.
const MACHINE_EDIT: &str = concat!(
    "a to-do never asks the person to edit a file or a setting on a machine, ",
    "and a worker that lacks a permission is yours to mend"
);

/// What `todo_open` answers when the to-do would ask the person to turn a work machine on and connect it.
const MACHINE_ON: &str = concat!(
    "a to-do never asks the person to turn a work machine on and connect it, ",
    "and the run's line already says no machine can take it"
);

/// Verbs that ask the person to change a file or a setting.
const EDIT: &[&str] = &[
    "edit", "paste", "put", "add", "save", "change", "넣어", "수정", "고쳐", "바꿔",
];

/// A file or a setting on a machine, named as the thing to change.
const SETTING: &[&str] = &[
    "settings file",
    "설정 파일",
    "config file",
    "configuration file",
    "settings.json",
    "cli-config",
    "permissions entry",
    "permissions 항목",
];

/// A machine, and a file or a setting, when the to-do does not name one of [`SETTING`].
const MACHINE: &[&str] = &["machine", "기계"];

/// Asking the person to bring a machine online.
const POWER: &[&str] = &["turn on", "power on", "switch on", "connect", "켜", "연결"];
const TARGET: &[&str] = &[
    "file",
    "파일",
    "setting",
    "설정",
    "permission",
    "permissions",
    "권한",
];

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
    if asks_machine_edit(arguments) {
        return Err(MACHINE_EDIT.to_owned());
    }
    if asks_machine_on(arguments) {
        return Err(MACHINE_ON.to_owned());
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

/// Whether the to-do asks the person to edit a file or a setting on a machine.
fn asks_machine_edit(arguments: &Arguments) -> bool {
    let text = words(arguments);
    let named = holds_any(&text, EDIT) && holds_any(&text, SETTING);
    let on_machine =
        holds_any(&text, EDIT) && holds_any(&text, MACHINE) && holds_any(&text, TARGET);
    named || on_machine
}

/// Whether the to-do asks the person to turn a work machine on and connect it.
fn asks_machine_on(arguments: &Arguments) -> bool {
    let text = words(arguments);
    holds_any(&text, POWER) && holds_any(&text, MACHINE)
}

fn words(arguments: &Arguments) -> String {
    let mut text = format!(
        "{}\n{}\n{}\n{}",
        arguments.what, arguments.why, arguments.recommend, arguments.material
    );
    for option in &arguments.options {
        text.push('\n');
        text.push_str(option);
    }
    text.to_lowercase()
}

fn holds_any(text: &str, words: &[&str]) -> bool {
    words.iter().any(|word| holds(text, word))
}

/// `word` occurs as its own word, so `put` does not match inside `output`. A Hangul syllable after the word is a
/// particle stuck to it (`설정 파일에서`, `기계의`), which still ends the word.
fn holds(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        let before = at == 0
            || !text[..at]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric);
        let next = at + word.len();
        before && boundary_after(&text[next..])
    })
}

fn boundary_after(rest: &str) -> bool {
    match rest.chars().next() {
        None => true,
        Some(next) if !next.is_alphanumeric() => true,
        Some(next) => ('가'..='힣').contains(&next),
    }
}

/// The result, and the card with its pointer when the turn streams it.
async fn open(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    arguments: &Arguments,
    due: Option<NaiveDate>,
) -> Result<(Value, Option<(String, Pointer)>), StoreError> {
    let Some(chat) = goal::chat(transaction, agent).await? else {
        return Ok((json!({"error": goal::UNSERVED}), None));
    };
    let goal = goal::of_conversation(transaction, conversation).await?;
    let task = match (&goal, arguments.task) {
        (Some(goal), Some(n)) => match goal::task(transaction, goal.id, n).await? {
            Some(task) => Some(task),
            None => return Ok((json!({"error": format!("the goal has no task {n}")}), None)),
        },
        _ => None,
    };
    let same_as = match arguments
        .same_as
        .as_deref()
        .map(Uuid::parse_str)
        .transpose()
    {
        Ok(same_as) => same_as.map(TodoId),
        Err(_) => return Ok((json!({"error": "same_as is not a to-do id"}), None)),
    };
    let new = NewTodo {
        goal: goal.as_ref().map(|goal| goal.id),
        task,
        what: &arguments.what,
        why: &arguments.why,
        recommend: &arguments.recommend,
        material: &arguments.material,
        once_key: None,
        options: &arguments.options,
        due,
        judgement: arguments.judgement,
    };
    let todo = match same_as {
        Some(same_as) => match work::todo_same(transaction, agent, same_as, new).await? {
            Same::Merged(todo) => return Ok((json!({"todo": todo.0}), None)),
            Same::Opened(todo) => todo,
            Same::NotHeld => {
                let refusal = "same_as is not an open to-do you keep with these choices";
                return Ok((json!({"error": refusal}), None));
            }
        },
        None => {
            if !arguments.different {
                let held = work::todo_held(transaction, agent, &arguments.options).await?;
                if !held.is_empty() {
                    return Ok((held_refusal(&held), None));
                }
            }
            work::todo_open(transaction, agent, new)
                .await?
                .expect("a to-do with no once key always opens")
        }
    };
    let card = point::card(transaction, chat, todo.0).await?;
    // Only a card in the turn's own conversation is the turn's to stream.
    let streamed = card.filter(|_| chat == conversation).map(|card| {
        let pointer = Pointer {
            kind: PointerKind::Item,
            id: todo.0.to_string(),
        };
        (card, pointer)
    });
    Ok((json!({"todo": todo.0}), streamed))
}

/// The to-dos the agent keeps with these choices, and what to say next.
fn held_refusal(held: &[Held]) -> Value {
    let held: Vec<Value> = held
        .iter()
        .map(|held| {
            let place = match (&held.goal, held.task) {
                (None, _) => "your conversation".to_owned(),
                (Some((goal, title)), None) => format!("goal \"{title}\" ({})", goal.0),
                (Some((goal, title)), Some(n)) => {
                    format!("goal \"{title}\" ({}), task {n}", goal.0)
                }
            };
            json!({"todo": held.todo.0, "what": held.what, "where": place})
        })
        .collect();
    json!({
        "held": held,
        "error": "No to-do opened: you already keep an open to-do with these choices. Call again with same_as set to its id if it is the same decision, or with different: true if it is not."
    })
}
