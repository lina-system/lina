//! Tool results with text and image parts (lina#1199): an MCP tool's image block stored with its call and sent to the
//! model as content parts, and the text summary sent in their place to a model that refuses image parts.

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::support;
use crate::support::Database;

use super::mcp::{call, core, home, log, post_raw, stdio};
use super::{alpha, data, frames, owner, turns};

/// The base64 of the 1x1 PNG the fixture's `shot` answers.
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

/// The text summary of `shot`'s result: its text part, then a line for its image part.
const SUMMARY: &str = "{\"result\":\"a screenshot\"}\n[image]";

/// The image part of `shot`'s result.
fn image() -> Value {
    json!({"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{PNG}")}})
}

/// The parts of `shot`'s result: its text, then its image.
fn parts() -> Value {
    json!([{"type": "text", "text": "{\"result\":\"a screenshot\"}"}, image()])
}

/// The tool messages of a request body, `(tool_call_id, content)` in order, the content as sent: a string or parts.
fn contents(body: &Value) -> Vec<(String, Value)> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            (
                message["tool_call_id"].as_str().unwrap().to_owned(),
                message["content"].clone(),
            )
        })
        .collect()
}

/// The stored tool rows: each one's content and the parts of its native column.
async fn rows(database: &Database) -> Vec<(String, Option<Value>)> {
    owner(database)
        .await
        .query(
            "SELECT content, native->'parts' FROM memory.messages WHERE role = 'tool'",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

#[tokio::test]
async fn an_image_result_is_stored_and_sent_as_text_and_image_parts() {
    let database = support::database("parts_sent");
    alpha(&database);
    let home = home(
        "parts_sent",
        json!({"cam": stdio(&log("parts_sent"), json!({}))}),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_shot", "mcp__cam__shot", json!({}))]),
        Reply::Stream(vec!["I see it.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = frames(&post_raw(&core, "alpha", "Take a screenshot.").await);

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(contents(&sent[1].body), [("call_shot".to_owned(), parts())]);
    assert_eq!(rows(&database).await, [(SUMMARY.to_owned(), Some(parts()))]);
    assert_eq!(data(&frames, "assistant.completed").len(), 1);
    assert_eq!(data(&frames, "run.completed").len(), 1);
    assert!(data(&frames, "error").is_empty());
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn after_a_restart_the_stored_parts_are_sent_again() {
    let database = support::database("parts_restart");
    alpha(&database);
    let home = home(
        "parts_restart",
        json!({"cam": stdio(&log("parts_restart"), json!({}))}),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_shot", "mcp__cam__shot", json!({}))]),
        Reply::Stream(vec!["I see it.".into()], None),
        Reply::Stream(vec!["Still the same picture.".into()], None),
    ]);
    let first = core(&database, &magpie, &home);
    post_raw(&first, "alpha", "Take a screenshot.").await;
    drop(first);
    let core = core(&database, &magpie, &home);

    post_raw(&core, "alpha", "What did it show?").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    assert_eq!(contents(&sent[1].body), [("call_shot".to_owned(), parts())]);
    assert_eq!(contents(&sent[2].body), contents(&sent[1].body));
    assert_eq!(rows(&database).await, [(SUMMARY.to_owned(), Some(parts()))]);
}

#[tokio::test]
async fn a_model_that_refuses_image_parts_gets_the_summary_and_is_remembered() {
    let database = support::database("parts_refused");
    alpha(&database);
    let home = home(
        "parts_refused",
        json!({"cam": stdio(&log("parts_refused"), json!({}))}),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_shot", "mcp__cam__shot", json!({}))]),
        Reply::Status(
            400,
            r#"{"error":{"message":"image input is not supported"}}"#.into(),
        ),
        Reply::Stream(vec!["I read the summary.".into()], None),
        Reply::Stream(vec!["Still the summary.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = frames(&post_raw(&core, "alpha", "Take a screenshot.").await);

    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    assert_eq!(contents(&sent[1].body), [("call_shot".to_owned(), parts())]);
    assert_eq!(
        contents(&sent[2].body),
        [("call_shot".to_owned(), json!(SUMMARY))]
    );
    assert_eq!(rows(&database).await, [(SUMMARY.to_owned(), Some(parts()))]);
    assert_eq!(data(&frames, "assistant.completed").len(), 1);
    assert!(data(&frames, "error").is_empty());
    assert_eq!(turns(&database).await, ["complete"]);

    post_raw(&core, "alpha", "And now?").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 4);
    assert_eq!(
        contents(&sent[3].body),
        [("call_shot".to_owned(), json!(SUMMARY))]
    );
}

#[tokio::test]
async fn a_text_part_over_budget_is_shortened_and_the_image_part_is_sent_whole() {
    let database = support::database("parts_budget");
    alpha(&database);
    let home = home(
        "parts_budget",
        json!({"cam": stdio(&log("parts_budget"), json!({}))}),
    );
    // Over the MCP tool's budget of 100,000 characters.
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call(
            "call_shot",
            "mcp__cam__shot",
            json!({"chars": 150_000}),
        )]),
        Reply::Stream(vec!["A long one.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    post_raw(&core, "alpha", "Take a large screenshot.").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results = contents(&sent[1].body);
    assert_eq!(results.len(), 1);
    let (id, content) = &results[0];
    assert_eq!(id, "call_shot");
    assert_eq!(content[0]["type"], "text", "{content}");
    let text = content[0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("<persisted-output>\nThis tool result was too large ("),
        "{text}"
    );
    assert!(text.chars().count() < 3_000, "{text}");
    assert_eq!(content[1], image());
    let rows = rows(&database).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.as_ref(), Some(content));
}
