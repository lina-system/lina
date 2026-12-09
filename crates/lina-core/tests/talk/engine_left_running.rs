//! A command of a turn on the engine that leaves a process running (lina#349): the engine asks the model nothing by
//! itself about it, and the process ends with the turn's engine.

use std::fs;
use std::time::Duration;

use crate::magpie::{Magpie, Reply};
use crate::support;
use serde_json::json;

use super::{alpha, core_at, events, gone, home, post, written};

#[tokio::test]
async fn a_process_a_command_left_running_causes_no_request_and_ends_with_the_turn() {
    let name = "engine_left_running";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let command = r#"sleep 300 > /dev/null 2>&1 & echo $! > "$TMPDIR/child""#;
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_leave".into(),
            "bash".into(),
            json!({"command": command}),
        )]),
        Reply::Stream(vec!["Started.".into()], None),
        // Never asked for: with it, a request of the engine's own gets an answer and shows in the count.
        Reply::Stream(vec!["Unasked.".into()], None),
    ]);
    let core = core_at(&database, &magpie, &home);

    let frames = post(&core, "alpha", "Leave one running.").await;

    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    let file = written(&home, "child").await;
    let child = loop {
        if let Some(pid) = fs::read_to_string(&file).unwrap().strip_suffix('\n') {
            break pid.to_owned();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    gone(&child).await;
    // A request of the engine's own would follow the turn's last answer.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2, "the engine asked the model by itself");
    for request in &sent {
        let body = request.body.to_string();
        assert!(!body.contains("process running"), "{body}");
    }
}
