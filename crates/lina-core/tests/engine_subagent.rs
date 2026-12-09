//! A run of the plain subagent on the engine (lina#106): `lina-core serve --engine` against a test store, with the
//! stand-in engine in place of the real one. The run's brief is what the stand-in hears, so each test names there the
//! frames it writes (tests/fixtures/engine_stand_in.rs), and reads the run's rows and the frames the core sent.

use lina_mock_magpie as magpie;
#[expect(
    dead_code,
    reason = "these tests start their core with a variable and arguments"
)]
mod server;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewRun, NewTask, RunId, StartedBy, TaskKind};
use magpie::Magpie;
use serde_json::{Value, json};
use server::Core;
use support::Database;
use tokio_postgres::NoTls;
use uuid::Uuid;

const RESULT: &str = "result: done\nstands: Looked up.\nnext: Read the notes.\nartifacts: notes.md\n\nThe look-up is in the file.";

/// A core that runs on the stand-in, and the file that gets every frame the core sends it.
struct Run {
    database: Database,
    run: RunId,
    sent: PathBuf,
    _core: Core,
}

/// Queues a run of the plain subagent with this brief, then starts the core on the stand-in.
async fn started(name: &str, brief: &str) -> Run {
    let database = support::database(&format!("engine_subagent_{name}"));
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let run = queued(&database, brief).await;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("engine-subagent-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("engine");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nexec '{}' '{}' '{}' hello '{}'\n",
            env!("CARGO_BIN_EXE_engine-stand-in"),
            dir.join("env").display(),
            dir.join("pids").display(),
            dir.join("record").display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let core = Core::launch(
        &database,
        &Magpie::start(Vec::new()),
        &[("LINA_HOME", dir.join("home").to_str().unwrap())],
        &["--engine", script.to_str().unwrap()],
    );
    Run {
        database,
        run,
        sent: dir.join("record.sent"),
        _core: core,
    }
}

/// An open goal of alpha with one task whose queued run is the plain subagent's.
async fn queued(database: &Database, brief: &str) -> RunId {
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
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
    store
        .shared(async |transaction| {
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
            let task = NewTask {
                title: "Look it up".to_owned(),
                purpose: "Look it up".to_owned(),
                done_when: "it is looked up".to_owned(),
                kind: TaskKind::Other { doer: None },
                brief: brief.to_owned(),
                skills: Vec::new(),
                tool: Some("subagent".to_owned()),
                after: Vec::new(),
                needs: Default::default(),
                secrets: Vec::new(),
            };
            let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
            let run = NewRun {
                brief,
                started_by: StartedBy::Plan,
                tool: Some("subagent"),
            };
            Ok(work::run_queue(transaction, task, run).await?.unwrap())
        })
        .await
        .unwrap()
}

impl Run {
    /// Waits until the run is judged: its state, the exit code of its end and its result.
    async fn judged(&self) -> (String, Option<i32>, Option<String>) {
        let (owner, connection) = tokio_postgres::connect(&self.database.owner_dsn(), NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let row = owner
                .query_one(
                    "SELECT state, exit_code, result FROM work.runs WHERE run_id = $1",
                    &[&self.run.0],
                )
                .await
                .unwrap();
            let state: String = row.get(0);
            if !["queued", "running", "checking"].contains(&state.as_str()) {
                return (state, row.get(1), row.get(2));
            }
            assert!(Instant::now() < deadline, "the run stayed {state}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Every frame the core sent the stand-in from `open` on.
    fn sent(&self) -> Vec<Value> {
        fs::read_to_string(&self.sent)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The (purpose, run) of each model call row, and how many message rows and session lines the store has.
    async fn rows(&self) -> (Vec<(String, Option<Uuid>)>, i64) {
        let (owner, connection) = tokio_postgres::connect(&self.database.owner_dsn(), NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        let calls = owner
            .query("SELECT purpose, run_id FROM memory.model_calls", &[])
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        let kept = owner
            .query_one(
                "SELECT (SELECT count(*) FROM memory.messages) + (SELECT count(*) FROM memory.session_lines)",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        (calls, kept)
    }
}

fn answer(text: &str) -> Value {
    let line = json!({
        "type": "message",
        "id": "e1",
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
    });
    json!({"type": "line", "line": line.to_string()})
}

fn usage() -> Value {
    json!({"type": "usage", "model": "test-model", "input": 12, "output": 3, "cache_read": 0, "cache_write": 0,
        "started_at": 1, "duration_ms": 2, "failed": false})
}

#[tokio::test]
async fn a_run_on_the_engine_keeps_its_artifact_and_ends_with_the_reply() {
    let frames = json!([
        {"type": "tool_call", "id": "c1", "call": "c1", "tool": "artifact",
            "arguments": {"name": "notes.md", "text": "the look-up"}},
        {"type": "ask", "id": "a1", "call": "a1", "tool": "bash", "arguments": {"command": "ls"}, "tier": "exec"},
        answer(RESULT),
        usage(),
    ]);
    let brief = format!("await:{frames}");
    let run = started("done", &brief).await;
    // Proven: the result names notes.md, so the run kept that file.
    assert_eq!(
        run.judged().await,
        ("proven".to_owned(), Some(0), Some(RESULT.to_owned()))
    );
    let sent = run.sent();
    let of =
        |kind: &str| -> Vec<&Value> { sent.iter().filter(|frame| frame["type"] == kind).collect() };
    let tools: Vec<&Value> = of("open")[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| &tool["name"])
        .collect();
    assert_eq!(tools, ["artifact"]);
    assert_eq!(of("say")[0]["text"], brief);
    assert_eq!(of("tool_result")[0]["text"], "saved notes.md");
    assert_eq!(of("verdict")[0]["verdict"], "block");
    assert_eq!(
        run.rows().await,
        (vec![("subagent".to_owned(), Some(run.run.0))], 0)
    );
}

#[tokio::test]
async fn a_failed_session_ends_the_run_without_a_result() {
    let frames = json!([
        answer(RESULT),
        {"type": "settled", "says": 1, "outcome": "failed", "error": {"message": "the model is gone", "status": 400}},
    ]);
    let run = started("failed", &format!("send:{frames}")).await;
    assert_eq!(run.judged().await, ("unverified".to_owned(), Some(1), None));
    assert!(run.sent().iter().any(|frame| frame["type"] == "say"));
}

fn artifact(id: &str) -> Value {
    json!({"type": "tool_call", "id": id, "call": id, "tool": "artifact",
        "arguments": {"name": "notes.md", "text": "the look-up"}})
}

#[tokio::test]
async fn a_tool_call_of_the_last_reply_runs_and_the_run_stops_with_no_result() {
    let mut frames = vec![answer(RESULT)];
    frames.extend(std::iter::repeat_n(usage(), 7));
    frames.push(artifact("c7"));
    // The eighth reply is the last: its call runs, as on the core's own loop, and gets no result, which would only
    // ask the model a ninth time. The stand-in, which gets none, never settles.
    let last = json!({"type": "tool_call", "id": "c8", "call": "c8", "tool": "artifact",
        "arguments": {"name": "last.md", "text": "kept"}});
    frames.extend([usage(), last]);
    let run = started("capped", &format!("await:{}", Value::from(frames))).await;
    assert_eq!(run.judged().await, ("unverified".to_owned(), Some(1), None));
    let sent = run.sent();
    assert!(sent.iter().any(|frame| frame["type"] == "stop"), "{sent:?}");
    let answered: Vec<&Value> = sent
        .iter()
        .filter(|frame| frame["type"] == "tool_result")
        .map(|frame| &frame["id"])
        .collect();
    assert_eq!(answered, ["c7"]);
    let (owner, connection) = tokio_postgres::connect(&run.database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let kept: i64 = owner
        .query_one(
            "SELECT count(*) FROM work.artifacts WHERE run_id = $1 AND name = 'last.md'",
            &[&run.run.0],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(kept, 1, "the last reply's artifact is kept");
}

#[tokio::test]
async fn an_empty_final_reply_is_the_result_and_not_the_text_of_an_earlier_reply() {
    let empty = json!({
        "type": "message",
        "id": "e2",
        "message": {"role": "assistant", "content": []},
    });
    // The first reply says a whole result beside its call; the final reply says nothing.
    let frames = json!([
        answer(RESULT),
        artifact("c1"),
        usage(),
        {"type": "line", "line": empty.to_string()},
        usage(),
    ]);
    let run = started("empty", &format!("await:{frames}")).await;
    let (state, _, result) = run.judged().await;
    assert_eq!(result.as_deref(), Some(""));
    assert_ne!(state, "proven");
}

#[tokio::test]
async fn an_answer_of_the_last_reply_is_the_runs_result() {
    let mut frames = vec![artifact("c1")];
    frames.extend(std::iter::repeat_n(usage(), 8));
    frames.push(answer(RESULT));
    let run = started("last", &format!("await:{}", Value::from(frames))).await;
    assert_eq!(
        run.judged().await,
        ("proven".to_owned(), Some(0), Some(RESULT.to_owned()))
    );
}

/// A `settled` of a model call that failed with a 503 and names a wait of 10 ms.
fn busy() -> Value {
    json!({"type": "settled", "says": 1, "outcome": "failed",
        "error": {"message": "busy", "status": 503, "retry_after_ms": 10}})
}

fn retries(run: &Run) -> usize {
    run.sent()
        .iter()
        .filter(|frame| frame["type"] == "retry")
        .count()
}

#[tokio::test]
async fn a_busy_call_of_a_run_is_asked_again_and_the_run_completes() {
    let completed = json!({"type": "settled", "says": 1, "outcome": "completed"});
    let again = json!([artifact("c1"), answer(RESULT), usage(), completed]);
    let run = started("retried", &format!("script:{}", json!([[busy()], again]))).await;
    assert_eq!(
        run.judged().await,
        ("proven".to_owned(), Some(0), Some(RESULT.to_owned()))
    );
    assert_eq!(retries(&run), 1);
}

#[tokio::test]
async fn a_run_whose_attempts_run_out_ends_without_a_result() {
    let turns = json!([[answer(RESULT), busy()], [busy()], [busy()]]);
    let run = started("spent", &format!("script:{turns}")).await;
    assert_eq!(run.judged().await, ("unverified".to_owned(), Some(1), None));
    assert_eq!(retries(&run), 2);
}
