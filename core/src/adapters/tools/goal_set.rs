//! goal_set: stops, asks to resume, ends, renames, or re-assigns the area of the conversation's goal.

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::goal_open::unknown_area;
use super::{
    Ctx, Needs, Step, ToolErr, Tools, conv_goal, ensure_no_internal_refs, one_line, parse_args,
    refuse,
};
use crate::goals;
use crate::goals::session::Goal;
use crate::store::Transaction;

const BUDGET: usize = 4_000;
const LEFT: &str = "SELECT n, 0, 'task ' || n || ' (' || title || ') is still planned'
    FROM goals.tasks WHERE goal_id = $1 AND state = 'planned'
    UNION ALL
    SELECT t.n, r.attempt, 'run ' || r.attempt || ' of task ' || t.n || ' (' || t.title || ') is ' || r.state
        || ' and has no verdict'
    FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE t.goal_id = $1 AND r.state NOT IN ('proven', 'accepted', 'rejected', 'cancelled')
    ORDER BY 1, 2";
const ASKED: &str = "A card asks the person whether the goal goes on. The goal stays stopped until they approve it there from an owner device; no message or other answer resumes it.";
const NOW: &str = "SELECT area FROM goals.goals WHERE goal_id = $1";
const VERIFIED_RUN_IN_GOAL_TREE: &str = "WITH RECURSIVE completed(task_id) AS (
        SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND state = 'done'
        UNION ALL
        SELECT t.task_id FROM completed c JOIN goals.goals g ON g.task_id = c.task_id
        JOIN goals.tasks t ON t.goal_id = g.goal_id WHERE g.state = 'done' AND t.state = 'done')
    SELECT FROM completed JOIN goals.runs USING (task_id) WHERE state IN ('proven', 'accepted') LIMIT 1";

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

fn state_refusal<T>(goal: &Goal) -> Result<T, ToolErr> {
    refuse(format!("the goal is {}", goal.state))
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "goal_set",
        "Stop or end the goal, ask to resume it, or give it a new title. stopped holds it with the reason and cancels its runs on the way, returning pause confirmation status; open asks the person on a card whether a stopped goal goes on, and only their approval on that card resumes it; done requires at least one proven or accepted run, every task done or dropped and every run decided. title is the goal's new title, and the earlier title stays. One of the person's areas, by its exact name. Leave it out when you do not know one: the goal stays in the inbox. It sets or changes this open goal's area. Before done, write your finish report to the person yourself; done takes your one line on what now stands, and what worked and what failed in how the goal went.",
        obj!({
            "state": {"type": "string", "enum": ["stopped", "open", "done"], "description": "The goal's new state"},
            "title": {"type": "string", "description": "The goal's new title. The earlier title stays."},
            "area": {"type": "string", "description": "One of the person's areas, by its exact name. Leave it out when you do not know one: the goal stays in the inbox. It sets or changes this open goal's area."},
            "why": {"type": "string", "description": "For stopped: why the goal stops"},
            "line": {"type": "string", "description": "For done: one sentence for the person on what now stands. For a stopped goal of a standing duty: one sentence on what you checked or changed, kept as the duty's receipt"},
            "worked": {"type": "array", "items": {"type": "string"}, "description": "For done: what worked in how the goal went, one line each"},
            "failed": {"type": "array", "items": {"type": "string"}, "description": "For done: what failed or cost a redo, one line each"}
        }, []),
        Step::Goal,
        Some(BUDGET),
        |args| args["state"].as_str().or_else(|| args["title"].as_str()).or_else(|| args["area"].as_str()).unwrap_or_default().to_owned(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let mut arguments = parse_args::<Arguments>("goal_set", args)?;
            for (slot, label) in [(&mut arguments.title, "a title"), (&mut arguments.area, "an area")] {
                if let Some(val) = slot {
                    let trimmed = val.trim();
                    ensure!(!trimmed.is_empty(), format!("goal_set needs {label}"));
                    *val = trimmed.to_owned();
                }
            }
            ensure!(arguments.state.is_some() || arguments.title.is_some() || arguments.area.is_some(), "goal_set needs a state, a title, or an area");
            let nonblank = |t: &Option<String>| t.as_deref().is_some_and(|s| !s.trim().is_empty());
            match arguments.state {
                Some(State::Stopped) => ensure!(nonblank(&arguments.why), "stopping the goal needs a why"),
                Some(State::Done) => ensure!(nonblank(&arguments.line), "ending the goal needs a line: one sentence for the person on what now stands"),
                _ => {}
            }
            Ok(run_goal_set(&ctx, &arguments).await)
        },
    );
}

async fn validate_updates(
    tx: &Transaction<'_>,
    agent: &crate::store::AgentId,
    conv: Uuid,
    args: &Arguments,
) -> Result<(Goal, bool), ToolErr> {
    let goal = conv_goal(tx, conv).await?;
    // Validate title, area, and state transitions before any write so a partial update does not stick on refusal.
    if let Some(title) = args.title.as_deref() {
        ensure_no_internal_refs(tx, agent, conv, Some(goal.id), &[("title", title)]).await?;
    }
    let area_changed = match args.area.as_deref() {
        Some(area) => {
            let known = goals::area_repos(tx).await?;
            ensure!(known.iter().any(|o| o == area), unknown_area(area, &known));
            let cur: Option<String> = tx.query_one(NOW, &[&goal.id.0]).await?.get(0);
            cur.as_deref() != Some(area)
        }
        None => false,
    };
    if area_changed && goal.state != "open" {
        return state_refusal(&goal);
    }
    match &args.state {
        Some(State::Stopped) if goal.state != "open" => return state_refusal(&goal),
        Some(State::Open) if goal.state != "stopped" => return state_refusal(&goal),
        Some(State::Done) => check_end(tx, &goal).await?,
        _ => {}
    }
    Ok((goal, area_changed))
}

async fn run_goal_set(ctx: &Ctx, args: &Arguments) -> Value {
    if !matches!(args.state, Some(State::Done)) {
        return ctx
            .tx(async |tx| set(tx, &ctx.agent, ctx.turn, ctx.conv, args, None).await)
            .await;
    }
    let mut preflight_refusal = None;
    let loaded = ctx
        .store
        .scoped(&ctx.agent, async |tx| {
            let goal = match validate_updates(tx, &ctx.agent, ctx.conv, args).await {
                Ok((goal, _)) => goal,
                Err(ToolErr::Refusal(v)) => {
                    preflight_refusal = Some(v);
                    return Ok(None);
                }
                Err(ToolErr::Store(e)) => return Err(e),
            };
            let targets = goals::recheck::targets(tx, goal.id).await?;
            Ok(Some(targets))
        })
        .await;
    let targets = match (loaded, preflight_refusal) {
        (_, Some(v)) => return v,
        (Ok(Some(targets)), None) => targets,
        (Ok(None), None) => unreachable!("preflight returned None without refusal"),
        (Err(e), None) => return super::store_err(e),
    };
    if targets.is_empty() {
        return ctx
            .tx(async |tx| set(tx, &ctx.agent, ctx.turn, ctx.conv, args, None).await)
            .await;
    }
    // Perform live HTTP GETs outside any DB transaction so events::LOCK is never held over network I/O.
    let observed = goals::recheck::read_all(&targets, goals::recheck::read_http).await;
    ctx.tx(async |tx| set(tx, &ctx.agent, ctx.turn, ctx.conv, args, Some(&observed)).await)
        .await
}

async fn check_end(tx: &Transaction<'_>, goal: &Goal) -> Result<(), ToolErr> {
    if goal.state != "open" {
        return state_refusal(goal);
    }
    let rows = tx.query(LEFT, &[&goal.id.0]).await?;
    let left: Vec<String> = rows.iter().map(|r| r.get(2)).collect();
    let msg = format!(
        "The goal is not done yet: {}. Verify each run that waits for a verdict, and finish or drop each planned task first.",
        left.join("; ")
    );
    ensure!(left.is_empty(), msg);
    let missing = goals::uncovered(tx, goal.id).await?;
    ensure!(
        missing.is_empty(),
        format!(
            "Missing proof for {}. Plan a replacement with replaces set to that task number.",
            missing.join("; ")
        )
    );
    let ledger = goals::ledger::compare_for_end(tx, goal.id).await?;
    ensure!(ledger.ready, ledger.refusal_message());
    ensure!(
        tx.query_opt(VERIFIED_RUN_IN_GOAL_TREE, &[&goal.id.0])
            .await?
            .is_some(),
        "The goal has no proven or accepted run. Complete and verify at least one task first."
    );
    Ok(())
}

async fn set(
    tx: &Transaction<'_>,
    agent: &crate::store::AgentId,
    turn: Uuid,
    conv: Uuid,
    args: &Arguments,
    observed: Option<&[(goals::DeliveryTarget, goals::DeliveryReadResult)]>,
) -> Result<Value, ToolErr> {
    let (goal, area_changed) = validate_updates(tx, agent, conv, args).await?;
    let confirmed = if matches!(args.state, Some(State::Done)) {
        match observed {
            Some(observed) => {
                match goals::recheck::record_and_evaluate(tx, goal.id, observed).await? {
                    goals::RecheckEvaluated::AllConfirmed(confirmed) => Some(confirmed),
                    // ToolErr::Refusal commits via scoped_tx so the persisted observation survives restart.
                    goals::RecheckEvaluated::Blocked { summary, .. } => return refuse(summary),
                    goals::RecheckEvaluated::Stale => {
                        return refuse(
                            "The goal's delivery check targets changed while rechecking. Call goal_set again.",
                        );
                    }
                }
            }
            None => {
                if !goals::recheck::targets(tx, goal.id).await?.is_empty() {
                    return refuse(
                        "The goal's delivery check targets changed while closing. Call goal_set again.",
                    );
                }
                None
            }
        }
    } else {
        None
    };
    let mut answer = json!({});
    if let Some(area) = args.area.as_deref() {
        if area_changed && !goals::goal_area(tx, goal.id, area).await? {
            return state_refusal(&goal);
        }
        answer["area"] = json!(area);
    }
    match &args.state {
        Some(State::Stopped) => {
            let why = args.why.as_deref().unwrap_or_default().trim();
            if !goals::goal_stop_with_line(tx, goal.id, why, args.line.as_deref()).await? {
                return state_refusal(&goal);
            }
            answer["goal"] = json!("stopped");
            if let Some(pause) = goals::goal_pause(tx, goal.id).await? {
                answer["pause"] = serde_json::to_value(pause).expect("pause status serializes");
            }
        }
        Some(State::Open) => {
            if let Some(declined) = goals::resume_declined(tx, goal.id).await? {
                ensure!(
                    crate::talk::owner_spoke_for_goal_turn(
                        tx, agent, goal.id.0, conv, turn, declined,
                    )
                    .await?,
                    "the person chose to leave this goal stopped; ask again only after they write about it"
                );
            }
            let intake_cfg = crate::intake::load_config(tx).await?;
            if let crate::intake::GroundsCheck::Invalid { reason, .. } =
                crate::intake::check_resume_grounds(tx, goal.id, &intake_cfg).await?
            {
                return refuse(format!(
                    "cannot resume goal {}: outside grounds no longer hold ({reason})",
                    goal.id.0
                ));
            }
            let Some(card) = goals::resume_ask(tx, goal.id).await? else {
                return state_refusal(&goal);
            };
            answer["goal"] = json!("stopped");
            answer["asked"] = json!(card.0);
            answer["note"] = json!(ASKED);
        }
        Some(State::Done) => {
            check_end(tx, &goal).await?;
            let line = one_line(args.line.as_deref().unwrap_or_default());
            let (w, f) = (&args.worked, &args.failed);
            let closed = match confirmed.as_ref() {
                Some(confirmed) => {
                    goals::goal_done_rechecked(tx, goal.id, Some(&line), w, f, confirmed).await?
                }
                None => goals::goal_done(tx, goal.id, Some(&line), w, f).await?,
            };
            if !closed {
                check_end(tx, &goal).await?;
                return state_refusal(&goal);
            }
            answer["goal"] = json!("done");
        }
        None => {}
    }
    if let Some(title) = args.title.as_deref() {
        goals::goal_rename(tx, goal.id, title).await?;
        answer["title"] = json!(title);
    }
    Ok(answer)
}
