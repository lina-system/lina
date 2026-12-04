//! A run starts with the files of the tasks its task comes after (lina#1759), through the real `lina-core serve` and
//! the real `lina-runner` with the stand-in tool: task 2, after task 1, finds task 1's file read-only in
//! `work/after/1/`, its brief names the file with the task it came from, and its result holds a line of it.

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
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{self, NewRun, NewTask, RunId, StartedBy, TaskId, TaskKind};
use lina_runner::Scratch;
use magpie::Magpie;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_after_another_starts_with_its_files() {
    let database = support::database("run_after");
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
    let tasks = shared(&store, async |transaction| {
        let goal =
            work::goal_open(transaction, &owner, conversation, "report", "do it", None).await?;
        let tasks = [
            task("Research Lund", RESEARCH, Vec::new()),
            task("Write the report", REPORT, vec![1]),
        ];
        work::plan_change(transaction, goal, &tasks, &[]).await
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
    let scratch = Scratch::new("run-after");
    let bin = lina_runner::stand_in(&scratch.0);
    let folder = scratch.0.join("machine");
    let _runner = lina_runner::Runner::start(&folder, &core, token, 1, &bin, &[]);

    let state = "SELECT state FROM work.tasks WHERE task_id = $1";
    eventually("task 1 is not done", async || {
        (column(&store, state, research.0).await.as_deref() == Some("done")).then_some(())
    })
    .await;
    let run = queue(&store, report, REPORT).await;

    let result = "SELECT result FROM work.runs WHERE run_id = $1 AND state = 'proven'";
    let result = eventually("task 2's run is not proven", async || {
        column(&store, result, run.0).await
    })
    .await;
    assert!(result.contains("Lund has 128000 people."), "{result}");
    let task_folder = folder.join(format!("tasks/{}", report.0));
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
