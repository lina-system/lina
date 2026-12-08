//! The engine's `grep` in a turn (lina#1088, lina#117): its round, and the core's read rules on the paths it names.
//! What the old loop's search leaves out of a tree it searches stays held in not_on_engine.

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use super::{alpha, data, events, post, results, workdir};

fn grep(id: &str, arguments: Value) -> (String, String, Value) {
    (id.to_owned(), "grep".to_owned(), arguments)
}

#[tokio::test]
async fn a_grep_call_is_searched_then_answered() {
    let database = support::database("talk_search_round");
    alpha(&database);
    let file = workdir(&database, "talk_search_round").join("notes.txt");
    fs::write(&file, "the text of the notes\n").unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![grep("call_search", json!({"pattern": "text"}))]),
        Reply::Stream(vec!["The file says second.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Search the notes.").await;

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
    for event in ["tool.started", "tool.completed"] {
        let tool = data(&frames, event)[0];
        assert_eq!(
            (&tool["call_id"], &tool["tool_name"], &tool["preview"]),
            (&json!("call_search"), &json!("grep"), &json!("text"))
        );
    }
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let offered: Vec<&Value> = sent[0].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| &tool["function"]["name"])
        .collect();
    assert!(offered.contains(&&json!("grep")), "{offered:?}");
    let results = results(&sent[1].body);
    let [(call, result)] = &results[..] else {
        panic!("{results:?}");
    };
    assert_eq!(call, "call_search");
    let (head, rows) = result.split_once('\n').unwrap();
    assert!(head.starts_with("# notes.txt#"), "{result}");
    assert_eq!(rows, "*1:the text of the notes");
    assert_eq!(
        data(&frames, "assistant.completed")
            .iter()
            .map(|message| &message["content"])
            .collect::<Vec<_>>(),
        ["The file says second."]
    );
}

#[tokio::test]
async fn a_grep_that_names_a_denied_path_is_refused_with_the_read_rules_reason() {
    let database = support::database("talk_search_refusals");
    alpha(&database);
    let workdir = workdir(&database, "talk_search_refusals");
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("talk_search_refusals_home");
    fs::create_dir_all(home.join("vault")).unwrap();
    fs::write(workdir.join(".env"), "ENV_MARKER=env-file-marker-5180\n").unwrap();
    fs::write(home.join("vault/token.txt"), "vault-marker-6403\n").unwrap();
    // Built from parts, so no literal here has the shape a secret scanner flags.
    let key = ["synthetic", "-service-", "key-6620"].concat();
    fs::write(
        workdir.join(".bashrc"),
        format!("alias ll='ls -l'\nexport SERVICE_API_KEY={key}\n"),
    )
    .unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            grep("call_env", json!({"pattern": "ENV_MARKER", "path": ".env"})),
            grep(
                "call_vault",
                json!({"pattern": "vault-marker", "path": home.join("vault")}),
            ),
            grep(
                "call_rc",
                json!({"pattern": "SERVICE_API_KEY", "path": ".bashrc"}),
            ),
        ]),
        Reply::Stream(vec!["Three refused.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    let frames = post(&core, "alpha", "Search these.").await;

    let failed: Vec<&Value> = data(&frames, "tool.failed")
        .iter()
        .map(|frame| &frame["call_id"])
        .collect();
    assert_eq!(failed.len(), 3, "{failed:?}");
    assert!(data(&frames, "tool.completed").is_empty());
    let results = results(&magpie.requests()[1].body);
    let calls: Vec<&str> = results.iter().map(|(call, _)| call.as_str()).collect();
    assert_eq!(calls, ["call_env", "call_vault", "call_rc"]);
    assert_eq!(
        results[0].1,
        format!(
            "Access denied: {} is a secret-bearing environment file and cannot be read to prevent credential \
             leakage. If you need to check the file structure, read .env.example instead.",
            workdir.join(".env").display()
        )
    );
    assert_eq!(
        results[1].1,
        format!(
            "Access denied: {}/ is a LINA credential store and cannot be read directly.",
            home.join("vault").display()
        )
    );
    // The old loop masks the values of such a file; the engine's masking does not know the file a text came from, so
    // the file is refused (lina#297).
    assert_eq!(
        results[2].1,
        format!(
            "Access denied: {} holds secrets in its assignments, and their values are not shown here.",
            workdir.join(".bashrc").display()
        )
    );
    for (call, result) in &results {
        for marker in ["env-file-marker-5180", "vault-marker-6403", key.as_str()] {
            assert!(!result.contains(marker), "{call}: {result}");
        }
    }
}
