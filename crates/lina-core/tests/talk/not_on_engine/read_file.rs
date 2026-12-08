//! What read_file masks in a file it reads, which a read on the engine does not yet.

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use crate::{alpha, events, post, workdir};

/// Masking what a read returns (lina#234). The refusals hold on the engine: engine_talk's
/// read_file::a_denied_path_is_refused_with_the_read_rules_reason.
#[tokio::test]
async fn a_denied_path_is_refused_and_a_read_file_is_redacted() {
    let database = support::database("talk_tool_refusals");
    alpha(&database);
    let workdir = workdir(&database, "talk_tool_refusals");
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("talk_tool_refusals_home");
    fs::create_dir_all(&home).unwrap();
    fs::write(workdir.join(".env"), "ENV_MARKER=env-file-marker-4121\n").unwrap();
    fs::write(
        home.join("auth.json"),
        r#"{"marker": "auth-store-marker-7730"}"#,
    )
    .unwrap();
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
    let read =
        |id: &str, path: &str| (id.to_owned(), "read_file".to_owned(), json!({"path": path}));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            read("call_env", ".env"),
            read("call_store", home.join("auth.json").to_str().unwrap()),
            read("call_device", "/dev/zero"),
            read("call_notes", "notes.txt"),
        ]),
        Reply::Stream(vec!["Three refused, one read.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    let frames = post(&core, "alpha", "Read these.").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "tool.failed",
            "tool.started",
            "tool.failed",
            "tool.started",
            "tool.failed",
            "tool.started",
            "tool.completed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let ended: Vec<&Value> = frames
        .iter()
        .filter(|frame| ["tool.failed", "tool.completed"].contains(&frame.event.as_str()))
        .map(|frame| &frame.data["call_id"])
        .collect();
    assert_eq!(
        ended,
        ["call_env", "call_store", "call_device", "call_notes"]
    );

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results: Vec<(&Value, Value)> = sent[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            let content = message["content"].as_str().unwrap();
            (
                &message["tool_call_id"],
                serde_json::from_str(content).unwrap(),
            )
        })
        .collect();
    assert_eq!(results.len(), 4);
    for ((call, result), reason) in results.iter().zip([
        "secret-bearing environment file",
        "LINA credential store",
        "device file",
    ]) {
        let error = result["error"].as_str().unwrap();
        assert!(error.contains(reason), "{call}: {result}");
        for marker in ["env-file-marker-4121", "auth-store-marker-7730"] {
            assert!(!result.to_string().contains(marker), "{call}: {result}");
        }
    }
    let (call, result) = &results[3];
    assert_eq!(*call, "call_notes");
    assert!(result.get("error").is_none(), "{result}");
    let page = result.to_string();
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

/// lina#234.
#[tokio::test]
async fn a_private_key_cut_by_a_page_is_masked_on_every_line() {
    let database = support::database("talk_tool_key_pages");
    alpha(&database);
    let workdir = workdir(&database, "talk_tool_key_pages");
    // Built from parts, so no literal here has the shape a secret scanner flags.
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    let bodies = [
        "c3ludGhldGljIGJvZHkgQQ",
        "c3ludGhldGljIGJvZHkgQg",
        "c3ludGhldGljIGJvZHkgQw",
    ];
    let mut lines = vec![begin.clone(), bodies[0].to_owned(), end.clone()];
    lines.extend((4..=1998).map(|n| format!("filler {n}")));
    lines.extend([begin, bodies[1].to_owned(), bodies[2].to_owned(), end]);
    lines.push("Plain line after.".to_owned());
    fs::write(workdir.join("keys.txt"), lines.join("\n") + "\n").unwrap();
    let read = |id: &str, args: Value| (id.to_owned(), "read_file".to_owned(), args);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            read(
                "call_inside",
                json!({"path": "keys.txt", "offset": 2, "limit": 1}),
            ),
            read("call_first", json!({"path": "keys.txt"})),
            read("call_rest", json!({"path": "keys.txt", "offset": 2001})),
        ]),
        Reply::Stream(vec!["Three pages read.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the keys.").await;

    assert_eq!(events(&frames).last(), Some(&"done"));
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let pages: Vec<(String, String)> = sent[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            let result: Value = serde_json::from_str(message["content"].as_str().unwrap()).unwrap();
            (
                message["tool_call_id"].as_str().unwrap().to_owned(),
                result["content"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let calls: Vec<&str> = pages.iter().map(|(call, _)| call.as_str()).collect();
    assert_eq!(calls, ["call_inside", "call_first", "call_rest"]);
    for (call, page) in &pages {
        for body in bodies {
            assert!(!page.contains(body), "a key body in {call}");
        }
    }
    let mask = "[REDACTED PRIVATE KEY]";
    assert!(pages[0].1 == format!("2|{mask}"), "call_inside");
    let first: Vec<&str> = pages[1].1.split('\n').collect();
    assert_eq!(first.len(), 2000, "call_first");
    for number in [1, 2, 3, 1999, 2000] {
        assert!(
            first[number - 1] == format!("{number}|{mask}"),
            "call_first line {number}"
        );
    }
    assert!(first[3] == "4|filler 4", "call_first line 4");
    assert!(
        pages[2].1 == format!("2001|{mask}\n2002|{mask}\n2003|Plain line after."),
        "call_rest"
    );
}
