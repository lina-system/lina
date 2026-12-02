//! `@file:` and `@url:` references in a message (lina#1072): expanded once before the message is stored, a file only
//! inside the working folder and as read_file may read it, and refused whole when they hold more than half of the
//! model's context window.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::thread;

use serde_json::Value;

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support::{self, Database};

use super::{alpha, client, events, owner, post, workdir};

/// The content of the last message of magpie's only request.
fn sent(magpie: &Magpie) -> String {
    let requests = magpie.requests();
    assert_eq!(requests.len(), 1);
    let messages = requests[0].body["messages"].as_array().unwrap();
    messages.last().unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The content of the owner's stored message.
async fn stored(database: &Database) -> String {
    owner(database)
        .await
        .query_one(
            "SELECT content FROM memory.messages WHERE role = 'user'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

fn answers(frames: &[super::Frame]) {
    assert_eq!(
        events(frames),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
}

#[tokio::test]
async fn a_file_in_the_working_folder_is_attached_to_the_stored_message() {
    let database = support::database("references_file");
    alpha(&database);
    let workdir = workdir(&database, "references_file");
    fs::write(workdir.join("notes.txt"), "Buy oat milk.").unwrap();
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Noted.".into()], None)]);
    let core = Core::start(&database, &magpie);

    answers(&post(&core, "alpha", "What do I need (see @file:notes.txt)?").await);

    let content = sent(&magpie);
    assert!(
        content.ends_with(
            " UTC\n\nWhat do I need (see @file:notes.txt)?\n\n--- Attached Context ---\n\n\
             @file:notes.txt\n```\nBuy oat milk.\n```"
        ),
        "{content:?}"
    );
    assert_eq!(stored(&database).await, content);
}

#[tokio::test]
async fn an_environment_file_a_credential_store_and_a_file_outside_the_folder_are_refused() {
    let database = support::database("references_refused");
    alpha(&database);
    let workdir = workdir(&database, "references_refused");
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let home = tmp.join("references_refused_home");
    fs::create_dir_all(&home).unwrap();
    fs::write(workdir.join(".env"), "MARKER=env-file-marker-6113\n").unwrap();
    fs::write(
        home.join("auth.json"),
        r#"{"marker": "auth-store-marker-2087"}"#,
    )
    .unwrap();
    let outside = tmp.join("references_refused_outside.txt");
    fs::write(&outside, "outside-marker-9450").unwrap();
    let magpie = Magpie::start(vec![Reply::Stream(vec!["None of them.".into()], None)]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);
    let auth = format!("@file:{}", home.join("auth.json").display());
    let far = format!("@file:{}", outside.display());

    answers(&post(&core, "alpha", &format!("Read @file:.env {auth} {far}")).await);

    let content = sent(&magpie);
    let (_, missed) = content
        .split_once("\n\n--- References not expanded ---\n")
        .unwrap();
    let lines: Vec<&str> = missed.lines().collect();
    assert_eq!(lines.len(), 3, "{content:?}");
    for ((line, raw), reason) in lines.iter().zip(["@file:.env", &auth, &far]).zip([
        "secret-bearing environment file",
        "LINA credential store",
        "outside the agent's working folder",
    ]) {
        assert!(line.starts_with(&format!("- {raw}: ")), "{line:?}");
        assert!(line.contains(reason), "{line:?}");
    }
    let body = magpie.requests()[0].body.to_string();
    for marker in [
        "env-file-marker-6113",
        "auth-store-marker-2087",
        "outside-marker-9450",
    ] {
        assert!(!body.contains(marker), "{marker} reached the model");
    }
}

#[tokio::test]
async fn a_working_folder_that_is_gone_refuses_a_file_reference() {
    let database = support::database("references_folder_gone");
    alpha(&database);
    let workdir = workdir(&database, "references_folder_gone");
    fs::remove_dir_all(&workdir).unwrap();
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("references_folder_gone.txt");
    fs::write(&file, "unchecked-marker-3318").unwrap();
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Nothing.".into()], None)]);
    let core = Core::start(&database, &magpie);

    answers(&post(&core, "alpha", &format!("Read @file:{}", file.display())).await);

    let content = sent(&magpie);
    assert!(
        content.contains(&format!(
            "\n\n--- References not expanded ---\n- @file:{}: the working folder cannot be resolved",
            file.display()
        )),
        "{content:?}"
    );
    let body = magpie.requests()[0].body.to_string();
    assert!(!body.contains("unchecked-marker-3318"));
}

#[tokio::test]
async fn a_url_reference_attaches_the_fetched_text() {
    let database = support::database("references_url");
    alpha(&database);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(socket.try_clone().unwrap());
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 2 {
            line.clear();
        }
        let body = "fetched-page-text-5702";
        write!(
            socket,
            "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Read it.".into()], None)]);
    let core = Core::start(&database, &magpie);
    let reference = format!("@url:http://{address}/page.txt");

    answers(&post(&core, "alpha", &format!("Summarize {reference}.")).await);

    let content = sent(&magpie);
    assert!(
        content.ends_with(&format!(
            "\n\n--- Attached Context ---\n\n{reference}\n```\nfetched-page-text-5702\n```"
        )),
        "{content:?}"
    );
}

#[tokio::test]
async fn references_over_half_the_context_window_are_refused_and_nothing_is_stored() {
    let database = support::database("references_too_large");
    alpha(&database);
    let workdir = workdir(&database, "references_too_large");
    // Half of a window of 10 tokens is 5 tokens, 20 bytes.
    fs::write(workdir.join("long.txt"), "x".repeat(21)).unwrap();
    let owner = owner(&database).await;
    owner
        .execute(
            "UPDATE memory.agents SET context_window = 10 WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let response = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&serde_json::json!({"message": "Read @file:long.txt"}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 413);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "references_too_large");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("context window"), "{message:?}");
    assert!(magpie.requests().is_empty());
    let counts = owner
        .query_one(
            "SELECT (SELECT count(*) FROM memory.turns), (SELECT count(*) FROM memory.messages)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!((counts.get::<_, i64>(0), counts.get::<_, i64>(1)), (0, 0));
}
