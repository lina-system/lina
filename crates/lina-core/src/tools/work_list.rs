//! work_list: the open to-dos and the goals that are not done, read from the work view. The turn's note
//! carries them only when they changed, so a turn with no change has no list unless the agent asks.

use serde::Deserialize;
use serde_json::{Value, json};
use tokio_postgres::Row;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::turn;

/// Each list is at most this many lines. The `LIMIT` in each read is this number.
const LINES: i64 = 20;

/// A full list fits under this, so the round does not page it out. A goal turn has no `read_file`, and the paged
/// result tells the agent to open the saved file with that tool.
const BUDGET: usize = 16_000;

/// Forty lines of this length still fit [`BUDGET`] when every character is escaped to two in the JSON.
const LINE: usize = 180;

const WATCHES: &str = "SELECT EXISTS (SELECT FROM work.person WHERE watch_agent = $1)";

/// A to-do held for a set time is open to its keeper before it is on the person, so these read its state.
const TODOS: &str = "SELECT i.item_id::text, i.title, w.options,
        CASE WHEN g.goal_id IS NULL THEN 'your conversation'
             ELSE 'goal \"' || g.title || '\" (' || g.goal_id::text || ')'
                  || coalesce(', task ' || t.n::text, '') END,
        to_char(i.due, 'YYYY-MM-DD'), w.opened_by, w.state = 'open', count(*) OVER ()
    FROM work.items i
    JOIN work.todos w ON w.todo_id = i.item_id
    LEFT JOIN work.goals g ON g.goal_id = i.goal_id
    LEFT JOIN work.tasks t ON t.task_id = i.task_id
    WHERE i.kind = 'todo' AND i.agent = $1
      AND (w.state = 'open'
           OR ($2::int IS NOT NULL AND i.since >= now() - make_interval(days => $2::int)))
    ORDER BY w.state <> 'open',
             CASE WHEN w.state = 'open' THEN extract(epoch FROM i.born)
                  ELSE -extract(epoch FROM i.since) END,
             i.item_id
    LIMIT 20";

const GOALS: &str = "SELECT i.item_id::text, i.title, i.state, i.detail, i.line,
        coalesce(a.name, i.agent), count(*) OVER ()
    FROM work.items i
    LEFT JOIN work.agents a ON a.id = i.agent
    WHERE i.kind = 'goal' AND ($2::bool OR i.agent = $1)
      AND (i.state <> 'done'
           OR ($3::int IS NOT NULL AND i.state = 'done'
               AND i.since >= now() - make_interval(days => $3::int)))
    ORDER BY (i.state = 'done'),
             CASE WHEN i.state = 'done' THEN -extract(epoch FROM i.since)
                  ELSE extract(epoch FROM i.born) END,
             i.item_id
    LIMIT 20";

#[derive(Deserialize)]
struct Arguments {
    #[serde(default)]
    closed_days: Option<i64>,
    #[serde(default)]
    done_days: Option<i64>,
    #[serde(default)]
    every: bool,
}

#[derive(Clone, Copy)]
struct Span {
    closed_days: Option<i32>,
    done_days: Option<i32>,
    every: bool,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent) = (needs.services.store.clone(), needs.agent.clone());
    tools.register(
        "work_list",
        Entry {
            description: "Call this when you need your open to-dos and the goals that are not done, and this turn's \
                note did not list them."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "closed_days": {
                        "type": "integer",
                        "description": "Also list to-dos closed within this many days. Leave it out to list none."
                    },
                    "done_days": {
                        "type": "integer",
                        "description": "Also list goals done within this many days. Leave it out to list none."
                    },
                    "every": {
                        "type": "boolean",
                        "description": "Ask for every agent's goals. Only the agent that watches all goals can."
                    }
                }
            }),
            // A call lists to-dos and goals, so it is neither of those steps.
            step: Step::Other,
            preview: Box::new(|_| "open to-dos and goals".to_owned()),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: false,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, _| {
                let (store, agent) = (store.clone(), agent.clone());
                Box::pin(async move { run(&store, &agent, args).await })
            }),
        },
    );
}

async fn run(store: &Store, agent: &AgentId, args: Value) -> Value {
    let arguments = match serde_json::from_value::<Arguments>(args) {
        Ok(arguments) => arguments,
        Err(error) => return json!({"error": format!("work_list arguments: {error}")}),
    };
    let span = match span_of(&arguments) {
        Ok(span) => span,
        Err(error) => return json!({"error": error}),
    };
    store
        .scoped(agent, async |transaction| {
            list(transaction, agent, span).await
        })
        .await
        .unwrap_or_else(|error| json!({"error": turn::stored(error)}))
}

fn span_of(arguments: &Arguments) -> Result<Span, String> {
    Ok(Span {
        closed_days: days("closed_days", arguments.closed_days)?,
        done_days: days("done_days", arguments.done_days)?,
        every: arguments.every,
    })
}

fn days(name: &str, value: Option<i64>) -> Result<Option<i32>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    match i32::try_from(value) {
        Ok(days) if days >= 1 => Ok(Some(days)),
        _ => Err(format!("{name} must be a whole number of days, at least 1")),
    }
}

async fn list(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    span: Span,
) -> Result<Value, StoreError> {
    if span.every && !watches(transaction, agent).await? {
        return Ok(
            json!({"error": "Only the agent that watches all goals can ask for every agent's goals."}),
        );
    }
    let (todos, total_todos) = todos(transaction, agent, span.closed_days).await?;
    let (goals, total_goals) = goals(transaction, agent, span).await?;
    Ok(result(todos, total_todos, goals, total_goals))
}

async fn watches(transaction: &Transaction<'_>, agent: &AgentId) -> Result<bool, StoreError> {
    let row = transaction.query_one(WATCHES, &[&agent.as_str()]).await?;
    Ok(row.get(0))
}

async fn todos(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    closed_days: Option<i32>,
) -> Result<(Vec<String>, i64), StoreError> {
    let rows = transaction
        .query(TODOS, &[&agent.as_str(), &closed_days])
        .await?;
    let total = total(&rows, 7);
    let lines = rows.iter().map(todo_line).collect();
    Ok((lines, total))
}

fn todo_line(row: &Row) -> String {
    let (id, what, place, opened_by): (String, String, String, String) =
        (row.get(0), row.get(1), row.get(3), row.get(5));
    let options: Vec<String> = row.get(2);
    let due: Option<String> = row.get(4);
    let open: bool = row.get(6);
    let mut line = format!("{id} {what}.");
    if !options.is_empty() {
        line.push_str(" Choices: ");
        line.push_str(&options.join(" / "));
        line.push('.');
    }
    line.push_str(" Where: ");
    line.push_str(&place);
    line.push('.');
    if let Some(due) = due.as_deref() {
        line.push_str(" Due: ");
        line.push_str(due);
        line.push('.');
    }
    line.push_str(" Opened by ");
    line.push_str(&opened_by);
    line.push('.');
    // The closed mark stays on the line when the rest is cut, so a closed to-do does not read as open.
    let mark = if open { "" } else { " Closed." };
    let room = LINE.saturating_sub(mark.chars().count());
    if line.chars().count() > room {
        line = line.chars().take(room).collect();
    }
    line.push_str(mark);
    line
}

async fn goals(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    span: Span,
) -> Result<(Vec<String>, i64), StoreError> {
    let rows = transaction
        .query(GOALS, &[&agent.as_str(), &span.every, &span.done_days])
        .await?;
    let total = total(&rows, 6);
    let lines = rows.iter().map(|row| goal_line(row, span.every)).collect();
    Ok((lines, total))
}

/// The same sentence the note builds from a goal's row of the work view. The keeper is named only when the caller
/// asked for every agent's goals.
fn goal_line(row: &Row, every: bool) -> String {
    let (id, title, state, line, keeper): (String, String, String, String, String) =
        (row.get(0), row.get(1), row.get(2), row.get(4), row.get(5));
    let detail: Vec<String> = row.get(3);
    let id_mark = format!(" (goal {id}");
    let state_mark = format!("): {state}");
    let mut keeper_mark = String::new();
    if every {
        keeper_mark.push_str(", kept by ");
        keeper_mark.push_str(&keeper);
    }
    // The id and the state stay whole when the rest is cut, so a long title cannot hide which goal this is.
    let keeper_room = LINE.saturating_sub(id_mark.chars().count() + state_mark.chars().count());
    if keeper_mark.chars().count() > keeper_room {
        keeper_mark = keeper_mark.chars().take(keeper_room).collect();
    }
    let identity = format!("{id_mark}{keeper_mark}{state_mark}");
    let mut tail = String::new();
    if !detail.is_empty() {
        tail.push_str(" - ");
        tail.push_str(&detail.join("; "));
    }
    if !line.is_empty() {
        tail.push_str(". ");
        tail.push_str(&line);
    }
    let room = LINE.saturating_sub(identity.chars().count());
    let mut head: String = title.chars().take(room).collect();
    let left = room - head.chars().count();
    if tail.chars().count() > left {
        tail = tail.chars().take(left).collect();
    }
    head.push_str(&identity);
    head.push_str(&tail);
    head
}

fn total(rows: &[Row], column: usize) -> i64 {
    rows.first().map(|row| row.get(column)).unwrap_or(0)
}

fn result(todos: Vec<String>, total_todos: i64, goals: Vec<String>, total_goals: i64) -> Value {
    let mut value = json!({"todos": todos, "goals": goals});
    more(&mut value, "more_todos", total_todos, LINES);
    more(&mut value, "more_goals", total_goals, LINES);
    value
}

fn more(value: &mut Value, key: &str, total: i64, shown: i64) {
    let rest = total - shown.min(total);
    if rest > 0 {
        value[key] = json!(rest);
    }
}
