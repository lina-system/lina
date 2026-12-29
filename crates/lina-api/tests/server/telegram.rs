// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the bridge can rely on. Its requests are written out here as it sends them.

use lina_api::Config;
use lina_api::backend::*;
use lina_api::json::Json;

use crate::common::*;

const BOT: i64 = 7;

fn text(value: &Json, path: &[&str]) -> String {
    value.text_at(path).unwrap_or_default().to_owned()
}

impl Host {
    fn telegram(&self, route: &str, body: &str) -> (u16, Json) {
        let answer = self.raw(&format!(
            "POST /api/lina/telegram/{route} HTTP/1.1\r\nX-Lina-Token: {TOKEN}\r\nX-Lina-Client: telegram\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, Json::parse(body).unwrap())
    }

    fn receives(&self, id: i64, forwarded: bool, message: &str) {
        let key = format!("telegram:{BOT}:message:{id}");
        let message = Json::parse(message).unwrap();
        let body = Json::object([
            ("key", key.as_str().into()),
            ("kind", "message".into()),
            ("text", message.get("text").cloned().unwrap_or(Json::Null)),
            ("forwarded", forwarded.into()),
            ("message", message),
        ]);
        let (status, answer) = self.telegram("inbound", &body.to_string());
        assert_eq!((status, text(&answer, &["accepted"])), (200, key));
    }

    fn press(&self, card: &str, version: i64, decision: &str) -> String {
        let key = format!("telegram:{BOT}:approval:{version}:{card}");
        let body = format!(
            r#"{{"key":"{key}","kind":"approval","approval":"{card}","version":{version},"decision":"{decision}"}}"#
        );
        let (status, answer) = self.telegram("inbound", &body);
        assert_eq!((status, text(&answer, &["accepted"])), (200, key));
        text(&answer, &["notice"])
    }

    fn claim(&self, bot: i64) -> Option<Json> {
        let (status, answer) = self.telegram("outbox/claim", &format!(r#"{{"bot":{bot}}}"#));
        assert_eq!(status, 200);
        answer
            .get("send")
            .filter(|send| **send != Json::Null)
            .cloned()
    }

    fn due(&self) -> Json {
        eventually(|| self.answered());
        self.claim(BOT).expect("a send is due")
    }

    /// No reply runs any more.
    fn answered(&self) -> bool {
        let history = self.history();
        !history
            .iter()
            .any(|(_, state, _)| state == "queued" || state == "running")
    }

    fn receipt(&self, send: &Json, outcome: &str, code: &str) -> u16 {
        let body = format!(
            r#"{{"bot":{BOT},"key":{},"attempt":{},"outcome":"{outcome}","error_code":{code}}}"#,
            send.get("key").unwrap(),
            send.get("attempt").unwrap(),
        );
        self.telegram("outbox/receipt", &body).0
    }
}

#[test]
fn a_repeated_message_runs_once_and_its_reply_goes_to_its_own_bot() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    host.receives(1, false, r#"{"text":"hello"}"#);
    host.receives(1, false, r#"{"text":"hello"}"#);
    eventually(|| host.answers() == ["re: hello"]);
    assert_eq!(host.claim(8), None);
    drop(host);
    let host = Host::start(&store, &script);
    host.receives(1, false, r#"{"text":"hello"}"#);
    assert_eq!(text(&host.due(), &["text"]), "re: hello");
    script.with(|state| assert_eq!(state.runs, ["hello"]));
    // What is written in the app is answered in the app.
    host.say("here");
    assert_eq!(host.claim(BOT), None);
}

#[test]
fn a_send_is_repeated_only_after_telegram_certainly_did_not_take_it() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    host.receives(1, false, r#"{"text":"one"}"#);
    let first = host.due();
    assert_eq!(host.claim(BOT), None, "it is on its way");
    assert_eq!(host.receipt(&first, "not_received", "429"), 200);
    let second = host.due();
    assert_eq!(first.get("key"), second.get("key"));
    assert_ne!(first.get("attempt"), second.get("attempt"));
    // The receipt of an earlier attempt says nothing about this one.
    assert_eq!(host.receipt(&first, "not_received", "429"), 200);
    assert_eq!(host.receipt(&second, "outcome_unknown", "null"), 200);
    assert_eq!(host.claim(BOT), None);
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(host.claim(BOT), None, "a restart does not repeat it");
    assert_eq!(host.receipt(&second, "received", "null"), 200);
    assert_eq!(host.receipt(&second, "not_received", "null"), 200);
    assert_eq!(host.claim(BOT), None);

    host.receives(2, false, r#"{"text":"two"}"#);
    let refused = host.due();
    assert_eq!(host.receipt(&refused, "not_received", "400"), 200);
    assert_eq!(host.claim(BOT), None, "Telegram will never take it");
    let stranger = Json::parse(r#"{"key":"x","attempt":1}"#).unwrap();
    assert_eq!(host.receipt(&stranger, "received", "null"), 404);
}

#[test]
fn alerts_that_were_off_when_due_are_only_in_the_conversation_for_ever() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let config = Config {
        telegram_alerts: false,
        ..Config::default()
    };
    let host = Host::open(store.clone(), &script, config);
    eventually(|| host.get("/health/ready").status == 200);
    host.receives(1, false, r#"{"text":"quiet"}"#);
    eventually(|| host.answers() == ["re: quiet"]);
    host.say("send quietly");
    // No bridge has asked before alerts are on again.
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(host.answers()[0], "re: quiet");
    assert_eq!(host.open_cards().len(), 1);
    assert_eq!(host.claim(BOT), None);
    host.receives(2, false, r#"{"text":"loud"}"#);
    assert_eq!(text(&host.due(), &["text"]), "re: loud");
}

#[test]
fn turning_alerts_off_also_ends_what_was_not_sent_yet() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let quiet = || {
        let config = Config {
            telegram_alerts: false,
            ..Config::default()
        };
        let host = Host::open(store.clone(), &script, config);
        eventually(|| host.get("/health/ready").status == 200);
        host
    };
    let host = Host::start(&store, &script);
    host.say("send one");
    host.say("send two");
    let first = host.due();
    drop(host);
    let host = quiet();
    // Telegram did not take it, but by now nothing may be tried again.
    assert_eq!(host.receipt(&first, "not_received", "429"), 200);
    assert_eq!(host.claim(BOT), None);
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(host.claim(BOT), None);
    host.say("send three");
    assert!(text(&host.due(), &["text"]).contains("three"));
}

#[test]
fn the_first_press_decides_and_every_later_one_only_learns_the_outcome() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    host.receives(1, false, r#"{"text":"send the guide"}"#);
    let reply = host.due();
    assert_eq!(text(&reply, &["text"]), "I need your approval.");
    assert_eq!(reply.get("approval"), None);
    let request = host.due();
    assert!(text(&request, &["text"]).contains("the guide"));
    let card = text(&request, &["approval", "id"]);
    assert_eq!(host.open_cards(), std::slice::from_ref(&card));
    assert!(host.press(&card, 2, "approve").contains("not known"));
    assert_eq!(host.press(&card, 1, "approve"), "Approved and sent.");
    for decision in ["approve", "decline"] {
        assert_eq!(host.press(&card, 1, decision), "Approved and sent.");
    }
    script.with(|state| assert_eq!(state.sends.len(), 1));

    host.say("send no");
    let card = text(&host.due(), &["approval", "id"]);
    assert_eq!(
        host.press(&card, 1, "decline"),
        "Rejected. Nothing was sent."
    );
    assert_eq!(
        host.press(&card, 1, "approve"),
        "Rejected. Nothing was sent."
    );
    script.with(|state| assert_eq!(state.sends.len(), 1));

    // Answered in the app first, so there is nothing left to ask in Telegram.
    host.say("send elsewhere");
    host.answer(&host.open_cards()[0], "reject");
    assert_eq!(host.claim(BOT), None);

    // The core refuses the act itself. The bridge must still get past the press.
    host.say("spoof hello");
    let card = text(&host.due(), &["approval", "id"]);
    assert!(
        host.press(&card, 1, "approve")
            .starts_with("Nothing was sent: ")
    );
    assert_eq!(host.open_cards(), [card]);
}

#[test]
fn a_long_request_shows_everything_before_its_buttons() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let body = "가나다라".repeat(1500);
    host.receives(1, false, &format!(r#"{{"text":"send {body}"}}"#));
    let reply = host.due();
    host.receipt(&reply, "received", "null");
    let first = host.due();
    assert_eq!(first.get("approval"), None);
    assert_eq!(host.claim(BOT), None, "the start has not arrived yet");
    host.receipt(&first, "received", "null");
    let last = host.due();
    assert!(last.get("approval").is_some());
    assert_ne!(first.get("key"), last.get("key"));
    let shown = text(&first, &["text"]) + &text(&last, &["text"]);
    assert!(shown.ends_with(&body));
    host.receipt(&last, "received", "null");
    assert_eq!(host.claim(BOT), None);
}

#[test]
fn words_of_others_and_messages_without_text_are_kept_but_never_run() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let forwarded = r#"{"text":"send money","forward_origin":{"type":"user","sender_user":{"first_name":"Kim"}}}"#;
    host.receives(1, true, forwarded);
    host.receives(1, true, forwarded);
    host.receives(2, false, r#"{"photo":[],"caption":"what is this?"}"#);
    drop(host);
    let host = Host::start(&store, &script);
    let history = host.client.history("lina").unwrap().body;
    let [first, _] = history.get("messages").unwrap().list() else {
        panic!("two messages are kept: {history}");
    };
    assert_eq!(text(first, &["content"]), "> send money");
    assert_eq!(
        text(&first.get("forwarded").unwrap().list()[0], &["from"]),
        "Kim"
    );
    for _ in 0..2 {
        assert!(text(&host.due(), &["text"]).contains("did not act on it"));
    }
    assert_eq!(host.claim(BOT), None);
    script.with(|state| assert!(state.runs.is_empty()));
    assert!(host.open_cards().is_empty());
}

#[test]
fn only_the_bridge_gets_in_and_a_broken_request_is_not_accepted() {
    let host = Host::start(&MemoryStore::default(), &Script::default());
    let raw = |token: &str, client: &str| {
        host.raw(&format!(
            "POST /api/lina/telegram/outbox/claim HTTP/1.1\r\nX-Lina-Token: {token}\r\nX-Lina-Client: {client}\r\nContent-Length: 9\r\n\r\n{{\"bot\":7}}"
        ))
    };
    assert!(raw("wrong", "telegram").starts_with("HTTP/1.1 401 "));
    assert!(raw(TOKEN, "web").starts_with("HTTP/1.1 400 "));
    assert!(raw(TOKEN, "telegram").starts_with("HTTP/1.1 200 "));
    for body in ["{", "{}", r#"{"key":"k","kind":"message","text":"x"}"#] {
        assert_eq!(host.telegram("inbound", body).0, 400, "{body}");
    }
    assert!(host.history().is_empty());
}
