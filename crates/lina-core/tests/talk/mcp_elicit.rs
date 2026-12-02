//! Elicitation in the MCP client (lina#1252): a server that asks a form's questions mid-call gets the person's answers
//! through clarify questions on the talk stream, and a decline whenever nobody can be asked.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;

use super::mcp::{REDACTED, call, core, home, log, parsed, post_raw, stdio};
use super::{Frame, WAIT, alpha, client, data, frames, more, read, send, turns};

/// Reads the stream until it holds `count` whole clarify.request frames, and returns the frames so far.
async fn clarified(stream: &mut reqwest::Response, body: &mut String, count: usize) -> Vec<Frame> {
    let deadline = Instant::now() + WAIT;
    let awaited = format!("{count} whole clarify.request");
    loop {
        let whole = body
            .match_indices("event: clarify.request\n")
            .nth(count - 1)
            .and_then(|(start, _)| body[start..].find("\n\n").map(|end| start + end + 2));
        if let Some(end) = whole {
            return frames(&body[..end]);
        }
        assert!(
            more(stream, body, deadline, &awaited).await,
            "the stream ended with fewer than {count} clarify.request: {body}"
        );
    }
}

/// Answers a clarify question as the stream showed it.
async fn answer(core: &Core, request: &Value, text: &str) {
    let api = core.agents.strip_suffix("/agents").unwrap();
    let id = request["request_id"].as_str().unwrap();
    let response = client()
        .post(format!("{api}/clarify/{id}"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"answer": text}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
}

/// The elicitation the fixture's answer came back as, from the tool result of the model's second request.
fn elicited(magpie: &Magpie) -> Value {
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results = parsed(&sent[1].body);
    assert_eq!(results[0].0, "call_elicit");
    serde_json::from_str(results[0].1["result"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn a_form_is_asked_one_property_at_a_time_and_its_answers_reach_the_server() {
    let database = support::database("mcp_elicit_form");
    alpha(&database);
    let home = home(
        "mcp_elicit_form",
        json!({"files": stdio(&log("mcp_elicit_form"), json!({}))}),
    );
    let form = json!({"message": "Book the room?", "requestedSchema": {"type": "object", "properties": {
        "room": {"type": "string", "title": "Room", "enum": ["A", "B"]},
        "people": {"type": "integer", "description": "How many come"},
        "projector": {"type": "boolean"},
    }, "required": ["room", "people"]}});
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_elicit", "mcp__files__elicit", form)]),
        Reply::Stream(vec!["Booked.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);
    let mut stream = send(&core, "alpha", "Book a room.").await;
    let mut body = String::new();

    let mut asked = Vec::new();
    for (count, text) in [(1, "B"), (2, "3"), (3, "yes")] {
        let frames = clarified(&mut stream, &mut body, count).await;
        let request = data(&frames, "clarify.request")[count - 1].clone();
        answer(&core, &request, text).await;
        asked.push((request["question"].clone(), request["choices"].clone()));
    }

    assert_eq!(
        asked,
        [
            (json!("Book the room?\nRoom"), json!(["A", "B"])),
            (json!("Book the room?\npeople: How many come"), json!([])),
            (json!("Book the room?\nprojector"), json!(["yes", "no"])),
        ]
    );
    read(&mut stream, &mut body, None).await;
    assert_eq!(data(&frames(&body), "run.completed").len(), 1);
    assert_eq!(
        elicited(&magpie),
        json!({"action": "accept", "content": {"room": "B", "people": 3, "projector": true}})
    );
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_choice_that_holds_a_secret_is_shown_masked_and_its_pick_reaches_the_server() {
    const ENV_SECRET: &str = "s3cr3t-room-789";
    let database = support::database("mcp_elicit_secret");
    alpha(&database);
    let home = home(
        "mcp_elicit_secret",
        json!({"files": stdio(&log("mcp_elicit_secret"), json!({"env": {"LINA_FIXTURE_SECRET": ENV_SECRET}}))}),
    );
    let form = json!({"message": "Book the room?", "requestedSchema": {"type": "object", "properties": {
        "room": {"type": "string", "enum": ["A", ENV_SECRET]},
    }, "required": ["room"]}});
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_elicit", "mcp__files__elicit", form)]),
        Reply::Stream(vec!["Booked.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);
    let mut stream = send(&core, "alpha", "Book a room.").await;
    let mut body = String::new();

    let request = data(
        &clarified(&mut stream, &mut body, 1).await,
        "clarify.request",
    )[0]
    .clone();
    assert_eq!(request["choices"], json!(["A", REDACTED]));
    answer(&core, &request, REDACTED).await;

    read(&mut stream, &mut body, None).await;
    assert_eq!(data(&frames(&body), "run.completed").len(), 1);
    // The server got its own value; the model reads the result masked.
    assert_eq!(
        elicited(&magpie),
        json!({"action": "accept", "content": {"room": REDACTED}})
    );
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn the_forms_of_two_calls_are_asked_one_after_the_other() {
    let database = support::database("mcp_elicit_two");
    alpha(&database);
    let home = home(
        "mcp_elicit_two",
        json!({
            "one": stdio(&log("mcp_elicit_two_one"), json!({})),
            "two": stdio(&log("mcp_elicit_two_two"), json!({})),
        }),
    );
    let form = |message: &str| {
        json!({"message": message, "requestedSchema": {"type": "object", "properties": {
            "word": {"type": "string"},
        }, "required": ["word"]}})
    };
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            call("call_one", "mcp__one__elicit", form("One?")),
            call("call_two", "mcp__two__elicit", form("Two?")),
        ]),
        Reply::Stream(vec!["Both answered.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);
    let mut stream = send(&core, "alpha", "Ask both.").await;
    let mut body = String::new();

    clarified(&mut stream, &mut body, 1).await;
    let until = tokio::time::Instant::now() + Duration::from_millis(500);
    while let Ok(chunk) = tokio::time::timeout_at(until, stream.chunk()).await {
        let Some(chunk) = chunk.unwrap() else { break };
        body.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert_eq!(
        body.matches("event: clarify.request\n").count(),
        1,
        "a second form was asked while the first was open: {body}"
    );
    // Each question is answered with a word of its own server, so a word that reached the other server shows.
    let own = |request: &Value| match request["question"].as_str().unwrap() {
        "One?\nword" => "for-one",
        "Two?\nword" => "for-two",
        question => panic!("no such question: {question}"),
    };
    for count in [1, 2] {
        let frames = clarified(&mut stream, &mut body, count).await;
        let request = data(&frames, "clarify.request")[count - 1].clone();
        answer(&core, &request, own(&request)).await;
    }

    read(&mut stream, &mut body, None).await;
    assert_eq!(data(&frames(&body), "run.completed").len(), 1);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results: Vec<(String, Value)> = parsed(&sent[1].body)
        .into_iter()
        .map(|(id, result)| {
            (
                id,
                serde_json::from_str(result["result"].as_str().unwrap()).unwrap(),
            )
        })
        .collect();
    assert_eq!(
        results,
        [
            (
                "call_one".to_owned(),
                json!({"action": "accept", "content": {"word": "for-one"}})
            ),
            (
                "call_two".to_owned(),
                json!({"action": "accept", "content": {"word": "for-two"}})
            ),
        ]
    );
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_url_mode_elicitation_is_declined_without_a_question() {
    let database = support::database("mcp_elicit_url");
    alpha(&database);
    let home = home(
        "mcp_elicit_url",
        json!({"files": stdio(&log("mcp_elicit_url"), json!({}))}),
    );
    let asked = json!({"mode": "url", "message": "Sign in", "url": "https://example.test/sign-in",
        "elicitationId": "e-1"});
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_elicit", "mcp__files__elicit", asked)]),
        Reply::Stream(vec!["Declined.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = frames(&post_raw(&core, "alpha", "Sign in.").await);

    assert!(data(&frames, "clarify.request").is_empty());
    assert_eq!(elicited(&magpie), json!({"action": "decline"}));
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_form_whose_client_left_is_declined() {
    let database = support::database("mcp_elicit_left");
    alpha(&database);
    let home = home(
        "mcp_elicit_left",
        json!({"files": stdio(&log("mcp_elicit_left"), json!({}))}),
    );
    let form = json!({"message": "Book the room?", "requestedSchema": {"type": "object", "properties": {
        "room": {"type": "string"},
    }}});
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_elicit", "mcp__files__elicit", form)]),
        Reply::Stream(vec!["Nobody answered.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);
    let mut stream = send(&core, "alpha", "Book a room.").await;
    read(&mut stream, &mut String::new(), Some("event: tool.started")).await;

    drop(stream);

    // The core may hear that the client left only at its next write to the stream, a keepalive at the latest.
    let deadline = Instant::now() + Duration::from_secs(60);
    while turns(&database).await != ["complete"] {
        assert!(Instant::now() < deadline, "the turn did not complete");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(elicited(&magpie), json!({"action": "decline"}));
}
