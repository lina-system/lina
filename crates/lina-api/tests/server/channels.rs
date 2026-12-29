// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Messenger messages from a collector's batch to the reads and the commands.

use lina_api::Config;
use lina_api::backend::*;
use lina_api::client::Response;
use lina_api::json::Json;

use crate::common::*;

const BATCH: &str = r#"{"type":"batch","version":1,"source":"example/owner"}
{"type":"message","room":"family","room_name":"Family","native_id":"1","author":{"id":"u1","name":"Mina"},"timestamp_us":1700000000000000,"body":"dinner plan"}
{"type":"message","room":"team","room_name":"Team","native_id":"2","author":{"id":"u2"},"timestamp_us":1700000060000000,"body":"launch plan"}
{"type":"message","room":"team","room_name":"Team","native_id":"3","author":{"id":"u2"},"timestamp_us":1700000120000000,"body":"see you there"}
{"type":"status","status":"ok","cursor":"3"}"#;
const FAMILY: &str = r#"{"source":"example/owner","room":"family"}"#;
const ACCOUNT: &str = r#"{"source":"example/owner"}"#;
const DINNER: &str = "13:example/owner6:family1";

fn host(channels: &MemoryChannels) -> Host {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::with_channels(store, channels, &script, Config::default());
    eventually(|| host.get("/health/ready").status == 200);
    host
}

fn texts(answer: &Json, name: &str) -> Vec<String> {
    let messages = answer.get(name).unwrap().list().iter();
    messages
        .map(|message| message.text_at(&["text"]).unwrap().to_owned())
        .collect()
}

impl Host {
    fn ask(&self, path: &str) -> Response {
        self.get(&format!("/api/lina/channels/{path}"))
    }

    fn post(&self, path: &str, body: &str) -> (u16, Json) {
        self.send(&format!("channels/{path}"), body)
    }

    fn send(&self, path: &str, body: &str) -> (u16, Json) {
        let answer = self.raw(&format!(
            "POST /api/lina/{path} HTTP/1.1\r\nX-Lina-Token: {TOKEN}\r\nX-Lina-Client: telegram\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, Json::parse(body).unwrap())
    }

    fn collect(&self) -> Json {
        let (status, answer) = self.post("batches?source=example%2Fowner", BATCH);
        assert_eq!(status, 200, "{answer}");
        answer
    }

    fn rooms(&self) -> Vec<String> {
        let answer = self.ask("rooms").body;
        let rooms = answer.get("rooms").unwrap().list().iter();
        rooms
            .map(|room| room.text_at(&["room"]).unwrap().to_owned())
            .collect()
    }

    fn found(&self, query: &str) -> Vec<String> {
        texts(&self.ask(&format!("messages?{query}")).body, "messages")
    }
}

#[test]
fn a_batch_is_stored_once_and_can_be_listed_searched_and_read_in_context() {
    let host = host(&MemoryChannels::default());
    let first = host.collect();
    assert_eq!(first.text_at(&["status"]), Some("complete"));
    assert_eq!(first.text_at(&["cursor"]), Some("3"));
    assert_eq!(first.get("stored"), Some(&Json::Int(3)));
    let again = host.collect();
    assert_eq!(again.get("duplicate"), Some(&Json::Int(3)));

    assert_eq!(host.rooms(), ["team", "family"]);
    assert_eq!(host.found("text=PLAN"), ["launch plan", "dinner plan"]);
    assert_eq!(host.found("text=plan&author=mina"), ["dinner plan"]);
    assert_eq!(
        host.found("source=example%2Fowner&room=team&until_us=1700000120000000"),
        ["launch plan"]
    );
    let page = host.ask("messages?text=plan&limit=1").body;
    assert_eq!(page.get("more"), Some(&Json::Bool(true)));
    let id = page.get("messages").unwrap().list()[0].text_at(&["id"]);
    let context = host.ask(&format!("context?message={}&before=9", id.unwrap()));
    assert!(texts(&context.body, "before").is_empty(), "the other room");
    assert_eq!(texts(&context.body, "after"), ["see you there"]);
}

#[test]
fn an_excluded_room_or_source_is_gone_at_once_from_collection_and_every_read() {
    for (body, rooms, plans, taken) in [
        (FAMILY, vec!["team"], vec!["launch plan"], 2),
        (ACCOUNT, vec![], vec![], 0),
    ] {
        let channels = MemoryChannels::default();
        let first = host(&channels);
        first.collect();
        let context = format!("context?message={DINNER}");
        assert_eq!(first.ask(&context).status, 200, "allowed by default");

        let (status, answer) = first.post("exclude", body);
        assert_eq!((status, answer.get("excluded")), (200, Some(&true.into())));
        // The exclusion holds after a restart as well.
        for restart in [false, true] {
            let host = if restart { &host(&channels) } else { &first };
            assert_eq!(host.rooms(), rooms);
            assert_eq!(host.found("text=plan"), plans);
            assert!(host.found("source=example%2Fowner&room=family").is_empty());
            let gone = host.ask(&context);
            assert_eq!((gone.status, gone.code()), (404, Some("unknown_message")));
            let late = host.collect();
            assert_eq!(late.get("duplicate"), Some(&Json::Int(taken)));
            assert_eq!(late.get("excluded"), Some(&Json::Int(3 - taken)));
        }
        let listed = first.ask("exclusions").body;
        assert_eq!(listed.get("exclusions").unwrap().list().len(), 1);

        let (_, answer) = first.post("allow", body);
        assert_eq!(answer.get("excluded"), Some(&Json::Bool(false)));
        assert_eq!(first.rooms(), ["team", "family"]);
        assert_eq!(first.ask(&context).status, 200);
    }
}

#[test]
fn a_room_excluded_before_its_first_message_is_never_stored() {
    let host = host(&MemoryChannels::default());
    host.post("exclude", FAMILY);
    assert_eq!(host.collect().get("stored"), Some(&Json::Int(2)));
    // Taking it back shows that nothing was kept in the meantime.
    host.post("allow", FAMILY);
    assert_eq!(host.rooms(), ["team"]);
    // A room stays out while its account is.
    host.post("exclude", FAMILY);
    host.post("exclude", ACCOUNT);
    let (_, answer) = host.post("allow", FAMILY);
    assert_eq!(answer.get("changed"), Some(&Json::Bool(true)));
    assert_eq!(answer.get("excluded"), Some(&Json::Bool(true)));
}

#[test]
fn a_stopped_collector_does_not_look_like_an_empty_room() {
    let channels = MemoryChannels::default();
    let first = host(&channels);
    let source = "batches?source=example%2Fowner";
    let header = BATCH.lines().next().unwrap();
    let expired = r#"{"type":"status","status":"failed","code":"auth_expired"}"#;
    let (status, answer) = first.post(source, &format!("{header}\n{expired}"));
    assert_eq!((status, answer.text_at(&["status"])), (200, Some("failed")));
    let host = host(&channels);
    // A restart does not turn it into silence.
    for host in [&first, &host] {
        for path in ["rooms", "messages?text=x"] {
            let answer = host.ask(path).body;
            let incomplete = answer.get("incomplete").unwrap().list();
            assert_eq!(incomplete[0].text_at(&["code"]), Some("auth_expired"));
        }
    }
    host.collect();
    let answer = host.ask("rooms").body;
    assert!(answer.get("incomplete").unwrap().list().is_empty());
}

#[test]
fn an_export_of_messages_is_taken_and_a_wrong_request_is_refused() {
    let host = host(&MemoryChannels::default());
    let row = r#"{"guid":"M-1","chat_guid":"iMessage;-;+15550100","handle":"+15550100","date":730900800000000000,"text":"hi"}"#;
    let (_, answer) = host.post("batches?source=imessage%2Fowner&format=imessage", row);
    assert_eq!(answer.text_at(&["status"]), Some("complete"));
    assert_eq!(host.found("text=hi"), ["hi"]);

    for (path, body) in [
        ("batches", BATCH),
        ("batches?source=example%2Fowner&format=csv", BATCH),
        ("exclude", "{}"),
        ("exclude", r#"{"source":"example/owner","rom":"family"}"#),
        ("exclude", r#"{"source":"example/owner","room":""}"#),
        ("allow", r#"{"source":"example/owner","room":7}"#),
    ] {
        assert_eq!(host.post(path, body).0, 400, "{path} {body}");
    }
    for path in [
        "messages?room=family",
        "messages?limit=101",
        "messages?since_us=today",
        "context?message=1",
    ] {
        assert_eq!(host.ask(path).status, 400, "{path}");
    }
    assert_eq!(host.ask("exclude").status, 405);
    assert_eq!(host.ask("nothing").status, 404);
    assert_eq!(host.rooms().len(), 1, "nothing was excluded");
    let stranger = host.raw("GET /api/lina/channels/rooms HTTP/1.1\r\n\r\n");
    assert!(stranger.starts_with("HTTP/1.1 401"), "{stranger}");
}

#[test]
fn a_repeated_telegram_command_does_not_undo_a_newer_decision() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let channels = MemoryChannels::default();
    let open = || {
        let host = Host::with_channels(store.clone(), &channels, &script, Config::default());
        eventually(|| host.get("/health/ready").status == 200);
        host
    };
    let says = |host: &Host, id: i64, text: &str| {
        let body = format!(
            r#"{{"key":"telegram:7:message:{id}","kind":"message","text":"{text}","forwarded":false,"message":{{"text":"{text}"}}}}"#
        );
        let (status, answer) = host.send("telegram/inbound", &body);
        assert_eq!(status, 200, "{answer}");
        answer.get("answer").unwrap().list()[0]
            .text()
            .unwrap()
            .to_owned()
    };
    let host = open();
    host.collect();
    says(&host, 1, "/rooms family");
    assert!(says(&host, 2, "/exclude 1").starts_with("Excluded: Family"));
    assert_eq!(host.rooms(), ["team"]);
    host.post("allow", FAMILY);
    assert!(says(&host, 2, "/exclude 1").contains("already"));
    assert_eq!(host.rooms(), ["team", "family"]);
    drop(host);
    let host = open();
    assert!(says(&host, 2, "/exclude 1").contains("already"));
    assert_eq!(host.rooms(), ["team", "family"]);
}
