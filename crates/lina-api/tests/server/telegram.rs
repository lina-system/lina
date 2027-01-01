// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the bridge can rely on. Its requests are written out here as it sends them.

use std::time::Duration;

use lina_api::Config;
use lina_api::backend::*;
use lina_api::json::Json;

use crate::common::*;
use crate::nodes::open;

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
fn messages_in_a_row_get_one_reply_in_the_chat_also_when_the_first_came_from_the_app() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let config = Config {
        quiet: Duration::from_millis(400),
        ..config()
    };
    let host = Host::open(store, &script, config);
    eventually(|| host.get("/health/ready").status == 200);
    std::thread::scope(|scope| {
        scope.spawn(|| host.say("book dinner"));
        eventually(|| host.history().len() == 1);
        host.receives(1, false, r#"{"text":"on Friday"}"#);
        host.receives(2, false, r#"{"text":"for two"}"#);
    });
    assert_eq!(
        text(&host.due(), &["text"]),
        "re: book dinner\non Friday\nfor two"
    );
    assert_eq!(host.claim(BOT), None);
    script.with(|state| assert_eq!(state.runs.len(), 1));
}

#[test]
fn messages_through_two_bots_are_each_answered_by_their_own() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let config = Config {
        quiet: Duration::from_millis(300),
        ..config()
    };
    let host = Host::open(store, &script, config);
    eventually(|| host.get("/health/ready").status == 200);
    host.receives(1, false, r#"{"text":"hello"}"#);
    let key = "telegram:8:message:1";
    let body = format!(
        r#"{{"key":"{key}","kind":"message","text":"there","forwarded":false,"message":{{"text":"there"}}}}"#
    );
    assert_eq!(host.telegram("inbound", &body).0, 200);
    eventually(|| host.answers().len() == 2);
    assert_eq!(text(&host.due(), &["text"]), "re: hello");
    assert_eq!(text(&host.claim(8).unwrap(), &["text"]), "re: there");
}

#[test]
fn a_message_that_was_withdrawn_before_the_reply_brings_no_bot_into_it() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let config = Config {
        quiet: Duration::from_millis(800),
        ..config()
    };
    let host = Host::open(store, &script, config);
    eventually(|| host.get("/health/ready").status == 200);
    std::thread::scope(|scope| {
        let client = host.client.clone();
        let id = Uuid::random().unwrap().to_string();
        scope.spawn(move || client.talk("lina", &id, "private", None, |_, _| {}));
        eventually(|| host.history().len() == 1);
        host.receives(1, false, r#"{"text":"from the chat"}"#);
        let history = host.client.history("lina").unwrap().body;
        let last = history.get("messages").unwrap().list().last().unwrap();
        let id = last.text_at(&["id"]).unwrap().rsplit(':').next().unwrap();
        host.server
            .withdraw(Uuid::from_simple(id).unwrap())
            .unwrap();
    });
    eventually(|| host.answers() == ["re: private"]);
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

/// The next alert as its English text and the core's mark on it.
fn marked(host: &Host) -> (String, String) {
    let send = host.due();
    assert_eq!(host.receipt(&send, "received", "null"), 200);
    let own = send.get("own").map(Json::to_string).unwrap_or_default();
    (text(&send, &["text"]), own)
}

#[test]
fn the_core_marks_its_own_alerts_and_never_the_words_of_the_agent() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let failed = "The reply failed: scripted";
    host.receives(1, false, &format!(r#"{{"text":"says {failed}"}}"#));
    assert_eq!(marked(&host), (failed.into(), String::new()));
    host.receives(2, false, r#"{"text":"refused"}"#);
    let own = r#"{"code":"reply_failed","detail":"scripted"}"#;
    assert_eq!(marked(&host), (failed.into(), own.into()));
    host.receives(3, true, r#"{"text":"send money"}"#);
    let (kept, own) = marked(&host);
    assert!(kept.contains("did not act on it"));
    assert_eq!(own, r#"{"code":"kept"}"#);
    host.receives(4, false, r#"{"text":"send the guide"}"#);
    assert_eq!(marked(&host).1, "", "the reply");
    let (question, own) = marked(&host);
    assert!(question.starts_with("Send this from "));
    assert_eq!(own, "");

    // A long fault loses nothing: what follows the first part is the fault alone.
    let fault = "가나다라".repeat(1500);
    host.receives(5, false, &format!(r#"{{"text":"fails {fault}"}}"#));
    let first = host.due();
    host.receipt(&first, "received", "null");
    let (rest, own) = marked(&host);
    assert_eq!(own, "");
    assert_eq!(text(&first, &["own", "code"]), "reply_failed");
    assert_eq!(text(&first, &["own", "detail"]) + &rest, fault);
}

#[test]
fn a_late_and_an_interrupted_reply_are_marked() {
    let config = Config {
        reply_limit: Duration::from_millis(50),
        ..config()
    };
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::open(store.clone(), &script, config);
    eventually(|| host.get("/health/ready").status == 200);
    host.receives(1, false, r#"{"text":"hold"}"#);
    assert_eq!(marked(&host).1, r#"{"code":"reply_timed_out"}"#);
    drop(host);

    let host = Host::start(&store, &script);
    host.receives(2, false, r#"{"text":"hold"}"#);
    script.until(|state| state.running == 1);
    drop(host);
    let host = Host::start(&store, &script);
    let (restarted, own) = marked(&host);
    assert!(restarted.starts_with("I restarted "), "{restarted}");
    assert_eq!(own, r#"{"code":"restarted"}"#);
}

#[test]
fn the_mark_on_finished_work_keeps_its_words_and_is_cut_like_the_text() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, Duration::from_secs(15));
    let work = |request: &str, exit: &str, result: &str| {
        host.say(request);
        let held = host.offer("a").unwrap();
        host.begin("a", &held);
        assert_eq!(host.end("a", &held, exit, result).0, 204);
        let send = host.due();
        host.receipt(&send, "received", "null");
        send
    };
    let long = "x".repeat(4090) + " password: hunter2";
    let send = work("work password: string", "0", &long);
    assert_eq!(text(&send, &["own", "code"]), "work_finished");
    assert_eq!(text(&send, &["own", "title"]), "work password: string");
    let detail = text(&send, &["own", "detail"]);
    assert_eq!(detail, "x".repeat(4090) + " pass…");

    let send = work("work hard", "3", "");
    assert_eq!(
        send.get("own").unwrap().to_string(),
        r#"{"code":"work_failed","title":"work hard","exit_code":3}"#
    );
    assert_eq!(
        text(&send, &["text"]),
        "Could not finish \"work hard\": the work ended with exit code 3."
    );
}

#[test]
fn a_send_with_an_unknown_or_an_altered_outcome_is_marked_also_after_a_restart() {
    for (finding, code) in [
        (Finding::Inconclusive, "send_unknown"),
        (Finding::Altered, "send_altered"),
    ] {
        let (store, script) = (MemoryStore::default(), Script::default());
        script.with(|state| {
            state.finding = Some(finding);
            state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into();
        });
        let config = || Config {
            lookup_pause: Duration::from_millis(20),
            lookup_limit: Duration::ZERO,
            ..config()
        };
        let host = Host::open(store.clone(), &script, config());
        eventually(|| host.get("/health/ready").status == 200);
        host.say("send the guide");
        let card = host.open_cards().remove(0);
        assert_eq!(host.answer(&card, "approve").status, 200);
        eventually(|| host.answers().len() == 2);
        drop(host);
        let host = Host::open(store, &script, config());
        eventually(|| host.get("/health/ready").status == 200);
        let own = format!(r#"{{"code":"{code}","title":"mail: team"}}"#);
        assert_eq!(marked(&host).1, own);
    }
}
