//! The checklist tool on the talk route.

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use super::{alpha, call, events, held, hold, owner, post, results, states, stored};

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

/// One item, as a write sends it.
fn one(content: &str) -> Value {
    json!([{"id": "1", "content": content, "status": "pending"}])
}

fn write_of(id: &str, list: &Value) -> Reply {
    let arguments = json!({"items": list}).to_string();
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

#[tokio::test]
async fn a_checklist_survives_a_restart_and_stays_in_its_conversation() {
    let database = support::database("talk_checklist_restart");
    alpha(&database);
    database.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let magpie = Magpie::start(vec![write("call_write"), answer()]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Plan the change.").await;
    drop(core);

    let magpie = Magpie::start(vec![
        read("call_read"),
        answer(),
        read("call_beta"),
        answer(),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "What is left?").await;
    post(&core, "beta", "What is left?").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 4);
    assert_eq!(items(&sent[1].body, "call_read"), three());
    assert_eq!(items(&sent[3].body, "call_beta"), json!([]));
}

#[tokio::test]
async fn a_replayed_call_id_does_not_roll_the_checklist_back() {
    let database = support::database("talk_checklist_replay");
    alpha(&database);
    let (a, b) = (one("List A."), one("List B."));
    // The third reply repeats the id of the first write, which the conversation already ran.
    let magpie = Magpie::start(vec![
        write_of("call_a", &a),
        write_of("call_b", &b),
        write_of("call_a", &a),
        answer(),
        read("call_read"),
        answer(),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Plan the change.").await;
    post(&core, "alpha", "What is left?").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 6);
    assert_eq!(items(&sent[5].body, "call_read"), b);
}
