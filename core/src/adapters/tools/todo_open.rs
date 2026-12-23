//! todo_open: opens or updates a to-do on the person, with optional card streaming or deferred hold.

use std::time::SystemTime;

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Ctx, Needs, Step, ToolErr, Tools, arg_str, ensure_no_internal_refs, err, goal_chat, goal_task,
    parse_args, refuse, refuse_unserved, store_err,
};
use crate::goals::drive;
use crate::goals::session;
use crate::goals::{self, AskedIn, GoalId, NewTodo, OpenedBy, Same, TodoId};
use crate::nodes;
use crate::permissions::ask::todo::{APPROVE, REJECT};
use crate::permissions::write_grant;
use crate::store::{AgentId, Transaction};
use crate::talk::point::{self, Pointer, PointerKind};
use crate::talk::{self, Kind};

const BUDGET: usize = 1_000;
/// The result of a decision the person already answered (lina#766).
const ANSWERED_BEFORE: &str =
    "The person already answered this decision, and no to-do was opened: go on with their answer.";
/// The result for a question on hold (lina#607): one asked again, which does not notify the person, or a new card for the
/// same decision, which notifies them once like any new card.
const ON_HOLD: &str = "The person put this question on hold: do not go on with your recommendation. Wait until they answer or \
lift the hold.";
const KEPT_ASK: &str = "SELECT coalesce(recommend, ''), judgement, what, on_hold_since IS NOT NULL
    FROM goals.todos WHERE todo_id = $1";
const KEPT: &str = "SELECT state FROM goals.goals WHERE goal_id = $1 AND agent = $2";

#[derive(Deserialize)]
struct Arguments {
    what: String,
    #[serde(default)]
    why: String,
    recommend: Option<String>,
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
    #[serde(default)]
    own: bool,
    goal: Option<String>,
    assigned_agent: Option<String>,
    write: Option<WriteArg>,
}

#[derive(Deserialize)]
struct WriteArg {
    node: String,
    target: String,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let mut parameters = obj!({
        "what": {"type": "string", "description": "What the person must do or decide, as one short line"},
        "why": {"type": "string", "description": "Why it is needed: what waits on it"},
        "recommend": {"type": "string", "description": "The option the work goes on with when nobody answers; needed whenever options are given, and left out on a judgement"},
        "options": {"type": "array", "items": {"type": "string"}, "description": "The answers you offer, for a decision; leave out for a plain to-do"},
        "due": {"type": "string", "description": "The date it is due, YYYY-MM-DD"},
        "material": {"type": "string", "description": "What the person needs at hand to answer: the facts, links, drafts"},
        "judgement": {"type": "boolean", "description": "True for a decision on the person's ground: money, people outside, anything that cannot be undone, what a thing is"},
        "same_as": {"type": "string", "description": "The id of an open to-do you already keep that is this same decision, when the call told you of it"},
        "different": {"type": "boolean", "description": "True when you already keep an open to-do with these choices and this one is another decision"},
        "assigned_agent": {"type": "string", "description": "The id of the agent that prepares this to-do before the person acts"}
    }, "what");
    let with_person = needs.kind != Kind::Goal;
    let goal_turn = (!with_person).then_some(needs.turn.id);
    let p = &mut parameters["properties"];
    if with_person {
        p["goal"] = json!({"type": "string", "description": "The id of a goal you keep that is not done, when this to-do is that goal's"});
        p["own"] = json!({"type": "boolean", "description": "True when the person asked for this on their list"});
    } else {
        p["task"] = json!({"type": "integer", "description": "The number of the task that waits on it; it does not start until the to-do is done"});
        p["write"] = json!({"type": "object", "description": "To ask the person to let the task's next run write one path outside its folder: the node it runs on and the absolute path. Give task; the card asks approve or reject, and only the person's approve lets that one run write it", "properties": {"node": {"type": "string"}, "target": {"type": "string"}}, "required": ["node", "target"]});
    }
    let ctx = Ctx::new(needs);
    tools.add(
        "todo_open",
        "Put a to-do on the person: a decision, an answer or an action only they can give. It is the only way to ask the person something that outlives this turn. Always give the reason. An ordinary decision with options always carries `recommend`, the option the work goes on with when nobody answers: in a goal's session at once, from your conversation after a short wait; the to-do stays open for a later answer. A judgement takes no `recommend` and waits for the person's own answer: say in `why` the premise and the cost of getting it wrong. A decision you already keep open with the same choices is not opened again until you say which it is. The same what as a to-do you keep open, or closed with no answer from the person, changes that to-do in place. Tell the person the recommendation as your own, with its reason, or not at all, never as something this tool asked for. A decision a goal of yours needs is asked here, on that goal, as one card the goal session sees, never with clarify; from your conversation, name the goal with `goal`. When the person asked for this on their list, set own true and leave out the reason, the choices, the recommendation and judgement; a due day they said as tomorrow is taken from the day line of the prompt.",
        parameters,
        Step::TodoList,
        Some(BUDGET),
        |args| arg_str(args, "what").to_owned(),
        ctx,
        move |ctx, args, _| async move {
            let arguments = parse_args::<Arguments>("todo_open", args)?;
            let due = checked(&arguments, with_person)?;
            let hold = match goal_turn {
                Some(id) if arguments.judgement => Some((id, drive::person_zone(&ctx.store).await.map_err(store_err)?)),
                _ => None,
            };
            let mut res = ctx.tx(async |tx| open(tx, &ctx, &arguments, due, hold.as_ref()).await).await;
            if let Some(Value::String(card)) = res.as_object_mut().and_then(|m| m.remove("card")) {
                let id = res["todo"].as_str().unwrap_or_default().to_owned();
                talk::pointed(&ctx.frames, card, Pointer::to(PointerKind::Item, id), "", None, None);
            }
            Ok(res)
        },
    );
}

fn checked(a: &Arguments, with_person: bool) -> Result<Option<NaiveDate>, Value> {
    ensure!(
        !a.own || with_person,
        "own is taken only in a conversation with the person"
    );
    let req = !a.what.trim().is_empty() && (a.own || !a.why.trim().is_empty());
    ensure!(
        req,
        "a to-do needs what and why: it is recorded only with its reason"
    );
    if a.own {
        let disallowed = a.recommend.as_deref().is_some_and(|t| !t.trim().is_empty())
            || !a.options.is_empty()
            || a.judgement
            || a.same_as.is_some()
            || a.different
            || a.task.is_some()
            || a.goal.is_some()
            || a.write.is_some();
        ensure!(
            !disallowed,
            "a to-do on the person's list takes no choices, recommendation, judgement or task"
        );
    } else if a.judgement {
        ensure!(
            a.recommend.is_none(),
            "a judgement takes no recommend: say in why the premise and the cost of getting it wrong, and wait for the person's answer"
        );
    } else if let Some(rec) = &a.recommend {
        ensure!(
            !rec.trim().is_empty() && (a.options.is_empty() || a.options.contains(rec)),
            "recommend must be one of the options"
        );
    } else {
        ensure!(
            a.options.is_empty(),
            "a decision with options needs recommend, the option the work goes on with when nobody answers"
        );
    }
    let bad = |d: &str| err(format!("due '{d}' is not a date of the form YYYY-MM-DD"));
    a.due
        .as_deref()
        .map(|d| d.parse::<NaiveDate>().map_err(|_| bad(d)))
        .transpose()
}

async fn open(
    tx: &Transaction<'_>,
    ctx: &Ctx,
    args: &Arguments,
    due: Option<NaiveDate>,
    hold: Option<&(Uuid, String)>,
) -> Result<Value, ToolErr> {
    let (agent, conversation) = (&ctx.agent, ctx.conv);
    let chat = goal_chat(tx, agent).await?;
    let assigned = match args.assigned_agent.as_deref() {
        Some(id) => {
            let assigned = AgentId::new(id.trim());
            if !goals::agent_served(tx, &assigned).await? {
                return refuse_unserved(tx, &assigned).await;
            }
            Some(assigned)
        }
        None => None,
    };
    let mut new = NewTodo {
        goal: None,
        task: None,
        what: &args.what,
        why: &args.why,
        recommend: "",
        material: &args.material,
        once_key: None,
        options: &[],
        due,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Person,
    };
    if args.own {
        let todo = goals::todo_open(tx, agent, new)
            .await?
            .expect("a to-do with no once key always opens");
        if let Some(assigned) = &assigned {
            goals::todo_assign(tx, todo, assigned).await?;
        }
        return card_res(tx, chat, conversation, todo, None).await;
    }
    let conv_goal = session::of_conversation(tx, conversation).await?;
    let goal = match (&conv_goal, args.goal.as_deref()) {
        (Some(g), _) => Some(g.id),
        (None, Some(raw)) => {
            let id = Uuid::parse_str(raw.trim()).map_err(|_| err("goal is not a goal id"))?;
            let row = tx
                .query_opt(KEPT, &[&id, &agent.as_str()])
                .await?
                .ok_or_else(|| err("no goal of yours has that id"))?;
            ensure!(row.get::<_, String>(0) != "done", "that goal is done");
            Some(GoalId(id))
        }
        (None, None) => None,
    };
    if let Some(write) = &args.write {
        let goal = conv_goal
            .as_ref()
            .ok_or_else(|| err("write is asked only in a goal's session"))?;
        return ask_write(tx, ctx, args, write, goal.id, due, chat).await;
    }
    ensure_no_internal_refs(
        tx,
        agent,
        conversation,
        goal,
        &[("what", &args.what), ("why", &args.why)],
    )
    .await?;
    let task = match (&conv_goal, args.task) {
        (Some(g), Some(n)) => Some(goal_task(tx, g.id, n).await?),
        _ => None,
    };
    // A judgement waits only while the goal has other work once this to-do parks its task.
    let held = match (goal, hold) {
        (Some(g), Some((turn_id, zone))) => {
            let start_hour = crate::settings::day_start_hour(tx).await?;
            let today_s =
                crate::day::person_day_in(crate::outgoing::now_utc(), zone, start_hour).to_string();
            let after_today = due.is_none_or(|d| d.to_string() > today_s);
            let has_owner =
                talk::queries::turn_or_told_has_owner_message(tx, *turn_id, Some(agent.as_str()))
                    .await?;
            after_today && !has_owner && goals::goal_busy(tx, g, task).await?
        }
        _ => false,
    };
    // A decision the person already answered is not asked again (lina#766); a judgement always is, and so is one the
    // agent marks as another decision (`different`). Outside goals that is a decision of this conversation only.
    let asked_in = goal.map_or(AskedIn::Conversation(conversation), AskedIn::Goal);
    if args.same_as.is_none()
        && !args.different
        && !args.judgement
        && let Some((todo, answer)) =
            goals::todo_answered_before(tx, agent, asked_in, &args.what, &args.options).await?
    {
        return Ok(json!({"todo": todo.0, "answered": answer, "note": ANSWERED_BEFORE}));
    }
    let same_as = args
        .same_as
        .as_deref()
        .map(|s| Uuid::parse_str(s).map_err(|_| err("same_as is not a to-do id")))
        .transpose()?;
    (new.goal, new.task, new.recommend) =
        (goal, task, args.recommend.as_deref().unwrap_or_default());
    (new.options, new.judgement, new.held, new.opened_by) =
        (&args.options, args.judgement, held, OpenedBy::Agent);
    // A to-do asked again keeps its card; it goes ahead like a new one.
    let (todo, again) = match same_as.map(TodoId) {
        Some(same) => match goals::todo_same(tx, agent, same, new).await? {
            Same::Merged(todo) => (todo, true),
            Same::Opened(todo) => (todo, false),
            Same::NotHeld => {
                return refuse("same_as is not an open to-do you keep with these choices");
            }
        },
        None => {
            if !args.different {
                let conflicts = goals::todo_held(tx, agent, &args.options).await?;
                if !conflicts.is_empty() {
                    let list: Vec<Value> = conflicts
                        .iter()
                        .map(|h| {
                            let place = match (&h.goal, h.task) {
                                (None, _) => "your conversation".to_owned(),
                                (Some((g, t)), None) => format!("goal \"{t}\" ({})", g.0),
                                (Some((g, t)), Some(n)) => {
                                    format!("goal \"{t}\" ({}), task {n}", g.0)
                                }
                            };
                            json!({"todo": h.todo.0, "what": h.what, "where": place})
                        })
                        .collect();
                    return Err(json!({"held": list, "error": "No to-do opened: you already keep an open to-do with these choices. Call again with same_as set to its id if it is the same decision, or with different: true if it is not."}).into());
                }
            }
            let asked = match args.different {
                true => None,
                false => goals::todo_ask_again(tx, agent, new).await?,
            };
            match asked {
                Some(todo) => (todo, true),
                None => {
                    let todo = goals::todo_open(tx, agent, new).await?;
                    (todo.expect("a to-do with no once key always opens"), false)
                }
            }
        }
    };
    if let Some(assigned) = &assigned {
        goals::todo_assign(tx, todo, assigned).await?;
    }
    if goal.is_none() {
        goals::todo_asked_in(tx, todo, conversation, !again).await?;
    }
    // Outside the gate a question goes ahead on its recommendation (lina#112): at once in a goal's session, which
    // stays open for the person, and from a conversation when nobody answers before the wait is over.
    // A judgement waits for the person's own answer (lina#114).
    // The stored card decides: one asked again keeps its recommendation, judgement and title (crate::goals::todo_same),
    // and a new one for a decision on hold is on hold too (lina#607).
    let row = tx.query_one(KEPT_ASK, &[&todo.0]).await?;
    let (kept, judgement, what, on_hold): (String, bool, String, bool) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    let go_on_with = (!kept.is_empty() && !judgement && !on_hold).then_some(kept.as_str());
    if let Some(recommend) = go_on_with {
        match &conv_goal {
            Some(g) => goals::went_ahead(tx, g.id, todo, &what, recommend).await?,
            None => goals::todo_wait(tx, todo, SystemTime::now() + goals::question_wait()).await?,
        }
    }
    let mut out = if again {
        card_res(tx, chat, conversation, todo, Some(held)).await?
    } else if held {
        json!({"todo": todo.0, "shown": "at the next set time, or sooner when the goal has no other work"})
    } else {
        card_res(tx, chat, conversation, todo, None).await?
    };
    if let (Some(_), Some(recommend)) = (&conv_goal, go_on_with) {
        out["go_on_with"] = json!(recommend);
    }
    if on_hold {
        if again {
            // A card notifies the person once, when it opens.
            crate::outgoing::drop_for_item(tx, "todo", &todo.0.to_string()).await?;
        }
        out["on_hold"] = json!(ON_HOLD);
    }
    Ok(out)
}

/// A card that asks the person to let the next run of one task write one path on one node (lina#403). It waits for
/// the person's own approve or reject, like every approval card, and its card names the path, the node and the task.
async fn ask_write(
    tx: &Transaction<'_>,
    ctx: &Ctx,
    args: &Arguments,
    asked: &WriteArg,
    goal: GoalId,
    due: Option<NaiveDate>,
    chat: Uuid,
) -> Result<Value, ToolErr> {
    let n = args
        .task
        .ok_or_else(|| err("write needs task, the number of the task whose next run writes it"))?;
    ensure!(
        args.options.is_empty()
            && args.recommend.is_none()
            && args.same_as.is_none()
            && !args.different
            && args.assigned_agent.is_none(),
        "a write is asked with approve and reject only: leave out options, recommend, same_as, different and assigned_agent"
    );
    let task = goal_task(tx, goal, n).await?;
    let target = write_grant::target(&asked.target).ok_or_else(|| {
        err("write.target must be an absolute path below the root, with no `.` or `..` in it")
    })?;
    let node = nodes::joined(tx, &asked.node)
        .await?
        .ok_or_else(|| err("write.node names no joined node"))?;
    ensure!(
        !write_grant::pending(tx, task.0).await?,
        "this task already has a write asked or allowed that no run has taken; it asks for one at a time"
    );
    let write = write_grant::Write {
        node: node.0,
        target,
    };
    // The card's title, its approval and the goal's decision row on the answer all name the path, the node and the task.
    let shown = format!(
        "Write {} on {} in the next run of task {n}",
        write.target,
        asked.node.trim()
    );
    let material = [args.what.as_str(), args.material.as_str()]
        .iter()
        .filter(|t| !t.trim().is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("\n\n");
    let options = [APPROVE.to_owned(), REJECT.to_owned()];
    let new = NewTodo {
        goal: Some(goal),
        task: Some(task),
        what: &shown,
        why: &args.why,
        recommend: "",
        material: &material,
        once_key: None,
        options: &options,
        due,
        judgement: true,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    let todo = goals::todo_open(tx, &ctx.agent, new)
        .await?
        .expect("a to-do with no once key always opens");
    let approval = json!({"target": shown, "data": {"write": {"target": write.target, "node": asked.node.trim(), "task": n}}});
    goals::todo_approval(tx, todo, &approval).await?;
    write_grant::ask(tx, &ctx.agent, todo.0, task.0, &write).await?;
    card_res(tx, chat, ctx.conv, todo, None).await
}

async fn card_res(
    tx: &Transaction<'_>,
    chat: Uuid,
    conv: Uuid,
    todo: TodoId,
    release: Option<bool>,
) -> Result<Value, ToolErr> {
    if let Some(held) = release
        && (held || !goals::todo_release(tx, todo).await?)
    {
        return Ok(json!({"todo": todo.0}));
    }
    // Only a card in the turn's own conversation is the turn's to stream.
    let mut out = json!({"todo": todo.0});
    if let Some(card) = point::card(tx, chat, todo.0, None)
        .await?
        .filter(|_| chat == conv)
    {
        out["card"] = json!(card);
    }
    Ok(out)
}
