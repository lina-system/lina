// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the app reads when it opens. Each answer is the same after a restart.

use std::time::Duration;

use lina_api::Config;
use lina_api::backend::*;
use lina_api::client::Response;
use lina_api::json::Json;

use crate::common::*;
use crate::nodes;

fn open(store: &MemoryStore, script: &Script) -> Host {
    let config = Config {
        lookup_pause: Duration::from_millis(20),
        lookup_limit: Duration::ZERO,
        ..config()
    };
    let host = Host::open(store.clone(), script, config);
    eventually(|| host.get("/health/ready").status == 200);
    host
}

fn read(host: &Host, path: &str) -> Json {
    let answer = host.get(&format!("/api/lina/{path}"));
    assert_eq!(answer.status, 200, "{path}: {}", answer.body);
    answer.body
}

fn refused(host: &Host, path: &str) -> (u16, String) {
    let answer = host.get(&format!("/api/lina/{path}"));
    (answer.status, answer.code().unwrap().to_owned())
}

fn list(body: &Json, name: &str) -> Vec<Json> {
    body.get(name).unwrap().list().to_vec()
}

fn texts(rows: &[Json], name: &str) -> Vec<String> {
    let text = |row: &Json| row.text_at(&[name]).unwrap().to_owned();
    rows.iter().map(text).collect()
}

fn ask(host: &Host, domain: &str, query: Json) -> Response {
    let path = format!("/api/lina/{domain}/search");
    let body = Json::object([("query", query)]);
    host.client.call("POST", &path, Some(&body)).unwrap()
}

fn found(host: &Host, domain: &str, query: &str) -> Vec<Json> {
    let answer = ask(host, domain, query.into());
    assert_eq!(answer.status, 200, "{}", answer.body);
    list(&answer.body, "matches")
}

/// An approved message whose outcome nobody can tell, so the core reports it and asks the owner.
fn lose(host: &Host, script: &Script, text: &str) -> (String, String) {
    script.with(|state| {
        state.finding = Some(Finding::Inconclusive);
        state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into();
    });
    host.say(&format!("send {text}"));
    let card = host.open_cards().remove(0);
    assert_eq!(host.answer(&card, "approve").status, 200);
    eventually(|| !host.open_cards().is_empty());
    (card, host.open_cards().remove(0))
}

#[test]
fn the_agents_are_listed_and_an_unchanged_list_is_not_sent_again() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let before = read(&host, "agents");
    assert_eq!(
        before.to_string(),
        r#"{"agents":[{"id":"lina","name":"Lina","specialty":"","model":null,"reasoning_effort":null,"color":null}]}"#
    );
    let get = |held: &str| {
        host.raw(&format!(
            "GET /api/lina/agents HTTP/1.1\r\nX-Lina-Token: {TOKEN}\r\nIf-None-Match: {held}\r\n\r\n"
        ))
    };
    let first = get("\"other\"");
    assert!(first.starts_with("HTTP/1.1 200 "), "{first}");
    let tag = first.split("ETag: ").nth(1).unwrap();
    let tag = tag.split("\r\n").next().unwrap();
    for held in [tag.to_owned(), format!("\"other\", W/{tag}")] {
        let same = get(&held);
        assert!(same.starts_with("HTTP/1.1 304 "), "{same}");
        assert!(same.ends_with("\r\n\r\n"), "{same}");
    }
    host.say("hello");
    assert!(get(tag).starts_with("HTTP/1.1 200 "));
    let agent = list(&read(&host, "agents"), "agents").remove(0);
    assert!(matches!(agent.get("last_message_at"), Some(Json::Int(at)) if *at > 0));
}

#[test]
fn a_report_is_a_notice_that_leads_to_its_item_and_pages_go_back_in_time() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script);
    host.say("hello");
    let empty = r#"{"notices":[],"unread":0}"#;
    assert_eq!(read(&host, "notices").to_string(), empty);
    for unknown in ["nonsense", "", "00000000-0000-4000-8000-000000000000"] {
        let refusal = refused(&host, &format!("notices?before={unknown}"));
        assert_eq!(refusal, (404, "unknown_notice".into()), "{unknown}");
    }

    let mut live = host.client.events(None).unwrap();
    live.next().unwrap().unwrap();
    let (_, first) = lose(&host, &script, "the first");
    let told = loop {
        let change = live.next().unwrap().unwrap();
        let events = list(&change, "events").into_iter();
        let notice = |event: &Json| event.text_at(&["kind"]) == Some("notice");
        if let Some(event) = events.into_iter().find(notice) {
            break event;
        }
    };
    assert_eq!(told.text_at(&["source"]), Some("goals"));
    assert_eq!(host.answer(&first, "reject").status, 200);
    let (_, second) = lose(&host, &script, "the second");

    let all = read(&host, "notices");
    let notices = list(&all, "notices");
    assert_eq!(all.get("unread"), Some(&Json::Int(2)));
    assert_eq!(texts(&notices, "item_id"), [second, first]);
    assert_eq!(texts(&notices, "kind"), ["word", "word"]);
    assert!(texts(&notices, "sentence")[0].contains("could not find out"));
    let ids = texts(&notices, "id");
    assert_eq!(told.text_at(&["id"]), Some(&*ids[1]));
    let older = read(&host, &format!("notices?before={}", ids[0]));
    assert_eq!(list(&older, "notices"), notices[1..]);
    assert_eq!(older.get("unread"), Some(&Json::Int(2)), "of all notices");
    let oldest = read(&host, &format!("notices?before={}", ids[1]));
    assert!(list(&oldest, "notices").is_empty());
    drop(host);
    assert_eq!(read(&open(&store, &script), "notices"), all);
}

fn mark(host: &Host, path: &str, body: Option<&Json>) -> Response {
    let path = format!("/api/lina/notices/{path}");
    host.client.call("POST", &path, body).unwrap()
}

/// Whether each notice was read, newest first, and how many were not.
pub fn reading(host: &Host) -> (Vec<bool>, Json) {
    let all = read(host, "notices");
    let read = |notice: &Json| notice.get("read") == Some(&Json::Bool(true));
    let marks = list(&all, "notices").iter().map(read).collect();
    (marks, all.get("unread").unwrap().clone())
}

/// Three notices, of which the middle one is read by itself and the oldest together with it.
pub fn read_some(host: &Host, script: &Script) {
    for text in ["the first", "the second", "the third"] {
        let (_, question) = lose(host, script, text);
        assert_eq!(host.answer(&question, "reject").status, 200);
    }
    let ids = texts(&list(&read(host, "notices"), "notices"), "id");
    assert_eq!(reading(host), (vec![false; 3], Json::Int(3)));
    let one = mark(host, &format!("{}/read", ids[1]), None);
    assert_eq!(one.status, 200, "{}", one.body);
    assert_eq!(one.body.text_at(&["id"]), Some(&*ids[1]));
    assert_eq!(one.body.get("read"), Some(&Json::Bool(true)));
    assert_eq!(reading(host), (vec![false, true, false], Json::Int(2)));
    let through = Json::object([("through", ids[1].as_str().into())]);
    let rest = mark(host, "read", Some(&through));
    assert_eq!(rest.body.to_string(), r#"{"unread":1}"#);
}

#[test]
fn a_notice_that_was_read_stays_read_after_a_restart() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script);
    read_some(&host, &script);
    let some = (vec![false, true, true], Json::Int(1));
    assert_eq!(reading(&host), some);

    // A repeat writes nothing, and an unknown notice marks none.
    let ids = texts(&list(&read(&host, "notices"), "notices"), "id");
    let entries = || store.clone().open().unwrap().len();
    drop(host);
    let before = entries();
    let host = open(&store, &script);
    assert_eq!(reading(&host), some);
    let through = |id: &str| Json::object([("through", id.into())]);
    assert_eq!(mark(&host, &format!("{}/read", ids[2]), None).status, 200);
    assert_eq!(mark(&host, "read", Some(&through(&ids[1]))).status, 200);
    let nobody = "00000000-0000-4000-8000-000000000000";
    for (path, body) in [
        (format!("{nobody}/read"), None),
        ("nonsense/read".into(), None),
        ("read".into(), Some(through(nobody))),
        ("read".into(), Some(through("nonsense"))),
        ("read".into(), Some(Json::object([]))),
    ] {
        let refused = mark(&host, &path, body.as_ref());
        let refused = (refused.status, refused.code().unwrap().to_owned());
        assert_eq!(refused, (404, "unknown_notice".into()), "{path}");
    }
    assert_eq!(reading(&host), some);
    drop(host);
    assert_eq!(entries(), before);

    // Other screens hear of it, and a later notice is unread again.
    let host = open(&store, &script);
    let mut live = host.client.events(None).unwrap();
    live.next().unwrap().unwrap();
    let all = mark(&host, "read", Some(&through(&ids[0])));
    assert_eq!(all.body.to_string(), r#"{"unread":0}"#);
    let change = live.find(|change| !list(change.as_ref().unwrap(), "events").is_empty());
    let event = list(&change.unwrap().unwrap(), "events").remove(0);
    let named = ["source", "kind", "id"].map(|name| event.text_at(&[name]).unwrap().to_owned());
    assert_eq!(named, ["goals".to_owned(), "notice".into(), ids[0].clone()]);
    lose(&host, &script, "the fourth");
    assert_eq!(reading(&host).0, [false, true, true, true]);
}

#[test]
fn the_notice_of_finished_work_is_one_line_and_its_text_can_be_searched() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = nodes::open(&store, &script, Duration::from_secs(15));
    host.say("work sort\\nthe photos");
    let held = host.offer("a").unwrap();
    host.begin("a", &held);
    assert_eq!(host.end("a", &held, "0", "42 Photos").0, 204);
    let notice = list(&read(&host, "notices"), "notices").remove(0);
    let sentence = notice.text_at(&["sentence"]).unwrap();
    assert!(sentence.starts_with("Finished \"work sort"), "{sentence}");
    assert!(!sentence.contains("42"), "{sentence}");
    let goal = found(&host, "goals", "42 photos").remove(0);
    assert_eq!(goal.text_at(&["kind"]), Some("goal"));
    assert_eq!(notice.get("item_id"), goal.get("id"));
}

#[test]
fn talk_search_finds_what_the_conversation_shows_and_nothing_that_was_replaced() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    assert!(found(&host, "talk", "라운지").is_empty());
    host.say("says 라운지 비밀번호는 카드에 있어요");
    let (old, _) = host.say("says an old ANSWER");
    let new = Uuid::random().unwrap();
    host.talk(new, "says a better Answer", Some(old));

    assert_eq!(found(&host, "talk", " 비밀번호 ").len(), 2);
    let hits = found(&host, "talk", "answer");
    let reply = format!("{}:reply", message_id(new));
    // The old reply was replaced. Its message still stands in the history.
    assert_eq!(
        texts(&hits, "id"),
        [reply, message_id(new), message_id(old)]
    );
    assert_eq!(texts(&hits, "preview")[0], "a better Answer");
    assert!(found(&host, "talk", "nowhere").is_empty());
    assert!(found(&host, "talk", "a.*r").is_empty(), "it is no pattern");
    for i in 0..30 {
        host.say(&format!("many {i}"));
    }
    let many = found(&host, "talk", "many");
    assert_eq!(many.len(), 50);
    assert_eq!(texts(&many, "preview")[0], "re: many 29");
}

#[test]
fn work_search_puts_titles_first_and_names_the_item() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    assert!(found(&host, "goals", "guide").is_empty());
    for text in [
        "work now",
        "work now please",
        "send work now",
        "send the guide",
    ] {
        host.say(text);
    }
    let titles = |query: &str| {
        let hits = found(&host, "goals", query);
        let goals = hits
            .into_iter()
            .filter(|hit| hit.text_at(&["kind"]) == Some("goal"));
        texts(&goals.collect::<Vec<_>>(), "title")
    };
    assert_eq!(
        titles("WORK now"),
        ["work now", "work now please", "send work now"]
    );
    let hits = found(&host, "goals", "the guide");
    assert_eq!(texts(&hits, "kind"), ["goal", "card"]);
    assert_eq!(
        texts(&hits, "title"),
        ["send the guide", "Send to mail: team"]
    );
    for hit in &hits {
        let id = hit.text_at(&["id"]).unwrap();
        let item = read(&host, &format!("goals/items/{id}"));
        assert_eq!(item.get("title"), hit.get("title"));
    }
    for i in 0..25 {
        host.say(&format!("work batch {i}"));
    }
    assert_eq!(found(&host, "goals", "batch").len(), 20);
}

#[test]
fn a_search_takes_1_to_256_characters() {
    let host = Host::start(&MemoryStore::default(), &Script::default());
    for domain in ["talk", "goals"] {
        for bad in ["".into(), "  ".into(), "가".repeat(257).into(), Json::Null] {
            let answer = ask(&host, domain, bad);
            assert_eq!(
                (answer.status, answer.code()),
                (400, Some("invalid_search"))
            );
        }
        assert!(found(&host, domain, &"가".repeat(256)).is_empty());
        let get = refused(&host, &format!("{domain}/search"));
        assert_eq!(get, (405, "method_not_allowed".into()));
    }
}

#[test]
fn every_answer_of_the_owner_is_a_decision_that_keeps_its_id() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script);
    assert_eq!(read(&host, "decisions").to_string(), r#"{"decisions":[]}"#);
    for unknown in ["1", "0", "-1", "nonsense", "9223372036854775807"] {
        let refusal = refused(&host, &format!("decisions/{unknown}"));
        assert_eq!(refusal, (404, "unknown_decision".into()), "{unknown}");
    }

    host.say("send no");
    let rejected = host.open_cards().remove(0);
    assert_eq!(host.answer(&rejected, "reject").status, 200);
    // An answer that is refused decides nothing.
    assert_eq!(host.answer(&rejected, "approve").status, 409);
    let (card, question) = lose(&host, &script, "the guide");
    assert_eq!(host.answer(&question, "approve").status, 200);

    let all = read(&host, "decisions");
    let decisions = list(&all, "decisions");
    assert_eq!(
        texts(&decisions, "choice"),
        ["approve", "approve", "reject"]
    );
    let cards = decisions
        .iter()
        .map(|row| row.text_at(&["evidence", "card"]));
    let cards: Vec<_> = cards.map(Option::unwrap).collect();
    assert_eq!(cards, [&question, &card, &rejected]);
    let ids: Vec<_> = decisions.iter().map(|row| row.get("id").unwrap()).collect();
    assert_eq!(ids, [&Json::Int(3), &Json::Int(2), &Json::Int(1)]);
    let one = read(&host, "decisions/2");
    assert_eq!(one.text_at(&["label"]), Some("Send to mail: team"));
    assert_eq!(one.get("evidence"), decisions[1].get("evidence"));

    let session = decisions[0].text_at(&["conversation_id"]).unwrap();
    let other = Uuid::random().unwrap();
    for (query, count) in [
        ("agent=lina", 3),
        ("agent=other", 0),
        (&*format!("conversation={session}"), 3),
        (&*format!("conversation={other}"), 0),
        ("kind=approval_answer", 3),
        ("kind=blocked", 0),
        ("limit=1", 1),
        ("limit=200&agent=lina&kind=approval_answer", 3),
    ] {
        let some = read(&host, &format!("decisions?{query}"));
        assert_eq!(list(&some, "decisions"), decisions[..count], "{query}");
    }
    for bad in [
        "kind=other",
        "conversation=1",
        "limit=0",
        "limit=201",
        "limit=x",
    ] {
        let refusal = refused(&host, &format!("decisions?{bad}"));
        assert_eq!(refusal, (400, "invalid_filter".into()), "{bad}");
    }
    drop(host);
    assert_eq!(read(&open(&store, &script), "decisions"), all);
}
