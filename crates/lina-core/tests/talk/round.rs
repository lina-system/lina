//! The tool round: calls stored, run and answered, and a round that makes no progress ended.

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply, Request};
use crate::server::{Core, TOKEN};
use crate::support;
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};

use super::{
    alpha, call, client, data, events, held, history, hold, owner, post, results, said, states,
    turns, workdir,
};

/// The tools every request offers, one to a line in name order, so two changes that each add one do not meet on a line.
#[rustfmt::skip]
const OFFERED: &[&str] = &[
    "checklist",
    "clarify",
    "goal_open",
    "goal_tell",
    "open",
    "patch",
    "read_file",
    "remember",
    "report",
    "routine_set",
    "search",
    "search_files",
    "secrets",
    "skill_view",
    "skills_list",
    "terminal",
    "todo_close",
    "todo_open",
    "work_list",
    "write_file",
];

/// A turn's request offers tools; the refine loop's summary request offers none.
fn asker(request: &Request) -> &'static str {
    if request.body.get("tools").is_some() {
        "turn"
    } else {
        "refine"
    }
}

#[tokio::test]
async fn a_read_file_call_is_stored_then_read_then_answered() {
    let database = support::database("talk_tool_round");
    alpha(&database);
    // The core runs in crates/lina-core, whose own Cargo.toml starts with "[package]".
    let file = workdir(&database, "talk_tool_round").join("Cargo.toml");
    fs::write(&file, "first text, before the call row\n").unwrap();
    // The two reads differ only in spacing, so one of them is dropped.
    let magpie = Magpie::start(vec![
        Reply::Said(
            Vec::new(),
            vec![
                call("call_write", "delete_file", r#"{"path": "Cargo.toml"}"#),
                call("call_read", "read_file", r#"{"path": "Cargo.toml"}"#),
                call("call_again", "read_file", r#"{ "path":"Cargo.toml" }"#),
            ],
        ),
        Reply::Stream(
            vec!["The file says second.".into()],
            Some(json!({"total_tokens": 9})),
        ),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the call row waits on an advisory lock this test holds.
    let owner = owner(&database).await;
    hold(&owner, "NEW.tool_calls IS NOT NULL").await;

    let (frames, ()) = tokio::join!(post(&core, "alpha", "Read the file."), async {
        held(&owner).await;
        fs::write(&file, "second text, after the call row\n").unwrap();
        assert_eq!(magpie.requests().len(), 1);
        let tools: i64 = owner
            .query_one(
                "SELECT count(*) FROM memory.messages WHERE role = 'tool'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(tools, 0);
        owner
            .batch_execute("SELECT pg_advisory_unlock(1089)")
            .await
            .unwrap();
    });

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "tool.failed",
            "tool.started",
            "tool.completed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let tools: Vec<(&Value, &Value, &Value)> = frames
        .iter()
        .filter(|frame| frame.event.starts_with("tool."))
        .map(|frame| {
            (
                &frame.data["call_id"],
                &frame.data["tool_name"],
                &frame.data["preview"],
            )
        })
        .collect();
    let (write, read) = (
        (&json!("call_write"), &json!("delete_file"), &json!("")),
        (
            &json!("call_read"),
            &json!("read_file"),
            &json!("Cargo.toml"),
        ),
    );
    assert_eq!(tools, [write, write, read, read]);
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
    let messages = sent[1].body["messages"].as_array().unwrap();
    let [.., call, _, _] = &messages[..] else {
        panic!("{messages:?}");
    };
    assert_eq!(
        *call,
        json!({"role": "assistant", "content": "", "tool_calls": [
            {"id": "call_write", "type": "function",
                "function": {"name": "delete_file", "arguments": r#"{"path": "Cargo.toml"}"#}},
            {"id": "call_read", "type": "function",
                "function": {"name": "read_file", "arguments": r#"{"path": "Cargo.toml"}"#}}]})
    );
    let results = results(&sent[1].body);
    let calls: Vec<&str> = results.iter().map(|(call, _)| call.as_str()).collect();
    assert_eq!(calls, ["call_write", "call_read"]);
    let refused: Value = serde_json::from_str(&results[0].1).unwrap();
    assert_eq!(
        refused["error"],
        format!(
            "Tool 'delete_file' does not exist. Available tools: {}",
            OFFERED.join(", ")
        )
    );
    let read = &results[1].1;
    assert!(read.contains("second text, after the call row"), "{read}");
    for absent in ["first text", "[package]"] {
        assert!(!read.contains(absent), "{read}");
    }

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
            json!("The file says second.")
        )
    );
}

#[tokio::test]
async fn a_reply_whose_arguments_are_not_json_is_asked_again() {
    let database = support::database("talk_invalid_json");
    alpha(&database);
    let invalid = |id: &str| {
        Reply::Said(
            Vec::new(),
            vec![call(id, "read_file", r#"{"path": "notes.txt""#)],
        )
    };
    let magpie = Magpie::start(vec![
        invalid("call_1"),
        invalid("call_2"),
        invalid("call_3"),
        Reply::Stream(vec!["Moving on.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    assert_eq!(turns(&database).await, ["complete"]);
    let sent: Vec<Value> = magpie
        .requests()
        .iter()
        .map(|request| request.body["messages"].clone())
        .collect();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[1], sent[0]);
    assert_eq!(sent[2], sent[0]);
    let first = sent[0].as_array().unwrap();
    let [stored @ .., call, result] = &sent[3].as_array().unwrap()[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(stored, first);
    assert_eq!(
        *call,
        json!({"role": "assistant", "content": "", "tool_calls": [{"id": "call_3", "type": "function",
            "function": {"name": "read_file", "arguments": "{}"}}]})
    );
    assert_eq!(result["tool_call_id"], "call_3");
    let content: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
    let error = content["error"].as_str().unwrap();
    assert!(
        error.starts_with("Invalid JSON arguments. ")
            && error.ends_with(
                ". For tools with no required parameters, use an empty object: {}. Please retry with valid JSON."
            ),
        "{error}"
    );
    // Nothing of the first two replies was ever stored.
    assert_eq!(states(&database).await, [("call_3".into(), "done".into())]);
}

#[tokio::test]
async fn a_bare_marker_beside_a_call_is_not_said() {
    let database = support::database("talk_bare_marker");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Said(
            vec!["[read_".into(), "file]\n".into()],
            vec![call("call_read", "read_file", r#"{"path": "notes.txt"}"#)],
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
    let call = &magpie.requests()[1].body["messages"][2];
    assert_eq!(
        (&call["content"], &call["tool_calls"][0]["id"]),
        (&json!(""), &json!("call_read"))
    );
    let history = history(&core, "alpha").await;
    let contents: Vec<Value> = said(&history).into_iter().map(|said| said.2).collect();
    assert_eq!(contents.len(), 2);
    assert_eq!(contents[1], "The answer.");
}

#[tokio::test]
async fn a_call_id_stored_as_done_is_answered_from_the_store() {
    let database = support::database("talk_call_done");
    alpha(&database);
    fs::write(
        workdir(&database, "talk_call_done").join("notes.txt"),
        "the notes\n",
    )
    .unwrap();
    let read = || {
        Reply::Calls(vec![(
            "call_read".into(),
            "read_file".into(),
            json!({"path": "notes.txt"}),
        )])
    };
    let magpie = Magpie::start(vec![
        read(),
        read(),
        Reply::Stream(vec!["Read once.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    let ran: Vec<&str> = frames
        .iter()
        .filter(|frame| frame.event.starts_with("tool."))
        .map(|frame| frame.event.as_str())
        .collect();
    assert_eq!(ran, ["tool.started", "tool.completed"]);
    let results = results(&magpie.requests()[2].body);
    assert_eq!(results.len(), 2);
    assert!(results[0].1.contains("the notes"), "{}", results[0].1);
    assert_eq!(results[1], results[0]);
    assert_eq!(
        states(&database).await,
        [("call_read".into(), "done".into())]
    );
}

#[tokio::test]
async fn a_call_left_staged_by_a_dead_core_never_runs_again() {
    let database = support::database("talk_call_unknown");
    alpha(&database);
    let notes = workdir(&database, "talk_call_unknown").join("notes.txt");
    fs::write(&notes, "the notes\n").unwrap();
    let read = || {
        Reply::Calls(vec![(
            "call_read".into(),
            "read_file".into(),
            json!({"path": "notes.txt"}),
        )])
    };
    let magpie = Magpie::start(vec![
        read(),
        read(),
        Reply::Stream(vec!["Not read again.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the tool row waits on an advisory lock this test holds, after the read ran.
    let owner = owner(&database).await;
    hold(&owner, "NEW.role = 'tool'").await;
    let _held = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "First."}))
        .send()
        .await
        .unwrap();
    held(&owner).await;
    assert_eq!(
        states(&database).await,
        [("call_read".into(), "staged".into())]
    );
    // Drop kills the core with SIGKILL.
    drop(core);

    let core = Core::start(&database, &magpie);
    assert_eq!(
        states(&database).await,
        [("call_read".into(), "unknown".into())]
    );
    // The killed core's insert still waits on the lock; it ends, and the trigger goes.
    owner
        .batch_execute(
            "SELECT pg_terminate_backend(pid) FROM pg_locks
                WHERE locktype = 'advisory' AND NOT granted
                    AND database = (SELECT oid FROM pg_database WHERE datname = current_database());
            DROP TRIGGER hold ON memory.messages;
            SELECT pg_advisory_unlock(1089);",
        )
        .await
        .unwrap();
    fs::remove_file(&notes).unwrap();
    let frames = post(&core, "alpha", "Second.").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let results = results(&magpie.requests()[2].body);
    assert_eq!(results.len(), 1);
    let result: Value = serde_json::from_str(&results[0].1).unwrap();
    assert_eq!(result["code"], "outcome_unknown");
    assert_eq!(
        states(&database).await,
        [("call_read".into(), "unknown".into())]
    );
    let mut turns = turns(&database).await;
    turns.sort();
    assert_eq!(turns, ["complete", "interrupted"]);
}

#[tokio::test]
async fn the_results_of_one_reply_are_kept_in_its_order() {
    let database = support::database("talk_call_order");
    alpha(&database);
    let workdir = workdir(&database, "talk_call_order");
    // The first file is the larger, so its read is the one to end last.
    fs::write(workdir.join("a.txt"), "file a\n".repeat(20_000)).unwrap();
    fs::write(workdir.join("b.txt"), "file b\n").unwrap();
    let read =
        |id: &str, path: &str| (id.to_owned(), "read_file".to_owned(), json!({"path": path}));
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

#[tokio::test]
async fn the_results_of_a_round_stay_under_its_budget() {
    let database = support::database("talk_round_budget");
    alpha(&database);
    let workdir = workdir(&database, "talk_round_budget");
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("talk_round_budget_home");
    fs::create_dir_all(&home).unwrap();
    let names = ["a", "b", "c"];
    for name in names {
        let line = format!("{name}{}\n", "-".repeat(88));
        fs::write(workdir.join(format!("{name}.txt")), line.repeat(1_000)).unwrap();
    }
    let magpie = Magpie::start(vec![
        Reply::Calls(
            names
                .iter()
                .map(|name| {
                    (
                        format!("call_{name}"),
                        "read_file".to_owned(),
                        json!({"path": format!("{name}.txt")}),
                    )
                })
                .collect(),
        ),
        Reply::Stream(vec!["All read.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    post(&core, "alpha", "Read all three.").await;

    let results = results(&magpie.requests()[1].body);
    assert_eq!(results.len(), 3);
    let sizes: Vec<usize> = results
        .iter()
        .map(|(_, content)| content.chars().count())
        .collect();
    assert!(sizes.iter().sum::<usize>() < 200_000, "{sizes:?}");
    let shortened: Vec<(&String, &String)> = results
        .iter()
        .filter(|(_, content)| content.starts_with("<persisted-output>"))
        .map(|(call, content)| (call, content))
        .collect();
    let [(call, note)] = shortened[..] else {
        panic!("{shortened:?}");
    };
    let path = note
        .lines()
        .find_map(|line| line.strip_prefix("Full output saved to: "))
        .expect("the note names the saved file");
    assert!(Path::new(path).starts_with(&home), "{path}");

    // The model pages the saved file with read_file, near its end. The first turn is now due for a summary, and the
    // refine loop may ask for it before the turn's own requests, so each has its own replies.
    drop(core);
    let magpie = Magpie::keyed(
        asker,
        vec![
            (
                "turn",
                Reply::Calls(vec![(
                    "call_page".to_owned(),
                    "read_file".to_owned(),
                    json!({"path": path, "offset": 990, "limit": 20}),
                )]),
            ),
            ("turn", Reply::Stream(vec!["Paged.".into()], None)),
            (
                "refine",
                Reply::Stream(vec!["Three files read.".into()], None),
            ),
        ],
    );
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    post(&core, "alpha", "Read the end of it.").await;

    let asked: Vec<Request> = magpie
        .requests()
        .into_iter()
        .filter(|request| asker(request) == "turn")
        .collect();
    let (_, page) = crate::results(&asked[1].body)
        .into_iter()
        .find(|(call, _)| call == "call_page")
        .unwrap();
    let page: Value = serde_json::from_str(&page).unwrap();
    let last = format!(
        "1000|{}{}",
        call.strip_prefix("call_").unwrap(),
        "-".repeat(88)
    );
    assert!(
        page["content"]
            .as_str()
            .unwrap()
            .lines()
            .any(|line| line.split_once('|').map(|(_, rest)| rest) == Some(last.as_str())),
        "{page}"
    );
}

#[tokio::test]
async fn a_call_that_makes_no_progress_ends_the_turn_with_a_plain_reply() {
    let database = support::database("talk_guardrail");
    alpha(&database);
    fs::write(
        workdir(&database, "talk_guardrail").join("notes.txt"),
        "the notes\n",
    )
    .unwrap();
    // The first read, then an unchanged answer, then four refusals: the fifth call in a row without progress.
    let mut replies: Vec<Reply> = (1..=6)
        .map(|n| {
            Reply::Calls(vec![(
                format!("call_{n}"),
                "read_file".into(),
                json!({"path": "notes.txt"}),
            )])
        })
        .collect();
    replies.push(Reply::Stream(vec!["Next answer.".into()], None));
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    let events = events(&frames);
    assert_eq!(
        events[events.len() - 5..],
        [
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    assert!(!events.contains(&"error"));
    assert_eq!(data(&frames, "tool.started").len(), 6);
    let halt = data(&frames, "assistant.completed")[0]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        halt.starts_with("I stopped retrying because I kept running read_file 5 times"),
        "{halt}"
    );
    assert_eq!(turns(&database).await, ["complete"]);

    let frames = post(&core, "alpha", "Go on.").await;

    assert_eq!(
        data(&frames, "assistant.completed")[0]["content"],
        "Next answer."
    );
    let sent = magpie.requests();
    assert_eq!(sent.len(), 7);
    let messages = sent[6].body["messages"].as_array().unwrap();
    assert_eq!(
        messages[messages.len() - 2],
        json!({"role": "assistant", "content": halt})
    );
}

#[tokio::test]
async fn a_call_id_repeated_without_end_ends_the_turn_with_a_plain_reply() {
    let database = support::database("talk_guardrail_stored");
    alpha(&database);
    fs::write(
        workdir(&database, "talk_guardrail_stored").join("notes.txt"),
        "the notes\n",
    )
    .unwrap();
    // The first runs; the next four are answered from the store with the same result.
    let mut replies: Vec<Reply> = (1..=5)
        .map(|_| {
            Reply::Calls(vec![(
                "call_read".into(),
                "read_file".into(),
                json!({"path": "notes.txt"}),
            )])
        })
        .collect();
    replies.push(Reply::Stream(vec!["Next answer.".into()], None));
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    let events = events(&frames);
    assert_eq!(
        events[events.len() - 5..],
        [
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    assert!(!events.contains(&"error"));
    assert_eq!(data(&frames, "tool.started").len(), 1);
    let halt = data(&frames, "assistant.completed")[0]["content"].clone();
    assert!(
        halt.as_str()
            .unwrap()
            .starts_with("I stopped retrying because I kept running read_file 5 times"),
        "{halt}"
    );
    assert_eq!(turns(&database).await, ["complete"]);
    assert_eq!(magpie.requests().len(), 5);
}

#[tokio::test]
async fn arguments_that_are_never_json_end_the_turn_with_a_plain_reply() {
    let database = support::database("talk_guardrail_invalid");
    alpha(&database);
    // Every third reply is stored with an error result; the fifth stored one halts the turn.
    let replies: Vec<Reply> = (1..=15)
        .map(|n| {
            Reply::Said(
                Vec::new(),
                vec![call(&format!("call_{n}"), "read_file", r#"{"path": "#)],
            )
        })
        .collect();
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    let events = events(&frames);
    assert!(!events.iter().any(|event| event.starts_with("tool.")));
    let halt = data(&frames, "assistant.completed")[0]["content"].clone();
    assert!(
        halt.as_str()
            .unwrap()
            .starts_with("I stopped retrying because I kept running read_file 5 times"),
        "{halt}"
    );
    assert_eq!(turns(&database).await, ["complete"]);
    assert_eq!(magpie.requests().len(), 15);
}
