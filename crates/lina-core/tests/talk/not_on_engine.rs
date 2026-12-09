//! What the core's own loop does and a turn on the engine does not do yet. Each test names the issue that brings its
//! behaviour to the engine; it moves to tests/engine_talk.rs when that issue lands, and until then it holds the
//! behaviour here, on the loop that still serves a core started without `--engine`.

use std::sync::mpsc;

use serde_json::json;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use super::{alpha, data, frames, home, read, send};

// The tests of a talk module that stay here, each in a file of its own module's name.
#[path = "not_on_engine/briefing.rs"]
mod briefing;
#[path = "not_on_engine/checklist.rs"]
mod checklist;
#[path = "not_on_engine/compress.rs"]
mod compress;
#[path = "not_on_engine/compress_order.rs"]
mod compress_order;
#[path = "not_on_engine/desk_inbox.rs"]
mod desk_inbox;
#[path = "not_on_engine/ended.rs"]
mod ended;
#[path = "not_on_engine/patch.rs"]
mod patch;
#[path = "not_on_engine/point.rs"]
mod point;
#[path = "not_on_engine/read_file.rs"]
mod read_file;
#[path = "not_on_engine/references.rs"]
mod references;
#[path = "not_on_engine/round.rs"]
mod round;
#[path = "not_on_engine/search_files.rs"]
mod search_files;
#[path = "not_on_engine/secret_todo.rs"]
mod secret_todo;
#[path = "not_on_engine/secrets.rs"]
mod secrets;
#[path = "not_on_engine/sources.rs"]
mod sources;
#[path = "not_on_engine/terminal.rs"]
mod terminal;
#[path = "not_on_engine/terminal_secrets.rs"]
mod terminal_secrets;

/// Sends a message while the first turn runs and reads its stream to its `talk.started`.
async fn steer(core: &Core, message: &str) -> (reqwest::Response, String) {
    let mut stream = send(core, "alpha", message).await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("event: talk.started")).await;
    (stream, body)
}

/// lina#257.
#[tokio::test]
async fn a_steer_during_a_report_drops_its_card() {
    let database = support::database("talk_steer_report");
    alpha(&database);
    let (gate, held) = mpsc::channel();
    let plan = json!({"title":"Plan","summary":"Short.","body":"Hi.","line":"Read it."});
    let magpie = Magpie::start(vec![
        Reply::GatedCalls(vec![("call_report".into(), "report".into(), plan)], held),
        Reply::Stream(vec!["Changed course.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "Plan the calendar move.").await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some("event: run.started")).await;
    // `run.started` is before the model call. A steer that arrives then is taken as the prompt, and the scripted
    // report call still runs. The request being recorded means the call is in flight, so the steer waits until after it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while magpie.requests().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the model was not called"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let (mut second, mut second_body) = steer(&core, "Stop, do something else.").await;
    gate.send(()).unwrap();

    read(&mut first, &mut first_body, None).await;
    read(&mut second, &mut second_body, None).await;
    let first = frames(&first_body);
    assert!(!data(&first, "report.card").is_empty());
    let failed = data(&first, "tool.failed");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["call_id"], "call_report");
    assert!(
        data(&first, "message.started")
            .iter()
            .all(|started| started["message"].get("ref").is_none())
    );
}
