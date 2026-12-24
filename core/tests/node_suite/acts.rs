//! `lina_act` and the progress file through the node protocol (lina#165): a later run of a task, on a node that has
//! no session of the earlier one, starts from the progress the earlier run sent and the core's record of its acts.

use std::time::{SystemTime, UNIX_EPOCH};

use lina_core::goals::{
    self, AGAIN, Answer, NewRun, RunId, Seen, StartedBy, TaskId, TodoId, WAS_DONE,
};
use lina_core::store::AgentId;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Harness, ScriptedRunner, TaskOpts};

#[path = "checkout.rs"]
mod checkout;

const PROGRESS: &str = "Done: wrote the price summary (step 1).\nDone: asked the vendor for a quote (step 2).\n\
Left: compare the answers.\nNow: waiting for the vendor's answer.";

struct Taken {
    run: RunId,
    claim: String,
    brief: String,
    worker_brief: String,
}

async fn take(node: &ScriptedRunner) -> Taken {
    let taken = node
        .poll_and_start(
            json!({"room":1,"tools":["lina-engine"],"claims":[],"facts":super::facts()}),
        )
        .await;
    let run = &taken["run"];
    Taken {
        run: RunId(run["run"].as_str().unwrap().parse().unwrap()),
        claim: run["claim"].as_str().unwrap().to_owned(),
        brief: run["brief"].as_str().unwrap().to_owned(),
        worker_brief: run["worker"]["brief"].as_str().unwrap().to_owned(),
    }
}

async fn act(node: &ScriptedRunner, run: &Taken, args: Value) -> (StatusCode, Value) {
    let response = node
        .client
        .post(format!("{}/runs/{}/act", node.base, run.run.0))
        .bearer_auth(&node.token)
        .json(&json!({"claim": run.claim, "args": args}))
        .send()
        .await
        .unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

/// What the node sends after a step changed the run's PROGRESS.md.
async fn progress(node: &ScriptedRunner, run: &Taken, text: &str) {
    progress_at(node, run, text, 0).await;
}

/// The same, from a node whose clock reads `ahead` seconds past the core's.
async fn progress_at(node: &ScriptedRunner, run: &Taken, text: &str, ahead: u64) {
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + ahead;
    let line = json!({"seq": 1, "at": at, "kind": "text", "data": {"message": "PROGRESS.md", "text": text}});
    let response = node
        .client
        .post(format!("{}/runs/{}/activity", node.base, run.run.0))
        .bearer_auth(&node.token)
        .json(&json!({"claim": run.claim, "lines": [line]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

/// The node of the run is killed: its lease runs out and the core takes the run back as lost.
async fn killed(h: &Harness, run: RunId) {
    let lapse = "UPDATE goals.runs SET lease_until = now() - interval '2 hours' WHERE run_id = $1";
    h.shared(async |tx| Ok(tx.execute(lapse, &[&run.0]).await?))
        .await;
    assert!(h.shared(async |tx| goals::run_lost(tx, run).await).await);
}

/// The next run of the task, which the driver may have queued already.
async fn later(h: &Harness, task: TaskId) {
    let new = NewRun {
        brief: "ship it",
        started_by: StartedBy::Plan,
        tool: None,
    };
    h.shared(async |tx| goals::run_queue(tx, task, new).await)
        .await;
}

async fn acts(h: &Harness, task: TaskId) -> Vec<(String, Option<String>)> {
    let q = "SELECT state, result FROM goals.acts WHERE task_id = $1 ORDER BY created_at";
    h.shared(async |tx| Ok(tx.query(q, &[&task.0]).await?))
        .await
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

fn message() -> Value {
    json!({"call": "begin", "kind": "message_send", "summary": "Ask the vendor for a quote",
        "content": {"to": "the vendor's sales channel", "text": "What do 12 chairs cost?"}})
}

/// The person approves the act's card, as on the card in the app.
async fn approve(h: &Harness, todo: &Value) {
    let todo = TodoId(todo.as_str().unwrap().parse().unwrap());
    let alpha = AgentId::new("alpha");
    let ended = h
        .store
        .scoped(&alpha, async |tx| {
            goals::todo_answer(tx, todo, Answer::Option("approve")).await
        })
        .await
        .unwrap();
    assert!(matches!(ended, goals::Answered::Ended(_)), "{ended:?}");
}

/// The act waits on its card, the person approves it, and the next `begin` under the same claim goes.
async fn approved(h: &Harness, node: &ScriptedRunner, run: &Taken) -> String {
    let (status, waits) = act(node, run, message()).await;
    assert_eq!(
        (status, waits["answer"].as_str()),
        (StatusCode::OK, Some("wait")),
        "{waits}"
    );
    approve(h, &waits["todo"]).await;
    let (_, begun) = act(node, run, message()).await;
    assert_eq!(begun["answer"], "go", "{begun}");
    begun["key"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_later_run_on_another_node_starts_from_the_progress_and_the_acts_and_does_not_repeat_them()
 {
    let h = Harness::with_args("acts_resume", &["--lease", "90"]).await;
    let (_, first_token) = h.join("first").await;
    let first = h.scripted(&first_token);
    let (_, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&first).await;
    assert!(one.brief.starts_with("Kind of work:"), "{}", one.brief);
    assert!(
        one.brief
            .contains("Keep PROGRESS.md in the folder you start in")
    );
    assert!(one.brief.contains("with `lina_act` `begin` first"));
    assert!(one.brief.contains("`task`"), "{}", one.brief);
    // Only a code run has a method whose steps its result lists.
    assert!(!one.brief.contains("`Steps`"), "{}", one.brief);

    progress(&first, &one, PROGRESS).await;
    let key = approved(&h, &first, &one).await;
    let allowed: Vec<(String, String)> = h
        .shared(async |tx| {
            let rows = tx
                .query(
                    "SELECT evidence ->> 'rule', evidence ->> 'grant_key' FROM permissions.decisions WHERE kind = 'allowed'",
                    &[],
                )
                .await?;
            Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
        })
        .await;
    assert_eq!(allowed.len(), 1, "{allowed:?}");
    assert_eq!(allowed[0].0, "approval.grant");
    assert!(allowed[0].1.ends_with(&key), "{allowed:?} names {key}");
    let end = json!({"call": "end", "key": key, "ok": true, "result": "request 42 accepted"});
    let (_, ended) = act(&first, &one, end).await;
    assert_eq!(ended["recorded"], "done");
    killed(&h, one.run).await;

    later(&h, task).await;
    let (_, second_token) = h.join("second").await;
    let second = h.scripted(&second_token);
    let two = take(&second).await;
    assert_ne!(two.run, one.run);
    assert_eq!(two.brief, two.worker_brief);
    let brief = &two.brief;
    assert!(brief.starts_with("This task ran before."), "{brief}");
    let at = |part: &str| {
        brief
            .find(part)
            .unwrap_or_else(|| panic!("{part} not in {brief}"))
    };
    let (said, recorded) = (
        at(PROGRESS),
        at("- done: message_send, Ask the vendor for a quote."),
    );
    let (rule, handoff) = (
        at("Before you go on, read the state of the folder"),
        at("Kind of work:"),
    );
    assert!(
        said < recorded && recorded < rule && rule < handoff,
        "{brief}"
    );
    assert!(brief.contains("Result: request 42 accepted"));

    let (status, again) = act(&second, &two, message()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (
            again["answer"].as_str(),
            again["key"].as_str(),
            again["result"].as_str()
        ),
        (
            Some("done"),
            Some(key.as_str()),
            Some("request 42 accepted")
        )
    );
    assert_eq!(
        acts(&h, task).await,
        [("done".to_owned(), Some("request 42 accepted".to_owned()))]
    );
}

#[tokio::test]
async fn an_act_cut_off_with_its_node_is_never_begun_again_and_a_stale_claim_declares_nothing() {
    let h = Harness::with_args("acts_cut_off", &["--lease", "90"]).await;
    let (_, first_token) = h.join("first").await;
    let first = h.scripted(&first_token);
    let (_, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&first).await;
    approved(&h, &first, &one).await;
    let (_, twice) = act(&first, &one, message()).await;
    assert_eq!(twice["answer"], "outcome_unknown");
    // A second `begin` of an act already begun is no new attempt.
    assert_eq!(attempt(&h, task).await.0, 1);
    let stray = json!({"call": "end", "key": "0".repeat(64), "ok": true, "result": "sent"});
    assert_eq!(act(&first, &one, stray).await.1["recorded"], Value::Null);
    let wrong = json!({"call": "begin", "kind": "message_send", "summary": "", "content": {}});
    assert_eq!(act(&first, &one, wrong).await.0, StatusCode::BAD_REQUEST);
    killed(&h, one.run).await;
    assert_eq!(act(&first, &one, message()).await.0, StatusCode::CONFLICT);
    assert_eq!(acts(&h, task).await, [("outcome_unknown".to_owned(), None)]);

    later(&h, task).await;
    let (_, second_token) = h.join("second").await;
    let second = h.scripted(&second_token);
    let two = take(&second).await;
    assert!(
        two.brief.contains("The last run sent no PROGRESS.md."),
        "{}",
        two.brief
    );
    assert!(
        two.brief
            .contains("- outcome_unknown: message_send, Ask the vendor for a quote.")
    );
    assert_eq!(
        act(&second, &two, message()).await.1["answer"],
        "outcome_unknown"
    );
    assert_eq!(acts(&h, task).await, [("outcome_unknown".to_owned(), None)]);
}

#[tokio::test]
async fn the_later_runs_progress_is_read_even_when_the_earlier_nodes_clock_runs_ahead() {
    let h = Harness::with_args("acts_clocks", &["--lease", "90"]).await;
    let (_, ahead_token) = h.join("ahead").await;
    let ahead = h.scripted(&ahead_token);
    let (_, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&ahead).await;
    progress_at(&ahead, &one, "Done: step 1 (the earlier run).", 86_400).await;
    killed(&h, one.run).await;

    later(&h, task).await;
    let (_, behind_token) = h.join("behind").await;
    let behind = h.scripted(&behind_token);
    let two = take(&behind).await;
    progress(&behind, &two, "Done: step 1 and step 2 (the later run).").await;
    killed(&h, two.run).await;

    later(&h, task).await;
    let three = take(&behind).await;
    assert!(three.brief.contains("(the later run)"), "{}", three.brief);
    assert!(
        !three.brief.contains("(the earlier run)"),
        "{}",
        three.brief
    );
}

#[tokio::test]
async fn an_act_of_a_kind_permissions_does_not_list_is_refused_and_records_nothing() {
    let h = Harness::with_args("acts_unlisted", &["--lease", "90"]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    let (_, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&node).await;
    let mail = json!({"to": "a@example.com", "text": "Hello"});
    // A mail under a name of the run's own, a floor code no run card serves, and an act off the floor.
    for kind in ["send_note", "package_publish", "form_submit"] {
        let args = json!({"call": "begin", "kind": kind, "summary": "Send it", "content": mail});
        let (status, answer) = act(&node, &one, args).await;
        assert_eq!(
            (status, answer["answer"].as_str()),
            (StatusCode::OK, Some("refused")),
            "{kind}"
        );
        assert!(answer.get("key").is_none(), "{kind}: {answer}");
    }
    assert!(acts(&h, task).await.is_empty());
    let cards = "SELECT count(*) FROM goals.todos WHERE task_id = $1";
    let opened: i64 = h
        .shared(async |tx| Ok(tx.query_one(cards, &[&task.0]).await?.get(0)))
        .await;
    assert_eq!(opened, 0);
}

const RETRIED: &str =
    "- outcome_unknown, and the person asked to do it again (an earlier attempt may have gone out";
const NOT_DONE: &str = "- failed (recorded as not done";
const TWICE: &str = "If it did go out, approving this sends it a second time.";

/// The person's answer on the open to-do about the task's act whose outcome nobody knows.
async fn answer_unknown(h: &Harness, task: TaskId, option: &str) {
    let open = questions(h, task).await;
    let open: Vec<i32> = open
        .iter()
        .filter(|q| q.state == "open")
        .map(|q| q.attempt)
        .collect();
    let [attempt] = open[..] else {
        panic!("one open question, not {open:?}")
    };
    answer_on(h, task, attempt, Answer::Option(option)).await;
}

/// The person's answer on the to-do that asked about attempt `attempt` of the task's act, the open one if any.
async fn answer_on(h: &Harness, task: TaskId, attempt: i32, answer: Answer<'_>) {
    let todo = question(h, task, attempt).await;
    let alpha = AgentId::new("alpha");
    let ended = h
        .store
        .scoped(&alpha, async |tx| {
            goals::todo_answer(tx, todo, answer).await
        })
        .await
        .unwrap();
    assert!(matches!(ended, goals::Answered::Ended(_)), "{ended:?}");
}

/// The person reopens the to-do about the task's act whose outcome was unknown.
async fn reopen_unknown(h: &Harness, task: TaskId) {
    assert_eq!(reopen(h, task, 1).await, goals::Reopened::Open);
}

async fn reopen(h: &Harness, task: TaskId, attempt: i32) -> goals::Reopened {
    let todo = question(h, task, attempt).await;
    h.shared(async |tx| goals::todo_reopen(tx, todo).await)
        .await
}

#[derive(Debug, PartialEq)]
struct Question {
    attempt: i32,
    state: String,
    ended_by: Option<String>,
}

/// The to-dos the core opened about the task's act, by the attempt each asked about, oldest first.
async fn questions(h: &Harness, task: TaskId) -> Vec<Question> {
    let q = "SELECT split_part(w.once_key, ':', 3)::int, w.state, w.ended_by
        FROM goals.todos w JOIN goals.acts a ON starts_with(w.once_key, 'act:' || a.act_id || ':')
        WHERE a.task_id = $1 ORDER BY 1, w.created_at";
    h.shared(async |tx| Ok(tx.query(q, &[&task.0]).await?))
        .await
        .iter()
        .map(|r| Question {
            attempt: r.get(0),
            state: r.get(1),
            ended_by: r.get(2),
        })
        .collect()
}

fn asked(attempt: i32, state: &str, ended_by: Option<&str>) -> Question {
    Question {
        attempt,
        state: state.to_owned(),
        ended_by: ended_by.map(str::to_owned),
    }
}

async fn question(h: &Harness, task: TaskId, attempt: i32) -> TodoId {
    let q = "SELECT w.todo_id FROM goals.todos w JOIN goals.acts a ON w.once_key = 'act:' || a.act_id || ':' || $2
        WHERE a.task_id = $1 ORDER BY w.state = 'open' DESC, w.created_at DESC LIMIT 1";
    let todo: Uuid = h
        .shared(async |tx| {
            Ok(tx
                .query_one(q, &[&task.0, &attempt.to_string()])
                .await?
                .get(0))
        })
        .await;
    TodoId(todo)
}

/// The task's act: its attempt, its state, and whether the core has read that attempt.
async fn attempt(h: &Harness, task: TaskId) -> (i32, String, bool) {
    let q = "SELECT attempt, state, read_at IS NOT NULL FROM goals.acts WHERE task_id = $1";
    let row = h
        .shared(async |tx| Ok(tx.query_one(q, &[&task.0]).await?))
        .await;
    (row.get(0), row.get(1), row.get(2))
}

/// The person had a second attempt approved, and it went and was cut off too.
async fn retried_and_lost(h: &Harness, node: &ScriptedRunner, task: TaskId) {
    later(h, task).await;
    let run = take(node).await;
    let (todo, why) = waits_with(h, node, &run).await;
    assert!(why.contains(TWICE), "{why}");
    approve(h, &todo).await;
    let (_, begun) = act(node, &run, message()).await;
    assert_eq!(begun["answer"], "go", "{begun}");
    killed(h, run.run).await;
}

/// The card a `begin` waits on, and why it says it is asked.
async fn waits_with(h: &Harness, node: &ScriptedRunner, run: &Taken) -> (Value, String) {
    let (_, waits) = act(node, run, message()).await;
    assert_eq!(waits["answer"], "wait", "{waits}");
    let todo: Uuid = waits["todo"].as_str().unwrap().parse().unwrap();
    let why = "SELECT why FROM goals.todos WHERE todo_id = $1";
    let why: String = h
        .shared(async |tx| Ok(tx.query_one(why, &[&todo]).await?.get(0)))
        .await;
    (waits["todo"].clone(), why)
}

#[tokio::test]
async fn a_retry_the_person_asked_for_on_an_unknown_outcome_never_reads_as_not_done() {
    let h = Harness::with_args("acts_retried", &["--lease", "90"]).await;
    let (_, token) = h.join("first").await;
    let first = h.scripted(&token);
    let (_, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&first).await;
    approved(&h, &first, &one).await;
    killed(&h, one.run).await;
    // No place to read the receiver, twice, as after a restart: one to-do asks the person.
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    answer_unknown(&h, task, AGAIN).await;
    assert_eq!(acts(&h, task).await[0].0, "failed");
    // Before any retry begins, the person reopens that to-do and answers it again: the earlier answer still holds.
    reopen_unknown(&h, task).await;
    answer_unknown(&h, task, AGAIN).await;

    later(&h, task).await;
    let (_, other_token) = h.join("second").await;
    let second = h.scripted(&other_token);
    let two = take(&second).await;
    assert!(two.brief.contains(RETRIED), "{}", two.brief);
    assert!(!two.brief.contains("- failed"), "{}", two.brief);
    let (todo, why) = waits_with(&h, &second, &two).await;
    assert!(why.contains(TWICE), "{why}");

    // The new attempt goes on the person's approval, and the run reports that the receiver refused it.
    approve(&h, &todo).await;
    let (_, begun) = act(&second, &two, message()).await;
    assert_eq!(begun["answer"], "go", "{begun}");
    let end = json!({"call": "end", "key": begun["key"], "ok": false, "result": "the channel refused it"});
    assert_eq!(act(&second, &two, end).await.1["recorded"], "failed");
    assert_eq!(attempt(&h, task).await.0, 2);
    killed(&h, two.run).await;

    later(&h, task).await;
    let three = take(&second).await;
    assert!(three.brief.contains(NOT_DONE), "{}", three.brief);
    assert!(
        !three.brief.contains("asked to do it again"),
        "{}",
        three.brief
    );
    let (_, why) = waits_with(&h, &second, &three).await;
    assert!(!why.contains(TWICE), "{why}");

    // The person reopens the old to-do and answers it again: that answer did not write the act's state.
    reopen_unknown(&h, task).await;
    answer_unknown(&h, task, AGAIN).await;
    killed(&h, three.run).await;
    later(&h, task).await;
    let four = take(&second).await;
    assert!(four.brief.contains(NOT_DONE), "{}", four.brief);
    assert!(
        !four.brief.contains("asked to do it again"),
        "{}",
        four.brief
    );
}

#[tokio::test]
async fn an_act_the_receiver_shows_did_not_happen_reads_as_not_done() {
    let h = Harness::with_args("acts_not_done", &["--lease", "90"]).await;
    let (_, token) = h.join("first").await;
    let first = h.scripted(&token);
    let (_, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&first).await;
    approved(&h, &first, &one).await;
    killed(&h, one.run).await;
    goals::acts_settle(&h.store, async |_| Seen::NotDone).await;
    assert_eq!(acts(&h, task).await[0].0, "failed");

    later(&h, task).await;
    let two = take(&first).await;
    assert!(two.brief.contains(NOT_DONE), "{}", two.brief);
    assert!(!two.brief.contains("asked to do it again"), "{}", two.brief);
    let (_, why) = waits_with(&h, &first, &two).await;
    assert!(!why.contains(TWICE), "{why}");
}

#[tokio::test]
async fn an_answer_reaches_only_the_attempt_the_core_read_and_asked_about() {
    let h = Harness::with_args("acts_answer_attempt", &["--lease", "90"]).await;
    let (_, token) = h.join("first").await;
    let node = h.scripted(&token);
    let (_, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&node).await;
    approved(&h, &node, &one).await;
    killed(&h, one.run).await;
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    answer_unknown(&h, task, AGAIN).await;
    retried_and_lost(&h, &node, task).await;
    let unread = (2, "outcome_unknown".to_owned(), false);
    assert_eq!(attempt(&h, task).await, unread);

    // Before the core reads the new attempt, the person reopens the first question and answers it: nothing changes.
    reopen_unknown(&h, task).await;
    answer_on(&h, task, 1, Answer::Option(AGAIN)).await;
    assert_eq!(attempt(&h, task).await, unread);

    // The core reads the new attempt and asks about it. Reopened beside that question, the first one answers nothing.
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    let first = asked(1, "done", Some("person"));
    assert_eq!(questions(&h, task).await, [first, asked(2, "open", None)]);
    reopen_unknown(&h, task).await;
    answer_on(&h, task, 1, Answer::Option(WAS_DONE)).await;
    let read = (2, "outcome_unknown".to_owned(), true);
    assert_eq!(attempt(&h, task).await, read);

    // Reopened and left open, the first question does not stand for one about the new attempt: when the core next
    // asks about that attempt it ends the first, and it asks once.
    reopen_unknown(&h, task).await;
    answer_on(&h, task, 2, Answer::Text("not sure")).await;
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    let now = [
        asked(1, "done", Some("core")),
        asked(2, "done", Some("person")),
        asked(2, "open", None),
    ];
    assert_eq!(questions(&h, task).await, now);
    assert_eq!(attempt(&h, task).await, read);

    // The answer on the question about the new attempt is the one that counts.
    answer_on(&h, task, 2, Answer::Option(AGAIN)).await;
    later(&h, task).await;
    let three = take(&node).await;
    assert!(three.brief.contains(RETRIED), "{}", three.brief);
    let (_, why) = waits_with(&h, &node, &three).await;
    assert!(why.contains(TWICE), "{why}");
}

/// A reading a pass began on one attempt ends after the person answered, a new attempt went and was cut off: the pass
/// neither settles nor reads the new attempt, and does not ask about it. Nothing is compared by time.
#[tokio::test]
async fn a_pass_that_outlives_its_attempt_reads_settles_and_asks_nothing_of_the_next() {
    let h = Harness::with_args("acts_late_pass", &["--lease", "90"]).await;
    let (_, token) = h.join("first").await;
    let node = h.scripted(&token);
    let (_, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&node).await;
    approved(&h, &node, &one).await;
    killed(&h, one.run).await;

    // The slow reading of attempt 1 comes back with proof that it did not happen, after attempt 2 was lost.
    goals::acts_settle(&h.store, async |_| {
        goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
        answer_unknown(&h, task, AGAIN).await;
        retried_and_lost(&h, &node, task).await;
        Seen::NotDone
    })
    .await;
    assert_eq!(
        attempt(&h, task).await,
        (2, "outcome_unknown".to_owned(), false)
    );
    assert_eq!(
        questions(&h, task).await,
        [asked(1, "done", Some("person"))]
    );

    // A question the pass saw as asked and ended before the slow step opens nothing on the later attempt either.
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    answer_on(&h, task, 2, Answer::Text("not sure")).await;
    let (_, desks, _) = h.queue_one("desks", TaskOpts::default()).await;
    let other = take(&node).await;
    approved(&h, &node, &other).await;
    killed(&h, other.run).await;
    let first = "UPDATE goals.acts SET state_at = (SELECT min(state_at) FROM goals.acts) - interval '1 second'
        WHERE task_id = $1";
    h.shared(async |tx| Ok(tx.execute(first, &[&desks.0]).await?))
        .await;
    goals::acts_settle(&h.store, async |_| {
        goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
        answer_unknown(&h, task, AGAIN).await;
        retried_and_lost(&h, &node, task).await;
        Seen::Unavailable
    })
    .await;
    assert_eq!(
        attempt(&h, task).await,
        (3, "outcome_unknown".to_owned(), false)
    );
    let person = |attempt| asked(attempt, "done", Some("person"));
    assert_eq!(questions(&h, task).await, [person(1), person(2), person(2)]);

    // The next pass reads attempt 3 and asks about it once.
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    let now = [person(1), person(2), person(2), asked(3, "open", None)];
    assert_eq!(questions(&h, task).await, now);
}

/// A question from before attempts were counted (`act:<act_id>`) is kept and answers nothing, open or ended.
#[tokio::test]
async fn a_question_that_names_no_attempt_settles_nothing_and_the_core_asks_once_about_the_attempt()
{
    let h = Harness::with_args("acts_unattributed", &["--lease", "90"]).await;
    let (_, token) = h.join("first").await;
    let node = h.scripted(&token);
    let (_, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&node).await;
    approved(&h, &node, &one).await;
    killed(&h, one.run).await;
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    // As a store before the attempts kept it: the question names the act alone.
    let old = "UPDATE goals.todos w SET once_key = 'act:' || a.act_id FROM goals.acts a
        WHERE w.once_key = 'act:' || a.act_id || ':1' AND a.task_id = $1 RETURNING w.todo_id";
    let old: Uuid = h
        .shared(async |tx| Ok(tx.query_one(old, &[&task.0]).await?.get(0)))
        .await;
    let old = TodoId(old);
    let old_id = old;
    let alpha = AgentId::new("alpha");
    let ended = h
        .store
        .scoped(&alpha, async |tx| {
            goals::todo_answer(tx, old, Answer::Option(AGAIN)).await
        })
        .await
        .unwrap();
    assert!(matches!(ended, goals::Answered::Ended(_)), "{ended:?}");
    let read = (1, "outcome_unknown".to_owned(), true);
    assert_eq!(attempt(&h, task).await, read);

    // The core asks again, once, about the attempt it read.
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    assert_eq!(questions(&h, task).await, [asked(1, "open", None)]);
    // Reopened beside it, the old question answers nothing.
    let reopened = h.shared(async |tx| goals::todo_reopen(tx, old).await).await;
    assert_eq!(reopened, goals::Reopened::Open);
    let ended = h
        .store
        .scoped(&alpha, async |tx| {
            goals::todo_answer(tx, old, Answer::Option(WAS_DONE)).await
        })
        .await
        .unwrap();
    assert!(matches!(ended, goals::Answered::Ended(_)), "{ended:?}");
    assert_eq!(attempt(&h, task).await, read);

    // Reopened and left open, the core ends it when it next asks about the attempt, and asks once.
    let reopened = h.shared(async |tx| goals::todo_reopen(tx, old).await).await;
    assert_eq!(reopened, goals::Reopened::Open);
    answer_on(&h, task, 1, Answer::Text("not sure")).await;
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    goals::acts_settle(&h.store, async |_| Seen::Unavailable).await;
    let old = "SELECT state, ended_by FROM goals.todos WHERE todo_id = $1";
    let old: (String, Option<String>) = h
        .shared(async |tx| {
            let row = tx.query_one(old, &[&old_id.0]).await?;
            Ok((row.get(0), row.get(1)))
        })
        .await;
    assert_eq!(old, ("done".to_owned(), Some("core".to_owned())));
    let asked_now = [asked(1, "done", Some("person")), asked(1, "open", None)];
    assert_eq!(questions(&h, task).await, asked_now);
    assert_eq!(attempt(&h, task).await, read);
}

#[tokio::test]
async fn a_replacement_task_reads_inherited_acts_in_its_brief_and_gets_done_from_lina_act() {
    let h = Harness::with_args("acts_replace_node", &["--lease", "90"]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    let (goal, task_a, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&node).await;
    let key = approved(&h, &node, &one).await;
    let end = json!({"call": "end", "key": key, "ok": true, "result": "request 77 accepted"});
    assert_eq!(act(&node, &one, end).await.1["recorded"], "done");
    killed(&h, one.run).await;

    let task_b = h
        .shared(async |tx| {
            let n_a: i32 = tx
                .query_one("SELECT n FROM goals.tasks WHERE task_id = $1", &[&task_a.0])
                .await?
                .get(0);
            goals::plan_change(tx, goal, &[], &[(task_a, "replaced")]).await?;
            let needs = goals::TaskNeeds {
                replaces: Some(n_a),
                ..Default::default()
            };
            let nt = goals::NewTask {
                title: "chairs v2".to_owned(),
                purpose: "chairs".to_owned(),
                done_when: "done".to_owned(),
                kind: goals::TaskKind::Other { doer: None },
                brief: "finish it".to_owned(),
                skills: Vec::new(),
                tool: None,
                after: Vec::new(),
                needs,
                secrets: Vec::new(),
                proof: Vec::new(),
                outward: Vec::new(),
            };
            let task_b = goals::plan_change(tx, goal, &[nt], &[]).await?[0];
            let nr = NewRun {
                brief: "finish it",
                started_by: StartedBy::Plan,
                tool: None,
            };
            goals::run_queue(tx, task_b, nr).await?;
            Ok(task_b)
        })
        .await;

    let two = take(&node).await;
    assert!(
        two.brief
            .starts_with("This task replaces an earlier task that recorded outward acts."),
        "{}",
        two.brief
    );
    assert!(
        !two.brief.contains("This task ran before."),
        "{}",
        two.brief
    );
    assert!(
        two.brief
            .contains("- done: message_send, Ask the vendor for a quote."),
        "{}",
        two.brief
    );
    assert!(
        two.brief.contains("Result: request 77 accepted"),
        "{}",
        two.brief
    );

    let (status, answer) = act(&node, &two, message()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (
            answer["answer"].as_str(),
            answer["key"].as_str(),
            answer["result"].as_str()
        ),
        (
            Some("done"),
            Some(key.as_str()),
            Some("request 77 accepted")
        )
    );
    assert!(acts(&h, task_b).await.is_empty());
}
