//! What the core's own loop does and a turn on the engine does not do yet. Each test names the issue that brings its
//! behaviour to the engine; it moves to tests/engine_talk.rs when that issue lands, and until then it holds the
//! behaviour here, on the loop that still serves a core started without `--engine`.

use serde_json::json;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use super::{alpha, events, failed, owner, post};

// The tests of a talk module that stay here, each in a file of its own module's name.
#[path = "not_on_engine/checklist.rs"]
mod checklist;
#[path = "not_on_engine/desk_inbox.rs"]
mod desk_inbox;
#[path = "not_on_engine/ended.rs"]
mod ended;
#[path = "not_on_engine/patch.rs"]
mod patch;
#[path = "not_on_engine/read_file.rs"]
mod read_file;
#[path = "not_on_engine/round.rs"]
mod round;
#[path = "not_on_engine/search_files.rs"]
mod search_files;
#[path = "not_on_engine/sources.rs"]
mod sources;
#[path = "not_on_engine/terminal.rs"]
mod terminal;

/// The frames of a turn that failed after its reply began to stream.
const MID_REPLY: [&str; 6] = [
    "talk.started",
    "run.started",
    "message.started",
    "assistant.delta",
    "error",
    "done",
];

/// lina#275.
#[tokio::test]
async fn a_reply_that_breaks_off_is_told_as_ended_early() {
    let database = support::database("talk_failure_ended_early");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Broken(vec!["Half an ans".into()])]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Hi.").await;

    assert_eq!(events(&frames), MID_REPLY);
    let turn = failed(
        &database,
        &core,
        &frames,
        &json!({"cause": "ended_early"}),
        &["model stream ended"],
    )
    .await;
    assert_eq!(turn.text, "model stream ended before completion");
    assert!(turn.history.get("resets_at").is_none(), "{}", turn.history);
}

/// lina#275.
#[tokio::test]
async fn a_reply_the_store_does_not_take_is_told_as_store() {
    let database = support::database("talk_failure_store");
    alpha(&database);
    owner(&database)
        .await
        .batch_execute(
            "CREATE FUNCTION memory.refuse() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN RAISE EXCEPTION 'no replies today'; END $$;
            CREATE TRIGGER refuse BEFORE INSERT ON memory.messages FOR EACH ROW
                WHEN (NEW.role = 'assistant') EXECUTE FUNCTION memory.refuse();",
        )
        .await
        .unwrap();
    let magpie = Magpie::start(vec![Reply::Stream(vec!["An answer.".into()], None)]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Hi.").await;

    assert_eq!(events(&frames), MID_REPLY);
    let turn = failed(
        &database,
        &core,
        &frames,
        &json!({"cause": "store"}),
        &["no replies today"],
    )
    .await;
    assert!(turn.text.contains("the store failed"), "{}", turn.text);
    assert!(turn.history.get("resets_at").is_none(), "{}", turn.history);
}

/// Every model request of a turn names its conversation to the gateway, a call sent again among them (lina#276).
#[tokio::test]
async fn each_request_of_a_turn_carries_the_conversation_as_its_session_id() {
    let database = support::database("talk_session_header");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Busy(0),
        Reply::Stream(vec!["Here.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Hello.").await;

    let requests = magpie.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.headers["session-id"], frames[0].data["session_id"]);
    }
}
