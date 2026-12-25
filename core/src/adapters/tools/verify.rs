//! verify: records the goal session's verdict on an unverified run or retries the task.

use std::path::Path;

use super::{Ctx, Needs, Step, ToolErr, Tools, conv_goal, goal_task, parse_args};
use crate::events;
use crate::goals::drive::{self, LIMITS, Rejected};
use crate::goals::session::Goal;
use crate::goals::{self, NewRun, RunId, StartedBy, TaskId, steps};
use crate::store::{StoreError, Transaction};
use serde::Deserialize;
use serde_json::{Value, json};

const BUDGET: usize = 1_000;
const UNVERIFIED: &str =
    "SELECT run_id FROM goals.runs WHERE task_id = $1 AND state = 'unverified'";
const ATTEMPTS: &str = "SELECT count(*) FROM goals.runs WHERE task_id = $1 AND cause <> 'lost'";
const TASK: &str = "SELECT brief, tool FROM goals.tasks WHERE task_id = $1";
const LAST: &str = "SELECT state, cause, result, verified_by = 'core', run_id, state_at, kit_origin, private_kit_id, private_kit_version, private_kit_hash FROM goals.runs WHERE task_id = $1 ORDER BY attempt DESC LIMIT 1";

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
    tools.add(
        "verify",
        "Verify a task's run that the core could not prove (its result says blocked, or it left no readable RESULT.md), or retry a task. accept makes the task done, and is refused while the run's result does not hold the proof the task named; reject leaves it planned for you to plan anew; retry rejects the run that waits, if any, and queues the task again with a better brief; a task that was replaced is retried as its replacement, and a removed one never runs. Read the run's result in the digest before you verify.",
        obj!({
            "task": {"type": "integer", "description": "The task's number"},
            "verdict": {"type": "string", "enum": ["accept", "reject", "retry"], "description": "accept when the run did what the task's done condition asks, reject when it did not, retry to run the task again"},
            "note": {"type": "string", "description": "Why: the facts you verified by, kept with the run"},
            "brief": {"type": "string", "description": "For retry: the new brief, with what the last run missed; left out, the task's own brief"},
            "line": {"type": "string", "description": "One sentence on where the goal stands now, in the person's terms and language; name no tool, machine, path or command"}
        }, "task", "verdict", "note"),
        Step::Goal,
        Some(BUDGET),
        |args| format!("task {} {}", args["task"], args["verdict"].as_str().unwrap_or_default()),
        (Ctx::new(needs), needs.services.home.clone()),
        |(ctx, home), args, _| async move {
            let arguments = parse_args::<Arguments>("verify", args)?;
            Ok(ctx.tx(async |tx| verify(tx, &ctx, &arguments, &home).await).await)
        },
    );
}

async fn verify(
    tx: &Transaction<'_>,
    ctx: &Ctx,
    args: &Arguments,
    home: &Path,
) -> Result<Value, ToolErr> {
    let n = args.task;
    let goal = conv_goal(tx, ctx.conv).await?;
    let task = goal_task(tx, goal.id, n).await?;
    let unverified = unverified_run(tx, task).await?;
    let verdict = match args.verdict {
        Verdict::Accept => {
            ensure!(
                !goals::task_recheck(tx, task).await?,
                format!(
                    "task {n} is not accepted: the goal's target or method was corrected after it was planned. Drop it and plan a task that replaces it, or name it in keep of plan's playbook when its result holds under the criteria now"
                )
            );
            if let Some(run) = unverified {
                let missing = goals::proof_missing(tx, run).await?;
                ensure!(
                    missing.is_empty(),
                    format!(
                        "task {n} is not accepted: its run's result does not hold the proof the task named: {}. Retry the task with a brief that says what was missing, or reject it",
                        missing.join("; ")
                    )
                );
                ensure!(
                    !steps::outputs_missing(tx, run).await?,
                    format!(
                        "task {n} is not accepted: its run recorded no valid {}: a field is missing or mistyped, does not repeat the earlier result it uses, or its verdict is not the passing one. Retry the task",
                        steps::OUTPUTS_FILE
                    )
                );
                if let Some(why) = steps::outdated(tx, run).await? {
                    return super::refuse(format!(
                        "task {n} is not accepted: {why}. Retry the task"
                    ));
                }
                let unread = goals::run_unread(tx, run).await?;
                ensure!(
                    unread.is_empty(),
                    format!(
                        "task {n} is not accepted: the person answered after its run started, and the run did not read the answer: {}. Retry the task: the next run's brief holds the answer",
                        unread.join("; ")
                    )
                );
                if let Some(deadline) = goals::review_deadline(tx, run).await?
                    && std::time::SystemTime::now() < deadline
                {
                    let until = chrono::DateTime::<chrono::Utc>::from(deadline)
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                    return super::refuse(format!(
                        "task {n} is still in its review window until {until}; wait for the deadline to pass or reject it"
                    ));
                }
            }
            goals::Verdict::Accepted
        }
        Verdict::Reject => goals::Verdict::Rejected,
        Verdict::Retry => return retry(tx, ctx, &goal, task, args, home).await,
    };
    let verified = match unverified {
        Some(run) => goals::run_verdict(tx, run, &ctx.agent, verdict, &args.note).await?,
        None => false,
    };
    ensure!(
        verified,
        format!("task {n} has no run that waits for a verdict")
    );
    if let Some(line) = &args.line {
        goals::line_set(tx, goal.id.0, line).await?;
    }
    Ok(json!({"verified": n}))
}

async fn unverified_run(tx: &Transaction<'_>, task: TaskId) -> Result<Option<RunId>, StoreError> {
    let row = tx.query_opt(UNVERIFIED, &[&task.0]).await?;
    Ok(row.map(|r| RunId(r.get(0))))
}

async fn retry(
    tx: &Transaction<'_>,
    ctx: &Ctx,
    goal: &Goal,
    task: TaskId,
    args: &Arguments,
    home: &Path,
) -> Result<Value, ToolErr> {
    // Share the driver lock so the live-run count stays valid until commit.
    tx.execute(events::LOCK, &[]).await?;
    // A retry runs the saved definition: the newest task that replaces this one, and nothing for a removed step.
    let step = steps::current(tx, task).await?;
    let n = step.n;
    if let Some(why) = step.held {
        return super::refuse(format!("task {n} ('{}') does not run: {why}", step.title));
    }
    let task = step.task;
    let attempts: i64 = tx.query_one(ATTEMPTS, &[&task.0]).await?.get(0);
    let max_att = LIMITS.attempts;
    let att_msg = format!(
        "task {n} already had {max_att} attempts: drop it, plan it anew, or ask the person"
    );
    ensure!(attempts < max_att, att_msg);
    ensure!(
        goal.state == "open",
        format!(
            "the goal is {}: ask to resume it with goal_set first",
            goal.state
        )
    );
    let live = drive::live(tx, goal.id).await?;
    let live_msg = format!(
        "the goal has {live} runs on their way, the most at once: retry task {n} when one of them has ended; if its run waits for your verdict, reject it now"
    );
    ensure!(live < LIMITS.live, live_msg);
    if let Some(run) = unverified_run(tx, task).await? {
        goals::run_verdict(tx, run, &ctx.agent, goals::Verdict::Rejected, &args.note).await?;
    }
    let (row, last) = (
        tx.query_one(TASK, &[&task.0]).await?,
        tx.query_opt(LAST, &[&task.0]).await?,
    );
    let rej = last.as_ref().filter(|l| l.get::<_, &str>(0) == "rejected");
    let rejected = rej.map(|l| Rejected {
        run: RunId(l.get(4)),
        at: l.get(5),
        by_core: l.get(3),
        cause: l.get(1),
        result: l.get(2),
    });
    let new = NewRun {
        brief: args.brief.as_deref().unwrap_or(row.get(0)),
        started_by: StartedBy::Agent,
        tool: row.get(1),
    };
    let carried_kit = last.as_ref().map(goals::row_kit_pin);
    match drive::attempt(tx, goal, task, new, rejected, carried_kit.as_ref(), home).await? {
        goals::Admission::Queued(_) => {}
        goals::Admission::Unchanged(_) => {
            return Ok(
                json!({"not_queued": n, "reason": "unchanged_conditions", "waiting_for_input": true}),
            );
        }
        goals::Admission::SkillsUnavailable => {
            return super::refuse(format!(
                "task {n} cannot use its current skills. Check the files and the agent's role before retrying."
            ));
        }
        goals::Admission::Awaiting => {
            return super::refuse(format!(
                "task {n} waits on an open to-do: for the person's answer, or for your read through the connection it names"
            ));
        }
        goals::Admission::Held => {
            return super::refuse(format!(
                "task {n} waits for the person's words on a vault item it uses"
            ));
        }
        goals::Admission::Blocked(why) => {
            return super::refuse(format!("task {n} does not start: {why}"));
        }
        goals::Admission::Unavailable => {
            return super::refuse(format!(
                "task {n} has a run on its way, is handed to an agent, is held by the person on their own Mac or is no longer planned"
            ));
        }
    }
    if let Some(line) = &args.line {
        goals::line_set(tx, goal.id.0, line).await?;
    }
    Ok(json!({"queued": n}))
}
