//! search_files of the old loop (lina#1088): what a search on the engine does not do yet.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use crate::{
    alpha, call, data, events, frames, gone, held, hold, log, owner, pid, post, read, results,
    send, stop, stored, workdir,
};

fn search(id: &str, arguments: Value) -> (String, String, Value) {
    (id.to_owned(), "search_files".to_owned(), arguments)
}

/// The tool results of a request body, `(tool_call_id, result)` in order.
fn parsed(body: &Value) -> Vec<(String, Value)> {
    results(body)
        .into_iter()
        .map(|(call, content)| (call, serde_json::from_str(&content).unwrap()))
        .collect()
}

/// Each row of a path-grouped matches_text, behind its file's path.
fn rows(result: &Value) -> Vec<String> {
    let mut path = "";
    let mut rows = Vec::new();
    for line in result["matches_text"].as_str().unwrap().lines() {
        match line.strip_prefix("  ") {
            Some(row) => rows.push(format!("{path} {row}")),
            None => path = line,
        }
    }
    rows
}

/// Whether the tests run as root, whom no folder mode keeps out.
fn superuser() -> bool {
    Command::new("id").arg("-u").output().unwrap().stdout == b"0\n"
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// A call stored before it runs (lina#348), and a repeated call of one reply dropped (lina#259). The rest holds
/// on the engine: engine_talk's search_files::a_grep_call_is_searched_then_answered.
#[tokio::test]
async fn a_search_files_call_is_stored_then_searched_then_answered() {
    let database = support::database("talk_search_round");
    alpha(&database);
    let file = workdir(&database, "talk_search_round").join("notes.txt");
    fs::write(&file, "first text, before the call row\n").unwrap();
    // The two searches differ only in spacing, so one of them is dropped.
    let magpie = Magpie::start(vec![
        Reply::Said(
            Vec::new(),
            vec![
                call("call_search", "search_files", r#"{"pattern": "text"}"#),
                call("call_again", "search_files", r#"{ "pattern":"text" }"#),
            ],
        ),
        Reply::Stream(vec!["The file says second.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the call row waits on an advisory lock this test holds.
    let owner = owner(&database).await;
    hold(&owner, "NEW.tool_calls IS NOT NULL").await;

    let (frames, ()) = tokio::join!(post(&core, "alpha", "Search the notes."), async {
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
    for event in ["tool.started", "tool.completed"] {
        let tool = data(&frames, event)[0];
        assert_eq!(
            (&tool["call_id"], &tool["tool_name"], &tool["preview"]),
            (
                &json!("call_search"),
                &json!("search_files"),
                &json!("text")
            )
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
    assert!(offered.contains(&&json!("search_files")), "{offered:?}");
    let results = parsed(&sent[1].body);
    let [(call, result)] = &results[..] else {
        panic!("{results:?}");
    };
    assert_eq!(call, "call_search");
    assert_eq!(
        *result,
        json!({
            "total_count": 1,
            "matches_format": "path-grouped: each file path on its own line, followed by indented '<line>: <content>' rows for matching lines and '<line>- <content>' rows for context lines",
            "matches_text": "notes.txt\n  1: second text, after the call row",
        })
    );
    assert_eq!(
        data(&frames, "assistant.completed")
            .iter()
            .map(|message| &message["content"])
            .collect::<Vec<_>>(),
        ["The file says second."]
    );
}

/// lina#297: a search masks the values of a secret-bearing file. The rest holds on the engine: the files the read
/// rules refuse are left out (engine_talk's engine_search), and a denied path is refused (engine_talk's
/// search_files::a_grep_that_names_a_denied_path_is_refused_with_the_read_rules_reason).
#[tokio::test]
async fn search_files_keeps_to_the_read_rules() {
    let database = support::database("talk_search_refusals");
    alpha(&database);
    let workdir = workdir(&database, "talk_search_refusals");
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("talk_search_refusals_home");
    fs::create_dir_all(home.join("vault")).unwrap();
    fs::write(workdir.join(".env"), "ENV_MARKER=env-file-marker-5180\n").unwrap();
    fs::write(home.join("vault/token.txt"), "vault-marker-6403\n").unwrap();
    fs::write(
        home.join("auth.json"),
        r#"{"word": "home-needle", "token": "auth-store-marker-2917"}"#,
    )
    .unwrap();
    fs::write(home.join("notes.txt"), "the notes say home-needle\n").unwrap();
    // Built from parts, so no literal here has the shape a secret scanner flags.
    let key = ["synthetic", "-service-", "key-6620"].concat();
    fs::write(
        workdir.join(".bashrc"),
        format!("alias ll='ls -l'\nexport SERVICE_API_KEY={key}\n"),
    )
    .unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            search("call_env", json!({"pattern": "ENV_MARKER", "path": ".env"})),
            search(
                "call_vault",
                json!({"pattern": "vault-marker", "path": home.join("vault")}),
            ),
            search("call_home", json!({"pattern": "home-needle", "path": home})),
            search(
                "call_rc",
                json!({"pattern": "SERVICE_API_KEY", "path": ".bashrc"}),
            ),
        ]),
        Reply::Stream(vec!["Two refused, two searched.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    let frames = post(&core, "alpha", "Search these.").await;

    // The calls run together, so they end in any order.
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
    ended.sort();
    assert_eq!(
        ended,
        [
            ("call_env", "tool.failed"),
            ("call_home", "tool.completed"),
            ("call_rc", "tool.completed"),
            ("call_vault", "tool.failed"),
        ]
    );
    let results = parsed(&magpie.requests()[1].body);
    assert_eq!(results.len(), 4);
    for ((call, result), reason) in results
        .iter()
        .zip(["secret-bearing environment file", "LINA credential store"])
    {
        let error = result["error"].as_str().unwrap();
        assert!(error.contains(reason), "{call}: {result}");
    }
    let shown = home.join("notes.txt");
    assert_eq!(
        results[2].1["matches_text"],
        format!("{}\n  1: the notes say home-needle", shown.display())
    );
    assert_eq!(
        results[2].1["_omitted"],
        "1 result(s) omitted because they target credential, token, cache, or secret-bearing environment files."
    );
    assert_eq!(
        results[3].1["matches_text"],
        ".bashrc\n  2: export SERVICE_API_KEY=«redacted-secret»"
    );
    for (call, result) in &results {
        let text = result.to_string();
        for marker in [
            "env-file-marker-5180",
            "vault-marker-6403",
            "auth-store-marker-2917",
            key.as_str(),
        ] {
            assert!(!text.contains(marker), "{call}: {text}");
        }
    }
}

/// lina#316: the engine's search names no folder it could not read.
#[tokio::test]
async fn an_unreadable_folder_in_a_search_is_skipped_and_named() {
    let database = support::database("talk_search_unreadable");
    alpha(&database);
    let workdir = workdir(&database, "talk_search_unreadable");
    let locked = workdir.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(locked.join("inside.txt"), "needle inside\n").unwrap();
    fs::write(workdir.join("open.txt"), "needle outside\n").unwrap();
    set_mode(&locked, 0o000);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![search("call_search", json!({"pattern": "needle"}))]),
        Reply::Stream(vec!["Searched.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Search here.").await;

    set_mode(&locked, 0o755);
    let results = parsed(&magpie.requests()[1].body);
    let [(_, result)] = &results[..] else {
        panic!("{results:?}");
    };
    // Root reads a folder whatever its mode, so only the readable match is certain.
    if superuser() {
        assert!(
            rows(result).contains(&"open.txt 1: needle outside".to_owned()),
            "{result}"
        );
        return;
    }
    assert_eq!(rows(result), ["open.txt 1: needle outside"]);
    assert_eq!(
        result["warning"],
        "Skipped 1 unreadable path(s) with restricted permissions: locked. Results may be incomplete; fix permissions or run as a user that can read them to include them."
    );
}

/// lina#317: on the engine a call the stop ended keeps a result row.
#[tokio::test]
async fn a_stop_ends_a_running_search_and_its_rg() {
    let database = support::database("talk_search_stop");
    alpha(&database);
    let workdir = workdir(&database, "talk_search_stop");
    // An rg that logs its pid, then never ends.
    let bin = workdir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let log = log("talk_search_stop");
    let rg = bin.join("rg");
    fs::write(
        &rg,
        format!(
            "#!/bin/sh\necho \"pid $$\" >> '{}'\nexec sleep 600\n",
            log.display()
        ),
    )
    .unwrap();
    set_mode(&rg, 0o755);
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let magpie = Magpie::start(vec![Reply::Calls(vec![search(
        "call_search",
        json!({"pattern": "needle"}),
    )])]);
    let core = Core::start_with(&database, &magpie, &[("PATH", &path)]);
    let mut first = send(&core, "alpha", "Search forever.").await;
    let pid = pid(&log).await;

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);

    let mut body = String::new();
    read(&mut first, &mut body, None).await;
    assert_eq!(
        events(&frames(&body)),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "run.cancelled",
            "done"
        ]
    );
    gone(&pid).await;
    // search_files only reads, so its call keeps no result row.
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["interrupted"]);
    let rows: Vec<(&str, Option<i32>, Option<&str>)> = messages
        .iter()
        .map(|(role, _, calls, call)| (role.as_str(), *calls, call.as_deref()))
        .collect();
    assert_eq!(rows, [("user", None, None), ("assistant", Some(1), None)]);
}

/// lina#318: the engine's search opens the macOS protected folders under a folder it searches.
#[tokio::test]
async fn a_search_of_home_leaves_the_macos_protected_folders_unopened() {
    let database = support::database("talk_search_protected");
    alpha(&database);
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let (home, lina_home) = (
        tmp.join("talk_search_protected_home"),
        tmp.join("talk_search_protected_lina"),
    );
    fs::create_dir_all(&lina_home).unwrap();
    for folder in ["Documents", "proj", "Library"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    for folder in ["Documents", "proj"] {
        fs::write(home.join(folder).join("hit.txt"), "protected-word\n").unwrap();
    }
    let library = home.join("Library");
    set_mode(&library, 0o000);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            search(
                "call_home",
                json!({"pattern": "protected-word", "path": home}),
            ),
            search(
                "call_documents",
                json!({"pattern": "protected-word", "path": home.join("Documents")}),
            ),
            // rg lets a later glob win, so a file_glob that matches everything must not bring a folder back.
            search(
                "call_glob",
                json!({"pattern": "protected-word", "path": home, "file_glob": "*"}),
            ),
        ]),
        Reply::Stream(vec!["Searched.".into()], None),
    ]);
    let core = Core::start_with(
        &database,
        &magpie,
        &[
            ("HOME", home.to_str().unwrap()),
            ("LINA_HOME", lina_home.to_str().unwrap()),
        ],
    );

    post(&core, "alpha", "Search my home.").await;

    set_mode(&library, 0o755);
    let results = parsed(&magpie.requests()[1].body);
    let [(_, broad), (_, documents), (_, globbed)] = &results[..] else {
        panic!("{results:?}");
    };
    let hit = |folder: &str| {
        format!(
            "{} 1: protected-word",
            home.join(folder).join("hit.txt").display()
        )
    };
    let warning = broad["warning"].as_str().unwrap_or_default();
    if cfg!(target_os = "macos") {
        assert_eq!(rows(broad), [hit("proj")]);
        let (_, skipped) = warning
            .split_once("Skipped macOS protected folders")
            .unwrap_or_else(|| panic!("{broad}"));
        assert!(
            skipped.contains("Documents") && skipped.contains("Library"),
            "{broad}"
        );
        // Library was left unopened, so rg never found it unreadable.
        assert!(!warning.contains("unreadable"), "{broad}");
    } else {
        assert_eq!(rows(broad), [hit("Documents"), hit("proj")]);
        assert!(!warning.contains("protected folders"), "{broad}");
        if !superuser() {
            assert!(
                warning.contains(&format!(
                    "unreadable path(s) with restricted permissions: {}",
                    library.display()
                )),
                "{broad}"
            );
        }
    }
    assert_eq!(rows(documents), [hit("Documents")]);
    assert_eq!(globbed, broad);
}

/// lina#106: the old loop's search tool; the engine's search is held by the engine's own tests. The test goes with the core's own loop.
#[tokio::test]
async fn search_files_finds_contents_and_file_names_page_by_page() {
    let database = support::database("talk_search_modes");
    alpha(&database);
    let workdir = workdir(&database, "talk_search_modes");
    // Newest first is b, c, notes, a: not their path order.
    let base = SystemTime::now() - Duration::from_secs(3600);
    for (path, text, seconds) in [
        (
            "src/a.rs",
            "fn a() {}\nlet needle = 1;\nnext line\nneedle again\n",
            1,
        ),
        ("src/b.rs", "x\ny\nz\nneedle here\n", 4),
        ("docs/c.md", "needle in docs\n", 3),
        ("notes.txt", "nothing to see\n", 2),
    ] {
        let path = workdir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(base + Duration::from_secs(seconds))
            .unwrap();
    }
    let files = |pattern: &str| json!({"pattern": pattern, "target": "files"});
    let calls = vec![
        search(
            "call_glob",
            json!({"pattern": "needle", "file_glob": "*.rs"}),
        ),
        search(
            "call_context",
            json!({"pattern": "let needle", "context": 1}),
        ),
        search("call_none", json!({"pattern": "absent-word-913"})),
        search("call_names", files("*.rs")),
        search(
            "call_newest",
            json!({"pattern": "*", "target": "files", "order": "modified"}),
        ),
        search("call_rows", json!({"pattern": "needle"})),
        search("call_rows_1", json!({"pattern": "needle", "limit": 2})),
        search(
            "call_rows_2",
            json!({"pattern": "needle", "limit": 2, "offset": 2}),
        ),
        search("call_paths", files("*")),
        search(
            "call_paths_1",
            json!({"pattern": "*", "target": "files", "limit": 2}),
        ),
        search(
            "call_paths_2",
            json!({"pattern": "*", "target": "files", "limit": 2, "offset": 2}),
        ),
    ];
    let ids: Vec<String> = calls.iter().map(|(id, ..)| id.clone()).collect();
    let magpie = Magpie::start(vec![
        Reply::Calls(calls),
        Reply::Stream(vec!["Searched.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Search the tree.").await;

    assert_eq!(data(&frames, "tool.completed").len(), ids.len());
    let results = parsed(&magpie.requests()[1].body);
    let calls: Vec<&String> = results.iter().map(|(call, _)| call).collect();
    assert_eq!(calls, ids.iter().collect::<Vec<_>>());
    let result = |id: &str| &results.iter().find(|(call, _)| call == id).unwrap().1;

    let glob = result("call_glob");
    assert_eq!(glob["total_count"], 3);
    assert_eq!(
        glob["matches_text"],
        "src/a.rs\n  2: let needle = 1;\n  4: needle again\nsrc/b.rs\n  4: needle here"
    );
    let context = result("call_context");
    assert_eq!(context["total_count"], 3);
    assert_eq!(
        context["matches_text"],
        "src/a.rs\n  1- fn a() {}\n  2: let needle = 1;\n  3- next line"
    );
    assert_eq!(*result("call_none"), json!({"total_count": 0}));
    assert_eq!(
        *result("call_names"),
        json!({"total_count": 2, "files": ["src/a.rs", "src/b.rs"]})
    );
    assert_eq!(
        *result("call_newest"),
        json!({"total_count": 4, "files": ["src/b.rs", "docs/c.md", "notes.txt", "src/a.rs"]})
    );

    // Each first page stops at its limit and names the next offset; the next page continues there.
    let hint = "Results truncated. Use offset=2 to see more, or narrow with a more specific pattern or file_glob.";
    let rows_1 = result("call_rows_1");
    assert_eq!(
        (
            &rows_1["truncated"],
            &rows_1["total_count_is_lower_bound"],
            &rows_1["_hint"]
        ),
        (&json!(true), &json!(true), &json!(hint))
    );
    let all = rows(result("call_rows"));
    assert_eq!(
        all,
        [
            "docs/c.md 1: needle in docs",
            "src/a.rs 2: let needle = 1;",
            "src/a.rs 4: needle again",
            "src/b.rs 4: needle here"
        ]
    );
    assert!(result("call_rows").get("truncated").is_none());
    assert!(result("call_rows_2").get("truncated").is_none());
    assert_eq!([rows(rows_1), rows(result("call_rows_2"))].concat(), all);
    let paths_1 = result("call_paths_1");
    assert_eq!(
        *paths_1,
        json!({"total_count": 2, "files": ["docs/c.md", "notes.txt"], "truncated": true,
            "total_count_is_lower_bound": true, "_hint": hint})
    );
    assert_eq!(
        *result("call_paths_2"),
        json!({"total_count": 4, "files": ["src/a.rs", "src/b.rs"]})
    );
    assert_eq!(
        *result("call_paths"),
        json!({"total_count": 4, "files": ["docs/c.md", "notes.txt", "src/a.rs", "src/b.rs"]})
    );
}
