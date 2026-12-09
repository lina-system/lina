//! The tool round of a turn on the engine (lina#117): calls run, answered and stored in their order, and what the
//! person is told of an answer that carries calls. The round guards of the core's former loop are lina#259, lina#319
//! and lina#320; its answer from the store to a call id the conversation had is decided in docs/core/engine.md (lina#348).

use std::fs;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};

use super::{alpha, call, data, events, history, post, results, said, workdir};

/// The tools a turn on the engine offers in an app conversation: the engine's own, then the core's host tools.
const OFFERED: &[&str] = &[
    "read",
    "bash",
    "edit",
    "glob",
    "grep",
    "task",
    "wait",
    "todo",
    "web_search",
    "write",
    "clarify",
    "goal_open",
    "goal_tell",
    "open",
    "remember",
    "report",
    "routine_set",
    "search",
    "secrets",
    "skill_view",
    "skills_list",
    "todo_close",
    "todo_open",
    "work_list",
];

#[tokio::test]
async fn a_read_call_is_read_then_answered_and_its_rows_kept() {
    let database = support::database("talk_tool_round");
    alpha(&database);
    let file = workdir(&database, "talk_tool_round").join("Cargo.toml");
    fs::write(&file, "the text of the file\n").unwrap();
    let magpie = Magpie::start(vec![
        Reply::Said(
            Vec::new(),
            vec![
                call("call_write", "delete_file", r#"{"path": "Cargo.toml"}"#),
                call("call_read", "read", r#"{"path": "Cargo.toml"}"#),
            ],
        ),
        Reply::Stream(vec!["The file says its text.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the file.").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "tool.started",
            "tool.failed",
            "tool.completed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let tools: Vec<(&Value, &Value, &Value, &Value)> = frames
        .iter()
        .filter(|frame| frame.event.starts_with("tool."))
        .map(|frame| {
            (
                &frame.data["call_id"],
                &frame.data["tool_name"],
                &frame.data["preview"],
                &frame.data["step"],
            )
        })
        .collect();
    let (write, read) = (
        (
            &json!("call_write"),
            &json!("delete_file"),
            &json!(""),
            &json!("other"),
        ),
        (
            &json!("call_read"),
            &json!("read"),
            &json!("Cargo.toml"),
            &json!("reading_a_file"),
        ),
    );
    assert_eq!(tools, [write, read, write, read]);
    let reply = &data(&frames, "message.started")[0]["message"]["id"];
    assert_eq!(data(&frames, "run.completed")[0]["message_id"], *reply);

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let offered = sent[0].body["tools"].as_array().unwrap();
    for tool in offered {
        assert_eq!(tool["type"], "function");
    }
    let names: Vec<&str> = offered
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, OFFERED);
    let calls: Vec<(&Value, &Value)> = sent[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["tool_calls"].as_array())
        .flatten()
        .map(|call| (&call["id"], &call["function"]["name"]))
        .collect();
    assert_eq!(
        calls,
        [
            (&json!("call_write"), &json!("delete_file")),
            (&json!("call_read"), &json!("read"))
        ]
    );
    let results = results(&sent[1].body);
    let ids: Vec<&str> = results.iter().map(|(call, _)| call.as_str()).collect();
    assert_eq!(ids, ["call_write", "call_read"]);
    assert_eq!(results[0].1, "Tool delete_file not found");
    let read = &results[1].1;
    assert!(read.contains("the text of the file"), "{read}");
    // The core runs in crates/lina-core, whose own Cargo.toml starts with "[package]".
    assert!(!read.contains("[package]"), "{read}");

    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let rows: Vec<(String, Option<i32>, Option<String>)> = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT role, jsonb_array_length(tool_calls), tool_call_id FROM memory.messages
                    ORDER BY message_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect())
        })
        .await
        .unwrap();
    let tool = |id: &str| ("tool".to_owned(), None, Some(id.to_owned()));
    assert_eq!(
        rows,
        [
            ("user".to_owned(), None, None),
            ("assistant".to_owned(), Some(2), None),
            tool("call_write"),
            tool("call_read"),
            ("assistant".to_owned(), None, None),
        ]
    );

    let history = history(&core, "alpha").await;
    let said = said(&history);
    assert_eq!(said.len(), 2);
    assert_eq!(said[0].0, frames[0].data["message_id"]);
    assert_eq!(
        said[1],
        (
            reply.clone(),
            json!("assistant"),
            json!("The file says its text.")
        )
    );
}

/// The model reads its own earlier answer whole, the marker too (docs/core/engine.md); the person is told none of it.
#[tokio::test]
async fn a_bare_marker_beside_a_call_is_not_said() {
    let database = support::database("talk_bare_marker");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Said(
            vec!["[read".into(), "]\n".into()],
            vec![call("call_read", "read", r#"{"path": "notes.txt"}"#)],
        ),
        Reply::Stream(vec!["The answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "tool.failed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let told: Vec<&Value> = data(&frames, "assistant.delta")
        .iter()
        .map(|delta| &delta["delta"])
        .collect();
    assert_eq!(told, ["The answer."]);
    let history = history(&core, "alpha").await;
    let contents: Vec<Value> = said(&history).into_iter().map(|said| said.2).collect();
    assert_eq!(contents.len(), 2);
    assert_eq!(contents[1], "The answer.");
}

#[tokio::test]
async fn the_results_of_one_reply_are_kept_in_its_order() {
    let database = support::database("talk_call_order");
    alpha(&database);
    let workdir = workdir(&database, "talk_call_order");
    // The first file is the larger, so its read is the one to end last.
    fs::write(workdir.join("a.txt"), "file a\n".repeat(20_000)).unwrap();
    fs::write(workdir.join("b.txt"), "file b\n").unwrap();
    let read = |id: &str, path: &str| (id.to_owned(), "read".to_owned(), json!({"path": path}));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![read("call_a", "a.txt"), read("call_b", "b.txt")]),
        Reply::Stream(vec!["Both read.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Read both.").await;

    let results = results(&magpie.requests()[1].body);
    let calls: Vec<&str> = results.iter().map(|(call, _)| call.as_str()).collect();
    assert_eq!(calls, ["call_a", "call_b"]);
    assert!(results[0].1.contains("file a"));
    assert!(results[1].1.contains("file b"));
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let stored: Vec<String> = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT tool_call_id FROM memory.messages WHERE role = 'tool' ORDER BY message_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect())
        })
        .await
        .unwrap();
    assert_eq!(stored, ["call_a", "call_b"]);
}

/// A call id the conversation already has is a new call, not a question to answer from a stored result: a provider may
/// reuse an id for a call that must run (a read after an edit). The engine renames the repeat and runs it.
#[tokio::test]
async fn a_repeated_call_id_is_a_new_call_that_runs_again_under_a_renamed_id() {
    let database = support::database("talk_repeated_call_id");
    alpha(&database);
    let file = workdir(&database, "talk_repeated_call_id").join("notes.txt");
    fs::write(&file, "the text of the notes\n").unwrap();
    let ask = || {
        Reply::Said(
            Vec::new(),
            vec![call("call_read", "read", r#"{"path": "notes.txt"}"#)],
        )
    };
    let magpie = Magpie::start(vec![
        ask(),
        ask(),
        Reply::Stream(vec!["Read twice.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    let tools: Vec<(&str, &Value)> = frames
        .iter()
        .filter(|frame| frame.event.starts_with("tool."))
        .map(|frame| (frame.event.as_str(), &frame.data["call_id"]))
        .collect();
    assert_eq!(
        tools,
        [
            ("tool.started", &json!("call_read")),
            ("tool.completed", &json!("call_read")),
            ("tool.started", &json!("call_read_dup1")),
            ("tool.completed", &json!("call_read_dup1")),
        ]
    );
    assert_eq!(events(&frames).last(), Some(&"done"));
    assert_eq!(data(&frames, "run.completed").len(), 1);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    let answered = results(&sent[2].body);
    let ids: Vec<&str> = answered.iter().map(|(call, _)| call.as_str()).collect();
    assert_eq!(ids, ["call_read", "call_read_dup1"]);
    for (_, text) in &answered {
        assert!(text.contains("the text of the notes"), "{text}");
    }
}
