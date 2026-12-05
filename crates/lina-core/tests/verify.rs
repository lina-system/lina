//! The core verifies a finished run (lina#1146, check W5 of the build 5 design on lina#1099): a run that ended while the
//! core was down is verified once the core starts, however often it restarts; a proven run makes its task done and moves
//! its goal's item, and writes no message; and the files of a run go up through the runner route and back through the
//! app's.

use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "these tests start their core with variables")]
mod server;
mod support;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{
    self, Claimed, End, GoalId, MachineId, NewRun, NewTask, RunId, StartedBy, TaskId, TaskKind,
};
use magpie::{Magpie, Reply};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const RUN_RESULT: &str =
    "result: done\ntitle: Ship\nstands: It shipped.\nnext: Announce it.\n\nThe notes of the run.";

/// A core whose LINA home is a folder of this test, with the goal driver, whose pass judges the runs left checking.
fn start(database: &Database, name: &str) -> (Core, PathBuf) {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("verify-{name}"));
    fs::create_dir_all(&home).unwrap();
    let core = Core::launch(
        database,
        &Magpie::start(Vec::new()),
        &[("LINA_HOME", home.to_str().unwrap())],
        GOAL_DRIVER_ON,
    );
    (core, home)
}

async fn shared<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.shared(work).await.unwrap()
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// An open goal of alpha in a conversation of its own, with one task of another kind than code and its queued run.
async fn queued(store: &Store) -> (GoalId, TaskId, RunId) {
    queued_with(store, None).await
}

/// As [`queued`], the task and its run naming this tool.
async fn queued_with(store: &Store, tool: Option<&str>) -> (GoalId, TaskId, RunId) {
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
        let goal: GoalId = work::goal_open(
            transaction,
            &owner,
            conversation,
            "ship",
            "do it",
            None,
            None,
        )
        .await?;
        let new = NewTask {
            title: "Ship it".to_owned(),
            purpose: "Ship it".to_owned(),
            done_when: "it is shipped".to_owned(),
            kind: TaskKind::Other { doer: None },
            brief: "ship".to_owned(),
            skills: Vec::new(),
            tool: tool.map(str::to_owned),
            after: Vec::new(),
            needs: Default::default(),
            secrets: Vec::new(),
        };
        let task = work::plan_change(transaction, goal, &[new], &[]).await?[0];
        let new = NewRun {
            brief: "ship",
            started_by: StartedBy::Plan,
            tool,
        };
        let run = work::run_queue(transaction, task, new).await?.unwrap();
        Ok((goal, task, run))
    })
    .await
}

/// A joined machine and its token.
async fn machine(store: &Store) -> (MachineId, String) {
    let token = "synthetic-token-box".to_owned();
    let machine = shared(store, async |transaction| {
        let keeper = AgentId::new("alpha");
        work::machine_invite(transaction, "box", &keeper, "box", Duration::from_secs(600)).await?;
        work::machine_join(transaction, "box", &token).await
    })
    .await
    .unwrap();
    (machine, token)
}

/// The machine takes the oldest queued run.
async fn claim(store: &Store, machine: MachineId) -> Claimed {
    shared(store, async |transaction| {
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
    .unwrap()
}

/// The run ends with this run result under its claim, as the runner reports it.
async fn end(store: &Store, claimed: &Claimed, run_result: &str) {
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some(run_result),
        head: None,
    };
    let ended = shared(store, async |transaction| {
        work::run_end(transaction, claimed.run, claimed.claim, end).await
    })
    .await;
    assert!(ended);
}

/// The run's state and its task's.
async fn states(store: &Store, run: RunId) -> (String, String) {
    shared(store, async |transaction| {
        let row = transaction
            .query_one(
                "SELECT r.state, t.state FROM work.runs r JOIN work.tasks t USING (task_id) WHERE r.run_id = $1",
                &[&run.0],
            )
            .await?;
        Ok((row.get(0), row.get(1)))
    })
    .await
}

/// How many of alpha's messages, in any conversation, point at something: a card or a report.
async fn pointing(store: &Store) -> i64 {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT count(*) FROM memory.messages WHERE native ? 'ref'",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

/// The item as the app reads it.
async fn item(core: &Core, id: Uuid) -> Value {
    let base = core.agents.strip_suffix("/agents").unwrap();
    let response = reqwest::Client::new()
        .get(format!("{base}/work/items/{id}"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}

/// A goal item's tasks done, and its tasks not dropped.
async fn counts(core: &Core, goal: Uuid) -> (Option<i64>, Option<i64>) {
    let item = item(core, goal).await;
    (
        item["goal"]["tasks_verified"].as_i64(),
        item["goal"]["tasks_planned"].as_i64(),
    )
}

async fn connect(database: &Database) -> Store {
    Store::connect(&database.app_dsn(), 2).await.unwrap()
}

#[tokio::test]
async fn a_run_that_ended_while_the_core_was_down_is_verified_once_whatever_the_restarts() {
    let db = support::database("verify_w5");
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = connect(&db).await;
    let (machine, _) = machine(&store).await;
    let (goal, _, run) = queued(&store).await;
    let claimed = claim(&store, machine).await;
    end(&store, &claimed, RUN_RESULT).await;
    assert_eq!(
        states(&store, run).await,
        ("checking".to_owned(), "planned".to_owned())
    );

    // The proven run moves its goal's item, and no message is written for it.
    let (core, _) = start(&db, "w5");
    until("the run is not proven", async || {
        states(&store, run).await.0 == "proven"
    })
    .await;
    assert_eq!(
        states(&store, run).await,
        ("proven".to_owned(), "done".to_owned())
    );
    let one_of_one = (Some(1), Some(1));
    assert_eq!(counts(&core, goal.0).await, one_of_one);
    assert_eq!(pointing(&store).await, 0);

    // The core dies; another run ends while it is down. Once the second start has verified that one, each goal reads its
    // one task proven, and still no message points at anything.
    drop(core);
    let (second_goal, _, second_run) = queued(&store).await;
    let second = claim(&store, machine).await;
    end(&store, &second, RUN_RESULT).await;
    let (core, _) = start(&db, "w5");
    until("the second run is not verified", async || {
        states(&store, second_run).await.0 == "proven"
    })
    .await;
    assert_eq!(
        states(&store, run).await,
        ("proven".to_owned(), "done".to_owned())
    );
    assert_eq!(counts(&core, goal.0).await, one_of_one);
    assert_eq!(counts(&core, second_goal.0).await, one_of_one);
    assert_eq!(pointing(&store).await, 0);
}

/// The runner's route to a file of a run.
fn upload_url(core: &Core, run: RunId, name: &str) -> String {
    let base = core.agents.strip_suffix("/agents").unwrap();
    format!("{base}/runner/runs/{}/artifacts/{name}", run.0)
}

fn download_url(core: &Core, run: RunId, name: &str) -> String {
    let base = core.agents.strip_suffix("/agents").unwrap();
    format!("{base}/runs/{}/artifacts/{name}", run.0)
}

/// A hex sha256 of the bytes.
fn sha256(bytes: &[u8]) -> String {
    lina_core::artifacts::sha256(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[tokio::test]
async fn the_files_of_a_run_go_up_with_their_hash_and_the_run_result_that_names_one_not_uploaded_is_rejected()
 {
    let db = support::database("verify_artifacts");
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = connect(&db).await;
    let (machine, token) = machine(&store).await;
    let (core, home) = start(&db, "artifacts");
    let client = reqwest::Client::new();
    let put = async |run: RunId, name: &str, claim: &str, sha: &str, body: &'static [u8]| {
        client
            .put(upload_url(&core, run, name))
            .bearer_auth(&token)
            .header("x-lina-claim", claim)
            .header("x-lina-sha256", sha)
            .body(body)
            .send()
            .await
            .unwrap()
    };
    let get = async |run: RunId, name: &str| {
        client
            .get(download_url(&core, run, name))
            .header("x-hermes-session-token", TOKEN)
            .send()
            .await
            .unwrap()
    };
    let named = "result: done\nstands: It shipped.\nnext: Announce it.\nartifacts: notes.md\n\nSee the file.";

    // A run result that names a file the run never uploaded is rejected.
    let (_, task, run) = queued(&store).await;
    let claimed = claim(&store, machine).await;
    end(&store, &claimed, named).await;
    until("the run is not rejected", async || {
        states(&store, run).await.0 == "rejected"
    })
    .await;
    let cause: String = shared(&store, async |transaction| {
        Ok(transaction
            .query_one("SELECT cause FROM work.runs WHERE run_id = $1", &[&run.0])
            .await?
            .get(0))
    })
    .await;
    assert_eq!(cause, "exit: notes.md was not uploaded");

    // The core follows the rejected run up once by itself. The file of that run goes up: a wrong hash is refused and
    // stages nothing, a right one is stored, a name that leaves the folder and a claim that holds nothing are refused.
    let mut follow_up = None;
    until("the rejected run has no follow-up", async || {
        follow_up = shared(&store, async |transaction| {
            Ok(transaction
                .query_opt(
                    "SELECT run_id FROM work.runs WHERE task_id = $1 AND state = 'queued'",
                    &[&task.0],
                )
                .await?
                .map(|row| RunId(row.get(0))))
        })
        .await;
        follow_up.is_some()
    })
    .await;
    let run = follow_up.unwrap();
    let claimed = claim(&store, machine).await;
    assert_eq!(claimed.run, run);
    let claim_token = claimed.claim.0.to_string();
    let bytes: &'static [u8] = b"the notes of the run";
    let wrong = put(run, "notes.md", &claim_token, &sha256(b"other"), bytes).await;
    assert_eq!(wrong.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        wrong.json::<Value>().await.unwrap()["error"]["code"],
        "hash_mismatch"
    );
    let missing = get(run, "notes.md").await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        missing.json::<Value>().await.unwrap()["error"]["code"],
        "unknown_artifact"
    );
    let outside = put(run, "a//b", &claim_token, &sha256(bytes), bytes).await;
    assert_eq!(outside.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        outside.json::<Value>().await.unwrap()["error"]["code"],
        "invalid_name"
    );
    let stale = put(
        run,
        "notes.md",
        &Uuid::new_v4().to_string(),
        &sha256(bytes),
        bytes,
    )
    .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        stale.json::<Value>().await.unwrap()["error"]["code"],
        "stale_claim"
    );
    let right = put(run, "notes.md", &claim_token, &sha256(bytes), bytes).await;
    assert_eq!(right.status(), StatusCode::NO_CONTENT);
    let read = get(run, "notes.md").await;
    assert_eq!(read.status(), StatusCode::OK);
    assert_eq!(read.headers()["content-type"], "application/octet-stream");
    assert_eq!(read.bytes().await.unwrap(), bytes);

    // The same name again with other bytes, under the held claim, replaces the file for readers, and the first bytes stay
    // staged at their own path: a replacement never rewrites bytes a committed row pointed at.
    let other: &'static [u8] = b"other bytes";
    let replaced = put(run, "notes.md", &claim_token, &sha256(other), other).await;
    assert_eq!(replaced.status(), StatusCode::NO_CONTENT);
    assert_eq!(get(run, "notes.md").await.bytes().await.unwrap(), other);
    for kept in [bytes, other] {
        let staged = lina_core::artifacts::blob(&home, run, &lina_core::artifacts::sha256(kept));
        assert_eq!(fs::read(staged).unwrap(), kept);
    }

    // Its result names the file it uploaded, so the run is proven, and the task's item lists the file under that run.
    end(&store, &claimed, named).await;
    until("the run is not proven", async || {
        states(&store, run).await.0 == "proven"
    })
    .await;
    let runs = item(&core, task.0).await["task"]["runs"].clone();
    assert_eq!(runs[1]["state"], "proven", "{runs}");
    assert_eq!(runs[1]["artifacts"], json!(["notes.md"]), "{runs}");
}

#[tokio::test]
async fn a_plain_subagent_run_is_started_by_the_core_saves_its_file_and_is_verified() {
    let db = support::database("verify_w8");
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = connect(&db).await;
    let (machine, _) = machine(&store).await;
    let (_, _, run) = queued_with(&store, Some("subagent")).await;
    // No machine is given the run, whatever tools it lists.
    let given = shared(&store, async |transaction| {
        work::run_claim(
            transaction,
            machine,
            &["subagent".to_owned()],
            &[],
            Duration::from_secs(600),
        )
        .await
    })
    .await;
    assert!(given.is_none());

    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call-1".to_owned(),
            "artifact".to_owned(),
            json!({"name": "notes.md", "text": "the look-up"}),
        )]),
        Reply::Stream(
            vec!["result: done\nstands: Looked up.\nnext: Read the notes.\nartifacts: notes.md\n\nThe look-up is in the file.".to_owned()],
            None,
        ),
    ]);
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("verify-w8");
    fs::create_dir_all(&home).unwrap();
    let core = Core::start_with(&db, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);
    until("the run is not proven", async || {
        states(&store, run).await.0 == "proven"
    })
    .await;
    assert_eq!(
        states(&store, run).await,
        ("proven".to_owned(), "done".to_owned())
    );
    let read = reqwest::Client::new()
        .get(download_url(&core, run, "notes.md"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    assert_eq!(read.bytes().await.unwrap(), "the look-up".as_bytes());
    assert_eq!(pointing(&store).await, 0);
}

#[tokio::test]
async fn a_subagent_reply_slower_than_the_lease_keeps_its_run() {
    let db = support::database("verify_slow_reply");
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = connect(&db).await;
    let (_, task, run) = queued_with(&store, Some("subagent")).await;
    // The reply is held past one lease and the core's first lost-run check, which is one lease after it started, then
    // the next tick of 10 seconds.
    let (gate, held) = std::sync::mpsc::channel();
    let magpie = Magpie::start(vec![Reply::Gated(
        vec!["result: done\nstands: Looked up.\nnext: Read the notes.\n\nSlowly.".to_owned()],
        held,
    )]);
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("verify-slow-reply");
    fs::create_dir_all(&home).unwrap();
    let _core = Core::launch(
        &db,
        &magpie,
        &[("LINA_HOME", home.to_str().unwrap())],
        &["--lease", "3"],
    );
    until("the run is not running", async || {
        states(&store, run).await.0 == "running"
    })
    .await;
    tokio::time::sleep(Duration::from_secs(15)).await;
    gate.send(()).unwrap();
    until("the run is not proven", async || {
        states(&store, run).await.0 == "proven"
    })
    .await;
    assert_eq!(
        states(&store, run).await,
        ("proven".to_owned(), "done".to_owned())
    );
    let runs: i64 = shared(&store, async |transaction| {
        Ok(transaction
            .query_one(
                "SELECT count(*) FROM work.runs WHERE task_id = $1",
                &[&task.0],
            )
            .await?
            .get(0))
    })
    .await;
    assert_eq!(runs, 1);
}
