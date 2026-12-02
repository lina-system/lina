//! The read_file round on macOS, whose pinned open is its own code (lina#1212).

use std::fs;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::json;

use super::{alpha, events, held, hold, owner, post, results, workdir};

#[tokio::test]
async fn a_read_file_call_on_macos_is_stored_then_read_then_answered() {
    let database = support::database("talk_macos_read");
    alpha(&database);
    let file = workdir(&database, "talk_macos_read").join("notes.txt");
    fs::write(&file, "first text, before the call row\n").unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_read".into(),
            "read_file".into(),
            json!({"path": "notes.txt"}),
        )]),
        Reply::Stream(vec!["The file says second.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the call row waits on an advisory lock this test holds.
    let owner = owner(&database).await;
    hold(&owner, "NEW.tool_calls IS NOT NULL").await;

    let (frames, ()) = tokio::join!(post(&core, "alpha", "Read the file."), async {
        held(&owner).await;
        fs::write(&file, "second text, after the call row\n").unwrap();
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
            "tool.completed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results = results(&sent[1].body);
    let [(call, read)] = &results[..] else {
        panic!("{results:?}");
    };
    assert_eq!(call, "call_read");
    assert!(read.contains("second text, after the call row"), "{read}");
    assert!(!read.contains("first text"), "{read}");
}
