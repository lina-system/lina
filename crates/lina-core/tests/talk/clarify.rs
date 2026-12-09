//! The clarify tool on the talk route, on the engine (lina#117): the call answers at once, the question is a card, the
//! person's to-do, and their answer on it opens the next turn.

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use super::unanswered_card::{answer, item, last_said, on_person, requests};
use super::{alpha, call, data, events, post, read, results, send, stop};

/// The one tool result of the model's second request.
fn result(magpie: &Magpie) -> String {
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results = results(&sent[1].body);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, "call_clarify");
    results[0].1.clone()
}

/// The result says the question is a card.
fn assert_asked(result: &str) {
    let result: Value = serde_json::from_str(result).unwrap();
    assert!(result["asked"].is_string(), "{result}");
}

/// A model that asks with these clarify arguments, ends its turn, and answers what comes next.
fn asks(arguments: &str) -> Magpie {
    Magpie::start(vec![
        Reply::Said(Vec::new(), vec![call("call_clarify", "clarify", arguments)]),
        Reply::Stream(vec!["I asked.".into()], None),
        Reply::Stream(vec!["Friday it is.".into()], None),
    ])
}

/// The question's card as the person has it, after the turn that asked it.
async fn asked(core: &Core) -> Value {
    let frames = post(core, "alpha", "Book the meeting.").await;
    let ended = events(&frames);
    assert_eq!(ended[ended.len() - 2..], ["run.completed", "done"]);
    assert!(data(&frames, "clarify.request").is_empty());
    let todos = on_person(core).await;
    assert_eq!(todos.len(), 1, "{todos:?}");
    todos[0].clone()
}

/// The person picks `option` on the card, and the model reads it with the question as the next turn's message.
async fn picks(core: &Core, magpie: &Magpie, card: &Value, option: &str) {
    assert_eq!(
        answer(core, &card["id"], json!({"option": option})).await.0,
        200
    );
    let sent = requests(magpie, 3).await;
    let heard = format!(
        "My answer to \"{}\": {option}\n\nThe to-do is done. Say nothing about the to-do itself; act on the answer.",
        card["title"].as_str().unwrap()
    );
    assert!(
        last_said(&sent[2]).ends_with(&heard),
        "{}",
        last_said(&sent[2])
    );
}

#[tokio::test]
async fn a_clarify_call_asks_the_person_and_their_answer_reaches_the_model() {
    let database = support::database("talk_clarify");
    alpha(&database);
    let magpie = asks(r#"{"question": "Which day?", "choices": ["Monday", "Friday"]}"#);
    let core = Core::start(&database, &magpie);

    let card = asked(&core).await;

    assert_eq!(card["title"], "Which day?");
    assert_eq!(card["todo"]["options"], json!(["Monday", "Friday"]));
    assert!(card["todo"].get("recommend").is_none());
    assert_asked(&results(&magpie.requests()[1].body)[0].1);
    picks(&core, &magpie, &card, "Friday").await;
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
    // The engine holds the call to the tool's schema, which allows four choices, before the core sees it.
    let refused = result(&magpie);
    assert!(
        refused.starts_with("Validation failed for tool \"clarify\"")
            && refused.contains("choices"),
        "{refused}"
    );
    assert_eq!(on_person(&core).await, Vec::<Value>::new());
}

/// A card never waits inside a turn, so the stop comes while the turn that asked still writes. The stop ends the card
/// with no answer (lina#305), the next request carries the call with its result, the next message is not the card's
/// answer, and a later pick is not taken.
#[tokio::test]
async fn a_stop_after_the_question_ends_its_card_and_the_next_words_are_not_its_answer() {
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
        Reply::Hold(vec!["I asked.".into()]),
        Reply::Stream(vec!["Noted.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut stream = send(&core, "alpha", "Book the meeting.").await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("assistant.delta")).await;
    let card = on_person(&core).await.remove(0);

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    read(&mut stream, &mut body, None).await;
    post(&core, "alpha", "Never mind.").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    let messages = sent[2].body["messages"].as_array().unwrap();
    let at = messages
        .iter()
        .position(|message| message["tool_calls"][0]["id"] == "call_clarify")
        .expect("the assistant message with the call");
    assert_eq!(messages[at]["role"], "assistant");
    assert_eq!(messages[at + 1]["role"], "tool");
    assert_eq!(messages[at + 1]["tool_call_id"], "call_clarify");
    assert_asked(&results(&sent[2].body)[0].1);
    let done = item(&core, &card["id"]).await;
    assert_eq!(done["state"], "done");
    assert_eq!(done["todo"]["answered_by"], "core");
    assert!(done["todo"]["answer"].is_null(), "{done}");
    assert_eq!(
        answer(&core, &card["id"], json!({"text": "Friday"}))
            .await
            .0,
        409
    );
}

#[tokio::test]
async fn a_clarify_call_sends_its_recommendation() {
    let database = support::database("talk_clarify_recommend");
    alpha(&database);
    let magpie = asks(
        r#"{"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Friday"}"#,
    );
    let core = Core::start(&database, &magpie);

    let card = asked(&core).await;

    assert_eq!(card["title"], "Which day?");
    assert_eq!(card["todo"]["options"], json!(["Monday", "Friday"]));
    assert_eq!(card["todo"]["recommend"], "Friday");
    picks(&core, &magpie, &card, "Friday").await;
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
    let refused: Value = serde_json::from_str(&result(&magpie)).unwrap();
    assert_eq!(
        refused["error"],
        "recommend must be one of the choices, or be left out."
    );
    assert_eq!(on_person(&core).await, Vec::<Value>::new());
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
        Reply::Stream(vec!["I asked.".into()], None),
        Reply::Stream(vec!["Keeping them.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Move the backups.").await;

    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.completed", "done"]);
    let todos = on_person(&core).await;
    assert_eq!(todos.len(), 1, "{todos:?}");
    assert_eq!(todos[0]["title"], "Keep the old backups after the move?");
    assert_eq!(todos[0]["todo"]["recommend"], "Delete after a week");
    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    let refused = results(&sent[1].body);
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].0, "call_clarify");
    let refused: Value = serde_json::from_str(&refused[0].1).unwrap();
    assert!(refused["error"].as_str().unwrap().contains("one sentence"));
    let (call, result) = results(&sent[2].body).pop().unwrap();
    assert_eq!(call, "call_clarify_again");
    assert_asked(&result);

    assert_eq!(
        answer(&core, &todos[0]["id"], json!({"option": "Keep them all"}))
            .await
            .0,
        200
    );
    let sent = requests(&magpie, 4).await;
    assert!(
        last_said(&sent[3])
            .contains("My answer to \"Keep the old backups after the move?\": Keep them all"),
        "{}",
        last_said(&sent[3])
    );
}
