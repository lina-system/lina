//! Coding-tool upkeep, sandbox failure, unconfined mode, and web-search gating tests (lina#1150).

use std::fs;
use std::path::PathBuf;

use lina_core::goals::{self, MachineId, RunId};
use lina_core::store::Store;
use serde_json::{Value, json};

use super::lina_runner::{self, Runner};
use super::{Harness, LEASE, TaskOpts, eventually, queue_one, run_state, shared};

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

const SHIM_OF_A_GONE_TOOL: &str = "#!/bin/sh\nexec \"$(dirname \"$0\")/gone/claude\" \"$@\"\n";
const MACOS_SHIM_OF_A_GONE_TOOL: &str = "#!/bin/sh\necho \"$0: line 2: exec: $(dirname \"$0\")/gone/cursor-agent: cannot execute: No such file or directory\" >&2\nexit 126\n";
const NO_SANDBOX: &str = "#!/bin/sh
[ \"$1\" = --version ] && { echo 1; exit 0; }
echo \"args: $*\"
case \" $* \" in *' --sandbox enabled '*) echo 'Error: Sandbox mode is enabled but not available on this system.' >&2; exit 1;; esac
brief=$2
exec /bin/sh -ec \"${brief%%Rules of this run:*}\"
";
const WEB_GATED: &str = "#!/bin/sh
[ \"$1\" = --version ] && { echo 1; exit 0; }
case \" $* \" in
  *' --allowedTools WebSearch,WebFetch '*|*' web_search=\"live\" '*) echo 'web: allowed';;
  *) echo 'web: refused';;
esac
exec \"$(dirname \"$0\")/stand-in\" \"$@\"
";

async fn queued_with(store: &Store, tool: &str, brief: &str) -> RunId {
    let opts = TaskOpts {
        title: tool,
        purpose: tool,
        done_when: "it is done",
        brief,
        tool: Some(tool),
        ..Default::default()
    };
    queue_one(store, tool, opts).await.2
}

async fn reaches_checking(store: &Store, run: RunId) {
    eventually("run never ended", async || {
        matches!(
            run_state(store, run).await.as_str(),
            "checking" | "unverified"
        )
        .then_some(())
    })
    .await;
}

async fn tools_map(store: &Store, machine: MachineId) -> Value {
    shared(store, async |tx| {
        let t: String = tx
            .query_one(
                "SELECT tools::text FROM goals.machines WHERE machine_id = $1",
                &[&machine.0],
            )
            .await?
            .get(0);
        Ok(serde_json::from_str(&t).unwrap())
    })
    .await
}

async fn tool_todos(store: &Store) -> i64 {
    shared(store, async |tx| {
        Ok(tx
            .query_one(
                "SELECT count(*) FROM goals.todos WHERE starts_with(once_key, 'tool:')",
                &[],
            )
            .await?
            .get(0))
    })
    .await
}

async fn runner_entry(store: &Store, name: &str) -> Option<Value> {
    let machines = shared(store, async |tx| goals::machines(tx).await).await;
    let runners = serde_json::to_value(&machines[0]).unwrap()["runners"].clone();
    runners
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name)
        .cloned()
}

async fn facts_of(store: &Store, machine: MachineId) -> Value {
    eventually("no facts reported", async || {
        let f: Value = shared(store, async |tx| {
            Ok(tx
                .query_one(
                    "SELECT facts FROM goals.machines WHERE machine_id = $1",
                    &[&machine.0],
                )
                .await?
                .get(0))
        })
        .await;
        (f != json!({})).then_some(f)
    })
    .await
}

async fn shown_unconfined(store: &Store, name: &str) -> Vec<String> {
    shared(store, async |tx| {
        Ok(goals::machines(tx)
            .await?
            .into_iter()
            .find(|m| m.name == name)
            .unwrap()
            .unconfined)
    })
    .await
}

async fn setup_upkeep(
    db_name: &str,
    machine: &str,
    tools: &[(&str, &str)],
    flags: &[&str],
    unconfined: bool,
) -> (Harness, MachineId, PathBuf, Runner) {
    let h = Harness::with_args(db_name, &["--lease", LEASE]).await;
    let (id, token) = h.join(machine).await;
    let bin = h.dir("bin");
    fs::create_dir_all(&bin).unwrap();
    for (name, script) in tools {
        lina_runner::install(&bin, name, script);
    }
    let folder = h.dir("machine");
    let runner = if unconfined {
        Runner::start_unconfined(&folder, &h.core, &token, &bin)
    } else {
        Runner::start(&folder, &h.core, &token, 2, &bin, flags)
    };
    (h, id, bin, runner)
}

#[tokio::test]
async fn a_tool_that_fails_its_proof_after_an_update_takes_no_runs_and_opens_no_todo_until_it_passes()
 {
    let (h, machine, bin, _runner) = setup_upkeep(
        "tool_upkeep",
        "upkeep",
        &[("claude", UPKEEP), ("codex", lina_runner::STAND_IN)],
        &["--update-every", "2", "--retry-every", "1"],
        false,
    )
    .await;
    fs::write(bin.join("version"), "1\n").unwrap();

    let first = queued_with(&h.store, "claude", "true").await;
    reaches_checking(&h.store, first).await;
    assert_eq!(tool_todos(&h.store).await, 0);

    fs::write(bin.join("release"), "").unwrap();
    let failing = eventually("claude did not fail", async || {
        let r = runner_entry(&h.store, "claude").await?;
        let o = tools_map(&h.store, machine).await;
        (r["state"] == "failing" && o.get("claude").is_none()).then_some(r)
    })
    .await;
    assert_eq!(
        (
            &failing["failure"]["kind"],
            &failing["failure"]["exitCode"],
            &failing["failure"]["tail"]
        ),
        (&json!("no_token"), &json!(1), &json!("not signed in"))
    );
    let since = failing["failure"]["since"].as_i64().unwrap();
    eventually("codex did not return", async || {
        tools_map(&h.store, machine).await.get("codex").map(|_| ())
    })
    .await;

    let held = queued_with(&h.store, "claude", "true").await;
    let other = queued_with(&h.store, "codex", "true").await;
    reaches_checking(&h.store, other).await;
    h.polls(machine, 2).await;
    assert_eq!(h.run_state(held).await, "queued");
    assert_eq!(
        runner_entry(&h.store, "claude").await.unwrap()["failure"]["since"],
        since
    );
    assert_eq!(tool_todos(&h.store).await, 0);

    fs::remove_file(bin.join("broken")).unwrap();
    reaches_checking(&h.store, held).await;
    let passing = eventually("claude did not pass", async || {
        let r = runner_entry(&h.store, "claude").await?;
        (r["state"] == "passing").then_some(r)
    })
    .await;
    assert_eq!(passing["failure"], Value::Null);
    assert_eq!(tool_todos(&h.store).await, 0);
}

#[tokio::test]
async fn on_a_fresh_store_a_tool_that_is_not_on_the_machine_is_in_neither_list_and_opens_nothing() {
    let (h, machine, _, _runner) = setup_upkeep(
        "tool_upkeep_gone",
        "gone",
        &[
            ("claude", SHIM_OF_A_GONE_TOOL),
            ("cursor-agent", MACOS_SHIM_OF_A_GONE_TOOL),
            ("codex", lina_runner::STAND_IN),
        ],
        &[],
        false,
    )
    .await;

    eventually("codex missing", async || {
        tools_map(&h.store, machine).await.get("codex").map(|_| ())
    })
    .await;
    h.polls(machine, 2).await;
    let offered = tools_map(&h.store, machine).await;
    assert!(offered.get("claude").is_none() && offered.get("cursor").is_none());
    let (failing, raised) = h
        .shared(async |tx| {
            let f: String = tx
                .query_one(
                    "SELECT failing::text FROM goals.machines WHERE machine_id = $1",
                    &[&machine.0],
                )
                .await?
                .get(0);
            let r: i64 = tx
                .query_one("SELECT count(*) FROM goals.todos", &[])
                .await?
                .get(0);
            Ok((f, r))
        })
        .await;
    assert_eq!(
        (serde_json::from_str::<Value>(&failing).unwrap(), raised),
        (json!({}), 0)
    );
    let runners = h
        .shared(async |tx| {
            Ok(serde_json::to_value(&goals::machines(tx).await?[0]).unwrap()["runners"].clone())
        })
        .await;
    assert!(
        runners
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["name"] != "claude" && r["name"] != "cursor"),
        "{runners}"
    );
}

#[tokio::test]
async fn a_tool_whose_sandbox_cannot_start_fails_its_proof_for_that_reason_and_takes_no_run() {
    let (h, machine, _, _runner) = setup_upkeep(
        "tool_confined",
        "confined",
        &[
            ("cursor-agent", NO_SANDBOX),
            ("claude", lina_runner::STAND_IN),
        ],
        &[],
        false,
    )
    .await;

    let failing = eventually("cursor did not fail", async || {
        let r = runner_entry(&h.store, "cursor").await?;
        let o = tools_map(&h.store, machine).await;
        (o.get("claude").is_some() && r["state"] == "failing").then_some(r)
    })
    .await;
    assert!(tools_map(&h.store, machine).await.get("cursor").is_none());
    assert_eq!(
        (&failing["failure"]["kind"], &failing["failure"]["exitCode"]),
        (&json!("sandbox"), &json!(1))
    );
    assert_eq!(
        failing["failure"]["tail"],
        "Error: Sandbox mode is enabled but not available on this system."
    );

    let held = queued_with(&h.store, "cursor", "true").await;
    h.polls(machine, 2).await;
    assert_eq!(h.run_state(held).await, "queued");
    assert_eq!(tool_todos(&h.store).await, 0);
    assert!(
        facts_of(&h.store, machine)
            .await
            .get("unconfined")
            .is_none()
    );
    assert!(shown_unconfined(&h.store, "confined").await.is_empty());
}

#[tokio::test]
async fn a_machine_joined_unconfined_runs_such_a_tool_without_its_sandbox_and_says_so() {
    let (h, machine, _, _runner) = setup_upkeep(
        "tool_unconfined",
        "unconfined",
        &[("cursor-agent", NO_SANDBOX)],
        &[],
        true,
    )
    .await;
    let folder = h.dir("machine");
    let run = queued_with(&h.store, "cursor", "true").await;
    reaches_checking(&h.store, run).await;
    let logs: String = fs::read_dir(folder.join("tasks"))
        .unwrap()
        .map(|t| fs::read_to_string(t.unwrap().path().join("log.txt")).unwrap_or_default())
        .collect();
    assert!(
        logs.contains("--force --sandbox disabled") && !logs.contains("--sandbox enabled"),
        "{logs}"
    );
    let unconfined = eventually("unconfined missing", async || {
        facts_of(&h.store, machine).await.get("unconfined").cloned()
    })
    .await;
    assert_eq!(unconfined, json!(["cursor"]));
    assert_eq!(shown_unconfined(&h.store, "unconfined").await, ["cursor"]);
    assert_eq!(
        runner_entry(&h.store, "cursor").await.unwrap()["state"],
        "passing"
    );
}

#[tokio::test]
async fn a_run_without_its_tools_sandbox_changes_only_its_own_folders() {
    let (h, _, _, _runner) = setup_upkeep(
        "tool_held",
        "held",
        &[("cursor-agent", NO_SANDBOX)],
        &[],
        true,
    )
    .await;
    let folder = h.dir("machine");
    let brief = "printf in > inside.txt; printf state > \"$HOME/.cursor/state.txt\"; printf out > \"$HOME/outside.txt\" || echo refused-outside";
    let run = queued_with(&h.store, "cursor", brief).await;
    reaches_checking(&h.store, run).await;
    let task = fs::read_dir(folder.join("tasks"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let log = fs::read_to_string(task.join("log.txt")).unwrap();
    assert!(log.contains("refused-outside"), "{log}");
    let home = lina_runner::home(&folder);
    assert!(!home.join("outside.txt").exists());
    assert_eq!(
        fs::read_to_string(task.join("work/inside.txt")).unwrap(),
        "in"
    );
    assert_eq!(
        fs::read_to_string(home.join(".cursor/state.txt")).unwrap(),
        "state"
    );
}

#[tokio::test]
async fn a_run_reads_the_web_with_its_tools_own_search_and_fetch_unasked() {
    let (h, _, _, _runner) = setup_upkeep(
        "tool_web",
        "web",
        &[
            ("claude", WEB_GATED),
            ("codex", WEB_GATED),
            ("stand-in", lina_runner::STAND_IN),
        ],
        &[],
        false,
    )
    .await;
    let folder = h.dir("machine");
    for tool in ["claude", "codex"] {
        let run = queued_with(&h.store, tool, "true").await;
        reaches_checking(&h.store, run).await;
    }
    let logs: Vec<String> = fs::read_dir(folder.join("tasks"))
        .unwrap()
        .map(|t| fs::read_to_string(t.unwrap().path().join("log.txt")).unwrap())
        .collect();
    assert_eq!(logs.len(), 2);
    for log in logs {
        assert!(log.contains("web: allowed"), "{log}");
    }
}
