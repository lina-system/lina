//! What write_file asks the person, and what it writes without asking.

use std::fs;

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use super::patch::folders;
use super::{alpha, client, data, frames, read, results, send};

fn write(path: &str, content: &str) -> Reply {
    Reply::Calls(vec![(
        "call_write".to_owned(),
        "write_file".to_owned(),
        json!({"path": path, "content": content}),
    )])
}

/// The core's app paths, `http://<address>/api/lina`.
pub(super) fn api(core: &Core) -> String {
    core.agents.strip_suffix("/agents").unwrap().to_owned()
}

/// Reads the stream until its whole approval.request frame, and returns that frame's data.
pub(super) async fn asked(stream: &mut reqwest::Response, body: &mut String) -> Value {
    read(stream, body, Some("event: approval.request\n")).await;
    while !body.ends_with("\n\n") {
        read(stream, body, Some("\n\n")).await;
    }
    data(&frames(body), "approval.request")[0].clone()
}

pub(super) async fn decide(api: &str, request: &Value, decision: &str) {
    let id = request["request_id"].as_str().unwrap();
    let response = client()
        .post(format!("{api}/approvals/{id}"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"decision": decision, "content_version": request["content_version"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
}

/// The result the model's second request carries for the call.
fn result(magpie: &Magpie) -> Value {
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    serde_json::from_str(&results(&sent[1].body)[0].1).unwrap()
}

#[tokio::test]
async fn an_instruction_file_is_written_once_the_person_approves() {
    let database = support::database("talk_write_approve");
    alpha(&database);
    let (workdir, home) = folders(&database, "talk_write_approve");
    let file = workdir.join("AGENTS.md");
    fs::write(&file, "old\n").unwrap();
    let magpie = Magpie::start(vec![
        write("AGENTS.md", "new\n"),
        Reply::Stream(vec!["Rewritten.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);
    let mut stream = send(&core, "alpha", "Rewrite the rules.").await;
    let mut body = String::new();

    let request = asked(&mut stream, &mut body).await;

    assert_eq!(request["target"], "AGENTS.md");
    assert_eq!(
        request["action_summary"],
        "write_file: overwrite AGENTS.md (4 bytes)"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "old\n");
    decide(&api(&core), &request, "approve").await;
    read(&mut stream, &mut body, None).await;
    assert_eq!(fs::read_to_string(&file).unwrap(), "new\n");
    assert_eq!(result(&magpie)["bytes_written"], 4);
}

#[tokio::test]
async fn a_rejected_write_leaves_the_file_and_the_model_reads_the_refusal() {
    let database = support::database("talk_write_reject");
    alpha(&database);
    let (workdir, home) = folders(&database, "talk_write_reject");
    let file = workdir.join("AGENTS.md");
    fs::write(&file, "old\n").unwrap();
    let magpie = Magpie::start(vec![
        write("AGENTS.md", "new\n"),
        Reply::Stream(vec!["I left it.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);
    let mut stream = send(&core, "alpha", "Rewrite the rules.").await;
    let mut body = String::new();
    let request = asked(&mut stream, &mut body).await;

    decide(&api(&core), &request, "reject").await;
    read(&mut stream, &mut body, None).await;

    assert_eq!(fs::read_to_string(&file).unwrap(), "old\n");
    let error = result(&magpie)["error"].as_str().unwrap().to_owned();
    assert!(error.contains("The person rejected this call"), "{error}");
}

#[tokio::test]
async fn a_plain_file_is_created_without_asking() {
    let database = support::database("talk_write_plain");
    alpha(&database);
    let (workdir, home) = folders(&database, "talk_write_plain");
    let magpie = Magpie::start(vec![
        write("notes.txt", "hello\n"),
        Reply::Stream(vec!["Written.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    let frames = super::post(&core, "alpha", "Write the notes.").await;

    assert!(data(&frames, "approval.request").is_empty());
    assert_eq!(
        fs::read_to_string(workdir.join("notes.txt")).unwrap(),
        "hello\n"
    );
    assert_eq!(result(&magpie)["bytes_written"], 6);
}
