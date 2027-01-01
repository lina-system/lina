// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the owner does to goals and to-dos by hand, and that a restart and a repeated request
//! leave it as it was.

use std::time::{SystemTime, UNIX_EPOCH};

use lina_api::backend::*;
use lina_api::client::Response;
use lina_api::json::Json;

use crate::common::*;

const MINUTE: u64 = 60_000;

pub fn post(host: &Host, path: &str, body: &str) -> Response {
    let path = format!("/api/lina/goals/items{path}");
    let body = (!body.is_empty()).then(|| Json::parse(body).unwrap());
    host.client.call("POST", &path, body.as_ref()).unwrap()
}

fn done(host: &Host, path: &str, body: &str) -> Json {
    let answer = post(host, path, body);
    assert_eq!(answer.status, 200, "{path}: {}", answer.body);
    answer.body
}

fn refused(host: &Host, path: &str, body: &str) -> (u16, String) {
    let answer = post(host, path, body);
    (answer.status, answer.code().unwrap().to_owned())
}

fn conflict(code: &str) -> (u16, String) {
    (409, code.to_owned())
}

fn text<'a>(item: &'a Json, path: &[&str]) -> Option<&'a str> {
    item.text_at(path)
}

pub fn items(host: &Host) -> String {
    host.client.items("").unwrap().body.to_string()
}

/// A goal whose only step has ended, but whose result the core could not verify.
pub fn stuck_goal(host: &Host, script: &Script) -> String {
    script.with(|state| state.proofs.push_back(Ok(Evidence::Missing)));
    host.say("research https://museum.example At nine.");
    eventually(|| host.goal().0 == "stuck");
    let goals = host.client.items("kind=goal").unwrap().body;
    let newest = &goals.get("items").unwrap().list()[0];
    text(newest, &["id"]).unwrap().to_owned()
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_millis() as u64
}

/// The done mark of a [`stuck_goal`], as if the owner had made it `ago` milliseconds earlier.
pub fn mark_done(store: &mut dyn StoreBackend, goal: &str, ago: u64) {
    let goal = Uuid::parse(goal).unwrap();
    store.open().unwrap();
    // The check of the result was the first entry of the goal.
    let key = LogKey {
        request_id: goal,
        log_seq: 1,
    };
    let entry = Entry::Goal {
        step: GoalStep::MarkedDone,
        at: now() - ago,
    };
    assert_eq!(store.append(key, goal, &entry), Ok(Appended::New));
}

fn entries(store: &MemoryStore) -> usize {
    store.clone().open().unwrap().len()
}

#[test]
fn a_goal_keeps_its_title_and_area_and_a_repeat_writes_nothing() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let goal = stuck_goal(&host, &script);
    let (title, area) = (format!("/{goal}/title"), format!("/{goal}/area"));
    let since = host.client.items("kind=goal").unwrap().body;
    let since = since.get("items").unwrap().list()[0].get("since").cloned();

    let item = done(&host, &title, r#"{"title": "  박물관 시간  "}"#);
    assert_eq!(text(&item, &["title"]), Some("박물관 시간"));
    // The request itself stays as it was asked, and the goal stands as before.
    assert!(
        text(&item, &["goal", "expected"])
            .unwrap()
            .starts_with("research")
    );
    assert_eq!(item.get("since").cloned(), since);
    let item = done(&host, &area, r#"{"area": "여행"}"#);
    assert_eq!(text(&item, &["goal", "area"]), Some("여행"));
    let shown = items(&host);
    drop(host);

    let written = entries(&store);
    let host = Host::start(&store, &script);
    assert_eq!(items(&host), shown);
    done(&host, &title, r#"{"title": "박물관 시간"}"#);
    done(&host, &area, r#"{"area": "여행"}"#);
    let empty = |code: &str| (400, code.to_owned());
    assert_eq!(
        refused(&host, &title, r#"{"title": " "}"#),
        empty("empty_title")
    );
    assert_eq!(
        refused(&host, &area, r#"{"area": " "}"#),
        empty("empty_area")
    );
    assert_eq!(
        refused(&host, &area, r#"{"area": "inbox"}"#),
        empty("reserved_area")
    );
    for name in ["a b", "a/b", ".git", "-x", "a:b"] {
        let body = format!(r#"{{"area": "{name}"}}"#);
        assert_eq!(refused(&host, &area, &body), empty("invalid_area"));
    }
    drop(host);
    assert_eq!(entries(&store), written);
}

#[test]
fn a_done_mark_is_taken_back_and_the_goal_stands_as_before() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let mut host = Host::start(&store, &script);
    let goal = stuck_goal(&host, &script);
    let (mark, undo) = (format!("/{goal}/done"), format!("/{goal}/undo"));
    assert_eq!(refused(&host, &undo, ""), conflict("not_undoable"));

    for _ in 0..2 {
        assert_eq!(text(&done(&host, &mark, ""), &["state"]), Some("done"));
        assert_eq!(refused(&host, &mark, ""), conflict("not_done"));
        let area = refused(&host, &format!("/{goal}/area"), r#"{"area": "x"}"#);
        assert_eq!(area, conflict("not_open"));
        let shown = items(&host);
        drop(host);
        host = Host::start(&store, &script);
        assert_eq!(items(&host), shown);

        assert_eq!(text(&done(&host, &undo, ""), &["state"]), Some("stuck"));
        assert_eq!(refused(&host, &undo, ""), conflict("not_undoable"));
        drop(host);
        host = Host::start(&store, &script);
        assert_eq!(host.goal().0, "stuck");
    }
}

#[test]
fn a_done_mark_can_be_taken_back_for_ten_minutes() {
    for (ago, in_time) in [(9 * MINUTE, true), (10 * MINUTE, false)] {
        let (store, script) = (MemoryStore::default(), Script::default());
        let host = Host::start(&store, &script);
        let goal = stuck_goal(&host, &script);
        drop(host);
        mark_done(&mut store.clone(), &goal, ago);
        let host = Host::start(&store, &script);
        assert_eq!(host.goal().0, "done");
        let undo = format!("/{goal}/undo");
        if in_time {
            assert_eq!(text(&done(&host, &undo, ""), &["state"]), Some("stuck"));
        } else {
            assert_eq!(refused(&host, &undo, ""), conflict("undo_expired"));
            assert_eq!(host.goal().0, "done");
        }
    }
}

#[test]
fn a_goal_with_work_left_or_an_end_of_its_own_is_not_marked() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    host.say("send the report");
    let goals = host.client.items("kind=goal").unwrap().body;
    let goal = text(&goals.get("items").unwrap().list()[0], &["id"]).unwrap();
    let (mark, undo) = (format!("/{goal}/done"), format!("/{goal}/undo"));
    assert_eq!(refused(&host, &mark, ""), conflict("not_done"));
    host.answer(&host.open_cards()[0], "approve");
    eventually(|| host.goal().0 == "done");
    // Its checks ended it and not the owner.
    assert_eq!(refused(&host, &undo, ""), conflict("not_undoable"));
}

#[test]
fn a_done_goal_whose_request_was_corrected_stays_done() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    script.with(|state| state.proofs.push_back(Ok(Evidence::Missing)));
    let (request, _) = host.say("research https://museum.example At nine.");
    eventually(|| host.goal().0 == "stuck");
    let goals = host.client.items("kind=goal").unwrap().body;
    let goal = text(&goals.get("items").unwrap().list()[0], &["id"]).unwrap();
    done(&host, &format!("/{goal}/done"), "");
    host.talk(Uuid::random().unwrap(), "says never mind", Some(request));
    let undo = refused(&host, &format!("/{goal}/undo"), "");
    assert_eq!(undo, conflict("not_undoable"));
}

#[test]
fn opening_an_ended_goal_is_written_once_for_each_end() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let goal;
    {
        let host = Host::start(&store, &script);
        goal = stuck_goal(&host, &script);
    }
    let seen = format!("/{goal}/seen");
    let wrote = |acts: &[&str]| {
        let before = entries(&store);
        let host = Host::start(&store, &script);
        for act in acts {
            done(&host, &format!("/{goal}/{act}"), "");
        }
        drop(host);
        entries(&store) - before
    };
    assert_eq!(wrote(&["seen"]), 0);
    assert_eq!(wrote(&["done", "seen", "seen"]), 2);
    assert_eq!(wrote(&["seen"]), 0);
    assert_eq!(wrote(&["undo", "done", "seen"]), 3);

    let host = Host::start(&store, &script);
    let todo = post(&host, "", r#"{"text": "milk"}"#).body;
    let todo = text(&todo, &["id"]).unwrap();
    let unknown = (404, "unknown_item".to_owned());
    assert_eq!(refused(&host, &format!("/{todo}/seen"), ""), unknown);
    assert_eq!(refused(&host, &seen.replace(&goal, "nothing"), ""), unknown);
}

#[test]
fn a_to_do_of_the_owner_is_ended_and_opened_again() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let added = post(&host, "", r#"{"text": " 우유 사기 ", "due": "2028-02-29"}"#);
    assert_eq!(added.status, 201);
    let todo = added.body;
    assert_eq!(text(&todo, &["title"]), Some("우유 사기"));
    assert_eq!(text(&todo, &["due"]), Some("2028-02-29"));
    assert_eq!(todo.get("on_person"), Some(&Json::Bool(true)));
    let id = text(&todo, &["id"]).unwrap();
    let (answer, reopen) = (format!("/{id}/answer"), format!("/{id}/reopen"));
    assert_eq!(refused(&host, &reopen, ""), conflict("not_reopenable"));
    let option = refused(&host, &answer, r#"{"option": "approve"}"#);
    assert_eq!(option, (400, "not_an_option".into()));

    for words in ["", "두 팩 샀어"] {
        let ended = done(&host, &answer, &format!(r#"{{"text": "{words}"}}"#));
        let ended = &ended.get("items").unwrap().list()[0];
        assert_eq!(text(ended, &["state"]), Some("done"));
        assert_eq!(text(ended, &["todo", "answer"]), Some(words));
        let again = refused(&host, &answer, r#"{"text": ""}"#);
        assert_eq!(again, conflict("not_open"));
        let open = done(&host, &reopen, "");
        assert_eq!(text(&open, &["state"]), Some("not_started"));
        assert_eq!(open.get("todo").unwrap().get("answer"), Some(&Json::Null));
    }
    done(&host, &answer, r#"{"text": ""}"#);
    let shown = items(&host);
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(items(&host), shown);
    done(&host, &reopen, "");

    for (body, code) in [
        (r#"{"text": " "}"#, "empty_text"),
        (r#"{"text": "a", "due": "2027-02-29"}"#, "invalid_due"),
        (r#"{"text": "a", "colour": "red"}"#, "invalid_item"),
        (r#"{"text": "a", "labels": [1]}"#, "invalid_item"),
        (r#"{"text": "a", "labels": [" "]}"#, "invalid_external"),
        (r#"{"text": "a", "once_key": " "}"#, "invalid_external"),
        (
            r#"{"text": "a", "external_revision": 1}"#,
            "invalid_external",
        ),
    ] {
        assert_eq!(refused(&host, "", body), (400, code.into()), "{body}");
    }
    let other = refused(&host, "", r#"{"text": "a", "agent": "nobody"}"#);
    assert_eq!(other, (404, "unknown_agent".into()));
}

#[test]
fn an_item_of_a_tracker_is_one_to_do_that_follows_newer_revisions() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let mut host = Host::start(&store, &script);
    let import = |host: &Host, text: &str, revision: &str, state: &str| {
        let body = format!(
            r#"{{"text": "{text}", "once_key": "forge/7", "external_revision": {revision},
                "external_state": "{state}", "external_ref": "https://forge.example/7",
                "milestone": "first", "labels": ["bug"]}}"#
        );
        let answer = post(host, "", &body);
        let todo = answer.body.get("todo").unwrap();
        assert_eq!(text_of(todo, "once_key"), "forge/7");
        let title = text_of(&answer.body, "title");
        (answer.status, title, text_of(&answer.body, "state"))
    };
    fn text_of(value: &Json, name: &str) -> String {
        value.text_at(&[name]).unwrap().to_owned()
    }
    let is = |status, title: &str, state: &str| (status, title.to_owned(), state.to_owned());

    assert_eq!(
        import(&host, "one", "5", "open"),
        is(201, "one", "not_started")
    );
    assert_eq!(
        import(&host, "two", "5", "closed"),
        is(200, "one", "not_started")
    );
    assert_eq!(
        import(&host, "two", "null", "closed"),
        is(200, "one", "not_started")
    );
    drop(host);
    host = Host::start(&store, &script);
    assert_eq!(
        import(&host, "two", "4", "closed"),
        is(200, "one", "not_started")
    );
    assert_eq!(import(&host, "two", "6", "closed"), is(200, "two", "done"));
    let item = host.client.items("kind=todo").unwrap().body;
    let item = &item.get("items").unwrap().list()[0];
    let id = text_of(item, "id");
    assert_eq!(text(item, &["todo", "answered_by"]), Some("core"));
    // Only what the owner ended is theirs to open.
    let reopen = format!("/{id}/reopen");
    assert_eq!(refused(&host, &reopen, ""), conflict("not_reopenable"));
    assert_eq!(
        import(&host, "two", "7", "open"),
        is(200, "two", "not_started")
    );
    done(&host, &format!("/{id}/answer"), r#"{"text": ""}"#);
    assert_eq!(
        import(&host, "three", "8", "open"),
        is(200, "three", "done")
    );
    drop(host);
    host = Host::start(&store, &script);
    assert_eq!(
        import(&host, "three", "8", "open"),
        is(200, "three", "done")
    );
    assert_eq!(
        host.client
            .items("")
            .unwrap()
            .body
            .get("items")
            .unwrap()
            .list()
            .len(),
        1
    );
}

#[test]
fn a_rejected_send_is_opened_again_and_goes_out_once_when_it_is_approved() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    host.say("send the report");
    let card = host.open_cards().remove(0);
    let reopen = format!("/{card}/reopen");
    assert_eq!(refused(&host, &reopen, ""), conflict("not_reopenable"));
    host.answer(&card, "reject");
    let item = done(&host, &reopen, "");
    assert_eq!(text(&item, &["state"]), Some("waiting"));
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(host.open_cards(), std::slice::from_ref(&card));
    assert_eq!(host.answer(&card, "approve").status, 200);
    script.with(|state| assert_eq!(state.sends.len(), 1));
    // The approval was used, so there is nothing to take back.
    assert_eq!(refused(&host, &reopen, ""), conflict("not_reopenable"));
    let goals = host.client.items("kind=goal").unwrap().body;
    let goal = text(&goals.get("items").unwrap().list()[0], &["id"]).unwrap();
    let goal = refused(&host, &format!("/{goal}/reopen"), "");
    assert_eq!(goal, conflict("goal_not_reopenable"));
}

#[test]
fn a_rejection_that_was_taken_back_replays_after_its_request_was_withdrawn() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (request, _) = host.say("send the report");
    let card = host.open_cards().remove(0);
    host.answer(&card, "reject");
    done(&host, &format!("/{card}/reopen"), "");
    host.server.withdraw(request).unwrap();
    assert!(host.open_cards().is_empty());
    let shown = items(&host);
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(items(&host), shown);
    let reopen = refused(&host, &format!("/{card}/reopen"), "");
    assert_eq!(reopen, conflict("not_reopenable"));
}

#[test]
fn a_to_do_of_the_owner_belongs_to_no_conversation() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    host.say("send the report");
    let of_the_conversation = || {
        let goals = host.client.items("kind=goal").unwrap().body;
        let goal = &goals.get("items").unwrap().list()[0];
        let session = text(goal, &["conversation_id"]).unwrap();
        let found = host.client.items(&format!("conversation={session}"));
        found.unwrap().body.to_string()
    };
    let before = of_the_conversation();
    assert_eq!(post(&host, "", r#"{"text": "milk"}"#).status, 201);
    assert_eq!(of_the_conversation(), before);
    assert!(items(&host).contains("milk"));
}

#[test]
fn a_rejection_stays_once_the_request_was_corrected() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (request, _) = host.say("send the report");
    let card = host.open_cards().remove(0);
    host.answer(&card, "reject");
    host.talk(Uuid::random().unwrap(), "send the plan", Some(request));
    let reopen = refused(&host, &format!("/{card}/reopen"), "");
    assert_eq!(reopen, conflict("not_reopenable"));
    assert_eq!(host.open_cards().len(), 1);
}

#[test]
fn nothing_has_evidence_or_goes_ahead_by_itself_yet() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let goal = stuck_goal(&host, &script);
    let todo = post(&host, "", r#"{"text": "milk"}"#).body;
    let todo = text(&todo, &["id"]).unwrap().to_owned();
    let shown = items(&host);
    let hold = r#"{"hold": true}"#;
    let held = refused(&host, &format!("/{todo}/hold"), hold);
    assert_eq!(held, conflict("not_holdable"));
    let unknown = (404, "unknown_item".to_owned());
    assert_eq!(refused(&host, &format!("/{goal}/hold"), hold), unknown);
    let invalid = refused(&host, &format!("/{todo}/hold"), "{}");
    assert_eq!(invalid, (400, "invalid_hold".into()));
    let check = refused(&host, "/check", &format!(r#"{{"items": ["{todo}"]}}"#));
    assert_eq!(check, conflict("no_evidence"));
    for body in [r#"{"items": []}"#, r#"{"items": ["x"]}"#, "{}"] {
        assert_eq!(
            refused(&host, "/check", body),
            (400, "invalid_check".into())
        );
    }
    assert_eq!(items(&host), shown);
}

#[test]
fn a_withdrawn_request_takes_the_title_and_area_of_its_goal_with_it() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    script.with(|state| state.proofs.push_back(Ok(Evidence::Missing)));
    let (request, _) = host.say("research https://salary.example salary");
    eventually(|| host.goal().0 == "stuck");
    let goals = host.client.items("kind=goal").unwrap().body;
    let goal = text(&goals.get("items").unwrap().list()[0], &["id"]).unwrap();
    let (title, area) = (format!("/{goal}/title"), format!("/{goal}/area"));
    done(&host, &title, r#"{"title": "my salary"}"#);
    done(&host, &area, r#"{"area": "salary"}"#);
    done(&host, &format!("/{goal}/done"), "");
    host.server.withdraw(request).unwrap();
    assert!(!items(&host).contains("salary"));
    let undo = refused(&host, &format!("/{goal}/undo"), "");
    assert_eq!(undo, conflict("not_undoable"));
    // A title given afterwards is a new one and stays.
    done(&host, &title, r#"{"title": "forgotten work"}"#);
    drop(host);
    let host = Host::start(&store, &script);
    assert!(items(&host).contains("forgotten work"));
}
