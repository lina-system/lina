//! A done goal's item carries its finish as data (lina#109): what the core proved apart from what the goal's agent
//! accepted, the expected line beside the result, and the decisions the agent made rather than the person. A task a
//! linked goal finished is listed apart, and a run's pull request is the one it submitted (lina#55).

use std::time::Duration;

use lina_core::goals::{
    self, Check, Content, Decision, End, GoalId, NewTask, Origin, RunId, TaskId, TaskKind, Verdict,
};
use lina_core::nodes::{self, MachineId};
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};

use crate::{db_init, new_task, open_goal, plan, queue, queue_with_brief, store};

const LEASE: Duration = Duration::from_secs(600);
const END: End<'static> = End {
    cause: "exit",
    exit_code: Some(0),
    result: Some("done"),
    head: None,
};
const EXPECTED: &str = "A table of three quotes for 200 chairs, the cheapest under 9,000 dollars";
const RESULT: &str = "Supplier B is cheapest at 8,400 dollars for 200 chairs";

async fn machine(s: &Store) -> MachineId {
    let agent = AgentId::new("alpha");
    sh! { s, |tx| Ok(nodes::machine_invite(tx, "box", &agent, "box", LEASE).await?.unwrap()) }
}

/// Runs the task's next attempt to its end on `m`; the run then waits in `checking`. A retry after a rejected
/// run is queued only on changed conditions, so each attempt carries its own brief.
async fn ended(s: &Store, m: MachineId, task: TaskId, brief: &str) -> RunId {
    let run = queue_with_brief(s, task, None, brief)
        .await
        .expect("a planned task takes a run");
    let claimed = sh! { s, |tx| goals::run_claim(tx, m, &["codex".to_owned()], &[], LEASE).await }
        .expect("a queued run");
    eq! { claimed.run, run };
    ok! { sh! { s, |tx| goals::run_end(tx, run, claimed.claim, END).await } };
    run
}

async fn check(s: &Store, run: RunId, c: Check<'_>) {
    ok! { sh! { s, |tx| goals::run_check(tx, run, c).await } };
}

async fn accept(s: &Store, run: RunId) {
    check(s, run, Check::Unverified("no machine check")).await;
    ok! { sh! { s, |tx| goals::run_verdict(tx, run, &AgentId::new("alpha"), Verdict::Accepted, "read it").await } };
}

async fn decide(s: &Store, goal: GoalId, content: Content<'_>, origin: Origin) -> i64 {
    let d = Decision {
        content,
        origin,
        tier: Some(3),
        todo: None,
        message: None,
        why: Some("what the agent weighed, for its own session"),
        turn: None,
    };
    sh! { s, |tx| goals::decision_add(tx, goal, d).await };
    sh! { s, |tx| Ok(tx.query_one("SELECT max(decision_id) FROM goals.decisions WHERE goal_id = $1", &[&goal.0]).await?.get(0)) }
}

async fn finish(s: &Store, goal: GoalId) -> Value {
    let item =
        sh! { s, |tx| goals::item(tx, goal.0, Duration::ZERO).await }.expect("the goal's item");
    let item = serde_json::to_value(item).unwrap();
    item.pointer("/goal")
        .and_then(Value::as_object)
        .and_then(|g| g.get("finish"))
        .cloned()
        .expect("the goal part always carries finish")
}

fn task(id: TaskId, n: i32, title: &str) -> Value {
    json!({"task": id.0, "n": n, "title": title, "done_when": format!("{title} is done"), "pull_request": null})
}

/// The goal `agent` opens for `parent`, linked as the plan tool links a handed task, and ended done.
async fn done_by_linked_goal(s: &Store, agent: &str, parent: TaskId) -> GoalId {
    let sub = open_goal(s, agent, "Book the van", None).await;
    sh! { s, |tx| { tx.execute("UPDATE goals.goals SET task_id = $2 WHERE goal_id = $1", &[&sub.0, &parent.0]).await?; Ok(()) } };
    ok! { sh! { s, |tx| goals::goal_done(tx, sub, Some("The van is booked"), &[], &[]).await } };
    sub
}

#[tokio::test]
async fn a_done_goal_s_finish_separates_what_the_core_proved_from_what_its_agent_accepted() {
    let db = db_init("goal_finish", &["alpha"]);
    let s = store(&db, 2).await;
    let m = machine(&s).await;
    let goal = open_goal(&s, "alpha", "Chairs for the hall", None).await;
    ok! { sh! { &s, |tx| goals::goal_expect(tx, goal, EXPECTED).await } };
    let ts = plan(
        &s,
        goal,
        &[
            new_task("collect quotes", &[]),
            new_task("draft the note", &[]),
            new_task("call suppliers", &[]),
        ],
    )
    .await;
    let (quotes, note, call) = (ts[0], ts[1], ts[2]);

    // Each task has a rejected attempt first: the run that finished the task decides its list, once.
    let first = ended(&s, m, quotes, "collect three quotes").await;
    check(&s, first, Check::Rejected("no csv")).await;
    let second = ended(&s, m, quotes, "collect three quotes as a csv").await;
    check(&s, second, Check::Proven).await;
    let first = ended(&s, m, note, "draft the note").await;
    check(&s, first, Check::Rejected("empty note")).await;
    let second = ended(&s, m, note, "draft the note with the three prices").await;
    accept(&s, second).await;
    eq! { queue(&s, note, None).await, None, "a done task takes no further attempt" };

    ok! { sh! { &s, |tx| goals::plan_change(tx, goal, &[], &[(call, "quotes came by mail")]).await }.is_empty() };

    let must = decide(
        &s,
        goal,
        Content::Sentence("Delivery within two weeks is a must"),
        Origin::Agent,
    )
    .await;
    decide(
        &s,
        goal,
        Content::Sentence("Chairs must stack"),
        Origin::Person,
    )
    .await;
    let went = decide(
        &s,
        goal,
        Content::Sentence("Use the quotes as sent"),
        Origin::Default,
    )
    .await;
    // A core write's data carries more than the item's shape; only that shape is read back, and no decision's
    // reasoning, tier or source message is.
    let data = json!({"action": "add", "title": "Supplier B portal", "vault": "Work", "fields": ["username"], "item": "internal-id"});
    let kept = decide(&s, goal, Content::Data(&data), Origin::Agent).await;
    // The rows the core writes itself, in the shapes goals/grounds.rs and goals/run.rs give them.
    let grounds = json!({"secret_grounds": {"task": 1, "item": "portal", "verdict": "allowed", "why": "named", "words": [7]}});
    let grounded = decide(&s, goal, Content::Data(&grounds), Origin::Agent).await;
    let lost = json!({"choice": "requeue", "kind": "node_quiet", "quiet_seconds": 90, "node_id": "n", "task_id": quotes.0, "run_id": "r", "next_run_id": "r2"});
    let requeued = decide(&s, goal, Content::Data(&lost), Origin::Default).await;

    eq! { finish(&s, goal).await, Value::Null, "an open goal has no finish" };

    ok! { sh! { &s, |tx| goals::goal_done(tx, goal, Some(RESULT), &[], &[]).await } };

    eq! {
        finish(&s, goal).await,
        json!({
            "proven": [task(quotes, 1, "collect quotes")],
            "not_proven": [task(note, 2, "draft the note")],
            "delegated": [],
            "expected": EXPECTED,
            "result": RESULT,
            "decisions": [
                {"decision": must, "sentence": "Delivery within two weeks is a must", "data": null, "origin": "agent"},
                {"decision": went, "sentence": "Use the quotes as sent", "data": null, "origin": "default"},
                {"decision": kept, "sentence": null, "data": {"kind": "vault_write", "action": "add", "title": "Supplier B portal", "vault": "Work", "fields": ["username"]}, "origin": "agent"},
                {"decision": grounded, "sentence": null, "data": {"kind": "secret_grounds", "n": 1, "item": "portal", "verdict": "allowed"}, "origin": "agent"},
                {"decision": requeued, "sentence": null, "data": {"kind": "node_quiet", "task": quotes.0, "quiet_seconds": 90}, "origin": "default"},
            ],
        })
    };
}

#[tokio::test]
async fn a_goal_the_person_ends_has_no_result_and_a_goal_with_no_expected_line_shows_none() {
    let db = db_init("goal_finish_person", &["alpha"]);
    let s = store(&db, 2).await;
    let goal = open_goal(&s, "alpha", "Chairs for the hall", None).await;
    ok! { sh! { &s, |tx| goals::line_set(tx, goal.0, "comparing the quotes").await } };

    eq! { sh! { &s, |tx| goals::goal_done_by_person(tx, goal).await }, goals::Marked::Done };

    eq! {
        finish(&s, goal).await,
        json!({"proven": [], "not_proven": [], "delegated": [], "expected": null, "result": null, "decisions": []}),
        "the line the agent kept while working is not a finish line"
    };
}

#[tokio::test]
async fn a_proven_an_accepted_and_a_delegated_task_each_appear_once() {
    let db = db_init("goal_finish_handed", &["alpha", "beta"]);
    let s = store(&db, 2).await;
    let m = machine(&s).await;
    let goal = open_goal(&s, "alpha", "Chairs for the hall", None).await;
    let handed = NewTask {
        kind: TaskKind::Other {
            doer: Some(AgentId::new("beta")),
        },
        ..new_task("book the van", &[])
    };
    let ts = plan(
        &s,
        goal,
        &[
            new_task("collect quotes", &[]),
            new_task("draft the note", &[]),
            handed,
        ],
    )
    .await;
    let (quotes, note, van) = (ts[0], ts[1], ts[2]);
    let run = ended(&s, m, quotes, "collect three quotes").await;
    check(&s, run, Check::Proven).await;
    let run = ended(&s, m, note, "draft the note").await;
    accept(&s, run).await;
    let sub = done_by_linked_goal(&s, "beta", van).await;

    ok! { sh! { &s, |tx| goals::goal_done(tx, goal, Some(RESULT), &[], &[]).await } };

    let f = finish(&s, goal).await;
    eq! { f["proven"], json!([task(quotes, 1, "collect quotes")]) };
    eq! { f["not_proven"], json!([task(note, 2, "draft the note")]), "the linked goal adds nothing here" };
    eq! {
        f["delegated"],
        json!([{"task": van.0, "n": 3, "title": "book the van", "done_when": "book the van is done", "goal": sub.0}])
    };
}

/// Runs `task` to its end on `m`, keeping `bytes` as its file `name` while the run holds its claim, and proves it.
async fn proven_with_file(
    s: &Store,
    m: MachineId,
    task: TaskId,
    name: &str,
    bytes: &[u8],
) -> RunId {
    let run = queue_with_brief(s, task, None, name)
        .await
        .expect("a planned task takes a run");
    let claimed = sh! { s, |tx| goals::run_claim(tx, m, &["codex".to_owned()], &[], LEASE).await }
        .expect("a queued run");
    let sha = lina_core::artifacts::sha256(bytes);
    let size = i64::try_from(bytes.len()).unwrap();
    ok! { sh! { s, |tx| goals::artifact_add(tx, run, Some(claimed.claim), name, &sha, size, false).await } };
    ok! { sh! { s, |tx| goals::run_end(tx, run, claimed.claim, END).await } };
    check(s, run, Check::Proven).await;
    run
}

#[tokio::test]
async fn a_file_replaced_at_the_same_path_leaves_the_checked_bytes_of_the_first_run() {
    let db = db_init("goal_finish_replaced_file", &["alpha"]);
    let s = store(&db, 2).await;
    let m = machine(&s).await;
    let goal = open_goal(&s, "alpha", "Find vendors", None).await;
    let ts = plan(
        &s,
        goal,
        &[
            new_task("list vendors", &[]),
            new_task("list vendors again", &[]),
        ],
    )
    .await;
    let first = proven_with_file(&s, m, ts[0], "vendors.md", b"Five vendors.").await;
    proven_with_file(&s, m, ts[1], "vendors.md", b"Six vendors.").await;

    let kept = sh! { &s, |tx| goals::artifact(tx, first, "vendors.md").await }
        .expect("the first run's file");
    eq! { kept.sha256, lina_core::artifacts::sha256(b"Five vendors.").to_vec() };
    let late = lina_core::artifacts::sha256(b"Seven vendors.");
    ok! { !sh! { &s, |tx| goals::artifact_add(tx, first, None, "vendors.md", &late, 14, false).await }, "a checked run takes no file" };
    let kept = sh! { &s, |tx| goals::artifact(tx, first, "vendors.md").await }
        .expect("the first run's file");
    eq! { kept.sha256, lina_core::artifacts::sha256(b"Five vendors.").to_vec() };
}

#[tokio::test]
async fn the_finish_names_the_submitted_pull_request_and_a_later_merge_leaves_it_as_it_was() {
    let db = db_init("goal_finish_pull_request", &["alpha"]);
    let s = store(&db, 2).await;
    let m = machine(&s).await;
    let goal = open_goal(&s, "alpha", "Fix the login", None).await;
    let fix = plan(&s, goal, &[new_task("fix the login", &[])]).await[0];
    let run = ended(&s, m, fix, "fix the login").await;
    let pr = uuid::Uuid::new_v4();
    let link = format!("/forge/pulls/{pr}");
    // What `goals::pull_request_record` keeps when the run opens its pull request.
    sh! { &s, |tx| {
        tx.execute("INSERT INTO goals.pull_requests (pull_request_id, task_id, repo, branch, base, head) VALUES ($1, $2, 'app', 'fix/login', 'dev', 'a1')", &[&pr, &fix.0]).await?;
        tx.execute("UPDATE goals.runs SET pull_request = $2 WHERE run_id = $1", &[&run.0, &link]).await?;
        Ok(())
    } };
    check(&s, run, Check::Proven).await;
    ok! { sh! { &s, |tx| goals::goal_done(tx, goal, Some("The pull request is open"), &[], &[]).await } };

    let submitted = finish(&s, goal).await;
    let mut listed = task(fix, 1, "fix the login");
    listed["pull_request"] = json!(link);
    eq! { submitted["proven"], json!([listed]) };

    sh! { &s, |tx| {
        tx.execute("INSERT INTO goals.pull_request_merges (pull_request_id, head, run_id, base_tip, merged) VALUES ($1, 'a1', $2, 'b0', 'c2')", &[&pr, &run.0]).await?;
        Ok(())
    } };
    eq! { finish(&s, goal).await, submitted, "a merge after the end does not change what the goal delivered" };
}

#[tokio::test]
async fn a_result_is_stored_masked_and_a_file_whose_name_looks_like_a_key_still_proves_it() {
    let db = db_init("goal_finish_masked_result", &["alpha"]);
    let s = store(&db, 2).await;
    let m = machine(&s).await;
    let goal = open_goal(&s, "alpha", "Compare the libraries", None).await;
    let token = format!("ghp_{}", "a1B2c3".repeat(6));
    // The second name begins like an access token and is an ordinary file name.
    for (title, name, words, whole) in [
        (
            "read plainly",
            "notes.md",
            "Two libraries are compared.".to_owned(),
            true,
        ),
        (
            "read by name",
            "hf_transformers.md",
            format!("The page opened with {token} set."),
            false,
        ),
    ] {
        let spec = NewTask {
            done_when: json!({"nonempty_files": [name]}).to_string(),
            ..new_task(title, &[])
        };
        let task = plan(&s, goal, &[spec]).await[0];
        let run = queue_with_brief(&s, task, None, title)
            .await
            .expect("a run");
        let claimed =
            sh! { &s, |tx| goals::run_claim(tx, m, &["codex".to_owned()], &[], LEASE).await }
                .expect("a queued run");
        let sha = lina_core::artifacts::sha256(b"Compared.");
        ok! { sh! { &s, |tx| goals::artifact_add(tx, run, Some(claimed.claim), name, &sha, 9, false).await } };
        let report = format!(
            "result: done\nstands: {words}\nnext: Read it.\nartifacts: {name}\n\n{words}\n  Kept as written.  \n"
        );
        let end = End {
            result: Some(&report),
            ..END
        };
        ok! { sh! { &s, |tx| goals::run_end(tx, run, claimed.claim, end).await } };
        let stored: String = q1! { &s, "SELECT result FROM goals.runs WHERE run_id = $1", run.0 };
        assert!(!stored.contains("a1B2c3"), "{stored}");
        assert!(
            stored.contains(&format!("\nartifacts: {name}\n")),
            "{stored}"
        );
        eq! { stored == report, whole, "{stored}" };

        ex! { &s, "UPDATE goals.runs SET review_deadline = now() - interval '1 second' WHERE run_id = $1", run.0 };
        goals::verify::one(&s, &std::env::temp_dir(), run, None)
            .await
            .unwrap();
        let state: String =
            q1! { &s, "SELECT concat(state, ' ', cause) FROM goals.runs WHERE run_id = $1", run.0 };
        assert!(state.starts_with("proven"), "{name}: {state}");
    }
}

#[tokio::test]
async fn a_file_name_that_looks_like_a_key_is_masked_in_the_reason_of_a_check() {
    let db = db_init("goal_finish_masked_name", &["alpha"]);
    let s = store(&db, 2).await;
    let m = machine(&s).await;
    let goal = open_goal(&s, "alpha", "Compare the libraries", None).await;
    let secret = format!("ghp_{}.md", "a1B2c3".repeat(6));
    for (title, name) in [("plain", "notes.md"), ("like a key", secret.as_str())] {
        let spec = NewTask {
            done_when: json!({"nonempty_files": [name]}).to_string(),
            ..new_task(title, &[])
        };
        let task = plan(&s, goal, &[spec]).await[0];
        let run = queue_with_brief(&s, task, None, title)
            .await
            .expect("a run");
        let claimed =
            sh! { &s, |tx| goals::run_claim(tx, m, &["codex".to_owned()], &[], LEASE).await }
                .expect("a queued run");
        let sha = lina_core::artifacts::sha256(b"");
        ok! { sh! { &s, |tx| goals::artifact_add(tx, run, Some(claimed.claim), name, &sha, 0, false).await } };
        let report =
            format!("result: done\nstands: Compared.\nnext: Read it.\nartifacts: {name}\n");
        let end = End {
            result: Some(&report),
            ..END
        };
        ok! { sh! { &s, |tx| goals::run_end(tx, run, claimed.claim, end).await } };
        ex! { &s, "UPDATE goals.runs SET review_deadline = now() - interval '1 second' WHERE run_id = $1", run.0 };
        goals::verify::one(&s, &std::env::temp_dir(), run, None)
            .await
            .unwrap();
        let reasons: String = q1! { &s, "SELECT concat_ws(' | ', cause, verification_reason) FROM goals.runs WHERE run_id = $1", run.0 };
        assert!(reasons.contains("is empty"), "{reasons}");
        assert!(!reasons.contains("a1B2c3"), "{reasons}");
        eq! { reasons.contains("exit: notes.md is empty"), name == "notes.md", "{reasons}" };
    }
}
