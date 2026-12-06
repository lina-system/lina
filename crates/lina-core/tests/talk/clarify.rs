//! The clarify tool on the talk route.

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use super::{alpha, call, client, data, events, frames, post, read, results, send, stop};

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
    assert!(request.get("recommend").is_none());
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

/// A stop while the question is open withdraws it: the next request carries the call with an error result, and the
/// question is no longer pending.
#[tokio::test]
async fn a_stop_while_the_question_is_open_withdraws_it_from_the_next_request() {
    let database = support::database("talk_clarify_stop");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Said(
            Vec::new(),
            vec![call(
                "call_clarify",
                "clarify",
                r#"{"question": "Which day?"}"#,
            )],
        ),
        Reply::Stream(vec!["Noted.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut stream = send(&core, "alpha", "Book the meeting.").await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("clarify.request")).await;
    let asked = frames(&body);
    let id = data(&asked, "clarify.request")[0]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    read(&mut stream, &mut body, None).await;
    post(&core, "alpha", "Never mind.").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let messages = sent[1].body["messages"].as_array().unwrap();
    let at = messages
        .iter()
        .position(|message| message["tool_calls"][0]["id"] == "call_clarify")
        .expect("the assistant message with the call");
    assert_eq!(messages[at]["role"], "assistant");
    assert_eq!(messages[at + 1]["role"], "tool");
    assert_eq!(messages[at + 1]["tool_call_id"], "call_clarify");
    let withdrawn: Value =
        serde_json::from_str(messages[at + 1]["content"].as_str().unwrap()).unwrap();
    assert!(withdrawn["error"].as_str().unwrap().contains("withdrawn"));
    let api = core.agents.strip_suffix("/agents").unwrap();
    let answered = client()
        .post(format!("{api}/clarify/{id}"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"answer": "Friday"}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), 404);
}

#[tokio::test]
async fn a_clarify_call_sends_its_recommendation() {
    let database = support::database("talk_clarify_recommend");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Said(
            Vec::new(),
            vec![call(
                "call_clarify",
                "clarify",
                r#"{"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Friday"}"#,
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
    assert_eq!(request["recommend"], "Friday");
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

    assert_eq!(
        result(&magpie),
        json!({"question": "Which day?", "answer": "Friday"})
    );
}

#[tokio::test]
async fn a_recommend_that_is_not_a_choice_asks_nobody() {
    let database = support::database("talk_clarify_recommend_refused");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Said(
            Vec::new(),
            vec![call(
                "call_clarify",
                "clarify",
                r#"{"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Sunday"}"#,
            )],
        ),
        Reply::Stream(vec!["I will pick.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Choose.").await;

    let events = events(&frames);
    assert!(!events.contains(&"clarify.request"));
    assert_eq!(events[events.len() - 2..], ["run.completed", "done"]);
    assert_eq!(
        result(&magpie)["error"],
        "recommend must be one of the choices, or be left out."
    );
}

/// The card's title is the question alone: a question with a deadline clause in it is refused, and the person is asked
/// only once the model resends the question by itself.
#[tokio::test]
async fn a_clarify_question_of_more_than_one_sentence_gets_an_error_and_the_question_alone_is_asked()
 {
    let database = support::database("talk_clarify_sole_sentence");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Said(
            Vec::new(),
            vec![call(
                "call_clarify",
                "clarify",
                r#"{"question": "Keep the old backups after the move? If there is no answer, I will delete them in a week.", "choices": ["Delete after a week", "Keep them all"], "recommend": "Delete after a week"}"#,
            )],
        ),
        Reply::Said(
            Vec::new(),
            vec![call(
                "call_clarify_again",
                "clarify",
                r#"{"question": "Keep the old backups after the move?", "choices": ["Delete after a week", "Keep them all"], "recommend": "Delete after a week"}"#,
            )],
        ),
        Reply::Stream(vec!["Keeping them.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut stream = send(&core, "alpha", "Move the backups.").await;
    let mut body = String::new();

    read(&mut stream, &mut body, Some("clarify.request")).await;

    let asked = frames(&body);
    let requests = data(&asked, "clarify.request");
    assert_eq!(requests.len(), 1);
    let request = requests[0];
    assert_eq!(request["question"], "Keep the old backups after the move?");
    assert_eq!(request["recommend"], "Delete after a week");
    let api = core.agents.strip_suffix("/agents").unwrap();
    let id = request["request_id"].as_str().unwrap();
    let answered = client()
        .post(format!("{api}/clarify/{id}"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"answer": "Keep them all"}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), 200);
    read(&mut stream, &mut body, None).await;

    let frames = frames(&body);
    let events = events(&frames);
    assert_eq!(
        events.iter().filter(|e| **e == "clarify.request").count(),
        1
    );
    assert_eq!(events[events.len() - 2..], ["run.completed", "done"]);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    let refused = results(&sent[1].body);
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].0, "call_clarify");
    let refused: Value = serde_json::from_str(&refused[0].1).unwrap();
    assert!(refused["error"].as_str().unwrap().contains("one sentence"));
    let answer = results(&sent[2].body);
    let last = answer.last().unwrap();
    assert_eq!(last.0, "call_clarify_again");
    assert_eq!(
        serde_json::from_str::<Value>(&last.1).unwrap(),
        json!({"question": "Keep the old backups after the move?", "answer": "Keep them all"})
    );
}
