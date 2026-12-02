//! Outbound webhooks (lina#1251): the `hooks.outbound` targets of hooks.json, each POSTed the events it names by a
//! worker the turn never waits for, signed over the raw body and sent once more after a 5xx.

use std::collections::BTreeMap;
use std::io::BufReader;
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2_0_11::Sha256;
use uuid::Uuid;

use crate::magpie::Magpie;
use crate::server::Core;
use crate::support;

use super::hooks::{answers, configure, home};
use super::mcp::{core, logged, read_request, respond};
use super::{alpha, events, post};

/// A request the target took: its headers, names in lower case, and its raw body.
type Taken = (BTreeMap<String, String>, Vec<u8>);

/// A webhook target on a local port that answers every POST with one status, after holding it for a while.
struct Target {
    address: SocketAddr,
    taken: Arc<Mutex<Vec<Taken>>>,
    /// When it sent its first answer.
    answered: Arc<Mutex<Option<Instant>>>,
}

impl Target {
    fn start(status: u16, hold: Duration) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let taken = Arc::new(Mutex::new(Vec::new()));
        let answered = Arc::new(Mutex::new(None));
        let (took, said) = (Arc::clone(&taken), Arc::clone(&answered));
        thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let (took, said) = (Arc::clone(&took), Arc::clone(&said));
                thread::spawn(move || {
                    let mut reader = BufReader::new(socket);
                    while let Some((_, _, headers, body)) = read_request(&mut reader) {
                        took.lock().unwrap().push((headers, body));
                        thread::sleep(hold);
                        respond(reader.get_mut(), status, "application/json", &[], "{}");
                        said.lock().unwrap().get_or_insert_with(Instant::now);
                    }
                });
            }
        });
        Self {
            address,
            taken,
            answered,
        }
    }

    fn url(&self) -> String {
        format!("http://{}/events", self.address)
    }

    /// The requests it took, once it has `count`.
    async fn took(&self, count: usize) -> Vec<Taken> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let taken = self.taken.lock().unwrap().clone();
            if taken.len() >= count {
                return taken;
            }
            assert!(
                Instant::now() < deadline,
                "{} of {count} requests",
                taken.len()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// When it sent its first answer, once it has.
    async fn answered(&self) -> Instant {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(answered) = *self.answered.lock().unwrap() {
                return answered;
            }
            assert!(Instant::now() < deadline, "no answer");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Long enough for a second try, a second after the first, to arrive.
const SETTLE: Duration = Duration::from_millis(2500);

#[tokio::test]
async fn a_post_llm_call_target_gets_one_post_per_completed_turn_signed_over_its_raw_body() {
    let name = "hooks_webhook_signed";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let target = Target::start(204, Duration::ZERO);
    let secret = Uuid::new_v4().simple().to_string();
    configure(
        &home,
        json!({"hooks": {"outbound": [{
            "url": target.url(),
            "events": ["post_llm_call"],
            "name": "audit",
            "secret_env": "AUDIT_SECRET",
        }]}}),
        &[],
    );
    let magpie = Magpie::start(vec![answers()]);
    let core = Core::start_with(
        &database,
        &magpie,
        &[
            ("LINA_HOME", home.to_str().unwrap()),
            ("AUDIT_SECRET", &secret),
        ],
    );

    post(&core, "alpha", "Say hello.").await;

    target.took(1).await;
    tokio::time::sleep(SETTLE).await;
    let taken = target.taken.lock().unwrap().clone();
    let [(headers, body)] = &taken[..] else {
        panic!("{} requests", taken.len())
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    let digest: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        headers["x-hermes-signature-256"],
        format!("sha256={digest}")
    );
    assert_eq!(headers["x-hermes-event"], "post_llm_call");
    assert_eq!(headers["content-type"], "application/json");
    assert_eq!(headers["user-agent"], "lina-core");
    let payload: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(payload["hook_event_name"], "post_llm_call");
    assert_eq!(payload["extra"]["assistant_response"], "Done.");
    assert!(
        payload["extra"]["user_message"]
            .as_str()
            .unwrap()
            .ends_with("Say hello."),
        "{payload}"
    );
    assert_eq!(
        payload["delivery_id"],
        headers["x-hermes-delivery"].as_str()
    );
    assert!(
        payload["timestamp"].as_str().unwrap().ends_with('Z'),
        "{payload}"
    );
}

#[tokio::test]
async fn a_target_that_answers_500_is_sent_the_same_delivery_once_more_and_then_it_is_dropped() {
    let name = "hooks_webhook_retry";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let target = Target::start(500, Duration::ZERO);
    configure(
        &home,
        json!({"hooks": {"outbound": [{"url": target.url(), "events": ["post_llm_call"]}]}}),
        &[],
    );
    let magpie = Magpie::start(vec![answers()]);
    let core = core(&database, &magpie, &home);

    post(&core, "alpha", "Say hello.").await;

    target.took(2).await;
    logged(&core, "it is dropped").await;
    tokio::time::sleep(SETTLE).await;
    let taken = target.taken.lock().unwrap().clone();
    assert_eq!(taken.len(), 2);
    assert_eq!(
        taken[0].0["x-hermes-delivery"],
        taken[1].0["x-hermes-delivery"]
    );
    assert_eq!(taken[0].1, taken[1].1);
}

#[tokio::test]
async fn a_target_that_holds_its_answer_does_not_delay_the_reply_to_the_person() {
    let name = "hooks_webhook_slow";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let hold = Duration::from_secs(5);
    let target = Target::start(200, hold);
    configure(
        &home,
        json!({"hooks": {"outbound": [{
            "url": target.url(),
            "events": ["pre_llm_call", "post_llm_call"],
        }]}}),
        &[],
    );
    let magpie = Magpie::start(vec![answers()]);
    let core = core(&database, &magpie, &home);

    let started = Instant::now();
    let frames = post(&core, "alpha", "Say hello.").await;
    let ended = Instant::now();

    assert_eq!(events(&frames).last(), Some(&"done"));
    assert!(ended - started < hold, "{:?}", ended - started);
    let taken = target.took(1).await;
    let first: Value = serde_json::from_slice(&taken[0].1).unwrap();
    assert_eq!(first["hook_event_name"], "pre_llm_call");
    assert!(target.answered().await > ended);
}
