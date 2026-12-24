//! The board (lina#384): what waits on the person, what is under way and what ended, in one order for every client.

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, TimeDelta, Utc};
use lina_core::goals::{self, Check, Claimed, End, GoalId, NewTodo, OpenedBy, TaskId, TodoId};
use lina_core::nodes::{self, MachineId, Os};
use lina_core::store::{AgentId, Store};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use super::events::{next_json, ws};
use crate::magpie::Magpie;
use crate::server::{OTHER_ADDRESS, OWNER_ADDRESS, TOKEN};
use crate::{
    api_json, api_req, db_init, events_after, facts, new_task, new_todo, open_goal, open_todo,
    owner, plan, queue, start_gated, store,
};

const LEASE: Duration = Duration::from_secs(600);
const CLAIM: &str = "result: done\nstands: Every tool is sorted.\nnext: Nothing.";
const BLOCKED: &str = "result: blocked\nstands: The shed is locked.\nnext: Find the key.";

fn now() -> DateTime<Utc> {
    SystemTime::now().into()
}

async fn board_at(s: &Store, at: DateTime<Utc>) -> Value {
    sh! { s, |tx| goals::board(tx, at, LEASE, false, None).await }.grouped()
}

async fn board(s: &Store) -> Value {
    board_at(s, now()).await
}

fn ids(board: &Value, group: &str) -> Vec<Uuid> {
    let rows = board[group].as_array().unwrap().iter();
    rows.map(|row| row.get("item").unwrap_or(row)["id"].as_str().unwrap())
        .map(|id| id.parse().unwrap())
        .collect()
}

fn failure(board: &Value, goal: GoalId) -> Value {
    let at = ids(board, "needs_me").iter().position(|id| *id == goal.0);
    board["needs_me"][at.expect("the goal waits on the person")]["failure"].clone()
}

async fn node(s: &Store) -> MachineId {
    let alpha = AgentId::new("alpha");
    let m =
        sh! { s, |tx| Ok(nodes::machine_invite(tx, "box", &alpha, "box", LEASE).await?.unwrap()) };
    let f = facts(Os::Linux, vec![], 1, 32, 128_000);
    sh! { s, |tx| nodes::machine_seen(tx, m, &["codex".to_owned()], &f).await };
    m
}

async fn started(s: &Store, goal: GoalId, m: MachineId) -> (TaskId, Claimed) {
    let task = plan(s, goal, &[new_task("sort", &[])]).await[0];
    let run = queue(s, task, None).await.unwrap();
    let claimed =
        sh! { s, |tx| goals::run_claim(tx, m, &["codex".to_owned()], &[], LEASE).await }.unwrap();
    eq! { claimed.run, run };
    (task, claimed)
}

async fn ended(s: &Store, claimed: &Claimed, result: &str, check: Check<'_>) {
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some(result),
        head: None,
    };
    ok! { sh! { s, |tx| goals::run_end(tx, claimed.run, claimed.claim, end).await } };
    ok! { sh! { s, |tx| goals::run_check(tx, claimed.run, check).await } };
}

async fn stop(s: &Store, goal: GoalId, why: &str) {
    ok! { sh! { s, |tx| goals::goal_stop(tx, goal, why).await } };
}

async fn stop_at_limit(s: &Store, goal: GoalId) {
    ex! { s, "UPDATE goals.goals SET limit_reason = 'runs' WHERE goal_id = $1", goal.0 };
    stop(s, goal, "runs").await;
}

async fn seen(s: &Store, goal: GoalId) {
    ok! { sh! { s, |tx| goals::goal_seen(tx, goal).await } };
}

fn asked<'a>(goal: Option<GoalId>, what: &'a str, due: Option<&str>) -> NewTodo<'a> {
    NewTodo {
        due: due.map(|d| d.parse().unwrap()),
        opened_by: OpenedBy::Agent,
        ..new_todo(goal, None, what)
    }
}

#[tokio::test]
async fn the_earliest_due_comes_first_and_then_the_longest_wait() {
    let db = db_init("board_order", &["alpha"]);
    let s = store(&db, 2).await;
    let open = async |new: NewTodo<'_>, hours: i32| -> TodoId {
        let todo = open_todo(&s, "alpha", new).await.unwrap();
        ex! { &s, "UPDATE goals.todos SET created_at = now() - make_interval(hours => $2), state_at = now() - make_interval(hours => $2),
        shown_at = now() - make_interval(hours => $2) WHERE todo_id = $1", todo.0, hours };
        todo
    };
    let late = open(asked(None, "Late due", Some("2030-01-05")), 1).await;
    let three = open(asked(None, "Three hours", None), 3).await;
    let held = open(asked(None, "Held at first", None), 9).await;
    let early = open(asked(None, "Early due", Some("2030-01-02")), 2).await;
    let five = open(asked(None, "Five hours", None), 5).await;
    let own_new = open(new_todo(None, None, "Buy milk"), 1).await;
    let own_old = open(new_todo(None, None, "Buy stamps"), 4).await;
    // A question held back waits from when the person could first read it.
    ex! { &s, "UPDATE goals.todos SET shown_at = now() - interval '30 minutes' WHERE todo_id = $1", held.0 };

    let read = board(&s).await;
    eq! { ids(&read, "needs_me"), [early, late, five, three, held].map(|t| t.0) };
    eq! { ids(&read, "own"), [own_old, own_new].map(|t| t.0) };
    let shown: i64 = q1! { &s, "SELECT floor(extract(epoch FROM shown_at))::bigint FROM goals.todos WHERE todo_id = $1", held.0 };
    eq! { read["needs_me"][4]["waiting_since"], json!(shown) };
    eq! { read["needs_me"][4]["failure"], Value::Null };

    // Every open to-do on the person is in exactly one of the two groups.
    let filter = goals::Filter {
        on_person: true,
        ..Default::default()
    };
    let all = serde_json::to_value(sh! { &s, |tx| goals::items(tx, &filter).await }).unwrap();
    let listed = ids(&json!({"all": all}), "all");
    let grouped = [ids(&read, "needs_me"), ids(&read, "own")].concat();
    eq! { grouped.len(), listed.len() };
    eq! { BTreeSet::from_iter(grouped), BTreeSet::from_iter(listed) };

    // Goals that wait stand among the to-dos by the same rule.
    let limited = async |title: &str, due: Option<&str>, hours: i32| -> GoalId {
        let goal = open_goal(&s, "alpha", title, None).await;
        stop_at_limit(&s, goal).await;
        ex! { &s, "UPDATE goals.goals SET due = $2::text::date, state_at = now() - make_interval(hours => $3) WHERE goal_id = $1", goal.0, due, hours };
        goal
    };
    let goal_due = limited("Due between", Some("2030-01-03"), 1).await;
    let goal_four = limited("Four hours", None, 4).await;
    eq! { ids(&board(&s).await, "needs_me"), [early.0, goal_due.0, late.0, five.0, goal_four.0, three.0, held.0] };
}

#[tokio::test]
async fn a_goal_waits_on_the_person_only_when_nothing_else_moves_it_on() {
    let db = db_init("board_waits", &["alpha"]);
    let s = store(&db, 2).await;
    let m = node(&s).await;
    let goal = async |title: &str| open_goal(&s, "alpha", title, None).await;

    let limited = goal("Stopped at a limit").await;
    ok! { sh! { &s, |tx| goals::line_set(tx, limited.0, "Half of the shed is done").await } };
    stop_at_limit(&s, limited).await;

    // Its agent takes a rejected run up first.
    let agents_turn = goal("Run rejected, goal open").await;
    let (_, run) = started(&s, agents_turn, m).await;
    ended(&s, &run, BLOCKED, Check::Rejected("not sorted")).await;

    let failed = goal("Run rejected, goal stopped").await;
    let (task, run) = started(&s, failed, m).await;
    ended(&s, &run, BLOCKED, Check::Rejected("not sorted")).await;
    stop(&s, failed, "no key").await;

    let claims = goal("Run unverified, goal stopped").await;
    ok! { sh! { &s, |tx| goals::line_set(tx, claims.0, "Sorting the tools").await } };
    let (_, unverified) = started(&s, claims, m).await;
    ended(&s, &unverified, CLAIM, Check::Unverified("nobody looked")).await;
    stop(&s, claims, "cannot check").await;

    let parent = goal("Parent").await;
    let part = plan(&s, parent, &[new_task("part", &[])]).await[0];
    let linked = goal("Linked").await;
    ex! { &s, "UPDATE goals.goals SET task_id = $2 WHERE goal_id = $1", linked.0, part.0 };
    stop_at_limit(&s, linked).await;

    let options = ["Oak".to_owned(), "Pine".to_owned()];
    let default = NewTodo {
        recommend: "Oak",
        options: &options,
        ..asked(Some(parent), "Which wood?", None)
    };
    let default = open_todo(&s, "alpha", default).await.unwrap();
    sh! { &s, |tx| goals::went_ahead(tx, parent, default, "Which wood?", "Oak").await };

    let given_up = goal("Stopped by its agent").await;
    stop(&s, given_up, "no longer wanted").await;

    let read = board(&s).await;
    let waits = BTreeSet::from_iter(ids(&read, "needs_me"));
    eq! { waits, BTreeSet::from([limited, failed, claims, given_up].map(|g| g.0)), "{read}" };
    eq! { failure(&read, limited), json!({"line": "Half of the shed is done", "task": null, "run": null}) };
    eq! { failure(&read, failed), json!({"line": "The shed is locked.", "task": task.0, "run": run.run.0}) };
    // What nobody verified is not repeated as the reason.
    eq! { failure(&read, claims)["line"], json!("Sorting the tools") };
    eq! { failure(&read, claims)["run"], json!(unverified.run.0) };
    // A stopped goal is never listed as done, before or after the person opens it.
    eq! { failure(&read, given_up), json!({"line": "no longer wanted", "task": null, "run": null}) };
    eq! { ids(&read, "done"), [] as [Uuid; 0] };
    seen(&s, given_up).await;
    let read = board(&s).await;
    assert!(!ids(&read, "needs_me").contains(&given_up.0), "{read}");
    eq! { ids(&read, "done"), [] as [Uuid; 0] };
}

#[tokio::test]
async fn a_failure_after_the_person_opened_a_stopped_goal_is_news() {
    let db = db_init("board_late", &["alpha"]);
    let s = store(&db, 2).await;
    let m = node(&s).await;
    let goal = open_goal(&s, "alpha", "Stopped while checking", None).await;
    let (_, run) = started(&s, goal, m).await;
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some(BLOCKED),
        head: None,
    };
    ok! { sh! { &s, |tx| goals::run_end(tx, run.run, run.claim, end).await } };
    stop(&s, goal, "enough").await;
    ex! { &s, "UPDATE goals.goals SET state_at = now() - interval '2 hours' WHERE goal_id = $1", goal.0 };
    seen(&s, goal).await;
    ok! { sh! { &s, |tx| goals::run_check(tx, run.run, Check::Rejected("not sorted")).await } };

    let read = board(&s).await;
    eq! { ids(&read, "needs_me"), [goal.0], "{read}" };
    let failed: i64 = q1! { &s, "SELECT floor(extract(epoch FROM state_at))::bigint FROM goals.runs WHERE run_id = $1", run.run.0 };
    eq! { read["needs_me"][0]["waiting_since"], json!(failed) };

    seen(&s, goal).await;
    eq! { ids(&board(&s).await, "needs_me"), [] as [Uuid; 0] };
    let seq = s.last_event().await.unwrap();
    seen(&s, goal).await;
    eq! { events_after(&s, seq).await, [] };
}

/// The late failure carries the time its transaction began: before the stop, and before a failure already seen.
#[tokio::test]
async fn a_failure_recorded_late_is_news_whatever_its_time_says() {
    let db = db_init("board_order_of_writes", &["alpha"]);
    let s = store(&db, 2).await;
    let m = node(&s).await;
    let goal = open_goal(&s, "alpha", "Stopped while checking twice", None).await;
    let (_, first) = started(&s, goal, m).await;
    let (_, late) = started(&s, goal, m).await;
    for run in [&first, &late] {
        let end = End {
            cause: "exit",
            exit_code: Some(0),
            result: Some(BLOCKED),
            head: None,
        };
        ok! { sh! { &s, |tx| goals::run_end(tx, run.run, run.claim, end).await } };
    }
    ok! { sh! { &s, |tx| {
        tx.query_one("SELECT now()", &[]).await?;
        stop(&s, goal, "enough").await;
        ok! { sh! { &s, |other| goals::run_check(other, first.run, Check::Rejected("not sorted")).await } };
        eq! { failure(&board(&s).await, goal)["run"], json!(first.run.0) };
        seen(&s, goal).await;
        eq! { ids(&board(&s).await, "needs_me"), [] as [Uuid; 0] };
        goals::run_check(tx, late.run, Check::Rejected("not swept")).await
    } } };
    let before: bool = q1! { &s, "SELECT r.state_at < g.state_at AND r.state_at < g.seen_at FROM goals.runs r, goals.goals g
    WHERE r.run_id = $1 AND g.goal_id = $2", late.run.0, goal.0 };
    assert!(before, "the case must force the order");

    eq! { failure(&board(&s).await, goal)["run"], json!(late.run.0) };
    seen(&s, goal).await;
    eq! { ids(&board(&s).await, "needs_me"), [] as [Uuid; 0] };
    let seq = s.last_event().await.unwrap();
    seen(&s, goal).await;
    eq! { events_after(&s, seq).await, [] };
}

#[tokio::test]
async fn a_question_held_back_does_not_hide_its_goal() {
    let db = db_init("board_held", &["alpha"]);
    let s = store(&db, 2).await;
    let held = async |title: &str| -> (GoalId, TodoId) {
        let goal = open_goal(&s, "alpha", title, None).await;
        let new = NewTodo {
            judgement: true,
            held: true,
            ..asked(Some(goal), title, None)
        };
        (goal, open_todo(&s, "alpha", new).await.unwrap())
    };
    let (limited, spend) = held("Stopped at a limit").await;
    stop_at_limit(&s, limited).await;
    let (given_up, keep) = held("Stopped by its agent").await;
    stop(&s, given_up, "no longer wanted").await;

    let read = board(&s).await;
    eq! { ids(&read, "needs_me"), [limited.0, given_up.0], "{read}" };

    ex! { &s, "UPDATE goals.todos SET shown_at = now()" };
    let read = board(&s).await;
    eq! { BTreeSet::from_iter(ids(&read, "needs_me")), BTreeSet::from([spend.0, keep.0]) };
    eq! { ids(&read, "done"), [] as [Uuid; 0] };
}

#[tokio::test]
async fn a_goal_stopped_at_a_limit_without_a_line_names_the_limit() {
    let db = db_init("board_limit", &["alpha"]);
    let s = store(&db, 2).await;
    let limited = open_goal(&s, "alpha", "Stopped at a limit", None).await;
    stop_at_limit(&s, limited).await;
    let why = failure(&board(&s).await, limited);
    // `stop_at_limit` stores the limit `runs`.
    ok! { why["line"].as_str().unwrap().contains("runs"), "{why}" };
    // The driver can find the limit by itself and stop the goal with nothing but its name.
    let found = open_goal(&s, "alpha", "Found at its limit", None).await;
    stop(&s, found, "runs").await;
    eq! { failure(&board(&s).await, found), why };
}

#[tokio::test]
async fn a_stopped_goal_waits_only_once_its_run_in_check_has_ended() {
    let db = db_init("board_stopped_live", &["alpha"]);
    let s = store(&db, 2).await;
    let m = node(&s).await;
    let goal = open_goal(&s, "alpha", "Tidy the shed", None).await;
    let (_, run) = started(&s, goal, m).await;
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some(CLAIM),
        head: None,
    };
    ok! { sh! { &s, |tx| goals::run_end(tx, run.run, run.claim, end).await } };
    stop(&s, goal, "no longer wanted").await;
    let read = board(&s).await;
    eq! { (ids(&read, "working"), ids(&read, "needs_me")), (vec![goal.0], vec![]), "{read}" };
    // A proven check ends the run only after its review window.
    ex! { &s, "UPDATE goals.runs SET review_deadline = now() - interval '1 second' WHERE run_id = $1 AND review_deadline IS NOT NULL", run.run.0 };
    ok! { sh! { &s, |tx| goals::run_check(tx, run.run, Check::Proven).await } };
    let read = board(&s).await;
    eq! { (ids(&read, "working"), ids(&read, "needs_me")), (vec![], vec![goal.0]), "{read}" };
}

#[tokio::test]
async fn a_goal_its_agent_stopped_waits_also_when_the_person_cancelled_one_run() {
    let db = db_init("board_agent_cancelled", &["alpha"]);
    let s = store(&db, 2).await;
    let m = node(&s).await;
    let goal = open_goal(&s, "alpha", "Tidy the shed", None).await;
    let (_, run) = started(&s, goal, m).await;
    ok! { sh! { &s, |tx| goals::run_cancel(tx, run.run).await } };
    // The agent's own word, the same as the core's reason for a standalone run.
    stop(&s, goal, "cancelled").await;
    let read = board(&s).await;
    eq! { ids(&read, "needs_me"), vec![goal.0], "{read}" };
}

#[tokio::test]
async fn a_failed_run_gives_no_claim_or_progress_of_its_own_as_the_reason() {
    let db = db_init("board_reason", &["alpha"]);
    let s = store(&db, 2).await;
    let m = node(&s).await;
    let mut wrong = Vec::new();
    for (title, line, result, check) in [
        ("Rejected claim", "", CLAIM, Check::Rejected("not sorted")),
        (
            "Rejected at work",
            "Sorting by size",
            "",
            Check::Rejected("not sorted"),
        ),
        (
            "Blocked at work",
            "Every tool is sorted.",
            BLOCKED,
            Check::Unverified("nobody looked"),
        ),
    ] {
        let goal = open_goal(&s, "alpha", title, None).await;
        let (_, run) = started(&s, goal, m).await;
        ex! { &s, "UPDATE goals.runs SET line = $2 WHERE run_id = $1", run.run.0, line };
        ended(&s, &run, result, check).await;
        // The core writes its reason for a rejected run on the goal, where the agent can write over it.
        let core: String = q1! { &s, "SELECT line FROM goals.goals WHERE goal_id = $1", goal.0 };
        ok! { sh! { &s, |tx| goals::line_set(tx, goal.0, "Sorting the tools").await } };
        stop(&s, goal, "").await;
        let expected = match result {
            BLOCKED => "The shed is locked.",
            _ => &core,
        };
        let shown = failure(&board(&s).await, goal)["line"].clone();
        if shown != expected || expected.is_empty() {
            wrong.push(format!("{title}: {shown}, not {expected:?}"));
        }
    }
    ok! { wrong.is_empty(), "{wrong:#?}" };
}

#[tokio::test]
async fn a_run_lost_with_its_node_says_so_over_an_older_line() {
    let db = db_init("board_lost", &["alpha"]);
    let s = store(&db, 2).await;
    let m = node(&s).await;
    for (title, line) in [("Lost", ""), ("Lost at work", "Sorting by size")] {
        let goal = open_goal(&s, "alpha", title, None).await;
        let (task, run) = started(&s, goal, m).await;
        ex! { &s, "UPDATE goals.runs SET line = $2, lease_until = now() - interval '1 hour' WHERE run_id = $1", run.run.0, line };
        ok! { sh! { &s, |tx| goals::run_lost(tx, run.run).await } };
        stop(&s, goal, "").await;
        let why = failure(&board(&s).await, goal);
        ok! { why["line"].as_str().unwrap().contains("node"), "{title}: {why}" };
        eq! { (&why["task"], &why["run"]), (&json!(task.0), &json!(run.run.0)) };
    }
}

#[tokio::test]
async fn a_run_refused_for_its_repository_address_says_so_over_an_older_line() {
    let db = db_init("board_sign_in", &["alpha"]);
    let s = store(&db, 2).await;
    let m = node(&s).await;
    let goal = open_goal(&s, "alpha", "Refused", None).await;
    let (task, run) = started(&s, goal, m).await;
    let refused = goals::contract::repository::SIGN_IN_REFUSED;
    ok! { sh! { &s, |tx| goals::run_unstarted(tx, run.run, run.claim, refused).await } };
    ok! { sh! { &s, |tx| goals::line_set(tx, goal.0, "Sorting the tools").await } };
    stop(&s, goal, "").await;
    let why = failure(&board(&s).await, goal);
    eq! { why["line"], json!("The repository address holds a sign-in. Sign the node in to Git instead.") };
    eq! { (&why["task"], &why["run"]), (&json!(task.0), &json!(run.run.0)) };
}

#[tokio::test]
async fn an_open_goal_waits_on_the_person_while_its_request_is_blocked() {
    let db = db_init("board_blocked", &["alpha"]);
    let (s, o) = (store(&db, 2).await, owner(&db).await);
    let m = node(&s).await;
    let goal = open_goal(&s, "alpha", "Publish the page", None).await;
    sh! { &s, |tx| {
        tx.execute("WITH l AS (INSERT INTO goals.request_ledger (request_key, agent, summary, state, next_action)
                VALUES ('page', 'alpha', 'Publish the page', 'open', 'plan') RETURNING ledger_id)
            INSERT INTO goals.request_ledger_goals (ledger_id, goal_id) SELECT ledger_id, $1 FROM l", &[&goal.0]).await?;
        Ok(())
    } };
    let (_, run) = started(&s, goal, m).await;
    let denied = End {
        cause: "permission denied",
        exit_code: Some(1),
        result: None,
        head: None,
    };
    ok! { sh! { &s, |tx| goals::run_end(tx, run.run, run.claim, denied).await } };
    goals::verify::one_at(&s, &std::env::temp_dir(), run.run, None, SystemTime::now())
        .await
        .unwrap();

    let read = board(&s).await;
    eq! { ids(&read, "needs_me"), [goal.0], "{read}" };
    let why = failure(&read, goal);
    eq! { why["run"], json!(run.run.0) };
    ne! { why["line"], json!("") };
    let todos: i64 = q1! { &s, "SELECT count(*) FROM goals.todos" };
    eq! { todos, 0 };

    // Opening it settles nothing, and a write would cancel a handoff in progress.
    let scope = async || -> Uuid {
        let sql = "SELECT scope FROM goals.transfer_scopes WHERE goal_id = $1";
        o.query_one(sql, &[&goal.0]).await.unwrap().get(0)
    };
    let (before, seq) = (scope().await, s.last_event().await.unwrap());
    seen(&s, goal).await;
    eq! { scope().await, before };
    eq! { events_after(&s, seq).await, [] };
    eq! { ids(&board(&s).await, "needs_me"), [goal.0] };

    stop(&s, goal, "paused").await;
    ok! { sh! { &s, |tx| goals::goal_resume(tx, goal).await } };
    eq! { ids(&board(&s).await, "needs_me"), [] as [Uuid; 0] };
    let before = scope().await;
    seen(&s, goal).await;
    eq! { scope().await, before };
}

#[tokio::test]
async fn an_ended_goal_is_listed_for_seven_days_until_it_is_opened() {
    let db = db_init("board_done", &["alpha"]);
    let s = store(&db, 2).await;
    let done = async |title: &str, days: i64| {
        let goal = open_goal(&s, "alpha", title, None).await;
        ok! { sh! { &s, |tx| goals::goal_done(tx, goal, None, &[], &[]).await } };
        ex! { &s, "UPDATE goals.goals SET state_at = now() - $2::bigint * interval '1 day' WHERE goal_id = $1", goal.0, days };
        goal
    };
    let six = done("Six days ago", 6).await;
    let two = done("Two days ago", 2).await;
    done("Eight days ago", 8).await;
    let persons = open_goal(&s, "alpha", "Ended by the person", None).await;
    eq! { sh! { &s, |tx| goals::goal_done_by_person(tx, persons).await }, goals::Marked::Done };

    eq! { ids(&board(&s).await, "done"), [two.0, six.0] };
    eq! { ids(&board_at(&s, now() + TimeDelta::days(2)).await, "done"), [two.0] };

    let stands = async || -> String {
        q1! { &s, "SELECT changed_at::text || ' ' || wake_tries FROM goals.goals WHERE goal_id = $1", two.0 }
    };
    let (before, seq) = (stands().await, s.last_event().await.unwrap());
    seen(&s, two).await;
    seen(&s, two).await;
    eq! { events_after(&s, seq).await, [("goals".to_owned(), "goal".to_owned(), two.0.to_string())] };
    eq! { stands().await, before };
    eq! { ids(&board(&s).await, "done"), [six.0] };

    // A new end is news again.
    let again = open_goal(&s, "alpha", "Stops twice", None).await;
    stop_at_limit(&s, again).await;
    eq! { ids(&board(&s).await, "needs_me"), [again.0] };
    seen(&s, again).await;
    let read = board(&s).await;
    eq! { (ids(&read, "needs_me"), ids(&read, "done")), (vec![], vec![six.0]) };
    ok! { sh! { &s, |tx| goals::goal_resume(tx, again).await } };
    stop_at_limit(&s, again).await;
    eq! { ids(&board(&s).await, "needs_me"), [again.0] };
}

#[tokio::test]
async fn a_goal_under_way_has_one_row_with_its_running_run() {
    let db = db_init("board_working", &["alpha"]);
    let s = store(&db, 2).await;
    let m = node(&s).await;
    let goal = open_goal(&s, "alpha", "Tidy the shed", None).await;
    let (task, run) = started(&s, goal, m).await;
    let next = plan(&s, goal, &[new_task("sweep", &[])]).await[0];
    queue(&s, next, None).await.unwrap();
    ex! { &s, "UPDATE goals.runs SET line = 'Sorting by size' WHERE run_id = $1", run.run.0 };

    let read = board(&s).await;
    eq! { ids(&read, "working"), [goal.0] };
    let row = &read["working"][0];
    eq! { (&row["task"], &row["run"]), (&json!(task.0), &json!(run.run.0)) };
    eq! { row["line"], json!("Sorting by size") };
}

#[tokio::test]
async fn an_answer_on_one_device_takes_the_row_off_the_board_of_another() {
    let db = db_init("board_routes", &["alpha"]);
    let s = store(&db, 2).await;
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "board-routes");
    let goal = open_goal(&s, "alpha", "Plan the trip", None).await;
    let day = open_todo(&s, "alpha", asked(Some(goal), "Which day?", None))
        .await
        .unwrap();
    let ended = open_goal(&s, "alpha", "Pack the bags", None).await;
    ok! { sh! { &s, |tx| goals::goal_done(tx, ended, None, &[], &[]).await } };
    let read = async || {
        let (status, read) = api_json(&core, Method::GET, "/goals/board", None, None).await;
        eq! { status, 200 };
        read
    };
    eq! { ids(&read().await, "needs_me"), [day.0] };
    eq! { ids(&read().await, "done"), [ended.0] };

    let mut other = ws(&core, None).await;
    next_json(&mut other).await;
    let path = format!("/goals/items/{}/answer", day.0);
    let answer = json!({"text": "Tuesday"});
    let (status, body) = api_json(
        &core,
        Method::POST,
        &path,
        Some(OWNER_ADDRESS),
        Some(&answer),
    )
    .await;
    eq! { status, 200, "{body}" };
    let news = json!({"source": "goals", "kind": "todo", "id": day.0});
    loop {
        let frame = next_json(&mut other).await;
        let found = |e: &Value| ["source", "kind", "id"].iter().all(|k| e[*k] == news[*k]);
        if frame["events"].as_array().unwrap().iter().any(found) {
            break;
        }
    }
    eq! { ids(&read().await, "needs_me"), [] as [Uuid; 0] };

    // The mark grants nothing, so any device of the app may set it; ending a goal takes the owner's.
    let mark = |id: Uuid| format!("/goals/items/{id}/seen");
    let post =
        async |path: String| api_json(&core, Method::POST, &path, Some(OTHER_ADDRESS), None).await;
    eq! { post(format!("/goals/items/{}/done", goal.0)).await.0, 403 };
    let (status, item) = post(mark(ended.0)).await;
    eq! { (status, &item["id"]), (200, &json!(ended.0)) };
    eq! { ids(&read().await, "done"), [] as [Uuid; 0] };
    let (status, refused) = post(mark(day.0)).await;
    eq! { status, 404, "{refused}" };
    for (method, path, token, want) in [
        (Method::GET, "/goals/board".to_owned(), None, 401),
        (Method::POST, mark(ended.0), None, 401),
        (Method::GET, "/goals/board".to_owned(), Some(TOKEN), 200),
    ] {
        let sent = api_req(method, &core, &path, token, None).send().await;
        eq! { sent.unwrap().status(), want, "{path}" };
    }
}
