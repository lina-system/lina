// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What stays true while replies are stopped, corrected and followed by others, how work
//! completes its goal, and what may not leave the core.

use std::thread;
use std::time::{Duration, Instant};

use lina_api::backend::*;
use lina_api::json::Json;
use lina_api::{Config, Secrets};

use crate::common::*;
use crate::nodes::open;

const LEASE: Duration = Duration::from_secs(15);

impl Host {
    /// The id and the state of every goal.
    fn goals(&self) -> Vec<(String, String)> {
        let items = self.client.items("kind=goal").unwrap().body;
        let field = |item: &Json, name| item.text_at(&[name]).unwrap().to_owned();
        let items = items.get("items").unwrap().list().iter();
        items
            .map(|item| (field(item, "id"), field(item, "state")))
            .collect()
    }

    fn work(&self, result: &str) {
        let held = self.offer("a").unwrap();
        self.begin("a", &held);
        assert_eq!(self.end("a", &held, "0", result).0, 204);
    }
}

#[test]
fn finished_work_that_is_verified_and_accepted_completes_its_goal() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, LEASE);
    host.say("work sort the photos");
    host.work("42 photos");
    let done = ("done".to_owned(), Json::Int(1), Json::Int(1));
    eventually(|| host.goal() == done);
    drop(host);
    let host = open(&store, &script, LEASE);
    assert_eq!(host.goal(), done);
}

#[test]
fn a_reported_success_alone_never_completes_a_goal() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, LEASE);
    let shown = |state: &str, verified| (state.to_owned(), Json::Int(verified), Json::Int(1));

    script.with(|state| state.proofs = [Ok(Evidence::Missing)].into());
    host.say("work without a trace");
    host.work("done, trust me");
    eventually(|| host.goal() == shown("stuck", 0));
    script.with(|state| {
        assert_eq!(state.judged, 0, "there is nothing to judge");
        let [StepResult::Job { report, brief, .. }] = &state.checked[0].results[..] else {
            panic!("one job");
        };
        assert_eq!((&**report, &**brief), ("done, trust me", "without a trace"));
    });

    // A check that could not be made says nothing and is made again.
    script.with(|state| {
        state.proofs = [Err(fault(FaultKind::Transient))].into();
        state.judgments = [Ok(false)].into();
    });
    host.say("work on the wrong thing");
    host.work("the wrong thing");
    eventually(|| host.goal() == shown("stuck", 1));
    script.with(|state| assert_eq!((state.checked.len(), state.judged), (3, 1)));
    drop(host);
    let host = open(&store, &script, LEASE);
    let states: Vec<_> = host.goals().into_iter().map(|(_, state)| state).collect();
    assert_eq!(states, ["stuck", "stuck"], "both answers were recorded");
}

#[test]
fn research_completes_its_goal_only_when_its_sources_are_verified() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let shown = |state: &str, verified| (state.to_owned(), Json::Int(verified), Json::Int(1));
    script.with(|state| state.proofs = [Ok(Evidence::Missing)].into());
    host.say("research https://a.example/ it opens at nine");
    eventually(|| host.goal() == shown("stuck", 0));
    script.with(|state| {
        assert_eq!(state.judged, 0, "there is nothing to judge");
        let [StepResult::Research(research)] = &state.checked[0].results[..] else {
            panic!("one research");
        };
        assert_eq!(research.sources, ["https://a.example/"]);
        assert_eq!(research.report, "it opens at nine");
    });
    host.say("research https://b.example/ it closes at six");
    eventually(|| host.goal() == shown("done", 1));
    drop(host);
    let host = Host::start(&store, &script);
    let states: Vec<_> = host.goals().into_iter().map(|(_, state)| state).collect();
    assert_eq!(states, ["done", "stuck"]);
}

#[test]
fn the_receipt_of_a_mail_does_not_prove_the_research_behind_it() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.proofs = [Ok(Evidence::Missing)].into());
    let host = Host::start(&store, &script);
    host.say("tell it opens at nine");
    host.answer(&host.open_cards()[0], "approve");
    eventually(|| host.goal().0 == "stuck");
    script.with(|state| assert_eq!((state.checked.len(), state.judged), (1, 0)));
}

#[test]
fn a_corrected_goal_does_not_wait_for_the_retry_of_its_old_result() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let failed = || Err(fault(FaultKind::Transient));
    script.with(|state| state.proofs = [failed(), failed(), failed()].into());
    let host = open(&store, &script, LEASE);
    let (old, _) = host.say("work on the draft");
    host.work("the draft");
    script.until(|state| state.checked.len() == 3);
    // The old result would be checked again in four seconds.
    let start = Instant::now();
    host.talk(Uuid::random().unwrap(), "work on the final", Some(old));
    host.work("the final");
    eventually(|| host.goal().0 == "done");
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn a_receipt_does_not_prove_what_a_node_did_in_the_same_goal() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.proofs = [Ok(Evidence::Missing)].into());
    let host = open(&store, &script, LEASE);
    host.say("both the report");
    host.work("written");
    host.answer(&host.open_cards()[0], "approve");
    let half = ("stuck".to_owned(), Json::Int(1), Json::Int(2));
    eventually(|| host.goal() == half);
}

#[test]
fn a_stopped_reply_keeps_what_was_written_also_when_the_next_message_comes_at_once() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.hold_shut = true);
    let host = Host::start(&store, &script);
    let id = Uuid::random().unwrap();
    thread::scope(|scope| {
        scope.spawn(|| host.talk(id, "hold", None));
        script.until(|state| state.running == 1);
        eventually(|| {
            let history = host.client.history("lina").unwrap().body;
            history
                .get("reply")
                .is_some_and(|reply| reply.list()[0].text_at(&["content"]) == Some("a "))
        });
        host.client.stop("lina", &message_id(id)).unwrap();
        // Before the runtime has let go of the stopped reply.
        let next = scope.spawn(|| host.say("next").1);
        eventually(|| host.history().iter().any(|(_, state, _)| state == "queued"));
        script.with(|state| state.hold_shut = false);
        assert_eq!(next.join().unwrap().answer.as_deref(), Some("re: next"));
    });
    assert_eq!(host.answers(), ["a part", "re: next"]);
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(host.answers(), ["a part", "re: next"]);
    assert_eq!(host.state("hold"), "interrupted");
}

#[test]
fn a_correction_changes_the_goal_and_does_not_open_a_second_one() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, LEASE);
    let (old, _) = host.say("work on the draft");
    let goal = host.goals().remove(0).0;
    let stale = host.offer("a").unwrap();
    host.begin("a", &stale);
    host.talk(Uuid::random().unwrap(), "work on the final", Some(old));
    let goals = host.goals();
    assert_eq!(goals.len(), 1, "{goals:?}");
    assert_eq!(goals[0].0, goal);
    assert_eq!(host.end("a", &stale, "0", "the draft").0, 409);
    let held = host.offer("a").unwrap();
    let given = host.begin("a", &held);
    assert_eq!(given.text_at(&["run", "brief"]), Some("on the final"));
}

#[test]
fn a_rejected_send_no_longer_holds_up_the_goal_once_the_request_is_corrected() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (old, _) = host.say("send too early");
    host.answer(&host.open_cards()[0], "reject");
    host.talk(Uuid::random().unwrap(), "send at nine", Some(old));
    assert_eq!(host.goals().len(), 1);
    assert_eq!(host.goal().0, "waiting");
    host.answer(&host.open_cards()[0], "approve");
    eventually(|| host.goal().0 == "done");
    script.with(|state| assert_eq!(state.sends[0].body, "at nine"));
}

#[test]
fn an_unrelated_message_does_not_end_a_goal_whose_correction_waits_for_its_reply() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, LEASE);
    let (old, _) = host.say("work on the draft");
    let correction = Uuid::random().unwrap();
    thread::scope(|scope| {
        scope.spawn(|| host.talk(correction, "hold", Some(old)));
        script.until(|state| state.running == 1);
        host.say("what time is it?");
    });
    for host in [&host, &open(&store, &script, LEASE)] {
        let [(_, state)] = &host.goals()[..] else {
            panic!("one goal");
        };
        assert_ne!(state, "stopped");
        assert!(
            host.offer("a").is_none(),
            "nothing runs for the old request"
        );
    }
}

#[test]
fn a_later_reply_can_bring_the_plan_of_a_correction_that_got_none() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, LEASE);
    let (old, _) = host.say("work on the draft");
    let goal = host.goals().remove(0).0;
    let correction = Uuid::random().unwrap();
    thread::scope(|scope| {
        scope.spawn(|| host.talk(correction, "hold the final", Some(old)));
        script.until(|state| state.running == 1);
        host.client.stop("lina", &message_id(correction)).unwrap();
    });
    assert_eq!(host.goals(), [(goal.clone(), "stuck".to_owned())]);
    host.say("work on the final");
    script.with(|state| {
        let ask = state.asks.last().unwrap();
        assert_eq!(ask.corrected[0].request, "work on the draft");
        assert_eq!(ask.earlier[1].answer.as_deref(), Some("a part"));
        assert!(ask.earlier[1].stopped);
    });
    assert_eq!(host.goals(), [(goal, "not_started".to_owned())]);
    host.work("the final");
    eventually(|| host.goals()[0].1 == "done");
}

#[test]
fn the_next_reply_knows_the_reports_and_the_messages_it_asked_for() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let channels = MemoryChannels::default();
    let config = Config {
        nodes: vec![lina_api::NodeAccess {
            id: "a".into(),
            token: "a-token".into(),
        }],
        ..Config::default()
    };
    let host = Host::with_channels(store, &channels, &script, config);
    eventually(|| host.get("/health/ready").status == 200);
    let batch = r#"{"type":"batch","version":1,"source":"example/owner"}
{"type":"message","room":"family","native_id":"1","author":{"id":"mina"},"timestamp_us":1700000000000000,"body":"dinner at seven"}
{"type":"message","room":"team","native_id":"2","author":{"id":"joe"},"timestamp_us":1700000060000000,"body":"team dinner"}
{"type":"status","status":"partial","code":"unavailable"}"#;
    let post = |path: &str, body: &str| {
        let answer = host.raw(&format!(
            "POST /api/lina/channels/{path} HTTP/1.1\r\nX-Lina-Token: {TOKEN}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    };
    post("batches?source=example%2Fowner", batch);
    post("exclude", r#"{"source":"example/owner","room":"family"}"#);
    host.say("work sort the photos");
    host.work("42 photos");
    host.say("who wrote about dinner");
    script.with(|state| {
        let ask = state.asks.last().unwrap();
        let [report] = &ask.reports[..] else {
            panic!("one report");
        };
        assert_eq!(report.after, 1);
        assert!(report.text.ends_with("42 photos"));
        let found = ask.found.as_ref().unwrap().as_ref().unwrap();
        let bodies: Vec<_> = found.messages.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, ["team dinner"], "the family room is excluded");
        assert_eq!(found.incomplete.len(), 1);
    });
    host.say("thanks");
    script.with(|state| assert_eq!(state.asks.last().unwrap().found, None));
}

#[test]
fn nothing_the_core_answers_shows_a_registered_or_well_known_secret() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, LEASE);
    let key = format!("ghp_{}", "a1".repeat(18));
    // Both are known to the core itself: one by its form, one because it is the core's own.
    let (_, talk) = host.say(&format!("use {key} and {TOKEN} now"));
    let answer = talk.answer.unwrap();
    assert_eq!(answer, "re: use [redacted] and [redacted] now");
    host.say(&format!("send {key}"));
    host.say("work quietly");
    host.work(&format!("the token is {TOKEN}, password: {key}"));
    for path in ["/api/lina/agents/lina/talk", "/api/lina/goals/items"] {
        let shown = host.get(path).body.to_string();
        assert!(shown.contains("[redacted]"), "{path}");
        for secret in [&*key, TOKEN] {
            assert!(!shown.contains(secret), "{path}: {shown}");
        }
    }
    let claim = || {
        let answer = host.raw(&format!(
            "POST /api/lina/telegram/outbox/claim HTTP/1.1\r\nX-Lina-Token: {TOKEN}\r\nX-Lina-Client: telegram\r\nContent-Length: 9\r\n\r\n{{\"bot\":7}}"
        ));
        answer.split_once("\r\n\r\n").unwrap().1.to_owned()
    };
    for what in ["the card", "the report"] {
        let sent = claim();
        assert!(sent.contains("[redacted]"), "{what}: {sent}");
        assert!(
            !sent.contains(&key) && !sent.contains(TOKEN),
            "{what}: {sent}"
        );
    }
}

#[test]
fn a_secret_that_only_the_host_knows_is_masked_too() {
    let config = Config {
        secrets: Secrets::new(["correct horse".into()]),
        ..Config::default()
    };
    let host = Host::open(MemoryStore::default(), &Script::default(), config);
    eventually(|| host.get("/health/ready").status == 200);
    let (_, talk) = host.say("the word is correct horse");
    assert_eq!(talk.answer.as_deref(), Some("re: the word is [redacted]"));
}
