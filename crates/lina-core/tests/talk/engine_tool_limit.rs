//! The core's tool limit ends a command of a turn on the engine (lina#300), as it ends a call on the core's own loop.

use std::fs;
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use super::{alpha, events, gone, post, results, written};

fn bash(id: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![(id.into(), "bash".into(), arguments)])
}

/// The pid a command wrote to `"$TMPDIR/<name>"`.
async fn pid(core: &Core, name: &str) -> String {
    let file = written(&core.home, name).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let pid = fs::read_to_string(&file).unwrap().trim().to_owned();
        if pid.parse::<u32>().is_ok() {
            return pid;
        }
        assert!(Instant::now() < deadline, "no pid in {}", file.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Carried from the core's own terminal: what the command printed reaches the model with the notice, and what it
/// started is gone, the program it runs in the foreground and one it left running in the background alike.
#[tokio::test]
async fn a_command_past_the_limit_is_ended_and_the_model_reads_what_it_printed() {
    let database = support::database("engine_tool_limit");
    alpha(&database);
    let command = r#"echo printed; sleep 120 & echo $! > "$TMPDIR/child"; sh -c 'echo $$ > "$TMPDIR/pid"; exec sleep 60'"#;
    let magpie = Magpie::start(vec![
        bash("call_sleep", json!({"command": command})),
        Reply::Stream(vec!["Done.".into()], None),
    ]);
    let core = Core::start_with_args(&database, &magpie, &["--tool-limit", "2"]);
    let began = Instant::now();

    let frames = post(&core, "alpha", "Wait a while.").await;

    assert!(
        began.elapsed() < Duration::from_secs(30),
        "{:?}",
        began.elapsed()
    );
    let events = events(&frames);
    assert_eq!(
        events[events.len() - 2..],
        ["run.completed", "done"],
        "{frames:?}"
    );
    let sent = magpie.requests();
    let results = results(&sent.last().unwrap().body);
    let (_, output) = &results[0];
    for named in ["printed", "timed out after 2s", "goal session", "worker"] {
        assert!(output.contains(named), "{output}");
    }
    gone(&pid(&core, "pid").await).await;
    gone(&pid(&core, "child").await).await;
}

/// A timeout the model asks for gets no further than the limit, and a shorter one still ends the command first.
#[tokio::test]
async fn a_timeout_the_model_asks_for_holds_only_below_the_limit() {
    let database = support::database("engine_tool_limit_asked");
    alpha(&database);
    let magpie = Magpie::start(vec![
        bash("call_long", json!({"command": "sleep 60", "timeout": 600})),
        bash("call_short", json!({"command": "sleep 30", "timeout": 1})),
        Reply::Stream(vec!["Done.".into()], None),
    ]);
    let core = Core::start_with_args(&database, &magpie, &["--tool-limit", "3"]);
    let began = Instant::now();

    let frames = post(&core, "alpha", "Wait twice.").await;

    assert!(
        began.elapsed() < Duration::from_secs(30),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    let sent = magpie.requests();
    let results = results(&sent.last().unwrap().body);
    let output = |id: &str| {
        results
            .iter()
            .find(|(call, _)| call == id)
            .map(|(_, output)| output.clone())
            .unwrap_or_else(|| panic!("no result of {id}: {results:?}"))
    };
    let long = output("call_long");
    assert!(long.contains("timed out after 3s"), "{long}");
    assert!(long.contains("goal session"), "{long}");
    let short = output("call_short");
    assert!(short.contains("timed out after 1s"), "{short}");
}
