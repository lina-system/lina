//! The upkeep of a work machine's coding tools (lina#1150, check W12 of the build 3 design on lina#1306) through the
//! real `lina-core serve` and the real `lina-runner`: the vendor's updater changes a stand-in tool's version and its
//! proof run then fails. The machine reports the tool as failing and takes no run for it, though it still takes a run
//! for another tool. The core opens no to-do for the person: the devices read shows the tool as failing, with the kind of
//! failure and since when. Once the stand-in is repaired its next proof passes, the read shows it passing, and the
//! machine takes the run.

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
use serde_json::{Value, json};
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
            secrets: Vec::new(),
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

async fn tool_todos(store: &Store) -> i64 {
    shared(store, async |transaction| {
        let sql = "SELECT count(*) FROM work.todos WHERE starts_with(once_key, 'tool:')";
        Ok(transaction.query_one(sql, &[]).await?.get(0))
    })
    .await
}

/// The runner of this name in the devices read's one machine.
async fn runner(store: &Store, name: &str) -> Option<Value> {
    let machines = shared(store, async |transaction| work::machines(transaction).await).await;
    let runners = serde_json::to_value(&machines[0]).unwrap()["runners"].clone();
    let listed = runners.as_array().unwrap();
    listed.iter().find(|runner| runner["name"] == name).cloned()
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
async fn a_tool_that_fails_its_proof_after_an_update_takes_no_runs_and_opens_no_todo_until_it_passes()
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
    assert_eq!(tool_todos(&store).await, 0);

    // The updater moves the tool to a version that fails its proof: the read shows it failing, and no claude is among
    // the tools the machine offers.
    fs::write(bin.join("release"), "").unwrap();
    let failing = eventually(async || {
        let read = runner(&store, "claude").await?;
        let offered = tools(&store, machine).await;
        (read["state"] == "failing" && offered.get("claude").is_none()).then_some(read)
    })
    .await;
    assert_eq!(failing["failure"]["kind"], "no_token");
    assert_eq!(failing["failure"]["exitCode"], 1);
    assert_eq!(failing["failure"]["tail"], "not signed in");
    let since = failing["failure"]["since"].as_i64().unwrap();
    // An update round takes every idle tool off the list until its own check ends, so codex comes back on its own time.
    eventually(async || tools(&store, machine).await.get("codex").map(|_| ())).await;

    // A run for the failing tool stays queued, a run for the other tool is taken, and more polls keep the same since.
    let held = queued(&store, "claude").await;
    let other = queued(&store, "codex").await;
    reaches_checking(&store, other).await;
    polls(&store, machine, 2).await;
    assert_eq!(state(&store, held).await, "queued");
    let still = runner(&store, "claude").await.unwrap();
    assert_eq!(still["failure"]["since"], since);
    assert_eq!(tool_todos(&store).await, 0);

    // The tool is repaired: its next proof passes, the read shows it passing, and the run is taken.
    fs::remove_file(bin.join("broken")).unwrap();
    reaches_checking(&store, held).await;
    let passing = eventually(async || {
        let read = runner(&store, "claude").await?;
        (read["state"] == "passing").then_some(read)
    })
    .await;
    assert_eq!(passing["failure"], Value::Null);
    assert_eq!(tool_todos(&store).await, 0);
}

/// A shim LINA left on the PATH after the tool it starts was removed: the shell cannot find the command and ends with
/// 127.
const SHIM_OF_A_GONE_TOOL: &str = "#!/bin/sh\nexec \"$(dirname \"$0\")/gone/claude\" \"$@\"\n";

/// The same shim as the bash of macOS runs it: its `exec` of the missing file ends with 126.
const MACOS_SHIM_OF_A_GONE_TOOL: &str = "#!/bin/sh\necho \"$0: line 2: exec: $(dirname \"$0\")/gone/cursor-agent: cannot execute: No such file or directory\" >&2\nexit 126\n";

#[tokio::test]
async fn on_a_fresh_store_a_tool_that_is_not_on_the_machine_is_in_neither_list_and_opens_nothing() {
    let database = support::database("tool_upkeep_gone");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let token = "synthetic-token-gone";
    let machine = shared(&store, async |transaction| {
        let keeper = AgentId::new("alpha");
        let valid = Duration::from_secs(600);
        work::machine_invite(transaction, "gone", &keeper, "gone", valid).await?;
        work::machine_join(transaction, "gone", token).await
    })
    .await
    .unwrap();

    let scratch = Scratch::new("gone");
    let bin = scratch.0.join("bin");
    fs::create_dir_all(&bin).unwrap();
    lina_runner::install(&bin, "claude", SHIM_OF_A_GONE_TOOL);
    lina_runner::install(&bin, "cursor-agent", MACOS_SHIM_OF_A_GONE_TOOL);
    lina_runner::install(&bin, "codex", lina_runner::STAND_IN);

    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &[]);
    let _runner =
        lina_runner::Runner::start(&scratch.0.join("machine"), &core, token, 1, &bin, &[]);

    eventually(async || tools(&store, machine).await.get("codex").map(|_| ())).await;
    polls(&store, machine, 2).await;
    let offered = tools(&store, machine).await;
    assert!(offered.get("claude").is_none() && offered.get("cursor").is_none());
    let (failing, raised) = shared(&store, async |transaction| {
        let failing: String = transaction
            .query_one(
                "SELECT failing::text FROM work.machines WHERE machine_id = $1",
                &[&machine.0],
            )
            .await?
            .get(0);
        let raised: i64 = transaction
            .query_one("SELECT count(*) FROM work.todos", &[])
            .await?
            .get(0);
        Ok((failing, raised))
    })
    .await;
    assert_eq!(serde_json::from_str::<Value>(&failing).unwrap(), json!({}));
    assert_eq!(raised, 0);
    let runners = shared(&store, async |transaction| {
        let machines = work::machines(transaction).await?;
        Ok(serde_json::to_value(&machines[0]).unwrap()["runners"].clone())
    })
    .await;
    assert!(
        runners
            .as_array()
            .unwrap()
            .iter()
            .all(|runner| runner["name"] != "claude" && runner["name"] != "cursor"),
        "{runners}"
    );
}
