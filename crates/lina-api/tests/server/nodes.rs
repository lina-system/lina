// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the core does for a node, in the requests of `platform-node.yaml`.

use std::thread;
use std::time::Duration;

use lina_api::backend::*;
use lina_api::json::Json;
use lina_api::{Config, NodeAccess};

use crate::common::*;

/// The hash of `["demo",null,null,null,null]`.
const SETUP: &str = "564be58e92faa41d64956988ca91783852539bd04ac602e4dcec7e149af6f050";
const IDLE: &str = r#""build":"0.0.1","tools":["demo"],"room":1,"claims":[],"facts":{}"#;

pub fn open(store: &MemoryStore, script: &Script, lease: Duration) -> Host {
    let node = |id: &str| NodeAccess {
        id: id.into(),
        token: format!("{id}-token"),
    };
    let config = Config {
        nodes: vec![node("a"), node("b")],
        node_lease: lease,
        ..Config::default()
    };
    let host = Host::open(store.clone(), script, config);
    eventually(|| host.get("/health/ready").status == 200);
    host
}

fn code(body: &Json) -> Option<&str> {
    body.text_at(&["error", "code"])
}

fn field(value: &Json, name: &str) -> String {
    value.text_at(&[name]).unwrap().to_owned()
}

/// A run and the claim on it.
#[derive(Clone)]
pub struct Held(String, String);

impl Held {
    fn json(&self) -> String {
        format!(r#"{{"run":"{}","claim":"{}"}}"#, self.0, self.1)
    }
}

impl Host {
    fn node(&self, node: &str, route: &str, body: &str) -> (u16, Json) {
        let answer = self.raw(&format!(
            "POST /api/lina/node/{route} HTTP/1.1\r\nAuthorization: Bearer {node}-token\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, Json::parse(body).unwrap_or(Json::Null))
    }

    fn poll(&self, node: &str, body: &str) -> Json {
        let (status, answer) = self.node(node, "poll", &format!("{{{body}}}"));
        assert_eq!(status, 200, "{answer}");
        answer
    }

    pub fn offer(&self, node: &str) -> Option<Held> {
        let answer = self.poll(node, IDLE);
        let offer = answer.get("prepare")?;
        assert_eq!(offer.text_at(&["setup"]), Some(SETUP));
        assert_eq!(offer.get("brief"), None, "the brief waits for the start");
        Some(Held(field(offer, "run"), field(offer, "claim")))
    }

    pub fn begin(&self, node: &str, held: &Held) -> Json {
        self.poll(
            node,
            &format!(
                r#""start":{{"run":"{}","claim":"{}","observed":{{"node":"0.0.1","setup":"{SETUP}"}}}}"#,
                held.0, held.1
            ),
        )
    }

    pub fn end(&self, node: &str, held: &Held, exit: &str, result: &str) -> (u16, Json) {
        let body = format!(
            r#"{{"claim":"{}","cause":"exit","exit_code":{exit},"result":"{result}","head":null}}"#,
            held.1
        );
        self.node(node, &format!("runs/{}/end", held.0), &body)
    }

    fn stops(&self, node: &str, held: &Held) -> bool {
        let body = format!(
            r#""build":"0.0.1","tools":["demo"],"room":0,"claims":[{}],"facts":{{}}"#,
            held.json()
        );
        let answer = self.poll(node, &body);
        let stop = answer.get("stop").unwrap().list();
        stop.iter().any(|run| run.text() == Some(&held.0))
    }
}

#[test]
fn a_job_runs_under_one_claim_and_its_result_counts_once() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, Duration::from_secs(15));
    assert!(host.offer("a").is_none());
    host.say("work sort the photos");
    assert_eq!(host.goal().0, "not_started");
    let abandoned = host.offer("a").unwrap();
    assert!(host.offer("b").is_none(), "node a prepares it");
    // The answer was lost, and the node asks again.
    let held = host.offer("a").unwrap();
    assert_eq!(abandoned.0, held.0);
    let late = host.begin("a", &abandoned);
    assert_eq!(late.get("run"), Some(&Json::Null));
    assert_eq!(host.begin("b", &held).get("run"), Some(&Json::Null));
    for _ in 0..2 {
        let given = host.begin("a", &held);
        let run = given.get("run").unwrap();
        assert_eq!(run.text_at(&["brief"]), Some("sort the photos"));
        assert_eq!(run.text_at(&["claim"]), Some(&*held.1));
    }
    assert_eq!(host.goal().0, "running");
    assert!(!host.stops("a", &held));
    assert!(host.stops("a", &abandoned));

    for stale in [&abandoned, &Held(abandoned.1.clone(), held.1.clone())] {
        let (status, body) = host.end("a", stale, "0", "old");
        assert_eq!((status, code(&body)), (409, Some("stale_claim")));
    }
    assert_eq!(host.end("b", &held, "0", "other").0, 409);
    assert_eq!(host.answers().len(), 1);
    assert_eq!(host.end("a", &held, "0", "42 photos").0, 204);
    drop(host);
    let host = open(&store, &script, Duration::from_secs(15));
    assert_eq!(
        host.end("a", &held, "0", "42 photos").0,
        204,
        "a lost answer"
    );
    let (status, body) = host.end("a", &held, "0", "43 photos");
    assert_eq!((status, code(&body)), (409, Some("changed_report")));
    let answers = host.answers();
    assert_eq!(answers.len(), 2);
    assert!(answers[1].ends_with("42 photos"));
    // A result is no proof. Only a receipt verifies a step.
    let (state, verified, _) = host.goal();
    assert_eq!((&*state, verified), ("waiting", Json::Int(0)));
    assert!(host.offer("a").is_none());
}

#[test]
fn a_silent_node_loses_its_claim_to_a_new_one() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, Duration::from_millis(1500));
    host.say("work slowly");
    let old = host.offer("a").unwrap();
    host.begin("a", &old);
    for _ in 0..4 {
        thread::sleep(Duration::from_millis(500));
        assert!(!host.stops("a", &old), "it is renewed");
        assert!(host.offer("b").is_none());
    }
    eventually(|| host.offer("b").is_some());
    let new = host.offer("b").unwrap();
    assert_eq!(old.0, new.0);
    host.begin("b", &new);
    assert!(host.stops("a", &old));
    assert_eq!(
        code(&host.end("a", &old, "0", "old").1),
        Some("stale_claim")
    );
    assert_eq!(host.end("b", &new, "0", "new").0, 204);
    assert_eq!(
        code(&host.end("a", &old, "0", "old").1),
        Some("stale_claim")
    );
    assert!(host.answers()[1].ends_with("new"));
}

#[test]
fn a_claim_ends_with_its_lease_though_no_other_node_asks() {
    let lease = Duration::from_secs(1);
    let held = |started: bool| {
        let host = open(&MemoryStore::default(), &Script::default(), lease);
        host.say("work slowly");
        let held = host.offer("a").unwrap();
        if started {
            assert_ne!(host.begin("a", &held).get("run"), Some(&Json::Null));
        }
        thread::sleep(lease + Duration::from_millis(200));
        (host, held)
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            let (host, old) = held(true);
            assert!(host.stops("a", &old), "too late to renew");
            let new = host.offer("a").unwrap();
            assert_eq!(old.0, new.0);
            assert_ne!(old.1, new.1);
        });
        scope.spawn(|| {
            let (host, old) = held(true);
            let (status, body) = host.end("a", &old, "0", "late");
            assert_eq!((status, code(&body)), (409, Some("stale_claim")));
            assert_eq!(host.answers().len(), 1);
        });
        scope.spawn(|| {
            let (host, old) = held(false);
            assert_eq!(host.begin("a", &old).get("run"), Some(&Json::Null));
        });
    });
}

#[test]
fn a_result_under_the_hash_of_an_old_claim_is_refused() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, Duration::from_secs(15));
    host.say("work once");
    host.offer("a").unwrap();
    let held = host.offer("a").unwrap();
    host.begin("a", &held);
    drop(host);
    let journal = store.clone().open().unwrap().into_iter();
    let hashes: Vec<String> = journal
        .filter_map(|(_, entry)| match entry {
            Entry::Job {
                step: JobStep::Claimed { claim_hash, .. },
                ..
            } => Some(claim_hash.iter().map(|b| format!("{b:02x}")).collect()),
            _ => None,
        })
        .collect();
    let [old, current] = &hashes[..] else {
        panic!("two claims were made");
    };
    let host = open(&store, &script, Duration::from_secs(15));
    let result = |node: &str, hash: &str| {
        let body = format!(
            r#"{{"run":"{}","node":"a","claim_hash":"{hash}","result":"r","exit_code":0}}"#,
            held.0
        );
        host.node(node, "result", &body)
    };
    assert_eq!(code(&result("a", old).1), Some("stale_claim"));
    assert_eq!(code(&result("b", current).1), Some("stale_claim"));
    assert_eq!(result("a", "00").0, 422);
    assert_eq!(result("a", current).0, 204);
    assert_eq!(result("a", old).0, 409);
    assert_eq!(result("a", current).0, 204);
    assert_eq!(host.answers().len(), 2);
}

#[test]
fn a_corrected_request_stops_its_run_and_takes_no_result() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, Duration::from_secs(15));
    let (old, _) = host.say("work on this");
    let held = host.offer("a").unwrap();
    host.begin("a", &held);
    host.talk(Uuid::random().unwrap(), "never mind", Some(old));
    assert!(host.stops("a", &held));
    assert_eq!(
        code(&host.end("a", &held, "0", "late").1),
        Some("stale_claim")
    );
    assert_eq!(host.goal().0, "stopped");
    assert!(host.offer("a").is_none());
    assert_eq!(host.answers(), ["re: never mind"]);
}

#[test]
fn failed_work_is_reported_and_not_repeated() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, Duration::from_secs(15));
    host.say("work badly");
    let held = host.offer("a").unwrap();
    host.begin("a", &held);
    assert_eq!(host.end("a", &held, "3", "").0, 204);
    assert_eq!(host.goal().0, "stuck");
    assert!(host.answers()[1].contains("exit code 3"));
    assert!(host.offer("b").is_none());
}

#[test]
fn a_released_job_goes_to_another_node_and_an_empty_poll_wakes_for_new_work() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, Duration::from_secs(15));
    let empty = host.poll("a", &format!(r#"{IDLE},"accepts_wait":true"#));
    let epoch = format!(r#""{}""#, field(&empty, "queue_epoch"));
    thread::scope(|scope| {
        let waiting = scope.spawn(|| host.node("a", "wait", &epoch));
        host.say("work now");
        assert_eq!(waiting.join().unwrap().1.to_string(), epoch);
    });
    assert_eq!(host.node("a", "wait", &epoch).1, Json::Null, "used up");
    let held = host.offer("a").unwrap();
    host.poll("a", &format!(r#""release":{}"#, held.json()));
    assert!(
        host.offer("a").is_none(),
        "it could not prepare it just now"
    );
    assert!(host.offer("b").is_some());
}

#[test]
fn a_node_token_opens_only_the_node_routes_for_a_node_of_this_version() {
    let host = open(
        &MemoryStore::default(),
        &Script::default(),
        Duration::from_secs(15),
    );
    assert_eq!(host.node("c", "poll", "{}").0, 401);
    assert_eq!(host.node("a", "kept", "{}").0, 404);
    assert_eq!(host.node("a", "poll", "{}").0, 422);
    let other = IDLE.replace("0.0.1", "0.0.2");
    let (status, body) = host.node("a", "poll", &format!("{{{other}}}"));
    assert_eq!((status, code(&body)), (426, Some("node_version")));
    let app = host.raw("GET /api/lina/goals/items HTTP/1.1\r\nX-Lina-Token: a-token\r\n\r\n");
    assert!(app.starts_with("HTTP/1.1 401 "));
    let owner = host.raw(&format!(
        "POST /api/lina/node/poll HTTP/1.1\r\nX-Lina-Token: {TOKEN}\r\nContent-Length: 2\r\n\r\n{{}}"
    ));
    assert!(owner.starts_with("HTTP/1.1 401 "));
}
