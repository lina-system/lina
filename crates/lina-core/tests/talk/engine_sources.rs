//! What a turn on the engine reads with its own `read` tool is kept as the turn's sources (lina#258): the text the tool
//! held then, linked to the call's tool row, whatever the model was shown of it.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{SocketAddr, TcpListener};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support::{self, Database};

use super::{alpha, client, owner, post, send, turns, whole, workdir};

fn read(id: &str, path: &str) -> (String, String, Value) {
    (id.to_owned(), "read".to_owned(), json!({"path": path}))
}

fn answer(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

#[derive(Debug, PartialEq)]
struct Source {
    kind: String,
    origin: String,
    body: String,
    /// The call whose tool row the source names.
    call: String,
}

/// The sources of the store, in the order they were kept. Each is checked to be a row of its tool row's turn whose
/// digest and size are its body's.
async fn sources(database: &Database) -> Vec<Source> {
    owner(database)
        .await
        .query(
            "SELECT s.kind, s.origin, s.body, m.tool_call_id, s.sha256, s.bytes, m.role, s.turn_id = m.turn_id
            FROM memory.sources s JOIN memory.messages m USING (message_id) ORDER BY s.source_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| {
            let body: String = row.get(2);
            assert_eq!(
                (row.get::<_, String>(4), row.get::<_, i64>(5)),
                (format!("{:x}", Sha256::digest(&body)), body.len() as i64)
            );
            assert_eq!((row.get::<_, &str>(6), row.get::<_, bool>(7)), ("tool", true));
            Source {
                kind: row.get(0),
                origin: row.get(1),
                body,
                call: row.get(3),
            }
        })
        .collect()
}

/// What the model was given as the results of its calls, in the last request.
fn given(magpie: &Magpie) -> String {
    let requests = magpie.requests();
    let messages = requests.last().unwrap().body["messages"]
        .as_array()
        .unwrap();
    messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["content"].to_string())
        .collect()
}

#[tokio::test]
async fn a_file_a_turn_reads_in_part_is_kept_whole_as_it_was_then() {
    let database = support::database("engine_sources_file");
    alpha(&database);
    let workdir = workdir(&database, "engine_sources_file");
    let text: String = (1..=40)
        .map(|n| format!("entry {n} of the log\n"))
        .collect();
    fs::write(workdir.join("log.txt"), &text).unwrap();
    let (release, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![read("call_part", "log.txt:3-4")]),
        Reply::Gated(vec!["Read it.".into()], gate),
    ]);
    let core = Core::start(&database, &magpie);

    let response = send(&core, "alpha", "Read the log.").await;
    // The model is asked again only once the call has its result, so the file changes after the read.
    let deadline = Instant::now() + Duration::from_secs(60);
    while magpie.requests().len() < 2 {
        assert!(Instant::now() < deadline, "the read never finished");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    fs::write(workdir.join("log.txt"), "rewritten\n").unwrap();
    release.send(()).unwrap();
    whole(response).await;

    assert_eq!(turns(&database).await, ["complete"]);
    assert_eq!(
        sources(&database).await,
        [Source {
            kind: "file".to_owned(),
            origin: workdir.join("log.txt").to_str().unwrap().to_owned(),
            body: text,
            call: "call_part".to_owned(),
        }]
    );
    // The model read its part, and what it was not shown is in no session line either.
    assert!(given(&magpie).contains("entry 3 of the log"));
    assert!(!given(&magpie).contains("entry 30 of the log"));
    let lines: i64 = owner(&database)
        .await
        .query_one(
            "SELECT count(*) FROM memory.session_lines WHERE line LIKE '%entry 30 of the log%'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(lines, 0);
}

#[tokio::test]
async fn each_file_a_turn_reads_is_one_source_and_a_read_of_nothing_is_none() {
    let database = support::database("engine_sources_once");
    alpha(&database);
    let workdir = workdir(&database, "engine_sources_once");
    fs::write(workdir.join("one.txt"), "the first file\n").unwrap();
    fs::write(workdir.join("two.txt"), "the second file\n").unwrap();
    fs::write(workdir.join("empty.txt"), "").unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![read("call_both", "one.txt;two.txt")]),
        Reply::Calls(vec![
            read("call_again", "one.txt"),
            read("call_missing", "no-such-file.txt"),
            read("call_empty", "empty.txt"),
        ]),
        answer("Read them."),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Read these.").await;

    assert_eq!(turns(&database).await, ["complete"]);
    let file = |name: &str, body: &str| Source {
        kind: "file".to_owned(),
        origin: workdir.join(name).to_str().unwrap().to_owned(),
        body: body.to_owned(),
        call: "call_both".to_owned(),
    };
    assert_eq!(
        sources(&database).await,
        [
            file("one.txt", "the first file\n"),
            file("two.txt", "the second file\n"),
        ]
    );
}

#[tokio::test]
async fn a_key_a_turn_reads_does_not_reach_the_sources() {
    let database = support::database("engine_sources_key");
    alpha(&database);
    let workdir = workdir(&database, "engine_sources_key");
    let text = "before\n-----BEGIN PRIVATE KEY-----\nbm90LWEtcmVhbC1rZXk=\n-----END PRIVATE KEY-----\n\
                token ghp_inventedinventedinvented\nafter\n";
    fs::write(workdir.join("deploy.txt"), text).unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![read("call_key", "deploy.txt")]),
        answer("Read it."),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Read the deploy notes.").await;

    let kept = sources(&database).await;
    assert_eq!(kept.len(), 1);
    let body = &kept[0].body;
    assert!(
        body.starts_with("before\n") && body.ends_with("after\n"),
        "{body:?}"
    );
    assert!(
        !body.contains("bm90LWEtcmVhbC1rZXk=") && !body.contains("inventedinvented"),
        "{body:?}"
    );
}

#[tokio::test]
async fn an_original_too_large_to_keep_whole_is_kept_by_its_digest_and_size() {
    let database = support::database("engine_sources_large");
    alpha(&database);
    let workdir = workdir(&database, "engine_sources_large");
    // Bytes that are no UTF-8 decode to three bytes each, which takes 3 MiB past the 8 MiB kept whole.
    fs::write(workdir.join("blob.txt"), vec![0xff; 3 << 20]).unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![read("call_blob", "blob.txt:raw")]),
        answer("Read it."),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Read the blob.").await;

    let text = "\u{fffd}".repeat(3 << 20);
    let kept: Vec<(String, Option<String>, String, i64)> = owner(&database)
        .await
        .query("SELECT kind, body, sha256, bytes FROM memory.sources", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect();
    assert_eq!(
        kept,
        [(
            "file".to_owned(),
            None,
            format!("{:x}", Sha256::digest(&text)),
            text.len() as i64
        )]
    );
}

const PAGE: &str = "The release is on Friday.\nBring the notes.";

/// A server on this machine with one page; every other address is not found.
fn serve() -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for mut socket in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut lines = BufReader::new(socket.try_clone().unwrap()).lines();
                let request = lines.next().and_then(Result::ok).unwrap_or_default();
                while lines
                    .next()
                    .and_then(Result::ok)
                    .is_some_and(|line| !line.is_empty())
                {}
                let (status, body) = if request.starts_with("GET /plan.txt ") {
                    ("200 OK", PAGE)
                } else {
                    ("404 Not Found", "no such page")
                };
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\n\
                     connection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    address
}

#[tokio::test]
async fn a_page_a_turn_reads_is_a_source_and_a_page_that_is_not_there_is_none() {
    let database = support::database("engine_sources_page");
    alpha(&database);
    let address = serve();
    let page = format!("http://{address}/plan.txt");
    let gone = format!("http://{address}/gone.txt");
    let calls = || Reply::Calls(vec![read("call_page", &page), read("call_gone", &gone)]);
    let magpie = Magpie::start(vec![
        calls(),
        answer("May I?"),
        calls(),
        answer("May I read the other one too?"),
        calls(),
        answer("Read it."),
    ]);
    let core = Core::start(&database, &magpie);

    // A page on this machine needs the person's yes, one to-do for each address.
    post(&core, "alpha", "Read the plan.").await;
    assert_eq!(sources(&database).await, []);
    let api = core.agents.strip_suffix("/agents").unwrap();
    let list = async || -> Vec<Value> {
        let url = format!("{api}/work/items?on_person=true");
        let response = client().get(url).header("x-hermes-session-token", TOKEN);
        let listed: Value = response.send().await.unwrap().json().await.unwrap();
        listed["items"].as_array().unwrap().clone()
    };
    let mut cards = list().await;
    assert_eq!(cards.len(), 2, "{cards:?}");
    // The page that is not there first: its turn runs that read alone and keeps nothing.
    cards.sort_by_key(|card| !card.to_string().contains("gone.txt"));
    for (answered, card) in cards.iter().enumerate() {
        let url = format!("{api}/work/items/{}/answer", card["id"].as_str().unwrap());
        let response = client()
            .post(url)
            .header("x-hermes-session-token", TOKEN)
            .json(&json!({"option": "approve"}));
        assert_eq!(response.send().await.unwrap().status(), 200);
        // Each answer opens a turn, which reads what was approved so far.
        let deadline = Instant::now() + Duration::from_secs(60);
        while turns(&database)
            .await
            .iter()
            .filter(|state| *state == "complete")
            .count()
            < answered + 2
        {
            assert!(Instant::now() < deadline, "the answer's turn never ended");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if answered == 0 {
            assert!(given(&magpie).contains("HTTP 404"), "{}", given(&magpie));
            assert_eq!(sources(&database).await, []);
        }
    }

    let kept = sources(&database).await;
    assert_eq!(
        kept,
        [Source {
            kind: "web_page".to_owned(),
            origin: page,
            body: PAGE.to_owned(),
            call: "call_page".to_owned(),
        }]
    );
}
