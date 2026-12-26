//! A known model reset gives an unanswered app message one opportunity (lina#1664).

use super::*;
use lina_core::scheduler::tick::tick;
use std::time::SystemTime;

async fn deadline(db: &Database) -> SystemTime {
    db_one(db, "SELECT resets_at FROM talk.turns ORDER BY seq LIMIT 1").await
}

#[tokio::test]
async fn exhausted_retries_wake_once_at_reset() {
    let (db, m, core, frames) = ask(
        "talk_reset_due",
        rs! { Reply::Busy(0), Reply::Busy(0), Reply::Limited(3600) },
        "Which train?",
    )
    .await;
    assert_eq!(f0(&frames, "error")["cause"], "limit");
    assert_eq!(m.requests().len(), 3);
    drop(core);
    let clock = deadline(&db).await;
    let s = store(&db).await;
    let before = clock - Duration::from_micros(1);
    assert!(tick(&s, before.into()).await.turns.is_empty());
    assert_eq!(m.requests().len(), 3);
    assert_eq!(tick(&s, clock.into()).await.turns.len(), 1);
    assert!(tick(&s, clock.into()).await.turns.is_empty());
}

#[tokio::test]
async fn stop_during_limit_survives_restart_and_cancels_carry() {
    let (db, m, core, _) = ask(
        "talk_reset_stop",
        rs! { Reply::Limited(3600), says("Fine.") },
        "Which train?",
    )
    .await;
    let before = hist(&core).await;
    let id = vs(&before["messages"][0], "id");
    assert_eq!(before["awaiting_reset"], id);
    let response = client()
        .post(format!("{}/alpha/talk/stop", core.agents))
        .query(&[("message_id", id)])
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204);
    drop(core);
    let core = Core::start(&db, &m);
    let after = hist(&core).await;
    assert!(after.get("awaiting_reset").is_none());
    assert_eq!(after["messages"][0]["state"], "interrupted");
    assert!(
        tick(&store(&db).await, deadline(&db).await.into())
            .await
            .turns
            .is_empty()
    );
    done(&say(&core, "Something else.").await);
    lacks! { &told(&m, 1); "> Which train?" };
}

const DUE: &str = "UPDATE talk.turns SET resets_at = to_timestamp(1) WHERE cause = 'limit'";

#[tokio::test]
async fn stop_targets_the_original_message_during_the_reply() {
    let (db, m, core, first) = ask(
        "talk_reset_active_stop",
        rs! { Reply::Limited(3600), Reply::Hold(vec!["Starting".into()]) },
        "Which train?",
    )
    .await;
    drop(core);
    let changes = "SELECT count(*) FROM public.events WHERE source = 'talk' AND kind = 'message' AND id = 'alpha'";
    let before: i64 = db_one(&db, changes).await;
    db_batch(&db, DUE).await;
    let core = Core::start(&db, &m);
    until_requests(&m, 2).await;
    let id = vs(&first[0].data, "message_id");
    assert_eq!(db_one::<i64>(&db, changes).await, before + 1);
    let history = hist(&core).await;
    assert_eq!(history["messages"][0]["id"], id);
    assert_eq!(history["messages"][0]["state"], "running");
    let response = client()
        .post(format!("{}/alpha/talk/stop", core.agents))
        .query(&[("message_id", id)])
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204);
    tokio::time::timeout(Duration::from_secs(10), settled(&db, &m, 2))
        .await
        .expect("the original message must stop its reset reply");
    assert_eq!(turns(&db).await, ["failed", "interrupted"]);
}

#[tokio::test]
async fn restart_answers_once_and_keeps_the_hold_as_context() {
    let (db, m, core, _) = ask(
        "talk_reset_restart",
        rs! { Reply::Limited(3600), says("The express.") },
        "Which train? Do not book.",
    )
    .await;
    drop(core);
    db_batch(&db, DUE).await;
    let core = Core::start(&db, &m);
    settled(&db, &m, 2).await;
    let h = hist(&core).await;
    assert_eq!(said(&h).len(), 2);
    assert_eq!(h["messages"][0]["state"], "complete");
    assert!(h["messages"][0].get("cause").is_none());
    assert_eq!(h["messages"][1]["content"], "The express.");
    has! { &told(&m, 1); LABEL, "not new instructions", "> Which train? Do not book.", "Respect all holds" };
    let s = store(&db).await;
    assert!(tick(&s, SystemTime::now().into()).await.turns.is_empty());
    assert_eq!(m.requests().len(), 2);
}

#[tokio::test]
async fn the_wake_answers_on_the_settings_of_that_moment() {
    let (db, m, core, _) = ask(
        "talk_reset_settings",
        rs! { Reply::Limited(3600), says("The express."), says("At noon.") },
        "Which train?",
    )
    .await;
    drop(core);
    db_batch(
        &db,
        "UPDATE world.agents SET model = 'model-b', reasoning_effort = 'high' WHERE agent_id = 'alpha'",
    )
    .await;
    db_batch(&db, DUE).await;
    let core = Core::start(&db, &m);
    settled(&db, &m, 2).await;
    let h = hist(&core).await;
    assert_eq!(h["messages"][0]["state"], "complete");
    assert_eq!(h["messages"][1]["content"], "The express.");
    done(&say(&core, "When?").await);
    let asked: Vec<_> = m
        .requests()
        .iter()
        .map(|r| {
            let body = &r.body;
            (
                vs(body, "model").to_owned(),
                vs(body, "reasoning_effort").to_owned(),
            )
        })
        .collect();
    let new = ("model-b".to_owned(), "high".to_owned());
    assert_ne!(asked[0], new);
    assert_eq!(asked[1..], [new.clone(), new]);
}

#[tokio::test]
async fn second_failure_is_visible_and_waits_for_the_person() {
    let (db, m, core, _) = ask(
        "talk_reset_again",
        rs! { Reply::Limited(3600), Reply::Busy(0), says("The express.") },
        "Which train?",
    )
    .await;
    drop(core);
    db_batch(&db, DUE).await;
    let core = Core::start(&db, &m);
    settled(&db, &m, 2).await;
    let h = hist(&core).await;
    assert_eq!(said(&h).len(), 1);
    assert_eq!(h["messages"][0]["cause"], "unreachable");
    assert!(h["messages"][0].get("resets_at").is_none());
    let s = store(&db).await;
    assert!(tick(&s, SystemTime::now().into()).await.turns.is_empty());
    done(&say(&core, "Try again.").await);
    lacks! { &told(&m, 2); "> Which train?" };
    assert_eq!(m.requests().len(), 3);
}

/// The wake of the reset fails before its engine starts. The message is still owed once, unless the person stops it.
#[tokio::test]
async fn a_reset_wake_that_never_starts_still_owes_the_message_until_a_stop() {
    use std::os::unix::fs::PermissionsExt as _;
    for (name, stopped, targeted) in [
        ("talk_reset_no_engine", false, false),
        ("talk_reset_no_engine_stop", true, false),
        ("talk_reset_no_engine_stop_one", true, true),
    ] {
        let db = alpha_db(name);
        let m = Magpie::start(rs! { Reply::Limited(3600), says("Done.") });
        let script = crate::safe_retry::engine_wrapper(name);
        let args = ["--engine", script.to_str().unwrap()];
        let core = Core::start_with_args(&db, &m, &args);
        let limited = say(&core, "Which train?").await;
        let id = vs(&limited[0].data, "message_id");
        drop(core);
        db_batch(&db, DUE).await;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
        let core = Core::start_with_args(&db, &m, &args);
        until("the wake to fail", || async {
            (turns(&db).await == ["failed", "failed"]).then_some(())
        })
        .await;
        settled(&db, &m, 1).await;
        if stopped {
            let mut request = client()
                .post(format!("{}/alpha/talk/stop", core.agents))
                .header("x-lina-token", TOKEN);
            if targeted {
                request = request.query(&[("message_id", id)]);
            }
            assert_eq!(request.send().await.unwrap().status(), 204);
            assert_eq!(hist(&core).await["messages"][0]["state"], "interrupted");
        }
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        done(&say(&core, "Something else.").await);
        let next = told(&m, 1);
        assert_eq!(
            next.matches("> Which train?").count(),
            usize::from(!stopped),
            "{name}"
        );
    }
}

/// The wake of the reset never started, so the turn that answers the message later may promise more, as any other may.
#[tokio::test]
async fn a_promise_after_a_reset_wake_that_never_started_is_followed() {
    use chrono::{DateTime, TimeDelta, Utc};
    use lina_core::scheduler::{RoutineChange, cron};
    use std::os::unix::fs::PermissionsExt as _;
    let name = "talk_reset_no_engine_rest";
    let db = alpha_db(name);
    db_batch(&db, FEELING_LIVE).await;
    let m = promising(rs! {
        Reply::Limited(3600),
        says("Good morning."),
        says("Give me a moment."),
        says("The express."),
    });
    let script = crate::safe_retry::engine_wrapper(name);
    let args = ["--engine", script.to_str().unwrap()];
    let core = Core::start_with_args(&db, &m, &args);
    say(&core, "Which train?").await;
    drop(core);
    db_batch(&db, DUE).await;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
    let core = Core::start_with_args(&db, &m, &args);
    until("the wake to fail", || async {
        (turns(&db).await == ["failed", "failed"]).then_some(())
    })
    .await;
    drop(core);
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    // Only the end of a routine opens a turn for the message without a new one of the person, which would carry it itself.
    let routine = RoutineChange {
        cron: Some("0 0 1 1 *"),
        zone: Some("UTC"),
        prompt: Some("Say good morning."),
        ..Default::default()
    };
    let long_due = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::days(3 * 366);
    cron::set(
        &store(&db).await,
        &AgentId::new("alpha"),
        "yearly",
        routine,
        long_due,
    )
    .await
    .unwrap()
    .unwrap();
    let _core = Core::start_with_args(&db, &m, &args);
    until("the rest of the reply", || async {
        (spoken(&db).await == ["Good morning.", "Give me a moment.", "The express."]).then_some(())
    })
    .await;
    assert_eq!(
        asked_for_more(&m),
        [json!({"message": "Which train?", "reply": "Give me a moment."})]
    );
}

#[tokio::test]
async fn newer_answer_or_superseding_message_consumes_the_wait() {
    for (name, message) in [
        ("talk_reset_answer", "I found it. The express."),
        ("talk_reset_replace", "Forget the train. Which bus?"),
    ] {
        let (db, m, core, _) = ask(
            name,
            rs! { Reply::Limited(3600), says("Understood.") },
            "Which train?",
        )
        .await;
        let s = store(&db).await;
        let at = deadline(&db).await;
        let other = client()
            .post(format!("{}/alpha/talk", core.agents))
            .header("x-lina-token", TOKEN)
            .header("x-lina-client", "mobile")
            .json(&typed(message))
            .send()
            .await
            .unwrap();
        done(&frames(&whole(other).await));
        assert!(tick(&s, at.into()).await.turns.is_empty());
        assert_eq!(m.requests().len(), 2);
        has! { &told(&m, 1); LABEL, message };
    }
}

#[tokio::test]
async fn new_message_during_the_wake_follows_it_in_conversation_order() {
    let (release, gate) = std::sync::mpsc::channel();
    let (db, m, core, _) = ask(
        "talk_reset_race",
        rs! { Reply::Limited(3600), Reply::Gated(vec!["The ".into(), "express.".into()], gate), says("At noon.") },
        "Which train?",
    )
    .await;
    drop(core);
    db_batch(&db, DUE).await;
    let core = Core::start(&db, &m);
    until_requests(&m, 2).await;
    let next = send(&core, "alpha", "When?").await;
    assert_eq!(m.requests().len(), 2);
    release.send(()).unwrap();
    let second = frames(&whole(next).await);
    ev_end(&second, "assistant.completed run.completed done");
    assert_eq!(turns(&db).await, ["failed", "complete", "complete"]);
    let h = hist(&core).await;
    assert_eq!(said(&h).len(), 4);
    assert_eq!(h["messages"][1]["content"], "The express.");
    assert_eq!(h["messages"][3]["content"], "At noon.");
    has! { &told(&m, 1); "> Which train?" };
    lacks! { &told(&m, 2); "> Which train?" };
    assert_eq!(m.requests().len(), 3);
}

#[tokio::test]
async fn no_wake_after_a_call_or_for_an_auth_or_payment_refusal() {
    for (name, replies) in [
        ("talk_reset_action", rs! { look(), Reply::Limited(3600) }),
        (
            "talk_reset_auth",
            rs! { Reply::Status(401, "Sign in".into()) },
        ),
        (
            "talk_reset_paid",
            rs! { Reply::Status(402, "Payment required".into()) },
        ),
        (
            "talk_reset_refusal",
            rs! { Reply::Status(403, "Refused".into()) },
        ),
    ] {
        let count = replies.len();
        let (db, m, _core, f) = ask(name, replies, "Look it up.").await;
        let at = if count == 2 {
            assert_eq!(f0(&f, "error")["cause"], "limit");
            deadline(&db).await
        } else {
            assert_eq!(f0(&f, "error")["cause"], "refused");
            SystemTime::now() + Duration::from_secs(7200)
        };
        assert!(tick(&store(&db).await, at.into()).await.turns.is_empty());
        assert_eq!(m.requests().len(), count);
    }
}
