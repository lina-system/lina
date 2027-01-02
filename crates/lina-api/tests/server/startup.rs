// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

use lina_api::backend::*;
use lina_api::client::Client;
use lina_api::{Config, Server};

use crate::common::*;

/// Fails with `fault` from the entry number `at` on.
struct Broken {
    inner: MemoryStore,
    at: usize,
    fault: FaultKind,
}

impl StoreBackend for Broken {
    fn open(&mut self) -> Result<Vec<Logged>, Fault> {
        if self.at == 0 {
            return Err(fault(self.fault));
        }
        self.inner.open()
    }

    fn append(&mut self, key: LogKey, request: Uuid, entry: &Entry) -> Result<Appended, Fault> {
        self.at -= 1;
        if self.at == 0 {
            self.at = 1;
            return Err(fault(self.fault));
        }
        self.inner.append(key, request, entry)
    }

    fn is_withdrawn(&mut self, request: Uuid) -> Result<bool, Fault> {
        self.inner.is_withdrawn(request)
    }

    fn withdraw(&mut self, request: Uuid) -> Result<(), Fault> {
        StoreBackend::withdraw(&mut self.inner, request)
    }

    fn alerts(&mut self) -> &mut dyn AlertLedger {
        self.inner.alerts()
    }

    fn sends(&mut self) -> &mut dyn SendLedger {
        self.inner.sends()
    }
}

#[test]
fn a_starting_core_is_alive_but_takes_no_request() {
    let script = Script::default();
    script.with(|state| state.start_shut = true);
    let host = Host::open(MemoryStore::default(), &script, config());
    assert_eq!(host.get("/health/live").status, 200);
    let ready = host.get("/health/ready");
    assert_eq!((ready.status, ready.code()), (503, Some("not_ready")));
    assert_eq!(host.say("early").1.refused, Some((503, "not_ready".into())));
    script.with(|state| state.start_shut = false);
    eventually(|| host.get("/health/ready").status == 200);
    assert!(host.history().is_empty());
}

#[test]
fn a_journal_that_cannot_be_trusted_stops_requests_but_not_the_process() {
    for kind in [FaultKind::DependencyDown, FaultKind::OutcomeUnknown] {
        for at in [0, 1, 3] {
            let script = Script::default();
            let store = Broken {
                inner: MemoryStore::default(),
                at,
                fault: kind,
            };
            let host = Host::open(store, &script, config());
            if at > 0 {
                eventually(|| host.get("/health/ready").status == 200);
                assert_eq!(host.say("replay").1.answer, None);
            }
            eventually(|| host.get("/health/ready").code() == Some("dependency_down"));
            assert_eq!(host.get("/health/live").status, 200);
            assert_eq!(
                host.say("more").1.refused,
                Some((503, "dependency_down".into()))
            );
        }
    }
}

#[test]
fn a_write_that_did_not_happen_can_be_sent_again() {
    let script = Script::default();
    let store = Broken {
        inner: MemoryStore::default(),
        at: 1,
        fault: FaultKind::Transient,
    };
    let host = Host::open(store, &script, config());
    eventually(|| host.get("/health/ready").status == 200);
    assert_eq!(host.say("hello").1.refused, Some((503, "transient".into())));
    assert_eq!(host.get("/health/ready").status, 200);
    assert!(host.history().is_empty());
}

#[test]
fn only_the_token_or_an_unused_ticket_gets_in() {
    let host = Host::start(&MemoryStore::default(), &Script::default());
    let url = format!("http://{}", host.server.addr());
    let stranger = Client::new(&url, "wrong-token").unwrap();
    assert_eq!(
        stranger.history("lina").unwrap().code(),
        Some("unauthorized")
    );
    assert!(stranger.events(None).is_err());

    let issued = host
        .client
        .call("POST", "/api/lina/events/ticket", None)
        .unwrap();
    let ticket = issued.body.text_at(&["ticket"]).unwrap();
    let open = |path: &str| {
        host.raw(&format!(
            "GET /api/lina/{path}?ticket={ticket} HTTP/1.1\r\nHost: x\r\n\r\n"
        ))
    };
    // A ticket opens the event stream and nothing else, and only once.
    assert!(open("goals/items").starts_with("HTTP/1.1 401 "));
    assert!(open("events").starts_with("HTTP/1.1 400 "));
    assert!(open("events").starts_with("HTTP/1.1 401 "));
}

#[test]
fn plain_http_is_served_on_loopback_only() {
    let start = |listen: &str, token: &str| {
        let (store, script) = (MemoryStore::default(), Script::default());
        Server::start(
            listen,
            token.into(),
            config(),
            Box::new(store),
            Box::new(MemoryChannels::default()),
            Box::new(script),
            Box::new(NoWorkers),
        )
    };
    assert!(start("0.0.0.0:0", TOKEN).is_err());
    assert!(start("127.0.0.1:0", "").is_err());
    assert!(Client::new("http://192.0.2.1:80", TOKEN).is_err());
}

#[test]
fn broken_and_unsupported_requests_are_refused_without_a_message() {
    let host = Host::start(&MemoryStore::default(), &Script::default());
    let post = |headers: &str, body: &str| {
        host.raw(&format!(
            "POST /api/lina/agents/lina/talk HTTP/1.1\r\nX-Lina-Token: {TOKEN}\r\n{headers}\r\n{body}"
        ))
    };
    let send = |body: &str| {
        let length = body.len();
        post(
            &format!("X-Lina-Client: terminal\r\nContent-Length: {length}\r\n"),
            body,
        )
    };
    let long = format!(
        r#"{{"parts":[{{"type":"text","text":"{}"}}]}}"#,
        "x".repeat(4001)
    );
    for (answer, wanted) in [
        (host.raw("nonsense\r\n\r\n"), "400"),
        (
            host.raw(&format!("GET /{} HTTP/1.1\r\n\r\n", "x".repeat(20_000))),
            "400",
        ),
        (post("Content-Length: 2\r\n", "{}"), "400"),
        (
            post(
                "X-Lina-Client: terminal\r\nTransfer-Encoding: chunked\r\n",
                "0\r\n\r\n",
            ),
            "411",
        ),
        (
            post(
                "X-Lina-Client: terminal\r\nContent-Length: 99999999\r\n",
                "",
            ),
            "413",
        ),
        (send("{"), "400"),
        (send(r#"{"parts":[{"type":"text","text":" "}]}"#), "400"),
        (
            send(r#"{"id":"7","parts":[{"type":"text","text":"x"}]}"#),
            "400",
        ),
        (
            send(r#"{"after_this":"yes","parts":[{"type":"text","text":"x"}]}"#),
            "400",
        ),
        // Dropping a field that is not supported would change what was asked.
        (
            send(r#"{"reply_to":"x","parts":[{"type":"text","text":"x"}]}"#),
            "400",
        ),
        (send(r#"{"parts":[{"type":"image","url":"data:"}]}"#), "400"),
        (send(&long), "413"),
    ] {
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {wanted} ")),
            "{answer:.300}"
        );
    }
    assert_eq!(
        host.get("/api/lina/agents/nova/talk").code(),
        Some("unknown_agent")
    );
    assert_eq!(host.get("/api/lina/agents/lina/talk/stop").status, 405);
    assert_eq!(host.get("/api/lina/world").status, 404);
    assert!(host.history().is_empty());
}

#[test]
fn a_journal_that_fails_ends_the_reply_that_is_still_open() {
    let script = Script::default();
    // The message, the begin of its reply and the first piece are written. The next message is not.
    let store = Broken {
        inner: MemoryStore::default(),
        at: 4,
        fault: FaultKind::DependencyDown,
    };
    let host = Host::open(store, &script, config());
    eventually(|| host.get("/health/ready").status == 200);
    let (client, (sender, faults)) = (host.client.clone(), channel());
    thread::spawn(move || {
        let id = Uuid::random().unwrap().to_string();
        client.talk("lina", &id, "hold", None, |event, data| {
            if event == "error" {
                let _ = sender.send(data.text_at(&["fault"]).map(str::to_owned));
            }
        })
    });
    eventually(|| {
        let history = host.client.history("lina").unwrap().body;
        let reply = history.get("reply").and_then(|reply| reply.list().first());
        reply.is_some_and(|reply| reply.text_at(&["content"]) == Some("a part"))
    });
    assert!(host.say("next").1.refused.is_some());
    let fault = faults.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(fault.as_deref(), Some("dependency_down"));
    // Its work is told to end as well, since no outcome can be written.
    script.until(|state| state.running == 0);
}

#[test]
fn a_withdrawal_ends_the_running_reply_and_removes_the_text_from_memory() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (secret, _) = host.say("the code is 7");
    let running = Uuid::random().unwrap();
    thread::scope(|scope| {
        let held = scope.spawn(|| host.talk(running, "hold", None));
        script.until(|state| state.running == 1);
        host.server.withdraw(secret).unwrap();
        // The reply could have built on the text.
        assert_eq!(held.join().unwrap().answer, None);
    });
    assert_eq!(script.with(|state| state.starts), 2);
    let history = host.history();
    assert!(
        history.iter().all(|(.., text)| !text.contains("the code")),
        "{history:?}"
    );
    host.say("hello");
    let ask = script.with(|state| state.asks.pop().unwrap());
    let earlier = ask.earlier.iter();
    let texts = earlier.flat_map(|last| [Some(&last.request), last.answer.as_ref()]);
    assert!(
        texts.flatten().all(|text| !text.contains("the code")),
        "the next reply still gets it"
    );
}

#[test]
fn nothing_is_withdrawn_while_an_approved_message_goes_out() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (request, _) = host.say("send see you at nine");
    let card = host.open_cards().remove(0);
    script.with(|state| state.send_shut = true);
    thread::scope(|scope| {
        let approval = scope.spawn(|| host.answer(&card, "approve"));
        script.until(|state| state.sends.len() == 1);
        let refused = host.server.withdraw(request).unwrap_err();
        assert_eq!(refused.kind, FaultKind::Transient);
        script.with(|state| state.send_shut = false);
        assert_eq!(approval.join().unwrap().status, 200);
    });
    host.server.withdraw(request).unwrap();
}

/// Leaves a message without an end and starts again after its time is over.
fn cut_off(store: &MemoryStore, script: &Script, between: impl FnOnce(Uuid)) -> Host {
    let limit = Duration::from_millis(400);
    let config = Config {
        reply_limit: limit,
        ..config()
    };
    let host = Host::open(store.clone(), script, config);
    eventually(|| host.get("/health/ready").status == 200);
    let id = Uuid::random().unwrap();
    let client = host.client.clone();
    let said = thread::spawn(move || {
        let _ = client.talk("lina", &id.to_string(), "hold", None, |_, _| {});
    });
    script.until(|state| state.running == 1);
    drop(host);
    said.join().unwrap();
    thread::sleep(limit);
    between(id);
    script.with(|state| state.recovered = Some("the whole answer".into()));
    Host::start(store, script)
}

#[test]
fn an_answer_that_is_recovered_after_its_time_was_over_does_not_block_the_next_start() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = cut_off(&store, &script, |_| {});
    assert_eq!(host.answers(), ["the whole answer"]);
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(host.answers(), ["the whole answer"]);
}

#[test]
fn no_answer_is_recovered_for_a_withdrawn_request() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = cut_off(&store, &script, |request| store.withdraw(request));
    let history = host.history();
    assert!(
        !format!("{history:?}").contains("the whole answer"),
        "{history:?}"
    );
}

#[test]
fn a_stop_that_may_not_have_ended_everything_is_not_shown_as_done() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let id = Uuid::random().unwrap();
    let mut events = vec![];
    thread::scope(|scope| {
        let said = scope.spawn(|| {
            let mut events = vec![];
            let talk = |event: &str, data: &lina_api::json::Json| {
                events.push((event.to_owned(), data.to_string()));
            };
            let sent = host
                .client
                .talk("lina", &id.to_string(), "survives", None, talk);
            sent.unwrap();
            events
        });
        script.until(|state| state.running == 1);
        host.client.stop("lina", &message_id(id)).unwrap();
        events = said.join().unwrap();
    });
    assert!(
        events.iter().all(|(event, _)| event != "run.cancelled"),
        "{events:?}"
    );
    let unknown =
        |(event, data): &(String, String)| event == "error" && data.contains("outcome_unknown");
    assert!(events.iter().any(unknown), "{events:?}");
    assert!(host.say("hello").1.answer.is_some());
}
