//! checklist: the list of one turn. It lives in memory for that turn and starts empty. Nothing rebuilds it from the
//! transcript, so the next turn and a restart both start from none. Each call's result stays in the transcript.

use std::collections::HashSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{Entry, Sharing, Step, Tools};

/// The caps keep the list, which every call returns whole, small enough for the model to read.
const MAX_ITEMS: usize = 100;
const MAX_CHARS: usize = 500;
const CUT: &str = "… [truncated]";

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    #[default]
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

#[derive(Clone, Serialize, Deserialize)]
struct Item {
    id: String,
    content: String,
    status: Status,
}

/// The list as one turn sees it.
struct Checklist {
    /// Held for a whole call, so the calls of one reply run in order.
    items: Mutex<Vec<Item>>,
}

pub fn register(tools: &mut Tools) {
    tools.register(
        "checklist",
        entry(Checklist {
            items: Mutex::new(Vec::new()),
        }),
    );
}

/// checklist in the table. It does not count as a write: a stopped call stores no result, so it changed nothing.
fn entry(list: Checklist) -> Entry {
    let list = Arc::new(list);
    Entry {
        description: "Track the checklist of this turn (3+ steps). Use for complex tasks with 3+ steps or when the user provides multiple tasks. For 'all N items' tasks, enumerate every instance as its own checklist item so none are silently dropped. The list starts empty each turn and is not carried to the next turn or across a restart. Work that will not finish in this turn is a goal, opened with goal_open. Call with no parameters to read the current list.\nList order is priority. Only ONE item in_progress at a time. Mark an item completed only after the work is verified done, never based on intent. If something fails, cancel it and add a revised item. Always returns the full current list.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "items": {
                    "type": "array",
                    "description": "Checklist items to write.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": {"type": "string"},
                            "content": {"type": "string", "description": "Task description"},
                            "status": {"type": "string", "enum": ["pending", "in_progress", "completed", "cancelled"]}
                        },
                        "required": ["id"]
                    }
                },
                "merge": {"type": "boolean", "description": "true: update existing items by id in the fields given, add new ones. false (default): replace the entire list with a fresh plan.", "default": false}
            },
            "required": []
        }),
        step: Step::TodoList,
        preview: Box::new(|args| match args["items"].as_array().map(Vec::len) {
            None => "read".to_owned(),
            Some(1) => "1 item".to_owned(),
            Some(count) => format!("{count} items"),
        }),
        sharing: Box::new(|_| Sharing {
            paths: Vec::new(),
            writes: false,
        }),
        budget: None,
        ask: Box::new(|_| None),
        body: Box::new(move |args, _, _, _| {
            let list = list.clone();
            Box::pin(async move { list.call(&args).await })
        }),
    }
}

impl Checklist {
    async fn call(&self, args: &Value) -> Value {
        let mut items = self.items.lock().await;
        if !args["items"].is_null() {
            match write(&items, &args["items"], args["merge"] == true) {
                Ok(written) => *items = written,
                Err(refusal) => return json!({"error": refusal}),
            }
        }
        result(&items)
    }
}

/// The list after one write. A refused write changes nothing.
fn write(list: &[Item], given: &Value, merge: bool) -> Result<Vec<Item>, String> {
    let given = given.as_array().ok_or("items must be an array")?;
    let mut next = if merge { list.to_vec() } else { Vec::new() };
    for fields in last_of_each_id(given) {
        let id = id(fields);
        match next.iter_mut().find(|item| item.id == id) {
            Some(item) => item.update(fields)?,
            None => next.push(Item::new(id, fields)?),
        }
    }
    next.truncate(MAX_ITEMS);
    Ok(next)
}

/// Each id once: the last item that has it, where that one stands.
fn last_of_each_id(given: &[Value]) -> Vec<&Value> {
    let mut seen = HashSet::new();
    let mut last: Vec<&Value> = given
        .iter()
        .rev()
        .filter(|fields| seen.insert(id(fields)))
        .collect();
    last.reverse();
    last
}

/// Models send ids as numbers too.
fn id(fields: &Value) -> String {
    let id = match &fields["id"] {
        Value::String(id) => id.trim().to_owned(),
        Value::Number(id) => id.to_string(),
        _ => String::new(),
    };
    if id.is_empty() { "?".to_owned() } else { id }
}

impl Item {
    fn new(id: String, fields: &Value) -> Result<Self, String> {
        Ok(Self {
            content: content(&id, &fields["content"])?,
            status: status(&fields["status"]),
            id,
        })
    }

    /// Takes the fields given and keeps the rest.
    fn update(&mut self, fields: &Value) -> Result<(), String> {
        if !fields["content"].is_null() {
            self.content = content(&self.id, &fields["content"])?;
        }
        if !fields["status"].is_null() {
            self.status = status(&fields["status"]);
        }
        Ok(())
    }
}

/// An item's text, cut after its head, which is the part to act on.
fn content(id: &str, given: &Value) -> Result<String, String> {
    let text = given.as_str().unwrap_or_default().trim();
    if text.is_empty() {
        return Err(format!(
            "Checklist item '{id}' has empty or missing content. Each item must have a non-empty description."
        ));
    }
    if text.chars().count() <= MAX_CHARS {
        return Ok(text.to_owned());
    }
    let head: String = text.chars().take(MAX_CHARS - CUT.chars().count()).collect();
    Ok(head + CUT)
}

/// An unknown or missing status is pending.
fn status(given: &Value) -> Status {
    Status::deserialize(given).unwrap_or_default()
}

fn result(items: &[Item]) -> Value {
    let count = |status| items.iter().filter(|item| item.status == status).count();
    json!({"items": items, "summary": {
        "total": items.len(),
        "pending": count(Status::Pending),
        "in_progress": count(Status::InProgress),
        "completed": count(Status::Completed),
        "cancelled": count(Status::Cancelled),
    }})
}
