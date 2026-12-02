//! The clarify tool on the talk route.

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use super::{alpha, call, client, data, events, frames, post, read, results, send};

/// The one tool result of the model's second request, parsed.
fn result(magpie: &Magpie) -> Value {
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results = results(&sent[1].body);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, "call_clarify");
    serde_json::from_str(&results[0].1).unwrap()
}

#[tokio::test]
async fn a_clarify_call_asks_the_person_and_their_answer_is_its_result() {
    let database = support::database("talk_clarify");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Said(
            Vec::new(),
            vec![call(
                "call_clarify",
                "clarify",
                r#"{"question": "Which day?", "choices": ["Monday", "Friday"]}"#,
            )],
        ),
        Reply::Stream(vec!["Friday it is.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut stream = send(&core, "alpha", "Book the meeting.").await;
    let mut body = String::new();

    read(&mut stream, &mut body, Some("clarify.request")).await;

    let asked = frames(&body);
    let request = data(&asked, "clarify.request")[0];
    assert_eq!(request["question"], "Which day?");
    assert_eq!(request["choices"], json!(["Monday", "Friday"]));
    let api = core.agents.strip_suffix("/agents").unwrap();
    let id = request["request_id"].as_str().unwrap();
    let answered = client()
        .post(format!("{api}/clarify/{id}"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"answer": "Friday"}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), 200);
    read(&mut stream, &mut body, None).await;

    let frames = frames(&body);
    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.completed", "done"]);
    assert_eq!(
        result(&magpie),
        json!({"question": "Which day?", "answer": "Friday"})
    );
}

#[tokio::test]
async fn a_clarify_call_over_the_limits_gets_an_error_and_asks_nobody() {
    let database = support::database("talk_clarify_limits");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Said(
            Vec::new(),
            vec![call(
                "call_clarify",
                "clarify",
                r#"{"question": "Which one?", "choices": ["a", "b", "c", "d", "e"]}"#,
            )],
        ),
        Reply::Stream(vec!["I will pick.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Choose.").await;

    let events = events(&frames);
    assert!(!events.contains(&"clarify.request"));
    assert_eq!(events[events.len() - 2..], ["run.completed", "done"]);
    assert!(result(&magpie)["error"].is_string());
}
