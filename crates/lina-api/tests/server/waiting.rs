// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Messages before their reply begins: what one reply answers, and editing them meanwhile.

use std::thread::{self, ScopedJoinHandle, sleep};
use std::time::{Duration, Instant};

use lina_api::Config;
use lina_api::backend::*;
use lina_api::client::Response;
use lina_api::json::Json;

use crate::common::*;

const QUIET: Duration = Duration::from_millis(400);

fn slow(store: impl StoreBackend + 'static, script: &Script) -> Host {
    let config = Config {
        quiet: QUIET,
        ..config()
    };
    let host = Host::open(store, script, config);
    eventually(|| host.get("/health/ready").status == 200);
    host
}

fn id() -> Uuid {
    Uuid::random().unwrap()
}

/// Sends a message and returns once the core has it.
fn send<'scope>(
    scope: &'scope thread::Scope<'scope, '_>,
    host: &'scope Host,
    text: &'static str,
) -> (Uuid, ScopedJoinHandle<'scope, Talk>) {
    let id = id();
    let talk = scope.spawn(move || host.talk(id, text, None));
    eventually(|| of(host, id).is_some());
    (id, talk)
}

/// The message in the history.
fn of(host: &Host, id: Uuid) -> Option<Json> {
    let history = host.client.history("lina").unwrap().body;
    let messages = history.get("messages").unwrap().list().iter();
    let message = message_id(id);
    let mut messages = messages.filter(|m| m.text_at(&["id"]) == Some(&*message));
    messages.next().cloned()
}

fn field(host: &Host, id: Uuid, name: &str) -> Option<String> {
    of(host, id)?.get(name).map(Json::to_string)
}

fn edit(host: &Host, id: Uuid, act: &str, body: &str) -> Response {
    let path = format!(
        "/api/lina/agents/lina/talk/messages/{}/edit/{act}",
        message_id(id)
    );
    let body = Json::parse(body).unwrap();
    host.client.call("POST", &path, Some(&body)).unwrap()
}

fn save(edit: &str, text: &str) -> String {
    format!(r#"{{"edit_id":"{edit}","parts":[{{"type":"text","text":"{text}"}}]}}"#)
}

fn code(response: &Response) -> (u16, Option<&str>) {
    (response.status, response.code())
}

#[test]
fn three_messages_in_a_row_get_one_reply_that_has_them_in_order() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = slow(store.clone(), &script);
    thread::scope(|scope| {
        let (first, opener) = send(scope, &host, "book dinner");
        // It is there at once, although its reply waits.
        assert_eq!(host.state("book dinner"), "queued");
        sleep(QUIET / 2);
        let (_, second) = send(scope, &host, "on Friday");
        sleep(QUIET / 2);
        let (third, last) = send(scope, &host, "for two");
        script.with(|state| assert!(state.runs.is_empty()));

        let opener = opener.join().unwrap();
        let answer = "re: book dinner\non Friday\nfor two";
        assert_eq!(opener.answer.as_deref(), Some(answer));
        for joined in [second.join().unwrap(), last.join().unwrap()] {
            assert_eq!(joined.events, ["talk.started", "talk.started", "done"]);
            assert_eq!(joined.delivery.as_deref(), Some("steered"));
        }
        let opened = format!("{:?}", message_id(first));
        assert_eq!(field(&host, third, "steered_into"), Some(opened));
        assert_eq!(field(&host, first, "steered_into"), None);
        assert_eq!(field(&host, third, "turn_id"), Some(format!("\"{first}\"")));
        assert_eq!(host.state("for two"), "complete");
        assert_eq!(host.answers(), [answer]);
    });
    script.with(|state| assert_eq!(state.runs, ["book dinner\non Friday\nfor two"]));
    // What comes after the reply is a new request, and the whole replays as it was.
    host.say("thanks");
    script.with(|state| assert_eq!(state.asks[1].earlier.len(), 1));
    let history = host.history();
    drop(host);
    assert_eq!(slow(store, &script).history(), history);
}

#[test]
fn a_reply_begins_at_the_limit_while_messages_still_come() {
    let script = Script::default();
    let config = Config {
        quiet: Duration::from_secs(60),
        quiet_limit: QUIET,
        ..config()
    };
    let host = Host::open(MemoryStore::default(), &script, config);
    eventually(|| host.get("/health/ready").status == 200);
    let begun = Instant::now();
    assert_eq!(host.say("hello").1.answer.as_deref(), Some("re: hello"));
    assert!(begun.elapsed() >= QUIET);
}

#[test]
fn a_message_about_the_running_request_stops_the_reply_and_one_answer_covers_both() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    thread::scope(|scope| {
        let (first, opener) = send(scope, &host, "hold a table");
        script.until(|state| state.running == 1);
        script.with(|state| state.sort_shut = true);
        let (added, talk) = send(scope, &host, "also for three");
        // Kept and shown before anybody knows what it is about.
        assert_eq!(host.state("also for three"), "queued");
        assert_eq!(field(&host, added, "steered_into"), None);
        script.with(|state| state.sort_shut = false);

        let talk = talk.join().unwrap();
        assert_eq!(talk.events, ["talk.started", "talk.started", "done"]);
        assert_eq!(talk.delivery.as_deref(), Some("steered"));
        eventually(|| script.with(|state| state.runs.len() == 2));
        // The second run holds too, and has both messages.
        script.with(|state| {
            assert_eq!(state.runs[1], "hold a table\nalso for three");
            assert_eq!(
                state.asks.iter().map(|ask| ask.again).collect::<Vec<_>>(),
                [false, true]
            );
            assert!(state.asks[1].earlier.is_empty());
            assert_eq!(state.most_running, 1);
        });
        // The edit of a message in work is refused, and a stop that names either ends both.
        let refused = edit(&host, added, "hold", "{}");
        assert_eq!(code(&refused), (409, Some("turn_not_queued")));
        host.client.stop("lina", &message_id(added)).unwrap();
        let opener = opener.join().unwrap();
        assert_eq!(opener.events.last().map(String::as_str), Some("done"));
        // The pieces of the reply that began again are not added to the old ones.
        assert_eq!(opener.deltas, ["a part"]);
        assert_eq!(field(&host, first, "state"), field(&host, added, "state"));
    });
    assert_eq!(host.state("also for three"), "interrupted");
    assert_eq!(host.answers(), ["a part"]);
}

#[test]
fn an_unrelated_message_and_one_for_afterwards_do_not_stop_the_reply() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    thread::scope(|scope| {
        let (first, opener) = send(scope, &host, "hold");
        script.until(|state| state.running == 1);
        let (_, other) = send(scope, &host, "what is the time");
        script.until(|state| state.sorted == ["what is the time"]);
        // It would be about the running request, but the owner wants it done afterwards.
        let body = r#"{"after_this":true,"parts":[{"type":"text","text":"also tidy up"}]}"#;
        let host = &host;
        let after = scope.spawn(move || {
            host.raw(&format!(
                "POST /api/lina/agents/lina/talk HTTP/1.1\r\nHost: {}\r\nX-Lina-Token: {TOKEN}\r\nX-Lina-Client: web\r\nContent-Length: {}\r\n\r\n{body}",
                host.server.addr(),
                body.len()
            ))
        });
        eventually(|| host.history().len() == 3);
        sleep(Duration::from_millis(50));
        script.with(|state| {
            assert_eq!((state.runs.len(), state.running), (1, 1));
            assert_eq!(state.sorted, ["what is the time"]);
        });
        host.client
            .talk(
                "lina",
                &id().to_string(),
                "go",
                Some(&message_id(first)),
                |_, _| {},
            )
            .map(drop)
            .unwrap();
        // Only the latest message takes a correction, so the reply still runs.
        script.with(|state| assert_eq!(state.running, 1));
        assert_eq!(host.history().len(), 3);

        // A stop ends what waits behind the message too. Here nothing does any more.
        let stopped = message_id(first);
        host.client.stop("lina", &stopped).unwrap();
        assert_eq!(opener.join().unwrap().answer, None);
        assert_eq!(other.join().unwrap().delivery.as_deref(), Some("queued"));
        assert!(after.join().unwrap().contains("event: run.cancelled"));
    });
    script.with(|state| assert_eq!(state.runs, ["hold"]));
    assert_eq!(host.state("what is the time"), "interrupted");
}

#[test]
fn waiting_requests_are_answered_one_after_another_when_the_running_one_ends() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let config = Config {
        reply_limit: Duration::from_millis(500),
        ..config()
    };
    let host = Host::open(store.clone(), &script, config);
    eventually(|| host.get("/health/ready").status == 200);
    thread::scope(|scope| {
        let (_, opener) = send(scope, &host, "hold");
        script.until(|state| state.running == 1);
        let (_, second) = send(scope, &host, "says two");
        script.until(|state| state.sorted.len() == 1);
        let (_, third) = send(scope, &host, "says three");
        assert_eq!(opener.join().unwrap().fault.as_deref(), Some("transient"));
        assert_eq!(second.join().unwrap().answer.as_deref(), Some("two"));
        assert_eq!(third.join().unwrap().answer.as_deref(), Some("three"));
    });
    script.with(|state| {
        assert_eq!(state.runs, ["hold", "says two", "says three"]);
        assert_eq!(state.most_running, 1);
        assert_eq!(state.asks[2].earlier.len(), 2);
    });
    assert_eq!(host.answers(), ["two", "three"]);
}

#[test]
fn a_held_message_waits_until_its_edit_is_saved_and_the_reply_gets_the_new_text() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = slow(store.clone(), &script);
    thread::scope(|scope| {
        let (first, opener) = send(scope, &host, "dinner for two");
        let held = edit(&host, first, "hold", r#"{"edit_id":"e1"}"#);
        assert_eq!(held.status, 200, "{}", held.body);
        assert_eq!(held.body.text_at(&["state"]), Some("held"));
        // The same hold again changes nothing, and another one is refused.
        assert_eq!(
            edit(&host, first, "hold", r#"{"edit_id":"e1"}"#).body,
            held.body
        );
        let other = edit(&host, first, "hold", "{}");
        assert_eq!(code(&other), (409, Some("edit_held")));
        assert_eq!(field(&host, first, "edit_held").as_deref(), Some("true"));

        // A message that is not held gets its reply meanwhile, and the hold stays.
        assert_eq!(host.say("hello").1.answer.as_deref(), Some("re: hello"));
        script.with(|state| assert_eq!(state.runs, ["hello"]));

        let saved = edit(&host, first, "save", &save("e1", "dinner for three"));
        assert_eq!(saved.status, 200, "{}", saved.body);
        assert_eq!(saved.body.text_at(&["content"]), Some("dinner for three"));
        let talk = opener.join().unwrap();
        assert_eq!(talk.answer.as_deref(), Some("re: dinner for three"));
        assert_eq!(talk.shown.as_deref(), Some("dinner for three"));
        assert_eq!(field(&host, first, "edit_held"), None);
        assert_eq!(field(&host, first, "edit_version").as_deref(), Some("1"));

        // A client that lost the answer repeats the save, also after the reply.
        let again = edit(&host, first, "save", &save("e1", "other words"));
        assert_eq!(again.body.text_at(&["content"]), Some("dinner for three"));
        assert_eq!(again.body.get("replayed"), Some(&Json::Bool(true)));
        for (act, body, wanted) in [
            ("cancel", r#"{"edit_id":"e1"}"#, (409, Some("edit_saved"))),
            ("hold", r#"{"edit_id":"e1"}"#, (409, Some("edit_saved"))),
            (
                "hold",
                r#"{"edit_id":"e2"}"#,
                (409, Some("turn_not_queued")),
            ),
            (
                "cancel",
                r#"{"edit_id":"e2"}"#,
                (409, Some("edit_conflict")),
            ),
            ("cancel", "{}", (400, Some("invalid_edit_body"))),
            (
                "hold",
                r#"{"edit_id":"a b"}"#,
                (400, Some("invalid_edit_body")),
            ),
            ("hold", r#"{"text":"x"}"#, (400, Some("invalid_edit_body"))),
        ] {
            let answer = edit(&host, first, act, body);
            assert_eq!(code(&answer), wanted, "{act} {body}");
        }
        let nowhere = edit(&host, id(), "hold", "{}");
        assert_eq!(code(&nowhere), (404, Some("unknown_message")));
        // The repeat of the message itself is still the same message.
        let repeat = host.talk(first, "dinner for two", None);
        assert_eq!(repeat.delivery.as_deref(), Some("duplicate"));
    });
}

#[test]
fn a_cancelled_edit_releases_the_message_as_it_was() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = slow(store.clone(), &script);
    thread::scope(|scope| {
        let (first, opener) = send(scope, &host, "dinner");
        let (second, _) = send(scope, &host, "for two");
        edit(&host, second, "hold", r#"{"edit_id":"e1"}"#);
        let taken = edit(&host, first, "hold", r#"{"edit_id":"e1"}"#);
        assert_eq!(code(&taken), (409, Some("edit_id_in_use")));
        sleep(QUIET * 2);
        script.with(|state| assert!(state.runs.is_empty(), "one held message holds the reply"));
        for replayed in [false, true] {
            let cancelled = edit(&host, second, "cancel", r#"{"edit_id":"e1"}"#);
            assert_eq!(cancelled.body.text_at(&["state"]), Some("cancelled"));
            assert_eq!(cancelled.body.get("replayed"), Some(&Json::Bool(replayed)));
        }
        let late = edit(&host, second, "save", &save("e1", "for three"));
        assert_eq!(code(&late), (409, Some("edit_cancelled")));
        let answer = opener.join().unwrap().answer;
        assert_eq!(answer.as_deref(), Some("re: dinner\nfor two"));
    });
}

#[test]
fn a_restart_keeps_what_waits_with_its_edits() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let config = Config {
        quiet: Duration::from_secs(60),
        ..config()
    };
    let host = Host::open(store.clone(), &script, config);
    eventually(|| host.get("/health/ready").status == 200);
    let (first, second) = (id(), id());
    thread::scope(|scope| {
        for (id, text) in [(first, "dinner"), (second, "for two")] {
            let client = host.client.clone();
            scope.spawn(move || client.talk("lina", &id.to_string(), text, None, |_, _| {}));
            eventually(|| of(&host, id).is_some());
        }
        edit(&host, second, "hold", r#"{"edit_id":"e1"}"#);
        edit(&host, second, "save", &save("e1", "for three"));
        edit(&host, first, "hold", r#"{"edit_id":"e2"}"#);
        drop(host);
    });

    let host = Host::start(&store, &script);
    sleep(Duration::from_millis(50));
    script.with(|state| assert!(state.runs.is_empty(), "the hold outlives the restart"));
    edit(&host, first, "cancel", r#"{"edit_id":"e2"}"#);
    eventually(|| host.answers() == ["re: dinner\nfor three"]);
}

#[test]
fn a_correction_of_one_message_keeps_the_others_of_the_same_reply() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = slow(store.clone(), &script);
    let second = thread::scope(|scope| {
        let (_, opener) = send(scope, &host, "send dinner");
        let (second, _) = send(scope, &host, "for two");
        opener.join().unwrap();
        second
    });
    assert_eq!(host.open_cards().len(), 1);
    let fixed = id();
    host.talk(fixed, "for three", Some(second));
    script.with(|state| assert_eq!(state.runs[1], "send dinner\nfor three"));
    // The goal goes on under the corrected request, with a new card.
    assert_eq!(host.open_cards().len(), 1);
    let goals = host.client.items("kind=goal").unwrap().body;
    let goals = goals.get("items").unwrap().list();
    assert_eq!(goals.len(), 1);
    assert_eq!(goals[0].text_at(&["title"]), Some("send dinner\nfor three"));
    assert_eq!(host.answers().len(), 1);
    let history = host.history();
    drop(host);

    // The first reply had the corrected message, so a withdrawal of that takes its reply too.
    let host = slow(store.clone(), &script);
    assert_eq!(host.history(), history);
    host.server.withdraw(second).unwrap();
    assert!(!format!("{:?}", host.history()).contains("for two"));
}

#[test]
fn a_withdrawal_takes_the_reply_that_covered_the_message() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = slow(store.clone(), &script);
    let secret = thread::scope(|scope| {
        let (_, opener) = send(scope, &host, "remember this");
        let (secret, _) = send(scope, &host, "the code is 7");
        opener.join().unwrap();
        secret
    });
    assert!(host.answers()[0].contains("the code is 7"));
    host.server.withdraw(secret).unwrap();
    let history = format!("{:?}", host.history());
    assert!(!history.contains("the code"), "{history}");
}

#[test]
fn a_reply_that_may_still_run_is_not_begun_again() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    thread::scope(|scope| {
        let (_, opener) = send(scope, &host, "survives");
        script.until(|state| state.running == 1);
        let (added, _) = send(scope, &host, "also for three");
        assert_eq!(
            opener.join().unwrap().fault.as_deref(),
            Some("outcome_unknown")
        );
        assert_eq!(field(&host, added, "state").as_deref(), Some("\"failed\""));
    });
    script.with(|state| assert_eq!(state.runs.len(), 1));
}

#[test]
fn a_journal_from_before_messages_were_collected_replays_as_it_happened() {
    let (mut store, script) = (MemoryStore::default(), Script::default());
    let requests = [id(), id()];
    store.open().unwrap();
    for (request, text) in requests.into_iter().zip(["replaced", "cut off"]) {
        let key = LogKey {
            request_id: request,
            log_seq: 0,
        };
        let asked = Entry::Asked {
            text: text.into(),
            corrects: None,
            arrival: Arrival::Replaced,
            at: 1,
            deadline: 2,
            telegram: None,
        };
        store.append(key, request, &asked).unwrap();
    }
    let host = Host::start(&store, &script);
    assert_eq!(host.state("replaced"), "interrupted");
    assert_eq!(host.state("cut off"), "interrupted");
    assert_eq!(host.say("hello").1.answer.as_deref(), Some("re: hello"));
    script.with(|state| assert_eq!(state.runs, ["hello"]));
}

#[test]
fn a_withdrawal_while_the_core_is_off_takes_the_reply_that_covered_the_message() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = slow(store.clone(), &script);
    let secret = thread::scope(|scope| {
        let (_, opener) = send(scope, &host, "send the plan");
        let (secret, _) = send(scope, &host, "the code is 7");
        opener.join().unwrap();
        secret
    });
    assert_eq!(host.open_cards().len(), 1);
    drop(host);
    store.withdraw(secret);
    let host = slow(store, &script);
    let history = format!("{:?}", host.history());
    assert!(!history.contains("the code"), "{history}");
    assert!(host.open_cards().is_empty());
}

#[test]
fn what_is_left_after_a_withdrawal_still_gets_its_reply() {
    // Either the message that opened the turn or one that joined it and is being edited goes.
    for opener_goes in [true, false] {
        let (store, script) = (MemoryStore::default(), Script::default());
        let config = Config {
            quiet: Duration::from_millis(1500),
            ..config()
        };
        let host = Host::open(store.clone(), &script, config);
        eventually(|| host.get("/health/ready").status == 200);
        let ids = [id(), id(), id()];
        thread::scope(|scope| {
            for (id, text) in ids.into_iter().zip(["dinner", "for two", "on Friday"]) {
                let client = host.client.clone();
                scope.spawn(move || client.talk("lina", &id.to_string(), text, None, |_, _| {}));
                eventually(|| of(&host, id).is_some());
            }
            let gone = ids[usize::from(!opener_goes)];
            edit(&host, gone, "hold", r#"{"edit_id":"e1"}"#);
            host.server.withdraw(gone).unwrap();
            let late = edit(&host, gone, "save", &save("e1", "secret"));
            assert_eq!(code(&late), (404, Some("unknown_message")));
        });
        let wanted = match opener_goes {
            true => "re: for two\non Friday",
            false => "re: dinner\non Friday",
        };
        eventually(|| host.answers() == [wanted]);
        let history = host.history();
        drop(host);
        assert_eq!(Host::start(&store, &script).history(), history);
    }
}

#[test]
fn a_reply_that_was_to_begin_again_when_the_core_died_is_not_run_a_second_time() {
    let (mut store, script) = (MemoryStore::default(), Script::default());
    let (first, second) = (id(), id());
    store.open().unwrap();
    let mut append = |request, log_seq, entry| {
        let key = LogKey {
            request_id: request,
            log_seq,
        };
        store.append(key, request, &entry).unwrap();
    };
    let asked = |text: &str| Entry::Asked {
        text: text.into(),
        corrects: None,
        arrival: Arrival::Queued,
        at: 1,
        deadline: 2,
        telegram: None,
    };
    append(first, 0, asked("pay the bill"));
    let step = TurnStep::Begun {
        deadline: 9,
        without: vec![],
    };
    append(first, 1, Entry::Turn { step, at: 1 });
    append(second, 0, asked("also the other"));
    let step = TurnStep::Joined { opener: first };
    append(second, 1, Entry::Turn { step, at: 2 });
    let host = Host::start(&store, &script);
    // What nobody had seen yet is still answered.
    eventually(|| host.answers() == ["re: also the other"]);
    assert_eq!(host.state("pay the bill"), "interrupted");
    script.with(|state| assert_eq!(state.runs, ["also the other"]));
}

#[test]
fn messages_about_something_else_share_a_reply_and_take_no_correction_from_the_running_one() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = slow(store, &script);
    thread::scope(|scope| {
        let (first, _opener) = send(scope, &host, "hold a table");
        script.until(|state| state.running == 1);
        let (_, _weather) = send(scope, &host, "what is the weather");
        script.until(|state| state.sorted.len() == 1);
        let (place, _) = send(scope, &host, "in Seoul");
        eventually(|| field(&host, place, "steered_into").is_some());
        let (_, added) = send(scope, &host, "also for two");
        assert_eq!(added.join().unwrap().delivery.as_deref(), Some("steered"));
        script.until(|state| state.runs.len() == 2);
        script.with(|state| {
            assert_eq!(
                state.sorted,
                ["what is the weather", "in Seoul", "also for two"]
            );
            assert_eq!(state.runs[1], "hold a table\nalso for two");
        });
        host.client.stop("lina", &message_id(first)).unwrap();
    });
}

#[test]
fn an_edit_can_make_a_waiting_message_one_about_the_running_request() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = slow(store, &script);
    thread::scope(|scope| {
        let (first, _opener) = send(scope, &host, "hold a table");
        script.until(|state| state.running == 1);
        let (other, talk) = send(scope, &host, "what is the time");
        script.until(|state| state.sorted.len() == 1);
        edit(&host, other, "hold", r#"{"edit_id":"e1"}"#);
        edit(&host, other, "save", &save("e1", "also for two"));
        assert_eq!(talk.join().unwrap().delivery.as_deref(), Some("steered"));
        script.until(|state| state.runs.len() == 2);
        host.client.stop("lina", &message_id(first)).unwrap();
    });
    script.with(|state| assert_eq!(state.runs[1], "hold a table\nalso for two"));
}

#[test]
fn a_stop_before_the_reply_begins_again_keeps_nothing_of_the_first_one() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.hold_shut = true);
    let host = Host::start(&store, &script);
    thread::scope(|scope| {
        let (first, _opener) = send(scope, &host, "hold a table");
        script.until(|state| state.running == 1);
        let (added, _) = send(scope, &host, "also for two");
        eventually(|| field(&host, added, "steered_into").is_some());
        // The model has had the first message, and not the second.
        let refused = edit(&host, first, "hold", "{}");
        assert_eq!(code(&refused), (409, Some("turn_not_queued")));
        assert_eq!(edit(&host, added, "hold", "{}").status, 200);
        host.client.stop("lina", &message_id(first)).unwrap();
        script.with(|state| state.hold_shut = false);
    });
    assert_eq!(host.state("hold a table"), "interrupted");
    assert!(host.answers().is_empty(), "{:?}", host.answers());
}

#[test]
fn a_reply_without_the_withdrawn_message_outlives_a_restart() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = slow(store.clone(), &script);
    let ids = thread::scope(|scope| {
        let (first, opener) = send(scope, &host, "dinner");
        let (second, _) = send(scope, &host, "for two");
        opener.join().unwrap();
        [first, second]
    });
    host.server.withdraw(ids[0]).unwrap();
    let fixed = host.talk(id(), "for three", Some(ids[1]));
    assert_eq!(fixed.answer.as_deref(), Some("re: for three"));
    let history = host.history();
    drop(host);
    assert_eq!(slow(store, &script).history(), history);
}

#[test]
fn a_correction_that_is_withdrawn_before_its_reply_runs_nothing_again() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = slow(store, &script);
    thread::scope(|scope| {
        let (_, opener) = send(scope, &host, "pay the bill");
        send(scope, &host, "and the rent");
        let (last, _) = send(scope, &host, "on Friday");
        opener.join().unwrap();
        let fixed = id();
        let client = host.client.clone();
        scope.spawn(move || {
            let (fixed, last) = (fixed.to_string(), message_id(last));
            client.talk("lina", &fixed, "on Monday", Some(&last), |_, _| {})
        });
        eventually(|| of(&host, fixed).is_some());
        send(scope, &host, "play music");
        host.server.withdraw(fixed).unwrap();
    });
    eventually(|| script.with(|state| state.runs.len() == 2));
    script.with(|state| assert_eq!(state.runs[1], "play music"));
}

#[test]
fn each_message_is_judged_by_itself_also_when_it_came_right_after_another() {
    // The correction comes while the one before it is still judged, or only through an edit.
    for edited in [false, true] {
        let (store, script) = (MemoryStore::default(), Script::default());
        let host = slow(store, &script);
        thread::scope(|scope| {
            let (first, _opener) = send(scope, &host, "hold a table");
            script.until(|state| state.running == 1);
            script.with(|state| state.sort_shut = true);
            let (weather, _) = send(scope, &host, "what is the weather");
            let text = if edited { "in Seoul" } else { "also for two" };
            let (added, _) = send(scope, &host, text);
            script.with(|state| state.sort_shut = false);
            if edited {
                script.until(|state| state.sorted.len() == 2);
                edit(&host, added, "hold", r#"{"edit_id":"e1"}"#);
                edit(&host, added, "save", &save("e1", "also for two"));
            }
            script.until(|state| state.runs.len() == 2);
            script.with(|state| assert_eq!(state.runs[1], "hold a table\nalso for two"));
            assert_eq!(field(&host, weather, "steered_into"), None);
            host.client.stop("lina", &message_id(first)).unwrap();
        });
    }
}

#[test]
fn an_edit_that_ends_late_does_not_change_a_reply_to_a_later_message() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = slow(store, &script);
    thread::scope(|scope| {
        let (first, talk) = send(scope, &host, "also the first");
        edit(&host, first, "hold", r#"{"edit_id":"e1"}"#);
        let (second, _later) = send(scope, &host, "hold on");
        script.until(|state| state.running == 1);
        edit(&host, first, "cancel", r#"{"edit_id":"e1"}"#);
        sleep(QUIET);
        script.with(|state| assert!(state.sorted.is_empty(), "{:?}", state.sorted));
        host.client.stop("lina", &message_id(second)).unwrap();
        assert_eq!(
            talk.join().unwrap().answer.as_deref(),
            Some("re: also the first")
        );
    });
}

#[test]
fn a_new_subject_does_not_join_one_whose_quiet_time_is_over() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.hold_shut = true);
    let host = slow(store, &script);
    thread::scope(|scope| {
        let (_, _opener) = send(scope, &host, "hold a table");
        script.until(|state| state.running == 1);
        let (_, weather) = send(scope, &host, "what is the weather");
        sleep(QUIET * 2);
        // The stopped reply has not let go yet.
        let (added, _) = send(scope, &host, "also for two");
        eventually(|| field(&host, added, "steered_into").is_some());
        sleep(QUIET * 2);
        let (other, _) = send(scope, &host, "play music");
        assert_eq!(field(&host, other, "steered_into"), None);
        host.client.call("POST", STOP, None).unwrap();
        script.with(|state| state.hold_shut = false);
        weather.join().unwrap();
    });
}

const STOP: &str = "/api/lina/agents/lina/talk/stop";

#[test]
fn whatever_the_order_a_restart_shows_the_same_and_nothing_withdrawn() {
    for seed in 1..=24u64 {
        let (store, script) = (MemoryStore::default(), Script::default());
        let config = || Config {
            quiet: Duration::from_millis(8),
            ..config()
        };
        let mut host = Host::open(store.clone(), &script, config());
        let ready = |host: &Host| eventually(|| host.get("/health/ready").status == 200);
        ready(&host);
        let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut next = move |below: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random >> 20) % below
        };
        let mut said: Vec<(Uuid, String)> = vec![];
        let mut gone: Vec<String> = vec![];
        for step in 0..14 {
            let any = said.len().checked_sub(1).map(|last| {
                let back = next(3).min(last as u64) as usize;
                (last, last - back)
            });
            match (next(10), any) {
                (6, Some((_, any))) => {
                    edit(
                        &host,
                        said[any].0,
                        "hold",
                        &format!(r#"{{"edit_id":"e{step}"}}"#),
                    );
                    let word = format!("edited{step}x");
                    if edit(
                        &host,
                        said[any].0,
                        "save",
                        &save(&format!("e{step}"), &word),
                    )
                    .status
                        == 200
                    {
                        said[any].1 = word;
                    }
                }
                (7, Some((_, any))) => {
                    host.server.withdraw(said[any].0).unwrap();
                    gone.push(said[any].1.clone());
                }
                (8, Some(_)) => {
                    host.client.call("POST", STOP, None).unwrap();
                }
                (9, Some((_, any))) => {
                    drop(host);
                    if step % 2 == 0 {
                        store.withdraw(said[any].0);
                        gone.push(said[any].1.clone());
                    }
                    host = Host::open(store.clone(), &script, config());
                    ready(&host);
                }
                (kind, any) => {
                    let text = match kind {
                        0 => format!("also word{step}x"),
                        1 => format!("send word{step}x"),
                        _ => format!("word{step}x"),
                    };
                    let corrects = any.filter(|_| kind >= 4).map(|(last, _)| said[last].0);
                    let (client, id) = (host.client.clone(), id());
                    let (words, old) = (text.clone(), corrects.map(message_id));
                    thread::spawn(move || {
                        let _ =
                            client.talk("lina", &id.to_string(), &words, old.as_deref(), |_, _| {});
                    });
                    eventually(|| of(&host, id).is_some());
                    said.push((id, text.rsplit(' ').next().unwrap().to_owned()));
                }
            }
            sleep(Duration::from_millis(next(12)));
        }
        eventually(|| {
            let history = host.history();
            let open =
                |(_, state, _): &(String, String, String)| state == "queued" || state == "running";
            !history.iter().any(open)
        });
        let (history, runs) = (host.history(), script.with(|state| state.runs.len()));
        let cards = host.open_cards();
        drop(host);
        let host = Host::open(store.clone(), &script, config());
        ready(&host);
        assert_eq!(host.history(), history, "seed {seed}");
        assert_eq!(host.open_cards(), cards, "seed {seed}");
        sleep(Duration::from_millis(20));
        assert_eq!(script.with(|state| state.runs.len()), runs, "seed {seed}");
        let shown = format!("{history:?}");
        for word in gone {
            assert!(!shown.contains(&word), "seed {seed}: {word} in {shown}");
        }
    }
}

#[test]
fn a_correction_does_not_run_the_rest_again_while_it_may_still_run() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = slow(store, &script);
    thread::scope(|scope| {
        send(scope, &host, "survives this");
        let (last, _) = send(scope, &host, "for two");
        script.until(|state| state.running == 1);
        let fixed = host.talk(id(), "for three", Some(last));
        assert_eq!(fixed.fault.as_deref(), Some("outcome_unknown"));
    });
    script.with(|state| assert_eq!(state.runs.len(), 1, "{:?}", state.runs));
}

#[test]
fn an_edit_takes_an_addition_out_again_when_it_is_about_something_else() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.hold_shut = true);
    let host = Host::start(&store, &script);
    thread::scope(|scope| {
        let (first, _opener) = send(scope, &host, "hold a table");
        script.until(|state| state.running == 1);
        let (added, talk) = send(scope, &host, "also for two");
        eventually(|| field(&host, added, "steered_into").is_some());
        edit(&host, added, "hold", r#"{"edit_id":"e1"}"#);
        edit(&host, added, "save", &save("e1", "what is the weather"));
        script.with(|state| state.hold_shut = false);
        script.until(|state| state.sorted.len() == 2);
        script.with(|state| assert_eq!(state.runs[1], "hold a table"));
        assert_eq!(field(&host, added, "steered_into"), None);
        host.client.stop("lina", &message_id(first)).unwrap();
        talk.join().unwrap();
    });
}

#[test]
fn the_correction_of_a_message_for_afterwards_stays_for_afterwards() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    thread::scope(|scope| {
        let (first, _opener) = send(scope, &host, "hold a table");
        script.until(|state| state.running == 1);
        let later = id();
        let body = format!(
            r#"{{"id":"{later}","after_this":true,"parts":[{{"type":"text","text":"tidy up"}}]}}"#
        );
        let client = host.client.clone();
        scope.spawn(move || {
            let body = Json::parse(&body).unwrap();
            let _ = client.call("POST", "/api/lina/agents/lina/talk", Some(&body));
        });
        eventually(|| of(&host, later).is_some());
        let host = &host;
        scope.spawn(move || host.talk(id(), "also tidy the desk", Some(later)));
        eventually(|| {
            host.history()
                .iter()
                .any(|(_, _, text)| text == "also tidy the desk")
        });
        sleep(Duration::from_millis(50));
        script.with(|state| {
            assert!(state.sorted.is_empty(), "{:?}", state.sorted);
            assert_eq!(state.runs.len(), 1);
        });
        host.client.stop("lina", &message_id(first)).unwrap();
    });
}

#[test]
fn a_message_whose_opener_moves_on_gets_its_answer_in_its_own_stream() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let config = Config {
        quiet: QUIET,
        reply_limit: Duration::from_millis(1500),
        ..config()
    };
    let host = Host::open(store, &script, config);
    eventually(|| host.get("/health/ready").status == 200);
    thread::scope(|scope| {
        send(scope, &host, "hold a table");
        script.until(|state| state.running == 1);
        script.with(|state| state.sort_shut = true);
        send(scope, &host, "also for two");
        let (other, talk) = send(scope, &host, "play music");
        assert!(field(&host, other, "steered_into").is_some());
        script.with(|state| state.sort_shut = false);
        let answer = talk.join().unwrap().answer;
        assert_eq!(answer.as_deref(), Some("re: play music"));
    });
}
