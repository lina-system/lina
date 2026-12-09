//! The paths of the engine's `read` the core's read rules refuse, and what the core masks in a file it reads (lina#117).
//! A range of lines from inside a private key block stays held in not_on_engine (lina#297).

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::json;

use super::{alpha, events, post, results, workdir};

#[tokio::test]
async fn a_denied_path_is_refused_and_a_read_file_is_redacted() {
    let database = support::database("talk_tool_refusals");
    alpha(&database);
    let workdir = workdir(&database, "talk_tool_refusals");
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("talk_tool_refusals_home");
    fs::create_dir_all(&home).unwrap();
    fs::write(workdir.join(".env"), "ENV_MARKER=env-file-marker-4121\n").unwrap();
    let store = home.join("auth.json");
    fs::write(&store, r#"{"marker": "auth-store-marker-7730"}"#).unwrap();
    // Built from parts, so no literal here has the shape a secret scanner flags.
    let github = ["ghp", "_", "QwErTyUiOpAsDfGhJkLzXcVbNmQwErTyUiOp"].concat();
    let key = "c3ludGhldGljIGtleSBib2R5IG9ubHk";
    let password = "synthetic-db-pass-5519";
    let bearer = "synthetic-bearer-value-2264";
    let notes = [
        "Plain line before.".to_owned(),
        format!("github {github}"),
        ["-----BEGIN ", "PRIVATE KEY-----"].concat(),
        key.to_owned(),
        ["-----END ", "PRIVATE KEY-----"].concat(),
        format!("db postgres://reader:{password}@db.example:5432/app"),
        format!("Authorization: Bearer {bearer}"),
        "Plain line after.".to_owned(),
    ]
    .join("\n");
    fs::write(workdir.join("notes.txt"), notes).unwrap();
    let read = |id: &str, path: &str| (id.to_owned(), "read".to_owned(), json!({"path": path}));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            read("call_env", ".env"),
            read("call_store", store.to_str().unwrap()),
            read("call_device", "/dev/zero"),
            read("call_notes", "notes.txt"),
        ]),
        Reply::Stream(vec!["Three refused, one read.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    let frames = post(&core, "alpha", "Read these.").await;

    // The engine starts the calls of an answer together, so they end in any order.
    let mut ended: Vec<(&str, &str)> = frames
        .iter()
        .filter(|frame| ["tool.failed", "tool.completed"].contains(&frame.event.as_str()))
        .map(|frame| {
            (
                frame.data["call_id"].as_str().unwrap(),
                frame.event.as_str(),
            )
        })
        .collect();
    ended.sort_unstable();
    assert_eq!(
        ended,
        [
            ("call_device", "tool.failed"),
            ("call_env", "tool.failed"),
            ("call_notes", "tool.completed"),
            ("call_store", "tool.failed"),
        ]
    );
    assert!(
        events(&frames).ends_with(&[
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]),
        "{:?}",
        events(&frames)
    );

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results = results(&sent[1].body);
    let calls: Vec<&str> = results.iter().map(|(call, _)| call.as_str()).collect();
    assert_eq!(
        calls,
        ["call_env", "call_store", "call_device", "call_notes"]
    );
    let env = workdir.join(".env");
    assert_eq!(
        results[0].1,
        format!(
            "Access denied: {} is a secret-bearing environment file and cannot be read to prevent credential \
             leakage. If you need to check the file structure, read .env.example instead.",
            env.display()
        )
    );
    assert_eq!(
        results[1].1,
        format!(
            "Access denied: {} is a LINA credential store and cannot be read directly.",
            store.display()
        )
    );
    assert!(results[2].1.contains("device file"), "{}", results[2].1);
    for (call, result) in &results {
        for marker in ["env-file-marker-4121", "auth-store-marker-7730"] {
            assert!(!result.contains(marker), "{call}: {result}");
        }
    }
    let page = &results[3].1;
    for kept in [
        "Plain line before.",
        "Plain line after.",
        "github «redacted:ghp_…»",
        "[REDACTED PRIVATE KEY]",
        "db postgres://reader:***@db.example:5432/app",
        "Authorization: Bearer «redacted-secret»",
    ] {
        assert!(page.contains(kept), "{kept:?} not in {page}");
    }
    for (name, secret) in [
        ("the GitHub token", github.as_str()),
        ("the private key body", key),
        ("the database password", password),
        ("the bearer value", bearer),
    ] {
        assert!(!page.contains(secret), "{name} is in the page");
    }
}
