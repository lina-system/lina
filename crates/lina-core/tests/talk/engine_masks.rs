//! What the engine's own tools return passes the core's redaction before the model reads it (lina#234).

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::json;

use super::{alpha, events, post, results, workdir};

#[tokio::test]
async fn a_secret_in_a_file_or_in_a_commands_output_reaches_no_model_request() {
    let database = support::database("engine_masks");
    alpha(&database);
    let workdir = workdir(&database, "engine_masks");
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
    let call = |id: &str, tool: &str, arguments| (id.to_owned(), tool.to_owned(), arguments);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call(
            "call_read",
            "read",
            json!({"path": "notes.txt"}),
        )]),
        Reply::Calls(vec![call(
            "call_bash",
            "bash",
            json!({"command": "cat notes.txt; cat notes.txt >&2; exit 3"}),
        )]),
        // From the key's body to the file's end: the block's END without its BEGIN.
        Reply::Calls(vec![call(
            "call_range",
            "read",
            json!({"path": "notes.txt:4-8"}),
        )]),
        Reply::Calls(vec![call(
            "call_grep",
            "grep",
            json!({"pattern": "github|Bearer", "path": "notes.txt"}),
        )]),
        Reply::Stream(vec!["Read, run and searched.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Look at the notes.").await;

    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    let sent = magpie.requests();
    assert_eq!(sent.len(), 5);
    // Each tool ran and its result reached the model: the plain lines and the masks are there.
    let results = results(&sent[4].body);
    let ids: Vec<&str> = results.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["call_read", "call_bash", "call_range", "call_grep"]);
    for (id, text) in &results[..2] {
        for kept in [
            "Plain line before.",
            "Plain line after.",
            "«redacted:ghp_…»",
            "[REDACTED PRIVATE KEY]",
            "postgres://reader:***@db.example:5432/app",
            "Bearer «redacted-secret»",
        ] {
            assert!(text.contains(kept), "{id}: {kept:?} is not in the result");
        }
    }
    assert!(results[2].1.contains("Plain line after."), "call_range");
    assert!(results[3].1.contains("«redacted:ghp_…»"), "call_grep");
    for (at, request) in sent.iter().enumerate() {
        let body = request.body.to_string();
        for (name, secret) in [
            ("the GitHub token", github.as_str()),
            ("the private key body", key),
            ("the database password", password),
            ("the bearer value", bearer),
        ] {
            // A fixed message, so a failure does not print the secret it found.
            assert!(!body.contains(secret), "request {at} holds {name}");
        }
    }
}

/// An output too long to show whole is saved by the engine as a file of the session, under the core's home. The file
/// holds no secret the core masks by its shape (lina#377).
#[tokio::test]
async fn a_long_output_is_saved_with_the_cores_masks() {
    let database = support::database("engine_masks_long");
    alpha(&database);
    let workdir = workdir(&database, "engine_masks_long");
    // Built from parts, so no literal here has the shape a secret scanner flags.
    let github = ["ghp", "_", "ZxCvBnMaSdFgHjKlQwErTyUiOpZxCvBnMaSdFg"].concat();
    let key = "bG9uZyBvdXRwdXQga2V5IGJvZHkgb25seQ";
    let password = "synthetic-long-pass-7731";
    let secrets = [
        ("the GitHub token", github.as_str()),
        ("the private key body", key),
        ("the database password", password),
    ];
    let notes = [
        format!("github {github}"),
        ["-----BEGIN ", "PRIVATE KEY-----"].concat(),
        key.to_owned(),
        ["-----END ", "PRIVATE KEY-----"].concat(),
        format!("db postgres://reader:{password}@db.example:5432/app"),
    ]
    .join("\n");
    fs::write(workdir.join("notes.txt"), notes).unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_long".to_owned(),
            "bash".to_owned(),
            json!({"command": "cat notes.txt; seq 1 400000; cat notes.txt"}),
        )]),
        Reply::Stream(vec!["Printed.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Print the notes around a long count.").await;

    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results = results(&sent[1].body);
    let printed = &results[0].1;
    // The output was cut, its end is shown, and the cut names the file that holds the whole of it.
    assert!(printed.contains("400000"), "the result has no end");
    assert!(
        printed.contains("local://"),
        "the result names no saved file"
    );
    let mut saved = Vec::new();
    files(&core.home, &mut saved);
    let logs: Vec<_> = saved
        .iter()
        .filter(|(path, _)| path.contains("/local/") && path.ends_with(".log"))
        .collect();
    assert!(!logs.is_empty(), "the engine saved no output");
    for (path, bytes) in &saved {
        let text = String::from_utf8_lossy(bytes);
        for (name, secret) in secrets {
            // A fixed message, so a failure does not print the secret it found.
            assert!(!text.contains(secret), "{path} holds {name}");
        }
    }
    let (path, bytes) = logs[0];
    let log = String::from_utf8_lossy(bytes);
    // No secret is in it, so the start of the file may be shown.
    let start = log.lines().next().unwrap_or_default();
    assert!(
        log.contains("\n399999\n"),
        "{path} ({} bytes, first line {start:?}) lost its lines",
        bytes.len()
    );
    assert!(
        log.contains("[REDACTED PRIVATE KEY]"),
        "the saved output has no mask"
    );
}

/// Every file under `folder`, by its path, with its bytes.
fn files(folder: &Path, found: &mut Vec<(String, Vec<u8>)>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => files(&path, found),
            Ok(kind) if kind.is_file() => {
                if let Ok(bytes) = fs::read(&path) {
                    found.push((path.display().to_string(), bytes));
                }
            }
            _ => {}
        }
    }
}
