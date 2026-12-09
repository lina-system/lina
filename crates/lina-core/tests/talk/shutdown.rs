//! The core shutting down while a command of a turn on the engine runs (lina#301): the command ends, and so does
//! every process it started.

use std::fs;
use std::path::Path;
use std::time::Duration;

use crate::magpie::{Magpie, Reply};
use crate::support;
use serde_json::json;

use super::{alpha, core_at, gone, home, send, written};

/// The pid a command wrote to `"$TMPDIR/<name>"`, once the whole line is there.
async fn pid(home: &Path, name: &str) -> String {
    let file = written(home, name).await;
    loop {
        let text = fs::read_to_string(&file).unwrap();
        if let Some(pid) = text.strip_suffix('\n') {
            return pid.to_owned();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn the_core_shutting_down_ends_a_running_command_and_its_child() {
    let name = "engine_shutdown";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    // The command's shell waits in the foreground, and leaves one child in the background that outlives the shell.
    let command = r#"echo $$ > "$TMPDIR/shell"; sleep 300 > /dev/null 2>&1 & echo $! > "$TMPDIR/child"; sleep 300 > /dev/null 2>&1 & echo $! > "$TMPDIR/waited"; wait $!"#;
    let magpie = Magpie::start(vec![Reply::Calls(vec![(
        "call_run".into(),
        "bash".into(),
        json!({"command": command}),
    )])]);
    let mut core = core_at(&database, &magpie, &home);
    let _stream = send(&core, "alpha", "Start it.").await;
    let shell = pid(&home, "shell").await;
    let child = pid(&home, "child").await;
    let waited = pid(&home, "waited").await;

    core.terminate();

    gone(&shell).await;
    gone(&waited).await;
    gone(&child).await;
}
