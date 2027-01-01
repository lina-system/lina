// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::thread;
use std::time::Duration;

use lina_api::Config;
use lina_api::backend::*;
use lina_api::json::Json;

use crate::common::*;

#[test]
fn a_message_sent_many_times_gets_one_run_and_one_answer_even_after_a_restart() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let id = Uuid::random().unwrap();
    let host = Host::start(&store, &script);
    let talks: Vec<_> = thread::scope(|scope| {
        let send = || scope.spawn(|| host.talk(id, "hello", None));
        let threads: Vec<_> = (0..8).map(|_| send()).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let answered = talks.iter().filter(|talk| talk.answer.is_some()).count();
    assert_eq!(answered, 1);
    let repeats = talks
        .iter()
        .filter(|talk| talk.delivery.as_deref() == Some("duplicate"));
    assert_eq!(repeats.count(), 7);
    assert_eq!(
        host.talk(id, "other words", None).refused,
        Some((409, "id_in_use".into()))
    );
    drop(host);

    let host = Host::start(&store, &script);
    let again = host.talk(id, "hello", None);
    assert_eq!(again.events, ["talk.started", "done"]);
    assert_eq!(again.delivery.as_deref(), Some("duplicate"));
    assert_eq!(host.answers(), ["re: hello"]);
    script.with(|state| assert_eq!(state.runs, ["hello"]));
}

#[test]
fn a_runtime_that_replays_its_log_adds_nothing_to_the_reply() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (_, talk) = host.say("replay");
    assert_eq!(talk.deltas, ["one ", "two"]);
    assert_eq!(talk.answer.as_deref(), Some("one two"));
    assert_eq!(
        talk.events,
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
}

#[test]
fn a_stopped_reply_runs_until_its_work_has_ended_and_the_next_one_waits() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.hold_shut = true);
    let host = Host::start(&store, &script);
    let id = Uuid::random().unwrap();
    thread::scope(|scope| {
        let held = scope.spawn(|| host.talk(id, "hold", None).events);
        script.until(|state| state.running == 1);
        // A stop for another message must not end this one.
        let other = message_id(Uuid::random().unwrap());
        assert_eq!(host.client.stop("lina", &other).unwrap().status, 204);
        assert_eq!(
            host.client.stop("lina", &message_id(id)).unwrap().status,
            204
        );
        thread::sleep(Duration::from_millis(50));
        assert_eq!(host.state("hold"), "running");
        assert!(!held.is_finished());

        let next = scope.spawn(|| host.say("next").1);
        // The stopped message, what was written for it, and this one.
        eventually(|| host.history().len() == 3);
        assert_eq!(host.state("next"), "queued");
        script.with(|state| state.hold_shut = false);
        let events = held.join().unwrap();
        assert_eq!(events[events.len() - 2..], ["run.cancelled", "done"]);
        let next = next.join().unwrap();
        assert_eq!(next.delivery.as_deref(), Some("queued"));
        assert_eq!(next.answer.as_deref(), Some("re: next"));
    });
    assert_eq!(host.state("hold"), "interrupted");
    assert_eq!(host.answers(), ["a part", "re: next"]);
    script.with(|state| assert_eq!(state.most_running, 1));
}

#[test]
fn a_correction_removes_the_old_answer_and_only_the_latest_message_takes_one() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (first, _) = host.say("dinner for two");
    let fixed = Uuid::random().unwrap();
    let talk = host.talk(fixed, "dinner for three", Some(first));
    assert_eq!(talk.answer.as_deref(), Some("re: dinner for three"));
    assert_eq!(host.answers(), ["re: dinner for three"]);
    script.with(|state| {
        let replaced = Exchange {
            request_id: first,
            request: "dinner for two".into(),
            answer: None,
            stopped: false,
        };
        assert_eq!(state.asks.last().unwrap().earlier, [replaced]);
    });
    // The repeat of an accepted correction is a duplicate and not a late edit.
    let again = host.talk(fixed, "dinner for three", Some(first));
    assert_eq!(again.delivery.as_deref(), Some("duplicate"));
    let late = host.talk(Uuid::random().unwrap(), "late", Some(first));
    assert_eq!(late.refused, Some((409, "not_latest".into())));
    let lost = host.talk(Uuid::random().unwrap(), "x", Some(Uuid::random().unwrap()));
    assert_eq!(lost.refused, Some((404, "unknown_message".into())));

    let id = Uuid::random().unwrap();
    thread::scope(|scope| {
        let held = scope.spawn(|| host.talk(id, "hold", None));
        script.until(|state| state.running == 1);
        let talk = host.talk(Uuid::random().unwrap(), "go", Some(id));
        assert_eq!(talk.answer.as_deref(), Some("re: go"));
        assert_eq!(held.join().unwrap().answer, None);
    });
    assert_eq!(host.answers(), ["re: dinner for three", "re: go"]);
}

#[test]
fn a_reply_cut_off_by_a_restart_is_interrupted_and_not_run_again() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let id = Uuid::random().unwrap();
    thread::scope(|scope| {
        let held = scope.spawn(|| host.talk(id, "hold", None).fault);
        script.until(|state| state.running == 1);
        // The next core takes the journal over while this one still runs.
        let next = Host::start(&store, &script);
        assert_eq!(next.state("hold"), "interrupted");
        let again = next.talk(id, "hold", None);
        assert_eq!(again.delivery.as_deref(), Some("duplicate"));
        // The old core cannot write a second outcome, and says so.
        host.client.stop("lina", &message_id(id)).unwrap();
        assert_eq!(held.join().unwrap().as_deref(), Some("dependency_down"));
        assert_eq!(host.get("/health/ready").code(), Some("dependency_down"));
        assert_eq!(next.answers(), [""; 0]);
    });
    script.with(|state| assert_eq!(state.runs, ["hold"]));
}

#[test]
fn a_failed_reply_names_its_class_and_a_slow_one_times_out() {
    let script = Script::default();
    let config = Config {
        reply_limit: Duration::from_millis(300),
        ..config()
    };
    let host = Host::open(MemoryStore::default(), &script, config);
    eventually(|| host.get("/health/ready").status == 200);
    for (text, fault) in [
        ("refused", "refused"),
        ("transient", "transient"),
        ("down", "dependency_down"),
        ("unknown", "outcome_unknown"),
        ("hold", "transient"),
        ("survives", "outcome_unknown"),
    ] {
        let (_, talk) = host.say(text);
        assert_eq!(talk.fault.as_deref(), Some(fault), "{text}");
        assert_eq!(talk.answer, None);
        assert_eq!(host.state(text), "failed");
    }
    assert_eq!(host.say("hello").1.answer.as_deref(), Some("re: hello"));
}

#[test]
fn an_answer_stands_when_its_plan_cannot() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    for (text, said, why) in [
        // Its plan has an empty message.
        (
            "send",
            "I need your approval.",
            "a message to team: it is empty or has no step of its own",
        ),
        // It names a goal that waits for no plan.
        (
            "refuse",
            "I started on it.",
            "the goal does not wait for a plan",
        ),
        // Its plan has no step, so nothing could ever show that it is done.
        ("nothing", "I started on it.", "the plan has no steps"),
    ] {
        let (_, talk) = host.say(text);
        let whole = format!("{said}\n\nNone of the work in this reply was started:\n- {why}");
        assert_eq!((talk.fault, talk.answer), (None, Some(whole)), "{text}");
    }
    let goals = host.client.items("kind=goal").unwrap().body;
    assert!(goals.get("items").unwrap().list().is_empty());
    assert!(host.open_cards().is_empty());
}

#[test]
fn a_correction_without_a_plan_that_fits_does_not_stop_its_goal() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (old, _) = host.say("send old words");
    let talk = host.talk(Uuid::random().unwrap(), "send", Some(old));
    assert_eq!(talk.fault.as_deref(), Some("refused"));
    assert_ne!(host.goal().0, "stopped");
    assert!(host.open_cards().is_empty());
}

#[test]
fn a_correction_needs_a_message_of_this_agent_and_words_and_holds_after_a_restart() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (first, _) = host.say("dinner at six");
    let before = host.history();
    let correct = |agent: &str, message: &str, parts: &str| {
        let id = Uuid::random().unwrap();
        let body = Json::parse(&format!(r#"{{"id":"{id}","parts":{parts}}}"#)).unwrap();
        let path = format!("/api/lina/agents/{agent}/talk/messages/{message}/correct");
        let answer = host.client.call("POST", &path, Some(&body)).unwrap();
        (answer.status, answer.code().unwrap().to_owned())
    };
    let (mine, words) = (message_id(first), r#"[{"type":"text","text":"at seven"}]"#);
    let hex = first.simple();
    for other in [
        format!("agent:other:{hex}"),
        format!("agent:lina2:{hex}"),
        hex.clone(),
        message_id(Uuid::NIL),
    ] {
        let unknown = (404, "unknown_message".to_owned());
        assert_eq!(correct("lina", &other, words), unknown, "{other}");
    }
    let unknown = (404, "unknown_agent".to_owned());
    assert_eq!(correct("other", &mine, words), unknown);
    for empty in [
        "[]",
        r#"[{"type":"text","text":""}]"#,
        r#"[{"type":"text","text":" \n\t"}]"#,
    ] {
        let refused = correct("lina", &mine, empty);
        assert_eq!(refused, (400, "invalid_talk_body".into()), "{empty}");
    }
    assert_eq!(host.history(), before, "nothing of it was taken");
    script.with(|state| assert_eq!(state.runs.len(), 1));

    let fixed = Uuid::random().unwrap();
    let words = "저녁은 7시, `let t = 19;` 그대로";
    host.talk(fixed, words, Some(first));
    let after = host.history();
    assert_eq!(host.answers(), [format!("re: {words}")]);
    drop(host);
    let again = Host::start(&store, &script);
    assert_eq!(again.history(), after);
    let repeat = again.talk(fixed, words, Some(first));
    assert_eq!(repeat.delivery.as_deref(), Some("duplicate"));
}
