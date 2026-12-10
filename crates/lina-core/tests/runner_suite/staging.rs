//! Staging limit and rejected-upload blob race tests (lina#1592).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lina_core::artifacts::{self, STAGING_LIMIT};
use lina_core::goals::{self, End, RunId};
use lina_core::store::Store;
use reqwest::StatusCode;
use serde_json::Value;
use uuid::Uuid;

use crate::support::Database;

use super::server::Core;
use super::{ScriptedRunner, TaskOpts, env, join_machine, queue_one, shared};

#[tokio::test]
async fn a_file_that_would_take_the_staging_over_its_limit_is_refused_until_there_is_room() {
    let (database, store, magpie) = env("staging_limit").await;
    queue_one(
        &store,
        "notes",
        TaskOpts {
            title: "notes",
            purpose: "notes",
            done_when: "they are written",
            brief: "write",
            ..Default::default()
        },
    )
    .await;
    let (_, token) = join_machine(&store, "scripted").await;
    let core = Core::start(&database, &magpie);
    let m = ScriptedRunner::of(&core, &token);
    let answer = m.poll(1, &[]).await;
    let run: Uuid = answer["run"]["run"].as_str().unwrap().parse().unwrap();
    let claim = answer["run"]["claim"].as_str().unwrap().to_owned();

    let body = b"synthetic notes\n";
    let sha256 = artifacts::sha256(body);
    let hex: String = sha256.iter().map(|b| format!("{b:02x}")).collect();
    let put = async || {
        m.client
            .put(format!("{}/runs/{run}/artifacts/notes.md", m.base))
            .bearer_auth(&token)
            .header("x-lina-claim", &claim)
            .header("x-lina-sha256", &hex)
            .body(body.to_vec())
            .send()
            .await
            .unwrap()
    };
    let blob = artifacts::blob(&core.home, RunId(run), &sha256);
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

    fs::File::create(&filler)
        .unwrap()
        .set_len(STAGING_LIMIT - body.len() as u64)
        .unwrap();
    assert_eq!(put().await.status(), StatusCode::NO_CONTENT);
}

async fn claimed_run(store: &Store) -> (RunId, lina_core::goals::Claim) {
    queue_one(
        store,
        "notes",
        TaskOpts {
            title: "notes",
            purpose: "notes",
            done_when: "they are written",
            brief: "write",
            ..Default::default()
        },
    )
    .await;
    let (id, _) = join_machine(store, "scripted").await;
    let cl = shared(store, async |tx| {
        goals::run_claim(tx, id, &["claude".into()], &[], Duration::from_secs(600)).await
    })
    .await
    .unwrap();
    (cl.run, cl.claim)
}

async fn run_rejected_upload_race(
    store: &Store,
    home: &Path,
    run: RunId,
    claim: lina_core::goals::Claim,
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
            .shared(async move |tx| {
                if let Some(name) = first_name {
                    assert!(
                        goals::artifact_add(tx, run, Some(claim), &name, &sha, bytes_len, false)
                            .await?
                    );
                } else {
                    assert!(goals::run_renew(tx, run, claim, Duration::from_secs(600)).await?);
                }
                let _ = locked_tx.send(());
                let _ = commit_rx.await;
                assert!(
                    goals::run_end(
                        tx,
                        run,
                        claim,
                        End {
                            cause: "exit",
                            exit_code: Some(0),
                            result: Some("ok"),
                            head: None
                        }
                    )
                    .await?
                );
                Ok(())
            })
            .await
            .unwrap();
    });
    locked_rx.await.unwrap();
    let (store_b, home_b, bytes_b) = (store.clone(), home.to_path_buf(), bytes.to_vec());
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
    assert!(
        !keep_b.await.unwrap().unwrap(),
        "b.txt arrived after the run ended"
    );
}

async fn race_case(
    db_name: &str,
    bytes: &[u8],
    commit_first: Option<&str>,
) -> (Database, PathBuf, PathBuf, Store, RunId) {
    let (database, _, _magpie) = env(db_name).await;
    let store = Store::connect(&database.app_dsn(), 4).await.unwrap();
    let (run, claim) = claimed_run(&store).await;
    let home =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{db_name}-{}", Uuid::new_v4()));
    fs::create_dir_all(&home).unwrap();
    let blob_path = artifacts::blob(&home, run, &artifacts::sha256(bytes));
    run_rejected_upload_race(&store, &home, run, claim, bytes, commit_first).await;
    (database, home, blob_path, store, run)
}

#[tokio::test]
async fn rejected_upload_does_not_unstage_a_committed_identical_blob() {
    let bytes = b"identical artifact payload\n";
    let (_db, home, _, store, run) =
        race_case("staging_concurrent_blob", bytes, Some("a.txt")).await;
    let artifact = shared(&store, async |tx| goals::artifact(tx, run, "a.txt").await)
        .await
        .expect("a.txt row exists");
    let read = artifacts::read(&home, None, run, "a.txt", &artifact).await;
    let _ = fs::remove_dir_all(&home);
    assert_eq!(read.unwrap(), bytes);
}

#[tokio::test]
async fn rejected_upload_unstages_an_unused_blob() {
    let bytes = b"orphaned artifact payload\n";
    let (_db, home, blob_path, _, _) = race_case("staging_unused_blob", bytes, None).await;
    assert!(
        !blob_path.exists(),
        "an unused blob staged by a rejected upload is removed"
    );
    let _ = fs::remove_dir_all(&home);
}
