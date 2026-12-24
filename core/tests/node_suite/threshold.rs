//! The large-file threshold as an install setting (lina#761): what the core publishes, where each path splits files,
//! and what stays readable after the setting changes, on both backends.

use std::path::Path;

use axum::http::{Method, StatusCode};
use lina_core::goals;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::large_files::{desk_read, desk_write, queued_task, refused};
use super::lina_node::{self, Runner, Scratch, git};
use super::magpie::Magpie;
use super::server::{self, Core, TOKEN, owner_args};
use super::support::Database;
use super::support::s3::{Fake, KEY_ID, SECRET};
use super::{
    ScriptedRunner, TaskOpts, env, eventually, join_machine, queue_one, run_state, shared,
};

const THRESHOLD: u64 = 2_000_000;
const LOWEST: u64 = 1024 * 1024;
const HIGHEST: u64 = 14 * 1024 * 1024;

fn film(len: u64) -> (Vec<u8>, String) {
    let bytes: Vec<u8> = (0..len).map(|at| (at % 251) as u8).collect();
    let sha256 = base16ct::lower::encode_string(&Sha256::digest(&bytes));
    (bytes, sha256)
}

/// A core on `fake`'s store, or on its built-in one.
fn core_at(
    (db, magpie, scratch): (&Database, &Magpie, &Path),
    fake: Option<&Fake>,
    threshold: u64,
) -> Core {
    let mut args = owner_args(scratch);
    args.extend([
        "--forge".to_owned(),
        format!("file://{}/{{repo}}.git", scratch.display()),
        "--large-files-threshold".to_owned(),
        threshold.to_string(),
    ]);
    if let Some(fake) = fake {
        args.extend(["--large-files".to_owned(), fake.address()]);
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let home = scratch.join("home");
    let vars = [
        ("LINA_HOME", home.to_str().unwrap()),
        ("LINA_LARGE_FILES_KEY_ID", KEY_ID),
        ("LINA_LARGE_FILES_SECRET", SECRET),
    ];
    Core::launch(db, magpie, &vars, &args)
}

/// A signed address, which is a path on the core when the store is the built-in one.
fn whole(core: &Core, url: &str) -> String {
    if url.starts_with('/') {
        format!("{}{url}", lina_node::base(core))
    } else {
        url.to_owned()
    }
}

/// Sends `bytes` where the core's `202` says.
async fn put_signed(core: &Core, asked: reqwest::Response, bytes: &[u8]) {
    assert_eq!(asked.status(), StatusCode::ACCEPTED);
    let upload: Value = asked.json().await.unwrap();
    let mut put = lina_core::http_client::new()
        .put(whole(core, upload["url"].as_str().unwrap()))
        .body(bytes.to_vec());
    for (name, value) in upload["headers"].as_object().unwrap() {
        put = put.header(name, value.as_str().unwrap());
    }
    assert!(put.send().await.unwrap().status().is_success());
}

async fn save(core: &Core, path: &str, bytes: &[u8]) -> reqwest::Response {
    let url = format!("/desk/file?repo=inbox&path={path}");
    let write = desk_write(core, Method::PUT, &url).body(bytes.to_vec());
    write.send().await.unwrap()
}

async fn ask_desk(core: &Core, path: &str, sha256: &str, size: u64) -> reqwest::Response {
    let url = format!("/desk/large-file?repo=inbox&path={path}");
    let ask = desk_write(core, Method::POST, &url).json(&json!({"sha256": sha256, "size": size}));
    ask.send().await.unwrap()
}

/// Whether the Desk holds a pointer at `path`, and the bytes a reader ends up with.
async fn read(core: &Core, path: &str) -> (bool, Vec<u8>) {
    let answer = desk_read(core, &format!("/desk/file?repo=inbox&path={path}")).await;
    if answer.headers()["content-type"] != "application/vnd.lina.large-file+json" {
        return (false, answer.bytes().await.unwrap().to_vec());
    }
    let answer: Value = answer.json().await.unwrap();
    let url = whole(core, answer["url"].as_str().unwrap());
    let file = lina_core::http_client::new().get(url).send().await.unwrap();
    assert_eq!(file.status(), StatusCode::OK);
    (true, file.bytes().await.unwrap().to_vec())
}

/// The threshold the core tells the app and the nodes, each behind its own token.
async fn published(core: &Core, node: &ScriptedRunner) -> Value {
    let app = format!("{}/api/lina/large-files", lina_node::base(core));
    let nodes = format!("{}/large-files", node.base);
    for url in [&app, &nodes] {
        let bare = node.client.get(url).send().await.unwrap();
        assert_eq!(bare.status(), StatusCode::UNAUTHORIZED, "{url}");
    }
    let app = node.client.get(app).header("x-lina-token", TOKEN);
    let nodes = node.client.get(nodes).bearer_auth(&node.token);
    let (app, nodes) = (app.send().await.unwrap(), nodes.send().await.unwrap());
    assert_eq!(
        (app.status(), nodes.status()),
        (StatusCode::OK, StatusCode::OK)
    );
    let (app, nodes): (Value, Value) = (app.json().await.unwrap(), nodes.json().await.unwrap());
    assert_eq!(app, nodes);
    app
}

async fn files_split_at_the_setting_and_stay_readable_when_it_moves(
    name: &str,
    fake: Option<Fake>,
) {
    let (db, store, magpie) = env(name).await;
    let (_, _, run_id) = queued_task(&store, "sleep 20").await;
    let (_, token) = join_machine(&store, "splitter").await;
    let scratch = Scratch::new(name);
    git(&scratch.0, &["init", "--quiet", "--bare", "inbox.git"]);
    let on = (&db, &magpie, scratch.0.as_path());
    let mut core = core_at(on, fake.as_ref(), THRESHOLD);
    let m = ScriptedRunner::of(&core, token.clone());
    assert_eq!(
        published(&core, &m).await,
        json!({"pointer_threshold": THRESHOLD})
    );
    let (run, claim) = m.take().await;

    let files = [
        ("below.bin", THRESHOLD - 1, false),
        ("at.bin", THRESHOLD, false),
        ("above.bin", THRESHOLD + 1, true),
    ];
    for (path, size, large) in files {
        let (bytes, sha256) = film(size);
        let talk = m
            .client
            .post(format!("{}/api/lina/talk/files", lina_node::base(&core)))
            .header("x-lina-token", TOKEN)
            .json(&json!({"sha256": sha256, "size": size}))
            .send()
            .await
            .unwrap();
        let saved = save(&core, path, &bytes).await;
        let sent = m.send(&run, &claim, path, bytes.clone()).await;
        let asked = ask_desk(&core, path, &sha256, size).await;
        let handed = m.ask(&run, &claim, path, &sha256, size).await;
        if large {
            assert_eq!(talk.status(), StatusCode::ACCEPTED);
            for inline in [saved, sent] {
                refused(inline, StatusCode::PAYLOAD_TOO_LARGE, "large_file").await;
            }
            assert_eq!(handed.status(), StatusCode::ACCEPTED);
            put_signed(&core, asked, &bytes).await;
            let asked = ask_desk(&core, path, &sha256, size).await;
            assert_eq!(asked.status(), StatusCode::OK);
            let handed = m.ask(&run, &claim, path, &sha256, size).await;
            assert_eq!(handed.status(), StatusCode::NO_CONTENT);
        } else {
            assert_eq!(saved.status(), StatusCode::OK, "{path}");
            assert_eq!(sent.status(), StatusCode::NO_CONTENT, "{path}");
            for signed in [talk, asked, handed] {
                refused(signed, StatusCode::UNPROCESSABLE_ENTITY, "small_file").await;
            }
        }
        let row = shared(&store, async |tx| goals::artifact(tx, run_id, path).await);
        assert_eq!(row.await.unwrap().large, large, "{path}");
        assert!(read(&core, path).await == (large, bytes), "{path}");
    }

    for (threshold, inline) in [(LOWEST, false), (HIGHEST, true)] {
        core.terminate();
        core = core_at(on, fake.as_ref(), threshold);
        let m = ScriptedRunner::of(&core, token.clone());
        assert_eq!(
            published(&core, &m).await,
            json!({"pointer_threshold": threshold})
        );
        for (path, size, large) in files {
            let (bytes, sha256) = film(size);
            assert!(
                read(&core, path).await == (large, bytes.clone()),
                "{path} at {threshold}"
            );
            let again = format!("{threshold}/{path}");
            let saved = save(&core, &again, &bytes).await;
            if inline {
                assert_eq!(saved.status(), StatusCode::OK, "{again}");
                assert!(read(&core, &again).await == (false, bytes), "{again}");
            } else {
                refused(saved, StatusCode::PAYLOAD_TOO_LARGE, "large_file").await;
                let asked = ask_desk(&core, &again, &sha256, size).await;
                assert!(asked.status().is_success(), "{again}");
            }
        }
    }
}

#[tokio::test]
async fn the_setting_splits_files_on_the_built_in_store() {
    files_split_at_the_setting_and_stay_readable_when_it_moves("threshold_built_in", None).await;
}

#[tokio::test]
async fn the_setting_splits_files_on_an_external_store() {
    let fake = Fake::start().await;
    files_split_at_the_setting_and_stay_readable_when_it_moves("threshold_s3", Some(fake)).await;
}

async fn a_node_hands_in_each_file_the_way_the_core_is_set(name: &str, fake: Option<Fake>) {
    const THREE: &str = "yes lina | head -c 1999999 > below.bin; yes lina | head -c 2000000 > at.bin; yes lina | head -c 2000001 > above.bin\nprintf 'result: done\\nstands: They are made.\\nnext: Look.\\nartifacts: below.bin, at.bin, above.bin\\n\\nSee the files.\\n' > RESULT.md\n";
    let (db, store, magpie) = env(name).await;
    let scratch = Scratch::new(name);
    git(&scratch.0, &["init", "--quiet", "--bare", "inbox.git"]);
    let opts = TaskOpts {
        title: "film",
        purpose: "film",
        done_when: r#"{"nonempty_files":["below.bin","at.bin","above.bin"]}"#,
        brief: THREE,
        ..Default::default()
    };
    let (_, _, run) = queue_one(&store, "film", opts).await;
    let (_, token) = join_machine(&store, "filmer").await;
    let core = core_at((&db, &magpie, &scratch.0), fake.as_ref(), THRESHOLD);
    let bin = lina_node::stand_in(&scratch.0);
    let _runner = Runner::start(&scratch.0.join("machine"), &core, &token, 1, &bin, &[]);
    eventually("run not proven", async || {
        (run_state(&store, run).await == "proven").then_some(())
    })
    .await;
    for (path, bytes, large) in [
        ("below.bin", 1_999_999, false),
        ("at.bin", 2_000_000, false),
        ("above.bin", 2_000_001, true),
    ] {
        let row = shared(&store, async |tx| goals::artifact(tx, run, path).await);
        let row = row.await.unwrap();
        assert_eq!((row.bytes, row.large), (bytes, large), "{path}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_splits_its_files_at_the_setting_of_a_core_with_the_built_in_store() {
    a_node_hands_in_each_file_the_way_the_core_is_set("threshold_node", None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_splits_its_files_at_the_setting_of_a_core_with_an_external_store() {
    let fake = Fake::start().await;
    a_node_hands_in_each_file_the_way_the_core_is_set("threshold_node_s3", Some(fake)).await;
}

#[tokio::test]
async fn a_core_does_not_start_with_a_threshold_outside_its_bounds() {
    let (db, _, magpie) = env("threshold_invalid").await;
    for value in ["", "0", "-1", "8MiB", "1048575", "14680065"] {
        let out = server::command(&db, &magpie)
            .args(["--large-files-threshold", value])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{value:?}");
        assert!(out.stdout.is_empty(), "{value:?} listened");
        let said = String::from_utf8(out.stderr).unwrap();
        let line = format!(
            "lina-core: --large-files-threshold: {value:?} is not a number of bytes from 1048576 (1 MiB) to 14680064 (14 MiB)"
        );
        assert!(said.lines().any(|l| l == line), "{said}");
    }
}
