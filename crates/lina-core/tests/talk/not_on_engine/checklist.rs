//! The checklist tool of the core's own loop, whose list lasts one turn. The engine's `todo` list lasts the
//! conversation and is held by `talk/engine_todo.rs`.

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use crate::{alpha, call, events, held, hold, owner, post, results, states, stored};

/// Three items, as a write sends them and as a result returns them.
fn three() -> Value {
    json!([
        {"id": "1", "content": "Find the file.", "status": "completed"},
        {"id": "2", "content": "Change it.", "status": "in_progress"},
        {"id": "3", "content": "Run the tests.", "status": "pending"},
    ])
}

fn write(id: &str) -> Reply {
    let arguments = json!({"items": three()}).to_string();
    Reply::Said(Vec::new(), vec![call(id, "checklist", &arguments)])
}

fn read(id: &str) -> Reply {
    Reply::Said(Vec::new(), vec![call(id, "checklist", "{}")])
}

fn answer() -> Reply {
    Reply::Stream(vec!["Done.".into()], None)
}

/// The items of one call's result in a request body.
fn items(body: &Value, call: &str) -> Value {
    let (_, content) = results(body)
        .into_iter()
        .find(|(id, _)| id == call)
        .unwrap_or_else(|| panic!("no result of {call} in {body}"));
    serde_json::from_str::<Value>(&content).unwrap()["items"].clone()
}

/// lina#348: each call is stored before it runs. The list itself is held on the engine by `talk/engine_todo.rs`.
#[tokio::test]
async fn a_checklist_is_written_then_read_then_answered() {
    let database = support::database("talk_checklist_round");
    alpha(&database);
    let magpie = Magpie::start(vec![write("call_write"), read("call_read"), answer()]);
    let core = Core::start(&database, &magpie);
    // The insert of each call row waits on an advisory lock this test holds.
    let owner = owner(&database).await;
    hold(&owner, "NEW.tool_calls IS NOT NULL").await;
    let results_stored = async || -> i64 {
        owner
            .query_one(
                "SELECT count(*) FROM memory.messages WHERE role = 'tool'",
                &[],
            )
            .await
            .unwrap()
            .get(0)
    };

    let (frames, ()) = tokio::join!(post(&core, "alpha", "Plan the change."), async {
        held(&owner).await;
        assert_eq!(magpie.requests().len(), 1);
        assert_eq!(results_stored().await, 0);
        // The lock is asked for again before the first call row commits, so the second one waits too.
        owner
            .batch_execute("SELECT pg_advisory_unlock(1089); SELECT pg_advisory_lock(1089)")
            .await
            .unwrap();
        held(&owner).await;
        assert_eq!(magpie.requests().len(), 2);
        assert_eq!(results_stored().await, 1);
        owner
            .batch_execute("SELECT pg_advisory_unlock(1089)")
            .await
            .unwrap();
    });

    assert_eq!(
        states(&database).await,
        [
            ("call_read".into(), "done".into()),
            ("call_write".into(), "done".into())
        ]
    );
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["complete"]);
    let ran: Vec<&str> = messages
        .iter()
        .filter(|(role, ..)| role == "tool")
        .filter_map(|(.., call)| call.as_deref())
        .collect();
    assert_eq!(ran, ["call_write", "call_read"]);
    let said: Vec<&str> = messages
        .iter()
        .filter(|(role, content, ..)| role == "assistant" && !content.is_empty())
        .map(|(_, content, ..)| content.as_str())
        .collect();
    assert_eq!(said, ["Done."]);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    assert_eq!(items(&sent[2].body, "call_read"), three());
    assert!(
        events(&frames).ends_with(&["assistant.completed", "run.completed", "done"]),
        "{frames:?}"
    );
}

fn stored_items(messages: &[(String, String, Option<i32>, Option<String>)], call: &str) -> Value {
    let (_, content, ..) = messages
        .iter()
        .find(|(.., id)| id.as_deref() == Some(call))
        .unwrap_or_else(|| panic!("no stored result of {call}"));
    serde_json::from_str::<Value>(content).unwrap()["items"].clone()
}

/// lina#106: the engine's list is read back on the next turn (`talk/engine_todo.rs`); the test goes with the core's
/// own loop.
#[tokio::test]
async fn a_checklist_written_in_one_turn_is_empty_on_the_next() {
    let database = support::database("talk_checklist_next_turn");
    alpha(&database);
    let magpie = Magpie::start(vec![
        write("call_write"),
        answer(),
        read("call_read"),
        answer(),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Plan the change.").await;
    post(&core, "alpha", "What is left?").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 4);
    assert_eq!(items(&sent[3].body, "call_read"), json!([]));
    let (_, messages) = stored(&database).await;
    assert_eq!(stored_items(&messages, "call_write"), three());
}

/// lina#106: the engine's list is read back after a restart (`talk/engine_todo.rs`); the test goes with the core's
/// own loop.
#[tokio::test]
async fn a_restart_does_not_bring_a_checklist_back() {
    let database = support::database("talk_checklist_restart");
    alpha(&database);
    let magpie = Magpie::start(vec![write("call_write"), answer()]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Plan the change.").await;
    drop(core);

    let magpie = Magpie::start(vec![read("call_read"), answer()]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "What is left?").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(items(&sent[1].body, "call_read"), json!([]));
    let (_, messages) = stored(&database).await;
    assert_eq!(stored_items(&messages, "call_write"), three());
}
