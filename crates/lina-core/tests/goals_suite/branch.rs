//! A code task's branch as the person reads it, takes it over and hands it back (lina#600).

use std::time::Duration;

use lina_core::goals::{self, Claimed, End, NewTask, Reading, RunId, TaskId, TaskKind};
use lina_core::nodes::{self, MachineId, Os};
use lina_core::store::{AgentId, Store};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::Magpie;
use crate::server::{Core, OWNER_ADDRESS};
use crate::{api_json, db_init, facts, new_task, open_goal, plan, queue, start_gated, store};

const LEASE: Duration = Duration::from_secs(600);
const REPO: &str = "https://example.com/owner/site.git";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const LATER: &str = "89abcdef0123456789abcdef0123456789abcdef";

fn code(title: &str, repo: &str) -> NewTask {
    NewTask {
        kind: TaskKind::Code {
            repo: repo.into(),
            base: None,
        },
        ..new_task(title, &[])
    }
}

async fn node(s: &Store) -> MachineId {
    let agent = AgentId::new("alpha");
    sh! { s, |tx| {
        let m = nodes::machine_invite(tx, "here", &agent, "here", LEASE).await?.unwrap();
        nodes::machine_seen(tx, m, &["codex".to_owned()], &facts(Os::Linux, vec![], 1, 8, 16_000)).await?;
        Ok(m)
    } }
}

async fn claim(s: &Store, m: MachineId) -> Claimed {
    sh! { s, |tx| goals::run_claim(tx, m, &["codex".to_owned()], &[], LEASE).await }.expect("a queued run")
}

async fn may_push(s: &Store, c: &Claimed, head: Option<&str>) -> bool {
    sh! { s, |tx| goals::run_may_push(tx, c.run, c.claim, head, LEASE).await }
}

async fn pushed(s: &Store, c: &Claimed, head: Option<&str>) -> bool {
    sh! { s, |tx| goals::run_pushed(tx, c.run, c.claim, head).await }
}

async fn holder(s: &Store, task: TaskId) -> Value {
    item(s, task).await["task"]["branch_holder"].clone()
}

async fn item(s: &Store, task: TaskId) -> Value {
    serde_json::to_value(sh! { s, |tx| goals::item(tx, task.0, LEASE).await }).unwrap()
}

async fn post(core: &Core, task: Uuid, what: &str) -> (u16, Value) {
    api_json(core, Method::POST, &format!("/goals/items/{task}/{what}"), Some(OWNER_ADDRESS), None).await
}

async fn started_by(s: &Store, run: RunId) -> String {
    q1! { s, "SELECT started_by FROM goals.runs WHERE run_id = $1", run.0 }
}

#[tokio::test]
async fn a_code_run_shows_its_branch_and_the_command_only_once_pushed_and_never_a_sign_in() {
    let db = db_init("branch_read", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "Ship the site", None).await;
    let signed_in = "https://x-access-token:secret@example.com/owner/site.git";
    let tasks = plan(&s, goal, &[code("Build", REPO), code("Fix", signed_in), new_task("Write", &[])]).await;
    let m = node(&s).await;
    let mut runs = Vec::new();
    for task in &tasks {
        queue(&s, *task, None).await.unwrap();
        runs.push(claim(&s, m).await);
    }
    let name = format!("lina/{}", tasks[0].0);
    eq! { item(&s, tasks[0]).await["task"]["runs"][0]["branch"], json!({"repository": REPO, "name": name, "head": null, "open_command": null}) };

    ok! { may_push(&s, &runs[0], Some(HEAD)).await };
    let built = item(&s, tasks[0]).await;
    let short = &tasks[0].0.simple().to_string()[..8];
    let command = format!("git fetch origin {name} && git worktree add --detach ../lina-{short} {HEAD}");
    eq! { (&built["task"]["branch_holder"], &built["task"]["runs"][0]["branch"]), (&json!("run"), &json!({"repository": REPO, "name": name, "head": HEAD, "open_command": command})) };

    ok! { may_push(&s, &runs[1], Some(HEAD)).await };
    let fixed = item(&s, tasks[1]).await;
    eq! { (&fixed["task"]["runs"][0]["branch"]["repository"], &fixed["task"]["runs"][0]["branch"]["open_command"]), (&Value::Null, &Value::Null) };
    ok! { !fixed.to_string().contains("secret"), "{fixed}" };

    eq! { item(&s, tasks[2]).await["task"]["runs"][0]["branch"], Value::Null };
}

#[tokio::test]
async fn the_person_takes_a_branch_over_and_no_run_works_on_it_until_they_hand_it_back() {
    let db = db_init("branch_hold", &["alpha"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let goal = open_goal(&s, "alpha", "Ship the site", None).await;
    let tasks = plan(&s, goal, &[code("Build", REPO), new_task("Write", &[])]).await;
    let (task, other) = (tasks[0], tasks[1]);
    let m = node(&s).await;
    queue(&s, task, None).await.unwrap();
    let running = claim(&s, m).await;
    ok! { !running.fresh && may_push(&s, &running, Some(HEAD)).await && pushed(&s, &running, Some(HEAD)).await };
    let (core, _) = start_gated(&db, &magpie, "branch-hold");

    let (st, taken) = post(&core, task.0, "take-over").await;
    eq! { (st, &taken["task"]["branch_holder"], &taken["task"]["runs"][0]["state"]), (200, &json!("owner"), &json!("cancelled")), "{taken}" };
    eq! { taken["task"]["runs"][0]["branch"]["head"], json!(HEAD) };
    let end = End { cause: "exit", exit_code: Some(0), result: Some("done"), head: Some(LATER) };
    let late_end = sh! { &s, |tx| goals::run_end(tx, running.run, running.claim, end).await };
    ok! { !may_push(&s, &running, Some(LATER)).await && !late_end };
    eq! { item(&s, task).await["task"]["runs"][0]["branch"]["head"], json!(HEAD) };
    eq! { queue(&s, task, None).await, None };
    let stand = sh! { &s, |tx| goals::stand(tx, goal).await }.unwrap();
    eq! { (stand.reading, stand.detail), (Reading::Waiting, vec!["the person holds the branch: Build".to_owned(), "to start: Write".to_owned()]) };

    for (id, want, code) in [(task.0, 409, "branch_not_held"), (other.0, 409, "branch_not_held"), (Uuid::nil(), 404, "unknown_item")] {
        let (st, body) = post(&core, id, "take-over").await;
        eq! { (st, &body["error"]["code"]), (want, &json!(code)), "{body}" };
    }
    let (st, body) = post(&core, other.0, "hand-back").await;
    eq! { (st, &body["error"]["code"]), (409, &json!("branch_not_held")), "{body}" };

    let (st, back) = post(&core, task.0, "hand-back").await;
    eq! { (st, &back["task"]["branch_holder"], &back["task"]["runs"][1]["state"]), (200, &json!("run"), &json!("queued")), "{back}" };
    let next = claim(&s, m).await;
    eq! { (next.task, next.fresh, started_by(&s, next.run).await.as_str()), (task, true, "person") };
    let (st, body) = post(&core, task.0, "hand-back").await;
    eq! { (st, &body["error"]["code"]), (409, &json!("branch_not_held")), "{body}" };
}

#[tokio::test]
async fn the_person_holds_the_branch_only_once_every_push_the_core_allowed_has_ended() {
    let db = db_init("branch_taking", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "Ship the site", None).await;
    let task = plan(&s, goal, &[code("Build", REPO)]).await[0];
    let m = node(&s).await;
    queue(&s, task, None).await.unwrap();
    let running = claim(&s, m).await;
    ok! { may_push(&s, &running, Some(HEAD)).await };

    let take = async || sh! { &s, |tx| goals::branch_take_over(tx, task).await };
    let hand = async || sh! { &s, |tx| goals::branch_hand_back(tx, task).await };
    eq! { take().await, goals::Moved::Moved };
    eq! { (holder(&s, task).await, hand().await), (json!("taking"), goals::Moved::Refused) };
    ok! { !may_push(&s, &running, Some(HEAD)).await };
    ok! { pushed(&s, &running, Some(LATER)).await };
    let held = item(&s, task).await;
    eq! { (&held["task"]["branch_holder"], &held["task"]["runs"][0]["branch"]["head"]), (&json!("owner"), &json!(LATER)) };

    // A node that stopped mid-push or lost the core never reports: the window runs out instead.
    eq! { hand().await, goals::Moved::Moved };
    let next = claim(&s, m).await;
    ok! { may_push(&s, &next, None).await };
    eq! { take().await, goals::Moved::Moved };
    eq! { holder(&s, task).await, json!("taking") };
    ex! { &s, "UPDATE goals.runs SET push_until = now() - interval '1 second' WHERE run_id = $1", next.run.0 };
    eq! { (holder(&s, task).await, hand().await), (json!("owner"), goals::Moved::Moved) };
}
