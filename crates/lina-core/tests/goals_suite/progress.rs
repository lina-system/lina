//! What the history behind a goal's card reads (lina#59): when the goal was made, its workers, the line its agent
//! wrote, and a mark only when something is wrong.

use std::time::Duration;

use chrono::NaiveDate;
use lina_core::goals::{
    self, Check, Claimed, End, GoalId, NewTodo, OpenedBy, RunId, TaskId, Verdict,
};
use lina_core::nodes::{self, MachineId, Os};
use lina_core::store::{AgentId, Store};
use reqwest::Method;
use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::magpie::Magpie;
use crate::server::{Core, TOKEN};
use crate::{
    api_req, db_init, facts, new_task, new_todo, open_goal, open_todo, owner, plan,
    queue_with_brief, store,
};

const LEASE: Duration = Duration::from_secs(600);
const BLOCKED: End<'static> = End {
    cause: "exit",
    exit_code: Some(0),
    result: Some("blocked"),
    head: None,
};

async fn node(s: &Store, name: &str) -> MachineId {
    let alpha = AgentId::new("alpha");
    let m =
        sh! { s, |tx| Ok(nodes::machine_invite(tx, name, &alpha, name, LEASE).await?.unwrap()) };
    let f = facts(Os::Linux, vec![], 1, 32, 128_000);
    sh! { s, |tx| nodes::machine_seen(tx, m, &["codex".to_owned()], &f).await };
    m
}

async fn started(s: &Store, task: TaskId, m: MachineId) -> (RunId, Claimed) {
    started_with_brief(s, task, m, "go").await
}

async fn started_with_brief(
    s: &Store,
    task: TaskId,
    m: MachineId,
    brief: &str,
) -> (RunId, Claimed) {
    let run = queue_with_brief(s, task, None, brief).await.unwrap();
    let claimed =
        sh! { s, |tx| goals::run_claim(tx, m, &["codex".to_owned()], &[], LEASE).await }.unwrap();
    assert_eq!(claimed.run, run);
    (run, claimed)
}

async fn checked(s: &Store, run: RunId, claimed: Claimed, check: Check<'_>) {
    ok! { sh! { s, |tx| goals::run_end(tx, run, claimed.claim, BLOCKED).await } };
    ok! { sh! { s, |tx| goals::run_check(tx, run, check).await } };
}

async fn goal_of(s: &Store, goal: GoalId) -> Value {
    let item = serde_json::to_value(sh! { s, |tx| goals::item(tx, goal.0, LEASE).await }).unwrap();
    let listed = serde_json::to_value(sh! { s, |tx| goals::items(tx, &goals::Filter { hold: LEASE, ..Default::default() }).await }).unwrap();
    let in_list = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == json!(goal.0))
        .cloned();
    if let Some(in_list) = in_list {
        eq! { in_list, item, "the list and the item read alike" };
    }
    item
}

async fn flag(s: &Store, goal: GoalId) -> Value {
    goal_of(s, goal).await["goal"]["flag"].clone()
}

#[tokio::test]
async fn a_goal_is_marked_only_while_something_is_wrong_and_never_for_time_without_news() {
    let db = db_init("goal_progress_flag", &["alpha"]);
    let s = store(&db, 2).await;
    let m = node(&s, "box").await;
    let goal = open_goal(&s, "alpha", "Tidy the shed", None).await;
    let tasks = plan(&s, goal, &[new_task("sort", &[]), new_task("sweep", &[])]).await;
    let (sort, sweep) = (tasks[0], tasks[1]);
    ok! { sh! { &s, |tx| goals::line_set(tx, goal.0, "Sorting the tools by size").await } };
    let (run, claimed) = started(&s, sort, m).await;

    // Six hours without news on a goal whose run goes on.
    ex! { &s, "UPDATE goals.goals SET created_at = now() - interval '7 hours', changed_at = now() - interval '6 hours' WHERE goal_id = $1", goal.0 };
    ex! { &s, "UPDATE goals.runs SET state_at = now() - interval '6 hours' WHERE run_id = $1", run.0 };
    let item = goal_of(&s, goal).await;
    let (made, changed): (i64, i64) = sh! { &s, |tx| {
        let r = tx.query_one("SELECT floor(extract(epoch FROM created_at))::bigint, floor(extract(epoch FROM changed_at))::bigint FROM goals.goals WHERE goal_id = $1", &[&goal.0]).await?;
        Ok((r.get(0), r.get(1)))
    } };
    eq! { (&item["since"], &item["goal"]["since"]), (&json!(changed), &json!(made)) };
    eq! { item["goal"]["nowLine"], json!("Sorting the tools by size") };
    eq! { item["goal"]["workers"], json!([{"kit": "other", "model": null, "node": "box"}]) };
    eq! { item["goal"]["flag"], Value::Null };
    // The line is the agent's to the letter: the core adds no task number or round count and drops no date or sum.
    let dated = "견적 30만 원을 12월 15일까지 맞추는 중";
    ok! { sh! { &s, |tx| goals::line_set(tx, goal.0, dated).await } };
    eq! { goal_of(&s, goal).await["goal"]["nowLine"], json!(dated) };

    // The run says it is blocked: a check is left to the goal's agent.
    checked(
        &s,
        run,
        claimed,
        Check::Unverified("the run says it is blocked"),
    )
    .await;
    eq! { flag(&s, goal).await, json!("check_left") };
    eq! { goal_of(&s, goal).await["goal"]["workers"], json!([{"kit": "other", "model": null, "node": "box"}]), "else the last run" };

    // The agent rejects it, and nothing takes the task up again.
    let alpha = AgentId::new("alpha");
    ok! { sh! { &s, |tx| goals::run_verdict(tx, run, &alpha, Verdict::Rejected, "nothing sorted").await } };
    eq! { flag(&s, goal).await, json!("stopped") };

    // A later attempt that passes ends the mark: a rejected run in the past is not a stopped task.
    let (again, claimed) = started_with_brief(&s, sort, m, "Sort the tools by size.").await;
    eq! { flag(&s, goal).await, Value::Null };
    checked(&s, again, claimed, Check::Proven).await;
    eq! { flag(&s, goal).await, Value::Null };

    // The core rejected the other task's run and the drive tries it again by itself: not stopped.
    let (swept, claimed) = started(&s, sweep, m).await;
    checked(
        &s,
        swept,
        claimed,
        Check::Rejected("the floor is not swept"),
    )
    .await;
    eq! { flag(&s, goal).await, Value::Null };

    // A limit outranks the rest, and a done goal carries no mark and no line.
    let key = format!("limit:{}", goal.0);
    let limit = NewTodo {
        once_key: Some(&key),
        opened_by: OpenedBy::Agent,
        ..new_todo(Some(goal), None, "stopped")
    };
    open_todo(&s, "alpha", limit).await.unwrap();
    eq! { flag(&s, goal).await, json!("limit") };
    ex! { &s, "UPDATE goals.goals SET state = 'done' WHERE goal_id = $1", goal.0 };
    let done = goal_of(&s, goal).await;
    eq! { (&done["goal"]["flag"], &done["goal"]["nowLine"]), (&Value::Null, &Value::Null) };
}

#[tokio::test]
async fn the_verified_share_counts_a_task_once_only_while_a_core_proof_stands() {
    let db = db_init("goal_progress_verified", &["alpha"]);
    let s = store(&db, 2).await;
    let m = node(&s, "box").await;
    let goal = open_goal(&s, "alpha", "Tidy the shed", None).await;
    let tasks = plan(&s, goal, &[new_task("sort", &[]), new_task("sweep", &[])]).await;
    let share = async || {
        let g = &goal_of(&s, goal).await["goal"];
        (g["tasks_verified"].as_i64(), g["tasks_planned"].as_i64())
    };

    // The core proved one task; the goal's agent only accepted the other.
    let (run, claimed) = started(&s, tasks[0], m).await;
    checked(&s, run, claimed, Check::Proven).await;
    let (run, claimed) = started(&s, tasks[1], m).await;
    checked(&s, run, claimed, Check::Unverified("nothing to check")).await;
    let alpha = AgentId::new("alpha");
    ok! { sh! { &s, |tx| goals::run_verdict(tx, run, &alpha, Verdict::Accepted, "looks swept").await } };
    eq! { share().await, (Some(1), Some(2)) };

    // A requirement of the proven task is revised: its proof no longer counts until the core checks again.
    ex! { &s, "UPDATE goals.tasks SET recheck = true WHERE task_id = $1", tasks[0].0 };
    eq! { share().await, (Some(0), Some(2)) };
}

async fn call(o: &Client, agent: Option<&str>, run: RunId, purpose: &str, model: &str) {
    o.execute(
        "INSERT INTO public.model_calls (agent_id, purpose, run_id, model, started_at, duration_ms, failed)
         VALUES ($1, $2, $3, $4, now(), 1, false)",
        &[&agent, &purpose, &run.0, &model],
    )
    .await
    .unwrap();
}

/// The goal object as the owner's routes give it, the same in the list and in the item.
async fn served(core: &Core, goal: GoalId) -> Value {
    let one = api_req(
        Method::GET,
        core,
        &format!("/goals/items/{}", goal.0),
        Some(TOKEN),
        None,
    )
    .send()
    .await
    .unwrap();
    eq! { one.status(), 200 };
    let one: Value = one.json().await.unwrap();
    let list: Value = api_req(Method::GET, core, "/goals/items", Some(TOKEN), None)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let listed = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == one["id"])
        .cloned();
    eq! { listed.as_ref(), Some(&one), "the list and the item read alike" };
    one["goal"].clone()
}

async fn workers(core: &Core, goal: GoalId) -> Value {
    served(core, goal).await["workers"].clone()
}

#[tokio::test]
async fn a_worker_s_model_is_the_one_model_its_goal_s_agent_s_calls_name() {
    let db = db_init("goal_progress_model", &["alpha", "beta"]);
    let s = store(&db, 2).await;
    let o = owner(&db).await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);
    let mut goals = Vec::new();
    for name in ["none", "one", "summary", "two", "other"] {
        // A node of its own for each run, so that no run waits for a slot.
        let m = node(&s, name).await;
        let goal = open_goal(&s, "alpha", name, None).await;
        let task = plan(&s, goal, &[new_task("hinge", &[])]).await[0];
        let (run, _) = started(&s, task, m).await;
        goals.push((name, goal, run));
    }
    let run = |n: &str| goals.iter().find(|g| g.0 == n).unwrap().2;
    // A retry on the same model and a summary on another still name one model.
    call(&o, Some("alpha"), run("one"), "goal_turn", "m-one").await;
    call(&o, Some("alpha"), run("one"), "goal_turn", "m-one").await;
    call(&o, Some("alpha"), run("one"), "summary", "m-small").await;
    call(&o, Some("alpha"), run("summary"), "summary", "m-small").await;
    call(&o, Some("alpha"), run("two"), "goal_turn", "m-one").await;
    call(&o, Some("alpha"), run("two"), "goal_turn", "m-two").await;
    // Rows of another agent and of no agent that name the run are not the goal's agent's: they are never read for it.
    call(&o, Some("beta"), run("other"), "goal_turn", "m-beta").await;
    call(&o, None, run("other"), "goal_turn", "m-none").await;
    call(&o, Some("beta"), run("one"), "goal_turn", "m-beta").await;

    for (name, goal, _) in &goals {
        let model = match *name {
            "one" => json!("m-one"),
            _ => Value::Null,
        };
        eq! { workers(&core, *goal).await, json!([{"kit": "other", "model": model, "node": name}]), "{name}" };
    }

    // The goals record's own read never reads the ledger and leaves the transaction in the scope it was in.
    let one = goals[1].1;
    let (model, scope): (Value, Option<String>) = sc! { &s, "alpha", |tx| {
        let item = serde_json::to_value(goals::item(tx, one.0, LEASE).await?).unwrap();
        Ok((item["goal"]["workers"][0]["model"].clone(), tx.query_one("SELECT public.lina_current_agent()", &[]).await?.get(0)))
    } };
    eq! { (model, scope.as_deref()), (Value::Null, Some("alpha")) };
    let scope: Option<String> = sc! { &s, "beta", |tx| {
        goals::items(tx, &goals::Filter { hold: LEASE, ..Default::default() }).await?;
        Ok(tx.query_one("SELECT public.lina_current_agent()", &[]).await?.get(0))
    } };
    eq! { scope.as_deref(), Some("beta") };
}

#[tokio::test]
async fn a_due_day_passes_on_the_person_s_own_calendar_not_the_store_s() {
    let db = db_init("goal_progress_due", &["alpha"]);
    let s = store(&db, 2).await;
    let o = owner(&db).await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);
    let day_in = async |zone: &str| -> NaiveDate {
        let sql = "SELECT to_char(now() AT TIME ZONE $1::text, 'YYYY-MM-DD')";
        let day: String = o.query_one(sql, &[&zone]).await.unwrap().get(0);
        day.parse().unwrap()
    };
    let set_due = async |goal: GoalId, due: NaiveDate| {
        let sql = "UPDATE goals.goals SET due = $2::text::date WHERE goal_id = $1";
        o.execute(sql, &[&goal.0, &due.to_string()]).await.unwrap();
    };
    // Each case is a goal due the day before the person's date, one due on it, and one whose open to-do was due the
    // day before; only the first and the last are overdue.
    let case = async |name: &str, today: NaiveDate| -> Vec<Value> {
        let yesterday = today.pred_opt().unwrap();
        let (late, due_today, todo_late) = (
            open_goal(&s, "alpha", &format!("{name} late"), None).await,
            open_goal(&s, "alpha", &format!("{name} today"), None).await,
            open_goal(&s, "alpha", &format!("{name} to-do"), None).await,
        );
        set_due(late, yesterday).await;
        set_due(due_today, today).await;
        let form = NewTodo {
            due: Some(yesterday),
            ..new_todo(Some(todo_late), None, "Sign the form")
        };
        open_todo(&s, "alpha", form).await.unwrap();
        let mut flags = Vec::new();
        for goal in [late, due_today, todo_late] {
            flags.push(served(&core, goal).await["flag"].clone());
        }
        flags
    };
    let expected = vec![json!("overdue"), Value::Null, json!("overdue")];

    // No LINA agent is set: the person's date is the UTC date.
    let utc = day_in("UTC").await;
    eq! { case("utc", utc).await, expected };

    // A zone whose date is not the UTC date now: a day ahead from 10:00 UTC, a day behind before 12:00 UTC, so one of
    // the two holds at any hour. Its date is the one a due day is read against, whatever date the store's session has.
    let ahead = ("Pacific/Kiritimati", day_in("Pacific/Kiritimati").await);
    let behind = ("Etc/GMT+12", day_in("Etc/GMT+12").await);
    let (zone, local) = if ahead.1 != utc { ahead } else { behind };
    ne! { local, utc, "{zone} has the UTC date" };
    db.lina_core(&["agent", "set", "alpha", "--timezone", zone]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    eq! { case(zone, local).await, expected, "{zone}: {local}, UTC: {utc}" };
}
