//! A run starts with the files of the tasks its task comes after (lina#1759), through the real `lina-core serve` and
//! the real `lina-runner` with the stand-in tool: task 2, after task 1, finds task 1's file read-only in
//! `work/after/1/`, its brief names the file with the task it came from, and its result holds a line of it; and a run
//! whose goal is stopped while the core reads those files is not handed out.

#[expect(
    dead_code,
    reason = "this test uses the stand-in, its scratch folder and the runner only"
)]
mod lina_runner;
use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "this test starts its core with nothing set")]
mod server;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::{Duration, Instant};

use lina_core::artifacts;
use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{self, GoalId, NewRun, NewTask, RunId, StartedBy, TaskId, TaskKind};
use lina_runner::Scratch;
use magpie::Magpie;
use serde_json::{Value, json};
use server::Core;
use uuid::Uuid;

/// Task 1 researches and leaves its notes as a file of its result.
const RESEARCH: &str = "printf 'Lund has 128000 people.\\n' > lund.md
printf 'result: done\\nstands: Lund is researched.\\nnext: Write the report.\\nartifacts: lund.md\\n' > RESULT.md
";

/// Task 2 writes its report from task 1's notes, as its folder holds them.
const REPORT: &str = "{ printf 'result: done\\nstands: The report is written.\\nnext: Send it.\\n\\n'; cat after/1/lund.md; } > RESULT.md
";

async fn shared<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.shared(work).await.unwrap()
}

fn task(title: &str, brief: &str, after: Vec<i32>) -> NewTask {
    NewTask {
        title: title.to_owned(),
        purpose: title.to_owned(),
        done_when: "it is written".to_owned(),
        kind: TaskKind::Other { doer: None },
        brief: brief.to_owned(),
        skills: Vec::new(),
        tool: None,
        after,
        needs: Default::default(),
        secrets: Vec::new(),
    }
}

async fn queue(store: &Store, task: TaskId, brief: &str) -> RunId {
    shared(store, async |transaction| {
        let new = NewRun {
            brief,
            started_by: StartedBy::Plan,
            tool: None,
        };
        Ok(work::run_queue(transaction, task, new).await?.unwrap())
    })
    .await
}

async fn column(store: &Store, sql: &str, id: Uuid) -> Option<String> {
    shared(store, async |transaction| {
        Ok(transaction
            .query_opt(sql, &[&id])
            .await?
            .and_then(|row| row.get(0)))
    })
    .await
}

async fn eventually<T>(what: &str, mut probe: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = probe().await {
            return found;
        }
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// A core with a goal of two tasks, the second after the first, a machine that ran the first one to done with the real
/// runner, and that runner.
struct Researched {
    _database: support::Database,
    _magpie: Magpie,
    store: Store,
    core: Core,
    scratch: Scratch,
    runner: Option<lina_runner::Runner>,
    token: &'static str,
    goal: GoalId,
    research: TaskId,
    report: TaskId,
}

async fn researched(name: &str) -> Researched {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let magpie = Magpie::start(Vec::new());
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
    let (goal, tasks) = shared(&store, async |transaction| {
        let goal = work::goal_open(
            transaction,
            &owner,
            conversation,
            "report",
            "do it",
            None,
            None,
        )
        .await?;
        let tasks = [
            task("Research Lund", RESEARCH, Vec::new()),
            task("Write the report", REPORT, vec![1]),
        ];
        Ok((
            goal,
            work::plan_change(transaction, goal, &tasks, &[]).await?,
        ))
    })
    .await;
    let (research, report) = (tasks[0], tasks[1]);
    queue(&store, research, RESEARCH).await;
    let token = "synthetic-token-writer";
    shared(&store, async |transaction| {
        work::machine_invite(
            transaction,
            "writer",
            &owner,
            "writer",
            Duration::from_secs(600),
        )
        .await?;
        work::machine_join(transaction, "writer", token).await
    })
    .await
    .unwrap();
    let core = Core::start(&database, &magpie);
    let scratch = Scratch::new(name);
    let bin = lina_runner::stand_in(&scratch.0);
    let runner = lina_runner::Runner::start(&scratch.0.join("machine"), &core, token, 1, &bin, &[]);
    let state = "SELECT state FROM work.tasks WHERE task_id = $1";
    eventually("task 1 is not done", async || {
        (column(&store, state, research.0).await.as_deref() == Some("done")).then_some(())
    })
    .await;
    Researched {
        _database: database,
        _magpie: magpie,
        store,
        core,
        scratch,
        runner: Some(runner),
        token,
        goal,
        research,
        report,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_after_another_starts_with_its_files() {
    let researched = researched("run_after").await;
    let (store, report) = (&researched.store, researched.report);
    let run = queue(store, report, REPORT).await;

    let result = "SELECT result FROM work.runs WHERE run_id = $1 AND state = 'proven'";
    let result = eventually("task 2's run is not proven", async || {
        column(store, result, run.0).await
    })
    .await;
    assert!(result.contains("Lund has 128000 people."), "{result}");
    let task_folder = researched
        .scratch
        .0
        .join(format!("machine/tasks/{}", report.0));
    let brief = fs::read_to_string(task_folder.join("brief.md")).unwrap();
    assert!(
        brief.contains("- after/1/lund.md: from task 1, Research Lund\n"),
        "{brief}"
    );
    let mode = fs::metadata(task_folder.join("work/after/1/lund.md"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o222, 0, "{mode:o}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_whose_goal_stops_while_its_files_are_read_is_not_handed_out() {
    let mut researched = researched("run_after_stopped").await;
    researched.runner = None;
    let store = &researched.store;
    // Task 1's staged file becomes a pipe, so the core's read of it waits until the test writes the file.
    let (run, sha256): (Uuid, Vec<u8>) = shared(store, async |transaction| {
        let row = transaction
            .query_one(
                "SELECT a.run_id, a.sha256 FROM work.artifacts a JOIN work.runs r USING (run_id)
                 WHERE r.task_id = $1 AND a.name = 'lund.md'",
                &[&researched.research.0],
            )
            .await?;
        Ok((row.get(0), row.get(1)))
    })
    .await;
    let staged = artifacts::blob(&researched.core.home, RunId(run), &sha256);
    let bytes = fs::read(&staged).unwrap();
    fs::remove_file(&staged).unwrap();
    let made = Command::new("mkfifo").arg(&staged).status().unwrap();
    assert!(made.success());
    let next = queue(store, researched.report, REPORT).await;

    let url = format!(
        "{}/api/lina/runner/poll",
        lina_runner::base(&researched.core)
    );
    let token = researched.token;
    let poll = tokio::spawn(async move {
        let facts = json!({"os": "linux", "arch": "x86_64", "cpus": 4, "memory": 8000, "gpus": [], "permissions": [], "slots": 1, "gpu_slots": 1, "steady": true, "fast_link": true});
        reqwest::Client::new()
            .post(url)
            .bearer_auth(token)
            .json(&json!({"room": 1, "tools": ["claude"], "claims": [], "facts": facts}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });
    let state = "SELECT state FROM work.runs WHERE run_id = $1";
    eventually("task 2's run is not claimed", async || {
        (column(store, state, next.0).await.as_deref() == Some("running")).then_some(())
    })
    .await;
    let stopped = shared(store, async |transaction| {
        work::goal_stop(transaction, researched.goal, "the person stopped it").await
    })
    .await;
    assert!(stopped);
    // Opening the pipe waits for the core's read, which then gets the file whole.
    tokio::task::spawn_blocking(move || fs::write(&staged, bytes))
        .await
        .unwrap()
        .unwrap();

    let answer = poll.await.unwrap();
    assert!(answer["run"].is_null(), "{answer}");
    assert_eq!(
        column(store, state, next.0).await.as_deref(),
        Some("cancelled")
    );
}
