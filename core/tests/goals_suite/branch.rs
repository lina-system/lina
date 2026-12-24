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
use crate::{
    api_json, db_init, facts, new_task, open_goal, plan, queue, queue_with_brief, start_gated,
    store,
};

const LEASE: Duration = Duration::from_secs(600);
const REPO: &str = "https://example.com/owner/site.git";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const LATER: &str = "89abcdef0123456789abcdef0123456789abcdef";
const MINE: &str = "fedcba9876543210fedcba9876543210fedcba98";
const OTHER: &str = "76543210fedcba9876543210fedcba9876543210";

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
    sh! { s, |tx| goals::run_claim(tx, m, &["codex".to_owned()], &[], LEASE).await }
        .expect("a queued run")
}

async fn may_push(s: &Store, c: &Claimed, head: Option<&str>, pushing: Option<&str>) -> bool {
    sh! { s, |tx| goals::run_may_push(tx, c.run, c.claim, head, pushing).await }
}

async fn take(s: &Store, task: TaskId) -> goals::Moved {
    sh! { s, |tx| goals::branch_take_over(tx, task).await }
}

async fn hand(s: &Store, task: TaskId, head: &str) -> goals::Moved {
    sh! { s, |tx| goals::branch_hand_back(tx, task, head).await }
}

async fn item(s: &Store, task: TaskId) -> Value {
    serde_json::to_value(sh! { s, |tx| goals::item(tx, task.0, LEASE).await }).unwrap()
}

async fn post(core: &Core, task: Uuid, what: &str, head: Option<&str>) -> (u16, Value) {
    let body = head.map(|head| json!({"head": head}));
    api_json(
        core,
        Method::POST,
        &format!("/goals/items/{task}/{what}"),
        Some(OWNER_ADDRESS),
        body.as_ref(),
    )
    .await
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
    let tasks = plan(
        &s,
        goal,
        &[
            code("Build", REPO),
            code("Fix", signed_in),
            new_task("Write", &[]),
        ],
    )
    .await;
    let m = node(&s).await;
    let mut runs = Vec::new();
    for task in &tasks {
        queue(&s, *task, None).await.unwrap();
        runs.push(claim(&s, m).await);
    }
    let name = format!("lina/{}", tasks[0].0);
    eq! { item(&s, tasks[0]).await["task"]["runs"][0]["branch"], json!({"repository": REPO, "name": name, "head": null, "open_command": null}) };

    ok! { may_push(&s, &runs[0], Some(HEAD), None).await };
    let built = item(&s, tasks[0]).await;
    let short = &tasks[0].0.simple().to_string()[..8];
    let command =
        format!("git fetch origin {name} && git worktree add --detach ../lina-{short} {HEAD}");
    eq! { (&built["task"]["branch_holder"], &built["task"]["runs"][0]["branch"]), (&json!("run"), &json!({"repository": REPO, "name": name, "head": HEAD, "open_command": command})) };

    ok! { may_push(&s, &runs[1], Some(HEAD), None).await };
    let fixed = item(&s, tasks[1]).await;
    eq! { (&fixed["task"]["runs"][0]["branch"]["repository"], &fixed["task"]["runs"][0]["branch"]["open_command"]), (&Value::Null, &Value::Null) };
    ok! { !fixed.to_string().contains("secret"), "{fixed}" };

    eq! { item(&s, tasks[2]).await["task"]["runs"][0]["branch"], Value::Null };
}

#[tokio::test]
async fn the_person_takes_a_branch_over_and_has_it_back_only_once_a_run_found_their_commit() {
    let db = db_init("branch_hold", &["alpha"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let goal = open_goal(&s, "alpha", "Ship the site", None).await;
    let tasks = plan(&s, goal, &[code("Build", REPO), new_task("Write", &[])]).await;
    let (task, other) = (tasks[0], tasks[1]);
    let m = node(&s).await;
    queue(&s, task, None).await.unwrap();
    let running = claim(&s, m).await;
    ok! { !running.branch_pushed && may_push(&s, &running, Some(HEAD), None).await };
    let (core, _) = start_gated(&db, &magpie, "branch-hold");

    let (st, taken) = post(&core, task.0, "take-over", None).await;
    eq! { (st, &taken["task"]["branch_holder"], &taken["task"]["runs"][0]["state"]), (200, &json!("owner"), &json!("cancelled")), "{taken}" };
    eq! { taken["task"]["runs"][0]["branch"]["head"], json!(HEAD) };
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some("done"),
        head: Some(LATER),
    };
    let late_end = sh! { &s, |tx| goals::run_end(tx, running.run, running.claim, end).await };
    ok! { !may_push(&s, &running, Some(LATER), None).await && !late_end };
    eq! { item(&s, task).await["task"]["runs"][0]["branch"]["head"], json!(HEAD) };
    eq! { queue(&s, task, None).await, None };
    let stand = sh! { &s, |tx| goals::stand(tx, goal).await }.unwrap();
    eq! { (stand.reading, stand.detail), (Reading::Waiting, vec!["the person holds the branch: Build".to_owned(), "to start: Write".to_owned()]) };

    for (id, want, code) in [
        (task.0, 409, "branch_not_held"),
        (other.0, 409, "branch_not_held"),
        (Uuid::nil(), 404, "unknown_item"),
    ] {
        let (st, body) = post(&core, id, "take-over", None).await;
        eq! { (st, &body["error"]["code"]), (want, &json!(code)), "{body}" };
    }
    let (st, body) = post(&core, other.0, "hand-back", Some(MINE)).await;
    eq! { (st, &body["error"]["code"]), (409, &json!("branch_not_held")), "{body}" };
    let upper = MINE.to_uppercase();
    for bad in [None, Some("main"), Some(&MINE[..39]), Some(upper.as_str())] {
        let (st, body) = post(&core, task.0, "hand-back", bad).await;
        eq! { (st, &body["error"]["code"]), (400, &json!("invalid_head")), "{bad:?} {body}" };
    }

    // The branch stays the person's while the run of the hand-back looks for their commit on origin.
    let (st, back) = post(&core, task.0, "hand-back", Some(MINE)).await;
    eq! { (st, &back["task"]["branch_holder"], &back["task"]["runs"][1]["state"]), (200, &json!("owner"), &json!("queued")), "{back}" };
    let next = claim(&s, m).await;
    let mine = format!("lina/{}-2", task.0);
    eq! { (next.task, next.branch.as_deref(), next.branch_pushed, next.branch_at.as_deref()), (task, Some(mine.as_str()), true, Some(MINE)) };
    eq! { started_by(&s, next.run).await, "person" };
    let (st, body) = post(&core, task.0, "hand-back", Some(MINE)).await;
    eq! { (st, &body["error"]["code"]), (409, &json!("branch_not_held")), "{body}" };
    // A branch of that name at another commit, one theirs descends from too, gives nothing back and lets nothing push.
    ok! { !may_push(&s, &next, Some(OTHER), Some(LATER)).await && !may_push(&s, &next, None, Some(LATER)).await };
    eq! { item(&s, task).await["task"]["branch_holder"], json!("owner") };
    ok! { may_push(&s, &next, Some(MINE), None).await };
    let had = item(&s, task).await;
    eq! { (&had["task"]["branch_holder"], &had["task"]["owner_branch"], &had["task"]["runs"][1]["branch"]["head"]), (&json!("run"), &Value::Null, &json!(MINE)) };
}

#[tokio::test]
async fn a_hand_back_whose_commit_was_not_on_origin_leaves_the_branch_with_the_person() {
    let db = db_init("branch_not_handed", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "Ship the site", None).await;
    let task = plan(&s, goal, &[code("Build", REPO)]).await[0];
    let m = node(&s).await;
    queue(&s, task, None).await.unwrap();
    let first = claim(&s, m).await;
    ok! { may_push(&s, &first, Some(HEAD), None).await };
    eq! { take(&s, task).await, goals::Moved::Moved };
    eq! { hand(&s, task, MINE).await, goals::Moved::Moved };
    let next = claim(&s, m).await;
    ok! { sh! { &s, |tx| goals::run_not_handed(tx, next.run, next.claim).await } };
    let kept = item(&s, task).await;
    eq! { (&kept["task"]["branch_holder"], &kept["task"]["runs"][1]["state"], &kept["task"]["owner_branch"]["start"]), (&json!("owner"), &json!("cancelled"), &json!(HEAD)) };
    eq! { queue(&s, task, None).await, None };
    eq! { hand(&s, task, OTHER).await, goals::Moved::Moved };
    eq! { claim(&s, m).await.branch_at.as_deref(), Some(OTHER) };
}

#[tokio::test]
async fn a_push_let_through_but_never_reported_is_where_the_person_may_start() {
    let db = db_init("branch_unconfirmed", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "Ship the site", None).await;
    let tasks = plan(&s, goal, &[code("Build", REPO), code("Fix", REPO)]).await;
    let m = node(&s).await;
    let mut runs = Vec::new();
    for task in &tasks {
        queue(&s, *task, None).await.unwrap();
        runs.push(claim(&s, m).await);
        ok! { may_push(&s, runs.last().unwrap(), Some(HEAD), Some(LATER)).await };
    }
    // The second run reported the push before the take-over; the first did not.
    ok! { may_push(&s, &runs[1], Some(LATER), None).await };
    for task in &tasks {
        eq! { take(&s, *task).await, goals::Moved::Moved };
    }
    let unreported = item(&s, tasks[0]).await["task"]["owner_branch"].clone();
    eq! { (&unreported["start"], &unreported["unconfirmed"]), (&json!(HEAD), &json!(LATER)) };
    ok! { unreported["start_command"].as_str().is_some_and(|c| c.contains(&format!("--is-ancestor {LATER} FETCH_HEAD")) && !c.contains("push")), "{unreported}" };
    let reported = item(&s, tasks[1]).await["task"]["owner_branch"].clone();
    eq! { (&reported["start"], &reported["unconfirmed"]), (&json!(LATER), &Value::Null) };
    // A run the person took the branch from is let through no more, and what it asks changes nothing.
    ok! { !may_push(&s, &runs[0], Some(LATER), Some(MINE)).await };
    eq! { item(&s, tasks[0]).await["task"]["owner_branch"], unreported };
}

#[tokio::test]
async fn each_take_over_gives_the_person_a_new_branch_that_no_earlier_run_can_reach() {
    let db = db_init("branch_generations", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "Ship the site", None).await;
    let task = plan(&s, goal, &[code("Build", REPO)]).await[0];
    let m = node(&s).await;
    let name = |n: i32| {
        if n == 1 {
            format!("lina/{}", task.0)
        } else {
            format!("lina/{}-{n}", task.0)
        }
    };

    // A run being checked when the person takes the branch: its verdict never lands, and its commit is where they start.
    queue(&s, task, None).await.unwrap();
    let first = claim(&s, m).await;
    ok! { may_push(&s, &first, Some(HEAD), None).await };
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some("done"),
        head: Some(HEAD),
    };
    ok! { sh! { &s, |tx| goals::run_end(tx, first.run, first.claim, end).await } };
    eq! { take(&s, task).await, goals::Moved::Moved };
    let proven = sh! { &s, |tx| goals::run_check(tx, first.run, goals::Check::Proven).await };
    let held = item(&s, task).await;
    eq! { (proven, &held["state"], &held["task"]["runs"][0]["state"]), (false, &json!("waiting"), &json!("cancelled")) };
    eq! { (&held["task"]["owner_branch"]["name"], &held["task"]["owner_branch"]["start"], &held["task"]["runs"][0]["branch"]["name"]), (&json!(name(2)), &json!(HEAD), &json!(name(1))) };

    // Handed back, found, and taken again before its run pushed: the person starts where they handed the branch back.
    eq! { hand(&s, task, MINE).await, goals::Moved::Moved };
    let second = claim(&s, m).await;
    eq! { second.branch, Some(name(2)) };
    ok! { may_push(&s, &second, Some(MINE), None).await };
    eq! { take(&s, task).await, goals::Moved::Moved };
    ok! { !may_push(&s, &second, Some(LATER), None).await };
    let again = item(&s, task).await;
    eq! { (&again["task"]["owner_branch"]["name"], &again["task"]["owner_branch"]["start"]), (&json!(name(3)), &json!(MINE)) };

    // A run of the third branch that pushes sets where the fourth starts; earlier runs keep their own names.
    eq! { hand(&s, task, OTHER).await, goals::Moved::Moved };
    let third = claim(&s, m).await;
    ok! { may_push(&s, &third, Some(OTHER), Some(LATER)).await && may_push(&s, &third, Some(LATER), None).await };
    eq! { take(&s, task).await, goals::Moved::Moved };
    let last = item(&s, task).await;
    let names: Vec<&Value> = last["task"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["branch"]["name"])
        .collect();
    eq! { names, vec![&json!(name(1)), &json!(name(2)), &json!(name(3))] };
    eq! { (&last["task"]["owner_branch"]["name"], &last["task"]["owner_branch"]["start"], &last["task"]["owner_branch"]["unconfirmed"]), (&json!(name(4)), &json!(LATER), &Value::Null) };
    ok! { last["task"]["owner_branch"]["start_command"].as_str().is_some_and(|c| !c.contains("push")), "{last}" };
}

#[tokio::test]
async fn a_branch_taken_before_any_push_offers_no_start() {
    let db = db_init("branch_no_head", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "Ship the site", None).await;
    let task = plan(&s, goal, &[code("Build", REPO)]).await[0];
    let m = node(&s).await;
    queue(&s, task, None).await.unwrap();
    claim(&s, m).await;
    eq! { take(&s, task).await, goals::Moved::Moved };
    eq! { item(&s, task).await["task"]["owner_branch"], json!({"name": format!("lina/{}-2", task.0), "start": null, "unconfirmed": null, "start_command": null}) };
}

#[tokio::test]
async fn the_run_of_a_hand_back_gets_no_verdict_until_the_core_recorded_its_find_and_a_find_asked_again_changes_nothing()
 {
    let db = db_init("branch_find", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "Ship the site", None).await;
    let task = plan(&s, goal, &[code("Build", REPO)]).await[0];
    let m = node(&s).await;
    queue(&s, task, None).await.unwrap();
    let first = claim(&s, m).await;
    ok! { may_push(&s, &first, Some(HEAD), None).await };
    eq! { take(&s, task).await, goals::Moved::Moved };
    let done = || End {
        cause: "exit",
        exit_code: Some(0),
        result: Some("done"),
        head: None,
    };

    // Ended before the core recorded the find, with no push: cancelled, never checked, and the branch stays the person's.
    eq! { hand(&s, task, MINE).await, goals::Moved::Moved };
    let quiet = claim(&s, m).await;
    ok! { sh! { &s, |tx| goals::run_end(tx, quiet.run, quiet.claim, done()).await } };
    let kept = item(&s, task).await;
    eq! { (&kept["state"], &kept["task"]["branch_holder"], &kept["task"]["runs"][1]["state"]), (&json!("waiting"), &json!("owner"), &json!("cancelled")) };
    ok! { !sh! { &s, |tx| goals::run_check(tx, quiet.run, goals::Check::Proven).await } };
    // A find that comes after it ended, as from a late retry, takes nothing back.
    ok! { !may_push(&s, &quiet, Some(MINE), None).await };
    eq! { item(&s, task).await["task"]["branch_holder"], json!("owner") };
    // A run that ends unstarted before the find waits for no verdict either.
    eq! { hand(&s, task, MINE).await, goals::Moved::Moved };
    let unstarted = claim(&s, m).await;
    ok! { sh! { &s, |tx| goals::run_unstarted(tx, unstarted.run, unstarted.claim, "secrets: the value of \"api\" was in a.txt").await } };
    let still = item(&s, task).await;
    eq! { (&still["task"]["branch_holder"], &still["task"]["runs"][2]["state"]), (&json!("owner"), &json!("cancelled")) };

    // Recorded, its answer lost and asked again: the same run and branch, recorded once.
    eq! { hand(&s, task, MINE).await, goals::Moved::Moved };
    let found = claim(&s, m).await;
    ok! { may_push(&s, &found, Some(MINE), None).await };
    let cursor = s.last_event().await.unwrap();
    ok! { may_push(&s, &found, Some(MINE), None).await };
    eq! { s.events_after(cursor).await.unwrap().len(), 0 };
    let had = item(&s, task).await;
    eq! { (&had["task"]["branch_holder"], had["task"]["runs"].as_array().unwrap().len()), (&json!("run"), 4) };
    // Ended with no push after the find: checked like any run, with the branch the runs'.
    ok! { sh! { &s, |tx| goals::run_end(tx, found.run, found.claim, done()).await } };
    let ended = item(&s, task).await;
    eq! { (&ended["task"]["branch_holder"], &ended["task"]["runs"][3]["state"]), (&json!("run"), &json!("checking")) };
}

#[tokio::test]
async fn a_hand_back_run_refused_while_queued_or_lost_while_running_gets_no_verdict_and_the_person_hands_it_back_again()
 {
    let db = db_init("branch_unjoined", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "Ship the site", None).await;
    let task = plan(&s, goal, &[code("Build", REPO)]).await[0];
    let m = node(&s).await;
    queue(&s, task, None).await.unwrap();
    let first = claim(&s, m).await;
    ok! { may_push(&s, &first, Some(HEAD), None).await };
    eq! { take(&s, task).await, goals::Moved::Moved };
    let not_handed = "the core did not record the person's branch on origin at the commit they handed it back at";
    let alpha = AgentId::new("alpha");
    let run_of = |item: &Value, i: usize| {
        RunId(Uuid::parse_str(item["task"]["runs"][i]["run"].as_str().unwrap()).unwrap())
    };
    let cause = async |run: RunId| -> String {
        q1! { &s, "SELECT cause FROM goals.runs WHERE run_id = $1", run.0 }
    };

    // Refused by its skills before a node took it: cancelled, never waiting for a verdict.
    eq! { hand(&s, task, MINE).await, goals::Moved::Moved };
    let queued = run_of(&item(&s, task).await, 1);
    ok! { sh! { &s, |tx| goals::run_unjoined(tx, queued, "skills: the skill is gone").await } };
    let held = item(&s, task).await;
    eq! { (&held["task"]["branch_holder"], &held["task"]["runs"][1]["state"], cause(queued).await.as_str()), (&json!("owner"), &json!("cancelled"), not_handed) };
    ok! { !sh! { &s, |tx| goals::run_verdict(tx, queued, &alpha, goals::Verdict::Accepted, "looks done").await } };
    eq! { item(&s, task).await["state"], held["state"] };

    // Taken from a node that went silent before its find: cancelled, not rejected.
    eq! { hand(&s, task, MINE).await, goals::Moved::Moved };
    let silent =
        sh! { &s, |tx| goals::run_claim(tx, m, &["codex".to_owned()], &[], Duration::ZERO).await }
            .expect("the hand-back's run");
    ok! { sh! { &s, |tx| goals::run_lost(tx, silent.run).await } };
    let lost = item(&s, task).await;
    eq! { (&lost["task"]["branch_holder"], &lost["task"]["runs"][2]["state"], cause(silent.run).await.as_str()), (&json!("owner"), &json!("cancelled"), not_handed) };
    eq! { hand(&s, task, MINE).await, goals::Moved::Moved };
}

/// Another hand-back would end the same way, so the person reads what to do instead (lina#2733).
#[tokio::test]
async fn a_hand_back_whose_address_is_refused_tells_the_person_why_and_leaves_them_the_branch() {
    use lina_core::goals::contract::repository::SIGN_IN_REFUSED;
    let db = db_init("branch_signed_in", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "Ship the site", None).await;
    let task = plan(&s, goal, &[code("Build", REPO)]).await[0];
    let m = node(&s).await;
    eq! { take(&s, task).await, goals::Moved::Moved };
    eq! { hand(&s, task, MINE).await, goals::Moved::Moved };
    let back = claim(&s, m).await;
    ok! { sh! { &s, |tx| goals::run_unstarted(tx, back.run, back.claim, SIGN_IN_REFUSED).await } };
    let kept = item(&s, task).await;
    eq! { (&kept["task"]["branch_holder"], &kept["task"]["runs"][0]["state"]), (&json!("owner"), &json!("cancelled")) };
    let cause: String = q1! { &s, "SELECT cause FROM goals.runs WHERE run_id = $1", back.run.0 };
    eq! { cause, SIGN_IN_REFUSED, "the run ended with another reason" };
    eq! { kept["task"]["runs"][0]["line"], json!("The repository address holds a sign-in. Sign the node in to Git instead."), "the person reads no reason" };
}

#[tokio::test]
async fn while_the_person_holds_the_branch_no_attempt_asks_what_changed_and_each_hand_back_starts_on_its_own_branch()
 {
    let db = db_init("branch_retry_conditions", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "Ship the site", None).await;
    let task = plan(&s, goal, &[code("Build", REPO)]).await[0];
    let m = node(&s).await;
    let retry = format!("retry:{}", task.0);

    // Handed back, found on origin, and rejected; then the person takes the branch over again.
    eq! { take(&s, task).await, goals::Moved::Moved };
    eq! { hand(&s, task, MINE).await, goals::Moved::Moved };
    let first = claim(&s, m).await;
    ok! { may_push(&s, &first, Some(MINE), None).await };
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some("done"),
        head: Some(MINE),
    };
    ok! { sh! { &s, |tx| goals::run_end(tx, first.run, first.claim, end).await } };
    ok! { sh! { &s, |tx| goals::run_check(tx, first.run, goals::Check::Rejected("tests fail")).await } };
    eq! { take(&s, task).await, goals::Moved::Moved };

    // An attempt on the very conditions that were rejected is refused while the person holds the branch, and asks
    // nobody what should change: nothing can run until they hand it back.
    let brief: String = q1! { &s, "SELECT brief FROM goals.runs WHERE run_id = $1", first.run.0 };
    ok! { queue_with_brief(&s, task, None, &brief).await.is_none() };
    let asked: i64 = q1! { &s, "SELECT count(*) FROM goals.todos WHERE once_key = $1", retry };
    eq! { (asked, &item(&s, task).await["task"]["branch_holder"]), (0, &json!("owner")) };

    // Their next hand-back has the same brief, yet runs on their new branch: it is not the attempt that was rejected.
    eq! { hand(&s, task, OTHER).await, goals::Moved::Moved };
    let second = claim(&s, m).await;
    // Found on origin, the branch is the runs' again, so the person can take it over once more.
    ok! { may_push(&s, &second, Some(OTHER), None).await };
    eq! { (second.branch, started_by(&s, second.run).await), (Some(format!("lina/{}-3", task.0)), "person".to_owned()) };

    // With no model for the goal's agent the queue takes nothing, so a hand-back is refused and the branch stays theirs.
    eq! { take(&s, task).await, goals::Moved::Moved };
    db.sh("psql --dbname branch_retry_conditions --command \"UPDATE world.agents SET model = NULL WHERE agent_id = 'alpha'\"");
    eq! { hand(&s, task, LATER).await, goals::Moved::Refused };
    let held = item(&s, task).await;
    eq! { (&held["task"]["branch_holder"], held["task"]["runs"].as_array().map(Vec::len)), (&json!("owner"), Some(2)) };
}
