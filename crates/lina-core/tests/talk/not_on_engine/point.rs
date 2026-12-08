//! On the core's own loop only: the report card in the stream.

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use crate::{Frame, alpha, client, data, history, post};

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

/// lina#257.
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

/// lina#257.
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

/// lina#257.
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

/// lina#257, lina#259.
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
