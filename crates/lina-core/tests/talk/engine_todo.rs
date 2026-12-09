//! The engine's `todo` list on the talk route (lina#302): a turn that ends with open items sends no request the core's
//! `say` did not cause, and the list lives for the conversation, read back from its lines on the next turn and after a
//! restart, and shown to the model only in the results of its own `todo` calls.

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use super::{alpha, events, owner, post, requests, results};

fn init() -> Reply {
    Reply::Calls(vec![(
        "call_init".into(),
        "todo".into(),
        json!({"op": "init", "items": ["Find the file.", "Change it."]}),
    )])
}

fn view() -> Reply {
    Reply::Calls(vec![(
        "call_view".into(),
        "todo".into(),
        json!({"op": "view"}),
    )])
}

fn answer(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

/// How many messages of a request name an item of the list.
fn naming(messages: &[Value]) -> usize {
    messages
        .iter()
        .filter(|message| message.to_string().contains("Change it."))
        .count()
}

/// The text the model read for one call in a request body.
fn result_of(body: &Value, call: &str) -> String {
    results(body)
        .into_iter()
        .find(|(id, _)| id == call)
        .unwrap_or_else(|| panic!("no result of {call} in {body}"))
        .1
}

#[tokio::test]
async fn a_turn_that_ends_with_open_todo_items_sends_no_request_of_the_engines_own() {
    let database = support::database("engine_todo_open");
    alpha(&database);
    let magpie = Magpie::start(vec![
        init(),
        answer("Started."),
        // What a request the engine sent on its own would be answered with.
        answer("Reminded."),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Plan the change.").await;

    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2, "{sent:#?}");
    assert!(
        sent.iter()
            .flatten()
            .all(|message| !message.to_string().contains("incomplete todo")),
        "{sent:#?}"
    );
    let rows: i64 = owner(&database)
        .await
        .query_one("SELECT count(*) FROM memory.model_calls", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 2);
    assert!(
        frames
            .iter()
            .all(|frame| !frame.data.to_string().contains("Reminded.")),
        "{frames:?}"
    );
}

#[tokio::test]
async fn a_todo_list_written_in_one_turn_is_read_on_the_next() {
    let database = support::database("engine_todo_next_turn");
    alpha(&database);
    let magpie = Magpie::start(vec![
        init(),
        answer("Started."),
        view(),
        answer("One is left."),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Plan the change.").await;
    post(&core, "alpha", "What is left?").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 4);
    let messages = requests(&magpie);
    // The next turn opens with the list only where the model saw it before: its call and that call's result.
    assert_eq!(naming(&messages[1]), 2, "{:#?}", messages[1]);
    assert_eq!(
        naming(&messages[2]),
        naming(&messages[1]),
        "{:#?}",
        messages[2]
    );
    let viewed = result_of(&sent[3].body, "call_view");
    assert!(viewed.contains("Change it. [pending]"), "{viewed}");
}

#[tokio::test]
async fn a_restart_brings_the_todo_list_back() {
    let database = support::database("engine_todo_restart");
    alpha(&database);
    let magpie = Magpie::start(vec![init(), answer("Started.")]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Plan the change.").await;
    let before = requests(&magpie);
    drop(core);

    let magpie = Magpie::start(vec![view(), answer("One is left.")]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "What is left?").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let messages = requests(&magpie);
    assert_eq!(
        naming(&messages[0]),
        naming(&before[1]),
        "{:#?}",
        messages[0]
    );
    let viewed = result_of(&sent[1].body, "call_view");
    assert!(viewed.contains("Change it. [pending]"), "{viewed}");
}
