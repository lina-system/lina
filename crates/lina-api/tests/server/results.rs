// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What stays true while replies are stopped, corrected and followed by others, how work
//! completes its goal, and what may not leave the core.

use std::thread;
use std::time::Duration;

use lina_api::backend::*;
use lina_api::json::Json;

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
                .is_some_and(|reply| reply.list()[0].text_at(&["content"]) == Some("part"))
        });
        host.client.stop("lina", &message_id(id)).unwrap();
        // Before the runtime has let go of the stopped reply.
        let next = scope.spawn(|| host.say("next").1);
        eventually(|| host.state("next") == "queued");
        script.with(|state| state.hold_shut = false);
        assert_eq!(next.join().unwrap().answer.as_deref(), Some("re: next"));
    });
    assert_eq!(host.answers(), ["part", "re: next"]);
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(host.answers(), ["part", "re: next"]);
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
