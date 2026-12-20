//! run_note: passes words from the goal session to a task's running run.

use serde::Deserialize;
use serde_json::json;

use super::{Ctx, Needs, Step, Tools, conv_goal, goal_task, parse_args, refuse};
use crate::goals::{self, Noted, RunId};

const BUDGET: usize = 1_000;
const RUNNING: &str = "SELECT run_id FROM goals.runs WHERE task_id = $1 AND state = 'running'";

#[derive(Deserialize)]
struct Arguments {
    task: i32,
    words: String,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "run_note",
        "Leave a note for a running worker. The returned note_id identifies the note in the task's run details. Check there for taken (current turn), queued (next turn), not_known (no acknowledgement), or refused (run ended). To change the task itself, drop it and add it again.",
        obj!({
            "task": {"type": "integer", "description": "The task's number"},
            "words": {"type": "string", "description": "The note, as the worker reads it"}
        }, "task", "words"),
        Step::Goal,
        Some(BUDGET),
        |args| format!("task {}", args["task"]),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let arguments = parse_args::<Arguments>("run_note", args)?;
            Ok(ctx.tx(async |tx| {
                let n = arguments.task;
                let goal = conv_goal(tx, ctx.conv).await?;
                let task = goal_task(tx, goal.id, n).await?;
                let id = uuid::Uuid::new_v4();
                let noted = match tx.query_opt(RUNNING, &[&task.0]).await? {
                    Some(row) => goals::leave_note(tx, RunId(row.get(0)), &arguments.words, id).await?,
                    None => Noted::NotRunning,
                };
                match noted {
                    Noted::Left => Ok(json!({"noted": n, "note_id": id})),
                    Noted::NotRunning => refuse(format!("task {n} has no running run")),
                    Noted::NoNotes(tool) => refuse(format!("the tool {tool} cannot take a note while it runs: to change the work, drop task {n} and add it again")),
                }
            }).await)
        },
    );
}
