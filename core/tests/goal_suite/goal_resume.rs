//! The card that asks the person whether a stopped goal goes on.

use std::time::SystemTime;

use crate::common::*;
use crate::goal::{assert_may_not_ask, stopped_setup};
use crate::server::{NO_OWNER, OTHER_ADDRESS};
use lina_core::goals::{Answer, EndedBy, Ending, Marked, Source};
use tokio_postgres::NoTls;

async fn ask(s: &Store, goal: GoalId) -> TodoId {
    shared(s, async |tx| goals::resume_ask(tx, goal).await)
        .await
        .expect("the goal is stopped")
}
async fn resume(s: &Store, goal: GoalId) {
    assert!(shared(s, async |tx| goals::goal_resume(tx, goal).await).await);
}
async fn stopped_at(s: &Store, goal: GoalId) -> SystemTime {
    q1(
        s,
        "SELECT state_at FROM goals.goals WHERE goal_id = $1",
        &[&goal.0],
    )
    .await
}
async fn ended(s: &Store, card: TodoId) -> (String, Option<String>) {
    let sql = "SELECT ended_by, answer FROM goals.todos WHERE todo_id = $1 AND state = 'done'";
    rows2(s, sql, &[&card.0]).await.remove(0)
}
/// The answer as the goal's record keeps it.
async fn recorded(s: &Store, card: TodoId) -> Vec<(String, String)> {
    let sql = "SELECT origin, sentence FROM goals.decisions WHERE todo_id = $1";
    srows2(s, "alpha", sql, &[&card.0]).await
}
/// The card's answers as Permissions keeps them, each with the device that gave it.
async fn devices(s: &Store, card: TodoId) -> Vec<(String, String)> {
    let sql = "SELECT choice, concat_ws(' ', evidence #>> '{by,device}', evidence->>'method') FROM permissions.decisions
        WHERE kind = 'approval_answer' AND evidence->>'card' = $1::uuid::text";
    srows2(s, "alpha", sql, &[&card.0]).await
}
fn from_phone(answer: &str) -> Vec<(String, String)> {
    vec![(answer.to_owned(), "phone button".to_owned())]
}
fn person(answer: &str) -> Vec<(String, String)> {
    let said = format!("Resume the goal \"Find chair vendors\"? -> {answer}");
    vec![("person".to_owned(), said)]
}
fn code(answer: &(u16, Value)) -> (u16, Option<&str>) {
    (answer.0, answer.1["error"]["code"].as_str())
}

#[tokio::test]
async fn only_an_approval_from_an_owner_device_resumes_a_stopped_goal() {
    let (db, s, goal, _) = stopped_setup("resume_device").await;
    let card = ask(&s, goal).await;
    let m = keyed(vec![]);
    let refuses = async |core: &Core, from: Option<&str>| {
        for option in ["approve", "reject"] {
            let refused = tap(core, card, option, from).await;
            assert_eq!(code(&refused), (403, Some("not_owner_device")));
        }
        assert_eq!(resume_cards(&s, goal).await, [card]);
        assert_eq!(goal_state(&s, goal).await, "stopped");
    };
    // One core at a time serves a database.
    {
        let no_owner = Core::start_with_args(&db, &m, NO_OWNER);
        refuses(&no_owner, Some(OWNER_ADDRESS)).await;
    }
    let core = owner_core(&db, &m, "resume-device", false);
    let shown = item(&core, card.0).await;
    assert_eq!(shown["on_person"], true);
    assert_eq!(shown["todo"]["options"], json!(["reject", "approve"]));
    refuses(&core, None).await;
    refuses(&core, Some(OTHER_ADDRESS)).await;

    let (status, said) = tap(&core, card, "approve", Some(OWNER_ADDRESS)).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(goal_state(&s, goal).await, "open");
    assert_eq!(recorded(&s, card).await, person("approve"));
}

#[tokio::test]
async fn a_resume_card_reads_what_its_routes_do_with_an_answer() {
    let (db, s, goal, _) = stopped_setup("resume_reads").await;
    let card = ask(&s, goal).await;
    let m = keyed(vec![("goal", text("It stays stopped."))]);
    let core = owner_core(&db, &m, "resume-reads", false);
    let none = |reason: &str| json!({"options": [], "reason": reason});
    let both = json!({"options": ["reject", "approve"], "reason": null});
    for (from, want) in [
        (Some(OWNER_ADDRESS), both),
        (Some(OTHER_ADDRESS), none("not_owner_device")),
        (None, none("device_unknown")),
    ] {
        let (_, read) = item_from(&core, card.0, "", None, from).await;
        assert_eq!(read["todo"]["accepts"], want, "{from:?}");
    }
    let (status, said) = tap(&core, card, "reject", Some(OWNER_ADDRESS)).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(todo_state(&s, card.0).await, "done");
    let (_, read) = item_from(&core, card.0, "", None, Some(OWNER_ADDRESS)).await;
    let never = json!({"allowed": false, "reason": "not_reopenable"});
    assert_eq!(read["todo"]["reopen"], never);
}

#[tokio::test]
async fn an_approval_counts_only_on_the_card_it_names_and_keeps_its_device() {
    let (db, s, goal, _) = stopped_setup("resume_bound").await;
    let card = ask(&s, goal).await;
    let m = keyed(vec![]);
    let core = owner_core(&db, &m, "resume-bound", false);
    let shown = item(&core, card.0).await["todo"]["approval"].clone();
    let path = format!("/goals/items/{}/answer", card.0);
    let approve = async |target: &Value, revision: &Value| {
        let body = json!({"option": "approve", "target": target, "revision": revision});
        post_json(&core, &path, Some(&body), true).await
    };

    let other = approve(&json!("Another request"), &shown["revision"]).await;
    assert_eq!(code(&other), (409, Some("approval_mismatch")));
    let outdated = approve(&shown["target"], &json!("an older card")).await;
    assert_eq!(code(&outdated), (409, Some("approval_stale")));
    assert_eq!(resume_cards(&s, goal).await, [card]);
    assert_eq!(goal_state(&s, goal).await, "stopped");
    assert!(devices(&s, card).await.is_empty());

    let (status, said) = approve(&shown["target"], &shown["revision"]).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(goal_state(&s, goal).await, "open");
    assert_eq!(devices(&s, card).await, from_phone("approve"));
}

#[tokio::test]
async fn a_no_leaves_the_goal_as_it_is_until_the_person_writes_about_it() {
    let (db, s, goal, conv) = stopped_setup("resume_no").await;
    let card = ask(&s, goal).await;
    let stopped = stopped_at(&s, goal).await;
    let m = keyed(vec![
        ("app", text("The goal is stopped.")),
        ("goal", call("goal_set", json!({"state": "open"}))),
        ("goal", text("It stays stopped.")),
        ("app", goal_tell(goal)),
        ("app", text("I passed that on.")),
        ("goal", call("goal_set", json!({"state": "open"}))),
        ("goal", text("It still stays stopped.")),
        ("app", goal_tell(goal)),
        ("app", text("I passed that on.")),
        ("goal", call("goal_set", json!({"state": "open"}))),
        ("goal", text("The person is asked.")),
    ]);
    let core = owner_core(&db, &m, "resume-no", true);
    wait_app_complete(&s).await;
    let (status, said) = tap(&core, card, "reject", Some(OWNER_ADDRESS)).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(recorded(&s, card).await, person("reject"));
    assert_eq!(devices(&s, card).await, from_phone("reject"));

    // The answer wakes the session, which may not ask again on its own.
    assert_may_not_ask(&m, &s, goal, conv, 1).await;
    assert_eq!(stopped_at(&s, goal).await, stopped);
    let path = format!("/goals/items/{}/reopen", card.0);
    let reopened = post_json(&core, &path, None, true).await;
    assert_eq!(code(&reopened), (409, Some("not_reopenable")));

    // Words passed on to the goal count only from an owner device.
    talk(&core, "Please go on.").await;
    assert_may_not_ask(&m, &s, goal, conv, 2).await;
    owner_talk(&core, "alpha", "Please resume now.").await;
    wait_asked(&m, "goal", 6).await;
    let asked_again = resume_cards(&s, goal).await;
    assert!(asked_again.len() == 1 && asked_again[0] != card);
    assert_eq!(goal_state(&s, goal).await, "stopped");
}

#[tokio::test]
async fn neither_the_agent_nor_silence_answers_the_card() {
    let (db, s, goal, _) = stopped_setup("resume_agent").await;
    let card = ask(&s, goal).await;
    let m = keyed(vec![
        ("app", text("The goal is stopped.")),
        ("app", goal_tell(goal)),
        ("app", text("I passed that on.")),
        ("goal", close_todo(card.0, "approve", "this_turn")),
        ("goal", close_todo(card.0, "approve", "earlier")),
        ("goal", close_todo(card.0, "approve", "evidence")),
        ("goal", text("The card waits.")),
    ]);
    let core = driver(&db, &m);
    wait_app_complete(&s).await;
    talk(&core, "approve").await;
    wait_asked(&m, "goal", 4).await;
    for request in &asked(&m, "goal")[1..4] {
        let refusal = content(messages(request).last().unwrap());
        assert!(refusal.contains("this card is at the gate"), "{refusal}");
    }

    for source in [Source::Earlier, Source::Evidence] {
        let by = EndedBy::Agent(source);
        let closed = shared(&s, async |tx| {
            goals::todo_close(tx, card, Some("approve"), by, None).await
        });
        assert!(!closed.await);
    }
    // The person's words, taken as an answer in the agent's own scope.
    scoped(&s, "alpha", async |tx| {
        goals::todo_answer(tx, card, Answer::Option("approve")).await
    })
    .await;
    let default = shared(&s, async |tx| {
        goals::todo_default(tx, card, Ending::Heard).await
    });
    assert_eq!(default.await, None);
    let deadline = s
        .shared(async |tx| goals::todo_wait(tx, card, SystemTime::now()).await)
        .await;
    assert!(deadline.is_err());
    assert_eq!(resume_cards(&s, goal).await, [card]);
    assert_eq!(goal_state(&s, goal).await, "stopped");
}

#[tokio::test]
async fn each_stop_has_one_card_and_an_earlier_one_resumes_no_later_stop() {
    let (db, s, goal, _) = stopped_setup("resume_stops").await;
    let first = ask(&s, goal).await;
    assert_eq!(ask(&s, goal).await, first);
    assert_eq!(resume_cards(&s, goal).await, [first]);

    resume(&s, goal).await;
    assert!(shared(&s, async |tx| goals::goal_stop(tx, goal, "again").await).await);
    let second = ask(&s, goal).await;
    assert_ne!(second, first);
    let m = keyed(vec![]);
    let core = owner_core(&db, &m, "resume-stops", false);
    let late = tap(&core, first, "approve", Some(OWNER_ADDRESS)).await;
    assert_eq!(code(&late), (409, Some("not_open")));
    assert_eq!(goal_state(&s, goal).await, "stopped");
    assert_eq!(resume_cards(&s, goal).await, [second]);
}

#[tokio::test]
async fn the_card_closes_when_the_goal_goes_on_without_it() {
    let (db, s) = store("resume_elsewhere").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Find chair vendors", "do it well", &[]).await;
    assert!(shared(&s, async |tx| goals::goal_stop(tx, goal, "enough").await).await);
    let card = ask(&s, goal).await;
    resume(&s, goal).await;
    assert_eq!(ended(&s, card).await, ("core".to_owned(), None));
    assert!(recorded(&s, card).await.is_empty());

    let marked = shared(&s, async |tx| goals::goal_done_by_person(tx, goal).await).await;
    assert_eq!(marked, Marked::Done);
    let m = keyed(vec![]);
    let core = owner_core(&db, &m, "resume-elsewhere", false);
    let late = tap(&core, card, "approve", Some(OWNER_ADDRESS)).await;
    assert_eq!(code(&late), (409, Some("not_open")));
    assert_eq!(goal_state(&s, goal).await, "done");
}

#[tokio::test]
async fn a_stop_that_commits_before_a_waiting_tap_keeps_the_goal_stopped() {
    let (db, s, goal, _) = stopped_setup("resume_race").await;
    let card = ask(&s, goal).await;
    let m = keyed(vec![]);
    let core = owner_core(&db, &m, "resume-race", false);
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let lock = "SELECT pg_advisory_lock(hashtextextended('public.events', 0))";
    let unlock = "SELECT pg_advisory_unlock(hashtextextended('public.events', 0))";
    let blocked = "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid))
        AND pid NOT IN (SELECT pid FROM pg_stat_activity WHERE query LIKE '%/* dispatch */%' OR query LIKE '%/* activity */%'))";
    owner.execute(lock, &[]).await.unwrap();
    let stop = async {
        until("the tap did not wait for the writer", async || {
            owner.query_one(blocked, &[]).await.unwrap().get(0)
        })
        .await;
        let sql = "UPDATE goals.goals SET state_at = clock_timestamp() WHERE goal_id = $1";
        owner.execute(sql, &[&goal.0]).await.unwrap();
        owner.execute(unlock, &[]).await.unwrap();
    };
    let ((status, said), ()) = tokio::join!(tap(&core, card, "approve", Some(OWNER_ADDRESS)), stop);
    assert_eq!(status, 200, "{said}");
    assert_eq!(goal_state(&s, goal).await, "stopped");
    let line: String = q1(
        &s,
        "SELECT line FROM goals.todos WHERE todo_id = $1",
        &[&card.0],
    )
    .await;
    assert!(line.contains("an earlier stop"), "{line}");
}

#[tokio::test]
async fn an_approval_after_the_goals_grounds_are_gone_says_why_it_stays_stopped() {
    let (db, s, goal, _) = stopped_setup("resume_grounds").await;
    let card = ask(&s, goal).await;
    // Outside goals run only while outside notices are accepted, which the default settings do not do.
    let grounds = "INSERT INTO public.intake_goal_grounds (goal_id, source, sender, matched_rule, strength, rule_version)
        VALUES ($1, 'outside', 'ops@example.com', 'invoices', 'explicit', 'v1')";
    exec(&s, grounds, &[&goal.0]).await;
    let m = keyed(vec![]);
    let core = owner_core(&db, &m, "resume-grounds", false);
    let (status, said) = tap(&core, card, "approve", Some(OWNER_ADDRESS)).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(goal_state(&s, goal).await, "stopped");
    let line = item(&core, card.0).await["line"].to_string();
    assert!(line.contains("no longer auto"), "{line}");
    assert_eq!(recorded(&s, card).await, person("approve"));
}
