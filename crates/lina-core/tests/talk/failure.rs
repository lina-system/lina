//! A failed turn (lina#1720): its `error` frame and the history name a cause from a fixed set, and the failure's own
//! text stays with the turn. The causes `ended_early` and `store` are not told on the engine yet (lina#275),
//! which holds the two tests of them that went with the core's former loop.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use super::{alpha, data, events, failed, post};

const NO_REPLY: [&str; 4] = ["talk.started", "run.started", "error", "done"];

#[tokio::test]
async fn a_refused_request_is_told_as_refused_and_its_text_is_read_from_the_command_line() {
    let database = support::database("talk_failure_refused");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Status(
        400,
        json!({"error": {"message": "model gpt-x is not allowed (HTTP 400)"}}).to_string(),
    )]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Hi.").await;

    assert_eq!(events(&frames), NO_REPLY);
    let turn = failed(
        &database,
        &core,
        &frames,
        &json!({"cause": "refused"}),
        &["gpt-x", "HTTP 400"],
    )
    .await;
    assert!(
        turn.text.contains("model gpt-x is not allowed (HTTP 400)"),
        "{}",
        turn.text
    );
    assert!(turn.history.get("resets_at").is_none(), "{}", turn.history);
    assert_eq!(
        database.lina_core(&["turn", "failure", &turn.id]),
        format!("refused: {}\n", turn.text)
    );
}

#[tokio::test]
async fn a_model_that_stays_busy_is_told_as_unreachable() {
    let database = support::database("talk_failure_unreachable");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Busy(0), Reply::Busy(0), Reply::Busy(0)]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Hi.").await;

    assert_eq!(events(&frames), NO_REPLY);
    let turn = failed(
        &database,
        &core,
        &frames,
        &json!({"cause": "unreachable"}),
        &["magpie is busy", "HTTP 503"],
    )
    .await;
    assert!(turn.text.contains("magpie is busy"), "{}", turn.text);
    assert!(turn.history.get("resets_at").is_none(), "{}", turn.history);
    assert_eq!(magpie.requests().len(), 3);
}

#[tokio::test]
async fn a_usage_limit_is_told_with_when_it_resets_and_is_not_waited_out() {
    let database = support::database("talk_failure_limit");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Limited(3600)]);
    let core = Core::start(&database, &magpie);
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let before = now();

    let frames = post(&core, "alpha", "Hi.").await;

    assert_eq!(events(&frames), NO_REPLY);
    let resets = data(&frames, "error")[0]["resets_at"].as_u64().unwrap();
    assert!((before + 3600..=now() + 3600).contains(&resets), "{resets}");
    let turn = failed(
        &database,
        &core,
        &frames,
        &json!({"cause": "limit", "resets_at": resets}),
        &["gpt-x", "HTTP 429"],
    )
    .await;
    assert!(
        turn.text.contains("model gpt-x is out of quota (HTTP 429)"),
        "{}",
        turn.text
    );
    assert_eq!(turn.history["resets_at"], json!(resets), "{}", turn.history);
    assert_eq!(magpie.requests().len(), 1);
}
