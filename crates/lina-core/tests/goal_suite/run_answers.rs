//! The person's answers that reach a run and the ones it reads (lina#1058). A run that ends with an answer it has not
//! read is not accepted, and the run that follows it gets that answer once. An answer left unread by a run that ends
//! or crashes reaches the next run of the task once, never also as a note.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;

use crate::common::*;

const QUESTION: &str = "Which city should the vendors deliver to?";
const ANSWER: &str = "Deliver to Berlin, not Paris.";
const NEW_ANSWER: &str = "Deliver to Munich instead.";
const LATER_QUESTION: &str = "Which day suits the delivery?";
const LATER_ANSWER: &str = "Thursday morning.";
const DONE: &str = "result: done\nstands: Ready.\nnext: Read it.\nartifacts: notes.md";
const NOTES: &[u8] = b"five vendors\n";

fn answer_line() -> String {
    format!("\n\nThe person's answers:\n- {QUESTION} -> {ANSWER}")
}

fn unread_cause() -> String {
    format!(
        "the person answered \"{QUESTION}\" after the run started, and the run did not read the answer"
    )
}

/// The person answers a question on the goal's one task through the app, as they answer any card.
async fn person_answers(g: &GoalBox) -> TodoId {
    let new = NewTodo {
        task: Some(g.task),
        ..new_todo(Some(g.goal), QUESTION)
    };
    let todo = open_todo(&g.store, "alpha", new).await;
    answer_item(&g.core, todo.0, ANSWER).await;
    todo
}

async fn reaches(s: &Store, task: TaskId, run: RunId, state: &str) -> Run {
    let mut found = None;
    until(&format!("the run did not become {state}"), async || {
        found = runs(s, task)
            .await
            .into_iter()
            .find(|r| r.id == run && r.state == state);
        found.is_some()
    })
    .await;
    found.unwrap()
}

/// The receipt a note of an answer carries, which the node gives back once the run read the note.
fn receipt(note: &Value) -> Uuid {
    note["answer"].as_str().unwrap().parse().unwrap()
}

async fn ends_done(r: &Runner, given: &Given, read: &[Uuid]) {
    r.upload(given, "notes.md", NOTES).await;
    let report =
        json!({"cause": "exit", "exit_code": 0, "result": DONE, "head": null, "read": read});
    assert_eq!(r.end(given, report).await, StatusCode::NO_CONTENT);
}

/// What the store records of `run` and the person's answers: how each reached it, and whether it was read.
async fn record(s: &Store, run: RunId) -> Vec<(String, bool, bool)> {
    let sql = "SELECT via, reached_at IS NOT NULL, read_at IS NOT NULL FROM goals.run_answers WHERE run_id = $1";
    query(s, sql, &[&run.0])
        .await
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

#[tokio::test]
async fn a_run_that_ends_with_an_answer_it_never_got_is_rejected_and_its_follow_up_brief_holds_the_answer()
 {
    let g = goal_box("answers_never_got", Vec::new()).await;
    let first = g.runner.take().await;
    assert!(!first.brief.contains(ANSWER));
    person_answers(&g).await;
    ends_done(&g.runner, &first, &[]).await;

    let rejected = reaches(&g.store, g.task, first.run, "rejected").await;
    assert_eq!(
        (rejected.cause.as_str(), rejected.verified_by.as_deref()),
        (unread_cause().as_str(), Some("core"))
    );
    assert_eq!(task_state(&g.store, g.task).await, "planned");

    let next = g.runner.take().await;
    assert_contains_all(
        &next.brief,
        &[
            &answer_line(),
            &format!("The last run was rejected: {}", unread_cause()),
        ],
    );
    assert_eq!(next.brief.matches(ANSWER).count(), 1, "{}", next.brief);
    assert_eq!(g.runner.notes(&next).await, Vec::<Value>::new());
    ends_done(&g.runner, &next, &[]).await;
    reaches(&g.store, g.task, next.run, "proven").await;
    until("the task is not done", async || {
        task_state(&g.store, g.task).await == "done"
    })
    .await;
}

#[tokio::test]
async fn an_answer_handed_to_the_running_run_once_and_read_lets_it_be_proven() {
    let g = goal_box("answers_read", Vec::new()).await;
    let first = g.runner.take().await;
    person_answers(&g).await;

    let handed = g.runner.notes(&first).await;
    let words = format!("The person's answers:\n- {QUESTION} -> {ANSWER}");
    assert_eq!(handed.len(), 1, "{handed:?}");
    assert_eq!(
        (&handed[0]["run"], &handed[0]["words"]),
        (&json!(first.run.0), &json!(words))
    );
    let read = receipt(&handed[0]);
    assert_eq!(
        record(&g.store, first.run).await,
        [("note".to_owned(), true, false)]
    );
    assert_eq!(g.runner.notes(&first).await, Vec::<Value>::new());

    ends_done(&g.runner, &first, &[read]).await;
    reaches(&g.store, g.task, first.run, "proven").await;
    assert_eq!(
        record(&g.store, first.run).await,
        [("note".to_owned(), true, true)]
    );
    until("the task is not done", async || {
        task_state(&g.store, g.task).await == "done"
    })
    .await;
}

#[tokio::test]
async fn an_answer_that_reached_the_run_but_was_not_read_is_not_accepted_and_reaches_the_next_run_once()
 {
    let g = goal_box("answers_unread", Vec::new()).await;
    let first = g.runner.take().await;
    person_answers(&g).await;
    let handed = g.runner.notes(&first).await;
    assert_eq!(handed.len(), 1);

    // A claim that does not hold the run reads nothing: only the run's own end report counts.
    let stale = Given {
        run: first.run,
        claim: Uuid::new_v4(),
        task: first.task,
        brief: String::new(),
        repo: None,
    };
    let report = json!({"cause": "exit", "exit_code": 0, "result": DONE, "head": null, "read": [receipt(&handed[0])]});
    assert_eq!(g.runner.end(&stale, report).await, StatusCode::CONFLICT);
    ends_done(&g.runner, &first, &[]).await;
    let rejected = reaches(&g.store, g.task, first.run, "rejected").await;
    assert_eq!(rejected.cause, unread_cause());
    assert_eq!(
        record(&g.store, first.run).await,
        [("note".to_owned(), true, false)]
    );

    let next = g.runner.take().await;
    assert_eq!(next.brief.matches(ANSWER).count(), 1, "{}", next.brief);
    assert_eq!(
        record(&g.store, next.run).await,
        [("brief".to_owned(), true, true)]
    );
    assert_eq!(g.runner.notes(&next).await, Vec::<Value>::new());
}

#[tokio::test]
async fn an_answer_left_unread_by_a_lost_run_reaches_its_replacement_once_in_its_brief() {
    let g = goal_box("answers_lost", Vec::new()).await;
    let first = g.runner.take().await;
    person_answers(&g).await;
    assert_eq!(g.runner.notes(&first).await.len(), 1);

    let lapse = "UPDATE goals.runs SET lease_until = now() - interval '1 minute' WHERE run_id = $1";
    exec(&g.store, lapse, &[&first.run.0]).await;
    let silent = shared(&g.store, async |tx| {
        goals::run_cancel_silent(tx, first.run, Duration::ZERO).await
    })
    .await;
    assert!(silent);
    let lost = reaches(&g.store, g.task, first.run, "cancelled").await;
    assert_eq!(lost.cause, "lost");

    let next = g.runner.take().await;
    assert_ne!(next.run, first.run);
    assert_contains_all(&next.brief, &[&answer_line()]);
    assert_eq!(next.brief.matches(ANSWER).count(), 1, "{}", next.brief);
    assert_eq!(g.runner.notes(&next).await, Vec::<Value>::new());
    ends_done(&g.runner, &next, &[]).await;
    reaches(&g.store, g.task, next.run, "proven").await;
}

#[tokio::test]
async fn an_answer_given_before_the_run_was_queued_is_in_its_brief_and_never_handed_again() {
    let (db, s) = store("answers_before").await;
    let (_, token) = invite_join(&s, "box").await;
    let (goal, _, task) = one_task(&s).await;
    let new = NewTodo {
        task: Some(task),
        ..new_todo(Some(goal), QUESTION)
    };
    let todo = open_todo(&s, "alpha", new).await;
    let person = goals::EndedBy::Person;
    let closed = shared(&s, async |tx| {
        goals::todo_close(tx, todo, Some(ANSWER), person, None).await
    })
    .await;
    assert!(closed);
    // The driver starts only now, so the run is queued after the answer.
    let m = Magpie::start(Vec::new());
    let core = driver(&db, &m);
    let runner = Runner::new(&core, &token);

    let first = runner.take().await;
    assert_contains_all(&first.brief, &[&answer_line()]);
    assert_eq!(
        record(&s, first.run).await,
        [("brief".to_owned(), true, true)]
    );
    assert_eq!(runner.notes(&first).await, Vec::<Value>::new());
    ends_done(&runner, &first, &[]).await;
    reaches(&s, task, first.run, "proven").await;
}

#[tokio::test]
async fn reading_an_answer_the_person_since_replaced_does_not_read_the_new_answer() {
    let g = goal_box("answers_replaced", Vec::new()).await;
    let first = g.runner.take().await;
    let todo = person_answers(&g).await;
    let old = g.runner.notes(&first).await;
    assert_eq!(old.len(), 1);

    // The person answers the to-do again before the run ends. The poll hands the new answer, but the tool already
    // gave its result, so the node never writes that note and reports only the first one as read.
    let person = goals::EndedBy::Person;
    let (reopened, closed) = shared(&g.store, async |tx| {
        let reopened = goals::todo_reopen(tx, todo).await?;
        let closed = goals::todo_close(tx, todo, Some(NEW_ANSWER), person, None).await?;
        Ok((matches!(reopened, goals::Reopened::Open), closed))
    })
    .await;
    assert!(reopened && closed);
    let new = g.runner.notes(&first).await;
    assert_eq!(new.len(), 1);
    assert!(new[0]["words"].as_str().unwrap().ends_with(NEW_ANSWER));
    assert_ne!(receipt(&new[0]), receipt(&old[0]));

    ends_done(&g.runner, &first, &[receipt(&old[0])]).await;
    let rejected = reaches(&g.store, g.task, first.run, "rejected").await;
    assert_eq!(rejected.cause, unread_cause());

    let next = g.runner.take().await;
    let line = format!("\n\nThe person's answers:\n- {QUESTION} -> {NEW_ANSWER}");
    assert_contains_all(&next.brief, &[&line]);
    assert_eq!(next.brief.matches(NEW_ANSWER).count(), 1, "{}", next.brief);
    assert!(!next.brief.contains(ANSWER), "{}", next.brief);
    assert_eq!(g.runner.notes(&next).await, Vec::<Value>::new());
}

/// The worker reports the notes it read, then stops at its usage limit: the same run waits, pinned to its node.
async fn waits_at_limit(g: &GoalBox, given: &Given, read: &[Uuid]) {
    let until = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 1;
    let limit = json!({"cause": "exit", "exit_code": 1, "result": null, "head": null, "limit_until": until, "read": read});
    assert_eq!(g.runner.end(given, limit).await, StatusCode::NO_CONTENT);
}

/// The pin runs out and another node takes the run with a new worker.
async fn taken_elsewhere(g: &GoalBox, run: RunId) -> (Runner, Given) {
    let aged = "UPDATE goals.runs SET state_at = now() - interval '10 minutes',
        limit_until = now() - interval '10 minutes', not_before = now() WHERE run_id = $1";
    exec(&g.store, aged, &[&run.0]).await;
    let (_, token) = invite_join(&g.store, "box2").await;
    let other = Runner::new(&g.core, &token);
    let resumed = other.take().await;
    assert_eq!(resumed.run, run);
    (other, resumed)
}

#[tokio::test]
async fn a_run_resumed_on_another_node_after_its_usage_limit_gets_the_answer_its_first_worker_read()
{
    let g = goal_box("answers_resumed_elsewhere", Vec::new()).await;
    let first = g.runner.take().await;
    person_answers(&g).await;
    let handed = g.runner.notes(&first).await;
    assert_eq!(handed.len(), 1);
    waits_at_limit(&g, &first, &[receipt(&handed[0])]).await;
    assert_eq!(
        record(&g.store, first.run).await,
        [("note".to_owned(), true, true)]
    );

    let (other, resumed) = taken_elsewhere(&g, first.run).await;
    assert_contains_all(&resumed.brief, &[&answer_line()]);
    assert_eq!(
        resumed.brief.matches(ANSWER).count(),
        1,
        "{}",
        resumed.brief
    );
    assert_eq!(
        record(&g.store, first.run).await,
        [("brief".to_owned(), true, true)]
    );
    assert_eq!(other.notes(&resumed).await, Vec::<Value>::new());

    ends_done(&other, &resumed, &[]).await;
    reaches(&g.store, g.task, first.run, "proven").await;
}

#[tokio::test]
async fn the_same_words_given_again_while_the_run_waits_count_as_in_the_brief_written_for_another_node()
 {
    // The answer comes before the driver starts, so the run is queued with it in its brief.
    let (db, store) = store("answers_same_words_again").await;
    let (_, token) = invite_join(&store, "box").await;
    let (goal, conv, task) = one_task(&store).await;
    let new = NewTodo {
        task: Some(task),
        ..new_todo(Some(goal), QUESTION)
    };
    let todo = open_todo(&store, "alpha", new).await;
    let person = goals::EndedBy::Person;
    let closed = shared(&store, async |tx| {
        goals::todo_close(tx, todo, Some(ANSWER), person, None).await
    })
    .await;
    assert!(closed);
    let magpie = keyed(Vec::new());
    let core = driver(&db, &magpie);
    let runner = Runner::new(&core, &token);
    let g = GoalBox {
        db,
        store,
        token,
        goal,
        conv,
        task,
        magpie,
        core,
        runner,
    };

    let first = g.runner.take().await;
    assert_eq!(first.brief.matches(ANSWER).count(), 1, "{}", first.brief);
    waits_at_limit(&g, &first, &[]).await;

    // While the run waits, the person reopens the to-do and gives the same words: a new version, the same text, so
    // the brief written for the next node reads as it did.
    let (reopened, closed) = shared(&g.store, async |tx| {
        let reopened = goals::todo_reopen(tx, todo).await?;
        let closed = goals::todo_close(tx, todo, Some(ANSWER), person, None).await?;
        Ok((matches!(reopened, goals::Reopened::Open), closed))
    })
    .await;
    assert!(reopened && closed);
    let (other, resumed) = taken_elsewhere(&g, first.run).await;
    assert_eq!(
        resumed.brief.matches(ANSWER).count(),
        1,
        "{}",
        resumed.brief
    );
    let current = "SELECT a.answered_at = w.state_at FROM goals.run_answers a JOIN goals.todos w USING (todo_id)
        WHERE a.run_id = $1";
    assert!(q1::<bool>(&g.store, current, &[&first.run.0]).await);
    assert_eq!(
        record(&g.store, first.run).await,
        [("brief".to_owned(), true, true)]
    );
    assert_eq!(other.notes(&resumed).await, Vec::<Value>::new());

    ends_done(&other, &resumed, &[]).await;
    reaches(&g.store, g.task, first.run, "proven").await;
}

#[tokio::test]
async fn a_run_claimed_again_on_its_own_node_after_its_usage_limit_gets_every_answer_in_its_brief()
{
    let g = goal_box("answers_resumed_here", Vec::new()).await;
    let first = g.runner.take().await;
    person_answers(&g).await;
    let handed = g.runner.notes(&first).await;
    assert_eq!(handed.len(), 1);
    waits_at_limit(&g, &first, &[receipt(&handed[0])]).await;

    // While the run waits, the person answers another question of the task. The node may continue the worker's
    // session or, its task folder emptied, start a new one: either way the tool is given the brief again.
    let new = NewTodo {
        task: Some(g.task),
        ..new_todo(Some(g.goal), LATER_QUESTION)
    };
    let later = open_todo(&g.store, "alpha", new).await;
    answer_item(&g.core, later.0, LATER_ANSWER).await;
    let resumed = g.runner.take().await;
    assert_eq!(resumed.run, first.run);
    for words in [ANSWER, LATER_ANSWER] {
        assert_eq!(resumed.brief.matches(words).count(), 1, "{}", resumed.brief);
    }
    let brief = ("brief".to_owned(), true, true);
    assert_eq!(record(&g.store, first.run).await, [brief.clone(), brief]);
    assert_eq!(g.runner.notes(&resumed).await, Vec::<Value>::new());

    ends_done(&g.runner, &resumed, &[]).await;
    reaches(&g.store, g.task, first.run, "proven").await;
}
