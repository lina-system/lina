//! Messages that point: a report the agent writes with the report tool, and a card for a work item.

use std::sync::OnceLock;

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use lina_core::point;
use lina_core::store::{AgentId, Store, StoreError};
use lina_core::work;
use serde_json::{Value, json};
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use super::{Frame, alpha, client, data, history, post, said};

/// The OpenAPI `nullable: true` of the contract files as the JSON Schema type list draft 7 reads.
fn nullable(node: Value) -> Value {
    match node {
        Value::Array(items) => Value::Array(items.into_iter().map(nullable).collect()),
        Value::Object(members) => {
            let null = members.get("nullable") == Some(&json!(true));
            let mut out: serde_json::Map<String, Value> = members
                .into_iter()
                .filter(|(key, _)| key != "nullable")
                .map(|(key, value)| (key, nullable(value)))
                .collect();
            if let Some(kind) = out.get_mut("type").filter(|_| null) {
                *kind = json!([kind.clone(), "null"]);
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn report_validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let contract: Value =
            serde_norway::from_str(include_str!("../../../../docs/api/work-client.yaml")).unwrap();
        let schema = json!({
            "$ref": "#/components/schemas/CoreReport",
            "components": nullable(contract["components"].clone()),
        });
        jsonschema::draft7::new(&schema).unwrap()
    })
}

/// The address of a report, beside the agents' paths.
fn report_url(core: &Core, id: &str) -> String {
    let base = core.agents.strip_suffix("/agents").unwrap();
    format!("{base}/reports/{id}")
}

/// The position of the first frame of this event that names this message.
fn position(frames: &[Frame], event: &str, message: &Value) -> usize {
    frames
        .iter()
        .position(|frame| {
            frame.event == event
                && (frame.data["message_id"] == *message || frame.data["message"]["id"] == *message)
        })
        .unwrap_or_else(|| panic!("no {event} for {message}"))
}

#[tokio::test]
async fn a_report_is_a_document_and_one_message_that_points_at_it() {
    let database = support::database("talk_report");
    alpha(&database);
    let plan = json!({
        "title": "Plan for the calendar move",
        "summary": "Three steps move the calendar to the new server without a lost event.",
        "body": "# Plan\n\n1. Copy the events.\n2. Check the copy.\n3. Switch the address.",
        "line": "Read the plan and tell me yes or no.",
    });
    let magpie = Magpie::start(vec![
        Reply::Said(
            vec!["I wrote the plan.".into()],
            vec![("call_report".into(), "report".into(), plan.to_string())],
        ),
        Reply::Stream(vec!["Tell me when you have read it.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Plan the calendar move.").await;

    let started = data(&frames, "message.started");
    let pointing: Vec<&Value> = started
        .iter()
        .map(|started| &started["message"])
        .filter(|message| message.get("ref").is_some())
        .collect();
    assert_eq!(pointing.len(), 1, "{started:?}");
    let report = pointing[0]["ref"]["id"].as_str().unwrap().to_owned();
    assert_eq!(pointing[0]["ref"], json!({"kind": "report", "id": report}));
    let hex = report.strip_prefix("rep_").unwrap();
    assert!(
        hex.len() == 12
            && hex
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "{report}"
    );
    let pointed = &pointing[0]["id"];
    let short = &started[0]["message"]["id"];
    let last = &data(&frames, "run.completed")[0]["message_id"];
    let at_started = position(&frames, "message.started", pointed);
    let at_completed = position(&frames, "assistant.completed", pointed);
    assert_eq!(frames[at_completed].data["content"], plan["line"]);
    assert_eq!(at_completed, at_started + 1);
    assert!(at_completed < position(&frames, "message.started", last));

    let history = history(&core, "alpha").await;
    assert_eq!(
        said(&history),
        [
            (
                frames[0].data["message_id"].clone(),
                json!("user"),
                frames[1].data["user_message"]["content"].clone()
            ),
            (
                short.clone(),
                json!("assistant"),
                json!("I wrote the plan.")
            ),
            (pointed.clone(), json!("assistant"), plan["line"].clone()),
            (
                last.clone(),
                json!("assistant"),
                json!("Tell me when you have read it.")
            ),
        ]
    );
    let messages = history["messages"].as_array().unwrap();
    assert_eq!(messages[2]["ref"], json!({"kind": "report", "id": report}));
    for index in [1, 3] {
        assert!(messages[index].get("ref").is_none(), "{}", messages[index]);
    }

    let response = client()
        .get(report_url(&core, &report))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let served: Value = response.json().await.unwrap();
    if let Err(error) = report_validator().validate(&served) {
        panic!("{served} is not a CoreReport: {error}");
    }
    assert_eq!(
        [
            &served["id"],
            &served["title"],
            &served["summary"],
            &served["body"],
            &served["agent"],
            &served["item_id"],
            &served["version"],
        ],
        [
            &json!(report),
            &plan["title"],
            &plan["summary"],
            &plan["body"],
            &json!("alpha"),
            &Value::Null,
            &json!(1),
        ]
    );
}

#[tokio::test]
async fn a_card_is_written_once_and_its_item_changes_without_it() {
    let database = support::database("talk_card");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Hello.".into()], None)]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Hi.").await;
    let conversation: Uuid = history(&core, "alpha").await["session_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let owner = AgentId::new("alpha");
    // A goal lives in a conversation of kind goal, which no core function makes yet.
    let goal = store
        .scoped(&owner, async |transaction| {
            let place: Uuid = transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0);
            work::goal_open(transaction, &owner, place, "Move the calendar", "do it", None, None).await
        })
        .await
        .unwrap();
    let card = async || {
        store
            .scoped(&owner, async |transaction| {
                point::card(transaction, conversation, goal.0).await
            })
            .await
            .unwrap()
    };
    let text = async || {
        client()
            .get(format!("{}/alpha/talk", core.agents))
            .header("x-hermes-session-token", TOKEN)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    };
    let state = async || {
        let base = core.agents.strip_suffix("/agents").unwrap();
        let response = client()
            .get(format!("{base}/work/items/{}", goal.0))
            .header("x-hermes-session-token", TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        response.json::<Value>().await.unwrap()["state"].clone()
    };

    let uid = card().await.expect("the first card is written");
    let source: String = store
        .scoped(&owner, async |transaction| {
            Ok(transaction
                .query_one("SELECT source FROM memory.messages WHERE uid = $1", &[&uid])
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(source, "core");
    assert!(uid.starts_with("core:alpha:"));

    let before = text().await;
    let history: Value = serde_json::from_str(&before).unwrap();
    let mut last = history["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert!(
        last.as_object_mut()
            .unwrap()
            .remove("timestamp")
            .unwrap()
            .is_number()
    );
    assert_eq!(
        last,
        json!({"id": uid, "role": "assistant", "content": "",
            "ref": {"kind": "item", "id": goal.0.to_string()}})
    );
    assert_eq!(card().await, None);
    assert_eq!(text().await, before);

    assert_eq!(state().await, "running");
    let stopped = store
        .scoped(&owner, async |transaction| {
            work::goal_stop(transaction, goal, "person said stop").await
        })
        .await
        .unwrap();
    assert!(stopped);
    assert_eq!(text().await, before);
    assert_eq!(state().await, "stopped");

    let refused = store
        .scoped(&owner, async |transaction| {
            transaction
                .execute(
                    "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, role, scope,
                                                  content, content_sha256, native)
                     VALUES ('agent:alpha:second-card', 'agent', 'alpha', $1, $1, 'assistant', 'agent', '', '',
                             jsonb_build_object('ref', jsonb_build_object('kind', 'item', 'id', $2::text)))",
                    &[&conversation.to_string(), &goal.0.to_string()],
                )
                .await?;
            Ok(())
        })
        .await;
    let Err(StoreError::Postgres(error)) = refused else {
        panic!("a second card was stored: {refused:?}");
    };
    let error = error.as_db_error().unwrap();
    assert_eq!(*error.code(), SqlState::UNIQUE_VIOLATION);
    assert_eq!(error.constraint(), Some("messages_one_card"));
}

const LINE: &str =
    "Read the plan carefully and tell me whether the calendar move can wait until Friday.";

fn split_line() -> (String, String) {
    let arguments =
        format!(r#"{{"title":"Plan","summary":"Short.","body":"Hi.","line":"{LINE}"}}"#);
    let half = arguments.chars().count() / 2;
    let at = arguments.char_indices().nth(half).unwrap().0;
    let line_at = arguments.find(LINE).unwrap();
    assert!(
        line_at < at && at < line_at + LINE.len(),
        "{arguments} splits at {at}, line at {line_at}"
    );
    (arguments, LINE[..at - line_at].to_owned())
}

#[tokio::test]
async fn a_report_card_shows_while_its_arguments_arrive_in_parts() {
    let (arguments, prefix) = split_line();
    let database = support::database("talk_report_card");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Said(
            Vec::new(),
            vec![("call_report".into(), "report".into(), arguments)],
        ),
        Reply::Stream(vec!["Tell me when you have read it.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Plan the calendar move.").await;

    let tool_at = frames
        .iter()
        .position(|frame| frame.event == "tool.started")
        .expect("tool.started");
    let cards: Vec<&Value> = frames
        .iter()
        .take(tool_at)
        .filter(|frame| frame.event == "report.card")
        .map(|frame| &frame.data)
        .collect();
    assert_eq!(cards.len(), 3, "{cards:?}");
    assert!(cards.iter().all(|card| card["call_id"] == "call_report"));
    assert_eq!(
        (&cards[0]["title"], &cards[0]["line"]),
        (&json!(""), &json!(""))
    );
    assert_eq!(
        (&cards[1]["title"], &cards[1]["line"]),
        (&json!("Plan"), &json!(prefix))
    );
    assert_eq!(
        (&cards[2]["title"], &cards[2]["line"]),
        (&json!("Plan"), &json!(LINE))
    );

    let started = data(&frames, "message.started");
    let pointing = started
        .iter()
        .find(|started| started["message"].get("ref").is_some())
        .expect("pointing message");
    assert_eq!(pointing["call_id"], "call_report");
    assert_eq!(pointing["message"]["ref"]["kind"], "report");
    let pointed = &pointing["message"]["id"];
    let at_started = position(&frames, "message.started", pointed);
    assert_eq!(frames[at_started + 1].event, "assistant.completed");
    assert_eq!(frames[at_started + 1].data["content"], LINE);

    let history = history(&core, "alpha").await;
    let messages = history["messages"].as_array().unwrap();
    let reports: Vec<&Value> = messages
        .iter()
        .filter(|message| message["ref"]["kind"] == "report")
        .collect();
    assert_eq!(reports.len(), 1, "{messages:?}");
    assert_eq!(reports[0]["content"], LINE);
    assert!(messages.iter().all(|message| message["content"] != prefix));

    let report = pointing["message"]["ref"]["id"].as_str().unwrap();
    let response = client()
        .get(report_url(&core, report))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let served: Value = response.json().await.unwrap();
    assert_eq!(
        (&served["title"], &served["summary"], &served["body"]),
        (&json!("Plan"), &json!("Short."), &json!("Hi."))
    );
}

#[tokio::test]
async fn a_report_that_never_finishes_is_not_stored() {
    let (arguments, _) = split_line();
    let database = support::database("talk_report_unfinished");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::BrokenCalls(vec![(
        "call_report".into(),
        "report".into(),
        serde_json::from_str(&arguments).unwrap(),
    )])]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Plan the calendar move.").await;

    assert!(!data(&frames, "report.card").is_empty());
    assert_eq!(data(&frames, "error")[0]["cause"], "ended_early");
    assert!(
        data(&frames, "message.started")
            .iter()
            .all(|started| started["message"].get("ref").is_none())
    );
    let base = core.agents.strip_suffix("/agents").unwrap();
    let response = client()
        .get(format!("{base}/reports"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let listed: Value = response.json().await.unwrap();
    assert_eq!(listed["reports"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn a_discarded_report_call_drops_its_card() {
    let database = support::database("talk_report_discarded");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Said(
            vec![],
            vec![("call_bad".into(), "report".into(), "{".into())],
        ),
        Reply::Stream(vec!["No report.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Plan the calendar move.").await;

    assert!(!data(&frames, "report.card").is_empty());
    let failed = data(&frames, "tool.failed");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["call_id"], "call_bad");
    assert!(data(&frames, "error").is_empty());
    assert!(
        data(&frames, "message.started")
            .iter()
            .all(|started| started["message"].get("ref").is_none())
    );
    let base = core.agents.strip_suffix("/agents").unwrap();
    let response = client()
        .get(format!("{base}/reports"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let listed: Value = response.json().await.unwrap();
    assert_eq!(listed["reports"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn a_duplicate_report_call_drops_the_card_that_does_not_run() {
    let database = support::database("talk_report_duplicate");
    alpha(&database);
    let plan = r#"{"title":"Plan","summary":"Short.","body":"Hi.","line":"Read it."}"#;
    let magpie = Magpie::start(vec![
        Reply::Said(
            vec![],
            vec![
                ("call_a".into(), "report".into(), plan.into()),
                ("call_b".into(), "report".into(), plan.into()),
            ],
        ),
        Reply::Stream(vec!["Read it.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Plan the calendar move.").await;

    let cards: Vec<_> = data(&frames, "report.card")
        .iter()
        .filter_map(|card| card["call_id"].as_str())
        .collect();
    assert!(
        cards.contains(&"call_a") && cards.contains(&"call_b"),
        "{cards:?}"
    );
    let failed = data(&frames, "tool.failed");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["call_id"], "call_b");
    let pointed: Vec<_> = data(&frames, "message.started")
        .iter()
        .filter_map(|started| started["call_id"].as_str())
        .collect();
    assert_eq!(pointed, ["call_a"]);

    let base = core.agents.strip_suffix("/agents").unwrap();
    let response = client()
        .get(format!("{base}/reports"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let listed: Value = response.json().await.unwrap();
    assert_eq!(listed["reports"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_report_call_kept_with_invalid_json_drops_its_card() {
    let database = support::database("talk_report_invalid");
    alpha(&database);
    let broken = |id: &str| Reply::Said(vec![], vec![(id.into(), "report".into(), "{".into())]);
    let magpie = Magpie::start(vec![
        broken("call_1"),
        broken("call_2"),
        broken("call_3"),
        Reply::Stream(vec!["Done.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Plan the calendar move.").await;

    let failed: Vec<_> = data(&frames, "tool.failed")
        .iter()
        .filter_map(|frame| frame["call_id"].as_str())
        .collect();
    assert!(failed.contains(&"call_3"), "{failed:?}");
    assert!(data(&frames, "error").is_empty());
    let base = core.agents.strip_suffix("/agents").unwrap();
    let response = client()
        .get(format!("{base}/reports"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let listed: Value = response.json().await.unwrap();
    assert_eq!(listed["reports"].as_array().unwrap().len(), 0);
}
