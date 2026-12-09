//! The limit of staging (lina#1592, docs/design/storage-by-address.md, The forge away) through the real
//! `lina-core serve`: a PUT that would take `<home>/artifacts` over 4 GiB is answered `507 staging_full` and stages
//! nothing, and the same PUT is taken once there is room.

#[expect(dead_code, reason = "this test uses the core's base address only")]
mod lina_runner;
use lina_mock_magpie as magpie;
mod server;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lina_core::artifacts::{self, STAGING_LIMIT};
use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{self, End, NewRun, NewTask, RunId, StartedBy, TaskKind};
use magpie::Magpie;
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::Core;
use uuid::Uuid;

async fn shared<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.shared(work).await.unwrap()
}

/// An open goal of alpha with one task of another kind than code and its queued run.
async fn queued_run(store: &Store) {
    let owner = AgentId::new("alpha");
    let conversation: Uuid = store
        .scoped(&owner, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    shared(store, async |transaction| {
        let goal = work::goal_open(
            transaction,
            &owner,
            conversation,
            "notes",
            "do it",
            None,
            None,
        )
        .await?;
        let task = NewTask {
            title: "notes".to_owned(),
            purpose: "notes".to_owned(),
            done_when: "they are written".to_owned(),
            kind: TaskKind::Other { doer: None },
            brief: "write".to_owned(),
            skills: Vec::new(),
            tool: None,
            after: Vec::new(),
            needs: Default::default(),
            secrets: Vec::new(),
        };
        let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
        let new = NewRun {
            brief: "write",
            started_by: StartedBy::Plan,
            tool: None,
        };
        work::run_queue(transaction, task, new).await?;
        Ok(())
    })
    .await;
}

/// A joined machine's token.
async fn machine(store: &Store) -> String {
    let token = "synthetic-token-scripted".to_owned();
    shared(store, async |transaction| {
        let keeper = AgentId::new("alpha");
        let name = "scripted";
        work::machine_invite(transaction, name, &keeper, name, Duration::from_secs(600)).await?;
        work::machine_join(transaction, name, &token).await
    })
    .await
    .unwrap();
    token
}

#[tokio::test]
async fn a_file_that_would_take_the_staging_over_its_limit_is_refused_until_there_is_room() {
    let database = support::database("staging_limit");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let magpie = Magpie::start(Vec::new());
    queued_run(&store).await;
    let token = machine(&store).await;
    let core = Core::start(&database, &magpie);
    let client = reqwest::Client::new();
    let base = format!("{}/api/lina/runner", lina_runner::base(&core));
    let poll = json!({
        "room": 1,
        "tools": ["claude"],
        "claims": [],
        "facts": {"os": "linux", "arch": "x86_64", "cpus": 32, "memory": 128000, "slots": 1, "steady": true, "fast_link": true},
    });
    let answer: Value = client
        .post(format!("{base}/poll"))
        .bearer_auth(&token)
        .json(&poll)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run: Uuid = answer["run"]["run"].as_str().unwrap().parse().unwrap();
    let claim = answer["run"]["claim"].as_str().unwrap().to_owned();

    let body = b"synthetic notes\n";
    let sha256 = artifacts::sha256(body);
    let hex: String = sha256.iter().map(|byte| format!("{byte:02x}")).collect();
    let put = async || {
        client
            .put(format!("{base}/runs/{run}/artifacts/notes.md"))
            .bearer_auth(&token)
            .header("x-lina-claim", &claim)
            .header("x-lina-sha256", &hex)
            .body(body.to_vec())
            .send()
            .await
            .unwrap()
    };
    let blob = artifacts::blob(&core.home, RunId(run), &sha256);
    // Another run's staged files leave one byte too few. The file is sparse, so it takes no disk.
    let other = core.home.join("artifacts").join(Uuid::new_v4().to_string());
    fs::create_dir_all(&other).unwrap();
    let filler = other.join("filler");
    fs::File::create(&filler)
        .unwrap()
        .set_len(STAGING_LIMIT - body.len() as u64 + 1)
        .unwrap();

    let full = put().await;
    assert_eq!(full.status(), StatusCode::INSUFFICIENT_STORAGE);
    let refusal: Value = full.json().await.unwrap();
    assert_eq!(refusal["error"]["code"], "staging_full", "{refusal}");
    assert!(refusal["error"]["message"].is_string(), "{refusal}");
    assert!(!blob.exists());

    fs::remove_file(&filler).unwrap();
    assert_eq!(put().await.status(), StatusCode::NO_CONTENT);
    assert_eq!(fs::read(&blob).unwrap(), body);

    // Staging is now exactly full with the file in it. Sending it again, as a runner does when an answer is lost, takes
    // no more room.
    fs::File::create(&filler)
        .unwrap()
        .set_len(STAGING_LIMIT - body.len() as u64)
        .unwrap();
    assert_eq!(put().await.status(), StatusCode::NO_CONTENT);
}

async fn claimed_run(store: &Store) -> (RunId, lina_core::work::Claim) {
    queued_run(store).await;
    let claimed = shared(store, async |transaction| {
        let keeper = AgentId::new("alpha");
        let name = "scripted";
        work::machine_invite(transaction, name, &keeper, name, Duration::from_secs(600)).await?;
        let machine = work::machine_join(transaction, name, "synthetic-token-scripted")
            .await?
            .unwrap();
        work::run_claim(
            transaction,
            machine,
            &["claude".to_owned()],
            &[],
            Duration::from_secs(600),
        )
        .await
    })
    .await
    .unwrap();
    (claimed.run, claimed.claim)
}

async fn run_rejected_upload_race(
    store: &Store,
    home: &Path,
    run: RunId,
    claim: lina_core::work::Claim,
    bytes: &[u8],
    commit_first: Option<&str>,
) {
    let sha = artifacts::sha256(bytes);
    let blob_path = artifacts::blob(home, run, &sha);
    let bytes_len = i64::try_from(bytes.len()).unwrap();
    let first_name = commit_first.map(str::to_owned);

    let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
    let (commit_tx, commit_rx) = tokio::sync::oneshot::channel();
    let store_tx = store.clone();
    let tx_task = tokio::spawn(async move {
        store_tx
            .shared(async move |transaction| {
                if let Some(name) = first_name {
                    let added = work::artifact_add(
                        transaction,
                        run,
                        Some(claim),
                        &name,
                        &sha,
                        bytes_len,
                        false,
                    )
                    .await?;
                    assert!(added);
                } else {
                    let renewed =
                        work::run_renew(transaction, run, claim, Duration::from_secs(600)).await?;
                    assert!(renewed);
                }
                let _ = locked_tx.send(());
                let _ = commit_rx.await;
                let ended = work::run_end(
                    transaction,
                    run,
                    claim,
                    End {
                        cause: "exit",
                        exit_code: Some(0),
                        result: Some("ok"),
                        head: None,
                    },
                )
                .await?;
                assert!(ended);
                Ok(())
            })
            .await
            .unwrap();
    });

    locked_rx.await.unwrap();

    let store_b = store.clone();
    let home_b = home.to_path_buf();
    let bytes_b = bytes.to_vec();
    let keep_b = tokio::spawn(async move {
        artifacts::keep(&store_b, &home_b, run, claim, "b.txt", bytes_b).await
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    while !blob_path.exists() {
        assert!(Instant::now() < deadline, "b.txt never staged the blob");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    commit_tx.send(()).unwrap();
    tx_task.await.unwrap();

    let kept_b = keep_b.await.unwrap().unwrap();
    assert!(!kept_b, "b.txt arrived after the run ended");
}

#[tokio::test]
async fn rejected_upload_does_not_unstage_a_committed_identical_blob() {
    let database = support::database("staging_concurrent_blob");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 4).await.unwrap();
    let (run, claim) = claimed_run(&store).await;

    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("staging-concurrent-blob-{}", Uuid::new_v4()));
    fs::create_dir_all(&home).unwrap();

    let bytes = b"identical artifact payload\n".to_vec();
    run_rejected_upload_race(&store, &home, run, claim, &bytes, Some("a.txt")).await;

    let artifact = shared(&store, async |transaction| {
        work::artifact(transaction, run, "a.txt").await
    })
    .await
    .expect("a.txt row exists");
    let read = artifacts::read(&home, None, run, "a.txt", &artifact).await;
    let _ = fs::remove_dir_all(&home);
    assert_eq!(read.unwrap(), bytes);
}

#[tokio::test]
async fn rejected_upload_unstages_an_unused_blob() {
    let database = support::database("staging_unused_blob");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 4).await.unwrap();
    let (run, claim) = claimed_run(&store).await;

    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("staging-unused-blob-{}", Uuid::new_v4()));
    fs::create_dir_all(&home).unwrap();

    let bytes = b"orphaned artifact payload\n".to_vec();
    let sha = artifacts::sha256(&bytes);
    let blob_path = artifacts::blob(&home, run, &sha);
    run_rejected_upload_race(&store, &home, run, claim, &bytes, None).await;

    assert!(
        !blob_path.exists(),
        "an unused blob staged by a rejected upload is removed"
    );
    let _ = fs::remove_dir_all(&home);
}
