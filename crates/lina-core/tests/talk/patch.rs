//! What the engine's `edit` changes, and what the core's write rules refuse it (lina#117). The model reads a file
//! first: an edit names the snapshot tag its read showed. That a call is stored before it runs stays held in
//! not_on_engine (lina#TBD-call-row-before-run).

use std::fs;

use crate::magpie::{Magpie, Reply, Request};
use crate::support;
use serde_json::json;

use super::{alpha, core_at, events, folders, post, results};

/// The tag of the snapshot a read result shows on its first line, `[path#TAG]`.
fn tag(read: &str) -> &str {
    let (_, rest) = read
        .split_once('#')
        .unwrap_or_else(|| panic!("no tag in {read:?}"));
    &rest[..4]
}

/// The model reads `path`, then makes the edit `edit` writes from the tag it read, then answers.
fn reads_then_edits(
    path: &'static str,
    edit: impl Fn(&str) -> String + Send + Sync + 'static,
) -> Magpie {
    Magpie::answering(
        move |request: &Request| match results(&request.body).len() {
            0 => Reply::Calls(vec![(
                "call_read".to_owned(),
                "read".to_owned(),
                json!({"path": path}),
            )]),
            1 => {
                let read = &results(&request.body)[0].1;
                Reply::Calls(vec![(
                    "call_edit".to_owned(),
                    "edit".to_owned(),
                    json!({"input": edit(tag(read))}),
                )])
            }
            _ => Reply::Stream(vec!["Edited.".into()], None),
        },
    )
}

#[tokio::test]
async fn an_edit_changes_the_file_it_names() {
    let name = "talk_patch_replace";
    let database = support::database(name);
    alpha(&database);
    let (workdir, home) = folders(&database, name);
    let file = workdir.join("notes.txt");
    fs::write(&file, "one\ntwo\nthree\n").unwrap();
    let magpie = reads_then_edits("notes.txt", |tag| {
        format!("[notes.txt#{tag}]\nPUT 2.=2:\n+2\n")
    });
    let core = core_at(&database, &magpie, &home);

    let frames = post(&core, "alpha", "Edit the notes.").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "tool.completed",
            "tool.started",
            "tool.completed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "one\n2\nthree\n");
    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    let edited = &results(&sent[2].body)[1].1;
    assert!(edited.ends_with("]\n1:one\n2:2\n3:three"), "{edited}");
}

#[tokio::test]
async fn an_edit_that_names_a_denied_path_changes_nothing() {
    let name = "talk_patch_denied";
    let database = support::database(name);
    alpha(&database);
    let (workdir, home) = folders(&database, name);
    fs::write(workdir.join("a.txt"), "alpha\n").unwrap();
    let denied = home.join(".env");
    fs::write(&denied, "KEPT=1\n").unwrap();
    let shown = denied.display().to_string();
    // The tag of a.txt is the one its read showed, so only the write rules keep the edit from a.txt.
    let magpie = reads_then_edits("a.txt", move |tag| {
        format!("[a.txt#{tag}]\nPUT 1.=1:\n+changed\n[{shown}#{tag}]\nPUT 1.=1:\n+SECRET=1\n")
    });
    let core = core_at(&database, &magpie, &home);

    post(&core, "alpha", "Edit both.").await;

    assert_eq!(
        fs::read_to_string(workdir.join("a.txt")).unwrap(),
        "alpha\n"
    );
    assert_eq!(fs::read_to_string(&denied).unwrap(), "KEPT=1\n");
    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    assert_eq!(
        results(&sent[2].body)[1].1,
        format!(
            "Write denied: '{}' is a protected system/credential file.",
            denied.display()
        )
    );
}
