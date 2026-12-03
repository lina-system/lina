//! The upkeep of a work machine's coding tools (lina#1150, check W12 of the build 3 design on lina#1306) through the
//! real `lina-core serve` and the real `lina-runner`: the vendor's updater changes a stand-in tool's version and its
//! proof run then fails. The machine reports the tool as failing and takes no run for it, though it still takes a run
//! for another tool. The core holds exactly one to-do on the person, however many polls report the failure. Once the
//! stand-in is repaired its next proof passes, the core ends the to-do itself, and the machine takes the run.

#[expect(
    dead_code,
    reason = "this test uses the stand-ins, its scratch folder and the runner only"
)]
mod lina_runner;
use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "this test starts its core with arguments only")]
mod server;
mod support;

use std::fs;
use std::time::{Duration, Instant, SystemTime};

use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{self, MachineId, NewRun, NewTask, RunId, StartedBy, TaskKind};
use lina_runner::Scratch;
use magpie::Magpie;
use serde_json::Value;
use server::Core;
use uuid::Uuid;

/// A tool with an updater and a sign-in. The version is read from a file. `update` moves to version 2 and breaks the
/// tool, once, when the test has released it; a broken tool refuses to run, as a tool that is no longer signed in does.
const UPKEEP: &str = "#!/bin/sh
here=$(dirname \"$0\")
case \"$1\" in
--version) cat \"$here/version\"; exit 0;;
update) if [ -e \"$here/release\" ] && [ ! -e \"$here/updated\" ]; then echo 2 > \"$here/version\"; touch \"$here/broken\" \"$here/updated\"; fi; exit 0;;
esac
if [ -e \"$here/broken\" ]; then echo 'not signed in' >&2; exit 1; fi
echo \"args: $*\"
exec /bin/sh -e
";

/// What `probe` finds, once it finds something.
async fn eventually<T>(mut probe: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = probe().await {
            return found;
        }
        assert!(Instant::now() < deadline, "not found in time");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn shared<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.shared(work).await.unwrap()
}

/// A queued run, with the brief `true`, of a new task of a new goal of alpha, for this tool.
async fn queued(store: &Store, tool: &str) -> RunId {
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
        let goal = work::goal_open(transaction, &owner, conversation, tool, "do it", None).await?;
        let task = NewTask {
            title: tool.to_owned(),
            done_when: "it is done".to_owned(),
            kind: TaskKind::Other { doer: None },
            brief: "true".to_owned(),
            skills: Vec::new(),
            tool: Some(tool.to_owned()),
            after: Vec::new(),
        };
        let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
        let new = NewRun {
            brief: "true",
            started_by: StartedBy::Plan,
            tool: Some(tool),
        };
        Ok(work::run_queue(transaction, task, new).await?.unwrap())
    })
    .await
}

async fn state(store: &Store, run: RunId) -> String {
    shared(store, async |transaction| {
        let sql = "SELECT state FROM work.runs WHERE run_id = $1";
        Ok(transaction.query_one(sql, &[&run.0]).await?.get(0))
    })
    .await
}

/// Returns once the run ended, its tool having exited: checking, or unverified once the core verified it with no RESULT.md.
async fn reaches_checking(store: &Store, run: RunId) {
    eventually(async || {
        matches!(state(store, run).await.as_str(), "checking" | "unverified").then_some(())
    })
    .await;
}

/// The tools the machine last reported as taking runs.
async fn tools(store: &Store, machine: MachineId) -> Value {
    shared(store, async |transaction| {
        let sql = "SELECT tools::text FROM work.machines WHERE machine_id = $1";
        let text: String = transaction.query_one(sql, &[&machine.0]).await?.get(0);
        Ok(serde_json::from_str(&text).unwrap())
    })
    .await
}

/// The to-dos that carry the key, as (state, ended_by, keeper), oldest first.
async fn todos(store: &Store, key: &str) -> Vec<(String, Option<String>, String)> {
    shared(store, async |transaction| {
        let sql = "SELECT state, ended_by, keeper FROM work.todos WHERE once_key = $1 ORDER BY created_at";
        let rows = transaction.query(sql, &[&key]).await?;
        Ok(rows
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .collect())
    })
    .await
}

/// Returns once the machine has polled `n` more times.
async fn polls(store: &Store, machine: MachineId, n: usize) {
    let seen = async || -> Option<SystemTime> {
        shared(store, async |transaction| {
            let sql = "SELECT seen_at FROM work.machines WHERE machine_id = $1";
            Ok(transaction.query_one(sql, &[&machine.0]).await?.get(0))
        })
        .await
    };
    let mut last = seen().await;
    let mut more = 0;
    eventually(async || {
        let now = seen().await;
        if now != last {
            last = now;
            more += 1;
        }
        (more >= n).then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_tool_that_fails_its_proof_after_an_update_takes_no_runs_and_raises_one_wait_until_it_passes()
 {
    let database = support::database("tool_upkeep");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let token = "synthetic-token-upkeep";
    let machine = shared(&store, async |transaction| {
        let keeper = AgentId::new("alpha");
        let hour = Duration::from_secs(600);
        work::machine_invite(transaction, "upkeep", &keeper, "upkeep", hour).await?;
        work::machine_join(transaction, "upkeep", token).await
    })
    .await
    .unwrap();
    let key = format!("tool:{}:claude", machine.0);

    let scratch = Scratch::new("upkeep");
    let bin = scratch.0.join("bin");
    fs::create_dir_all(&bin).unwrap();
    lina_runner::install(&bin, "claude", UPKEEP);
    lina_runner::install(&bin, "codex", lina_runner::STAND_IN);
    fs::write(bin.join("version"), "1\n").unwrap();

    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &["--lease", "2"]);
    let flags = ["--update-every", "2", "--retry-every", "1"];
    let _runner =
        lina_runner::Runner::start(&scratch.0.join("machine"), &core, token, 2, &bin, &flags);

    // A tool that passed its proof takes runs as before.
    let first = queued(&store, "claude").await;
    reaches_checking(&store, first).await;
    assert!(todos(&store, &key).await.is_empty());

    // The updater moves the tool to a version that fails its proof: one to-do on the keeper, and no claude among the
    // tools the machine offers.
    fs::write(bin.join("release"), "").unwrap();
    let raised = eventually(async || {
        let kept = todos(&store, &key).await;
        let offered = tools(&store, machine).await;
        (kept.len() == 1 && offered.get("claude").is_none()).then_some(kept)
    })
    .await;
    assert_eq!(raised, [("open".to_owned(), None, "alpha".to_owned())]);
    // An update round takes every idle tool off the list until its own check ends, so codex comes back on its own time.
    eventually(async || tools(&store, machine).await.get("codex").map(|_| ())).await;

    // A run for the failing tool stays queued, a run for the other tool is taken, and more polls open no second to-do.
    let held = queued(&store, "claude").await;
    let other = queued(&store, "codex").await;
    reaches_checking(&store, other).await;
    polls(&store, machine, 2).await;
    assert_eq!(state(&store, held).await, "queued");
    assert_eq!(todos(&store, &key).await, raised);

    // The tool is repaired: its next proof passes, the core ends the to-do itself, and the run is taken.
    fs::remove_file(bin.join("broken")).unwrap();
    reaches_checking(&store, held).await;
    let ended = eventually(async || {
        let kept = todos(&store, &key).await;
        let offered = tools(&store, machine).await;
        (kept.iter().all(|todo| todo.0 != "open") && offered.get("claude").is_some())
            .then_some(kept)
    })
    .await;
    assert_eq!(
        ended,
        [(
            "done".to_owned(),
            Some("core".to_owned()),
            "alpha".to_owned()
        )]
    );
}

/// A tool with a sandbox, installed as `cursor-agent`. With its sandbox on it says what cursor-agent says on a machine
/// that cannot start the sandbox; with it off it runs its brief, the argument after `-p`, as a shell script.
const NO_SANDBOX: &str = "#!/bin/sh
[ \"$1\" = --version ] && { echo 1; exit 0; }
echo \"args: $*\"
case \" $* \" in *' --sandbox enabled '*) echo 'Error: Sandbox mode is enabled but not available on this system.' >&2; exit 1;; esac
brief=$2
exec /bin/sh -ec \"${brief%%Rules of this run:*}\"
";

/// A joined machine of alpha's with this token.
async fn joined(store: &Store, name: &str, token: &str) -> MachineId {
    shared(store, async |transaction| {
        let keeper = AgentId::new("alpha");
        let hour = Duration::from_secs(600);
        work::machine_invite(transaction, name, &keeper, name, hour).await?;
        work::machine_join(transaction, name, token).await
    })
    .await
    .unwrap()
}

/// The facts of the machine's last poll, once it polled.
async fn facts(store: &Store, machine: MachineId) -> Value {
    eventually(async || {
        let facts: Value = shared(store, async |transaction| {
            let sql = "SELECT facts FROM work.machines WHERE machine_id = $1";
            Ok(transaction.query_one(sql, &[&machine.0]).await?.get(0))
        })
        .await;
        (facts != serde_json::json!({})).then_some(facts)
    })
    .await
}

/// The machine's `unconfined` in the devices read.
async fn shown_unconfined(store: &Store, name: &str) -> Vec<String> {
    shared(store, async |transaction| {
        let machines = work::machines(transaction).await?;
        Ok(machines
            .into_iter()
            .find(|machine| machine.name == name)
            .unwrap()
            .unconfined)
    })
    .await
}

#[tokio::test]
async fn a_tool_whose_sandbox_cannot_start_fails_its_proof_for_that_reason_and_takes_no_run() {
    let database = support::database("tool_confined");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let token = "synthetic-token-confined";
    let machine = joined(&store, "confined", token).await;
    let key = format!("tool:{}:cursor", machine.0);

    let scratch = Scratch::new("confined");
    let bin = scratch.0.join("bin");
    fs::create_dir_all(&bin).unwrap();
    lina_runner::install(&bin, "cursor-agent", NO_SANDBOX);
    lina_runner::install(&bin, "claude", lina_runner::STAND_IN);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &["--lease", "2"]);
    let _runner =
        lina_runner::Runner::start(&scratch.0.join("machine"), &core, token, 2, &bin, &[]);

    // The tool that proves takes runs; the one whose sandbox cannot start is not offered and holds one to-do that says
    // why.
    eventually(async || {
        let offered = tools(&store, machine).await;
        (offered.get("claude").is_some() && todos(&store, &key).await.len() == 1).then_some(())
    })
    .await;
    assert!(tools(&store, machine).await.get("cursor").is_none());
    let why: String = shared(&store, async |transaction| {
        let sql = "SELECT why FROM work.todos WHERE once_key = $1";
        Ok(transaction.query_one(sql, &[&key]).await?.get(0))
    })
    .await;
    assert_eq!(
        why,
        "this machine cannot start the sandbox of cursor: Error: Sandbox mode is enabled but not available on this system."
    );

    // Its run stays queued, and nothing says a tool runs unconfined.
    let held = queued(&store, "cursor").await;
    polls(&store, machine, 2).await;
    assert_eq!(state(&store, held).await, "queued");
    assert!(facts(&store, machine).await.get("unconfined").is_none());
    assert!(shown_unconfined(&store, "confined").await.is_empty());
}

#[tokio::test]
async fn a_machine_joined_unconfined_runs_such_a_tool_without_its_sandbox_and_says_so() {
    let database = support::database("tool_unconfined");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let token = "synthetic-token-unconfined";
    let machine = joined(&store, "unconfined", token).await;

    let scratch = Scratch::new("unconfined");
    let bin = scratch.0.join("bin");
    fs::create_dir_all(&bin).unwrap();
    lina_runner::install(&bin, "cursor-agent", NO_SANDBOX);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &["--lease", "2"]);
    let folder = scratch.0.join("machine");
    let _runner = lina_runner::Runner::start_unconfined(&folder, &core, token, &bin);

    // The tool proves without its sandbox, takes its run with the arguments of that case, and the facts and the
    // devices read name it.
    let run = queued(&store, "cursor").await;
    reaches_checking(&store, run).await;
    let logs: String = fs::read_dir(folder.join("tasks"))
        .unwrap()
        .map(|task| fs::read_to_string(task.unwrap().path().join("log.txt")).unwrap_or_default())
        .collect();
    assert!(logs.contains("--force --sandbox disabled"), "{logs}");
    assert!(!logs.contains("--sandbox enabled"), "{logs}");
    let unconfined = eventually(async || {
        let facts = facts(&store, machine).await;
        facts.get("unconfined").cloned()
    })
    .await;
    assert_eq!(unconfined, serde_json::json!(["cursor"]));
    assert_eq!(shown_unconfined(&store, "unconfined").await, ["cursor"]);
    assert!(
        todos(&store, &format!("tool:{}:cursor", machine.0))
            .await
            .is_empty()
    );
}
