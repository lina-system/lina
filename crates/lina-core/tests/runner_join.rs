//! Joining a work machine (lina#1151, check W11 of the build 3 design on lina#1306): a fresh machine runs the one
//! command `lina-core machine invite` prints, with an empty home folder, and takes its first run within a minute. The
//! home folder then holds the runner's state file and task folders, and nothing else. A machine whose slots are all
//! taken, or whose runner is stopped, is offered no run.

#[expect(
    dead_code,
    reason = "this test uses the stand-in, its scratch folder and the core's address only"
)]
mod lina_runner;
use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "this test starts its core with arguments only")]
mod server;
mod support;

use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use std::{env, fs};

use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{self, NewRun, NewTask, RunId, StartedBy, TaskKind};
use lina_runner::Scratch;
use magpie::Magpie;
use serde_json::{Value, json};
use server::Core;
use uuid::Uuid;

/// Short, so the runner polls about every 0.7 seconds.
const LEASE: &str = "2";

/// Writes the tool's process id where the test finds it, then holds the slot.
const BRIEF: &str = "echo $$ > ../tool.pid; sleep 20\n";

async fn shared<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.shared(work).await.unwrap()
}

/// An open goal of alpha with `n` tasks of kind other, each with its queued run of BRIEF.
async fn queued_runs(store: &Store, n: usize) -> Vec<RunId> {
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
            "ship",
            "do it",
            None,
            None,
        )
        .await?;
        let tasks: Vec<NewTask> = (1..=n)
            .map(|i| NewTask {
                title: format!("part {i}"),
                purpose: format!("part {i}"),
                done_when: "it is done".to_owned(),
                kind: TaskKind::Other { doer: None },
                brief: BRIEF.to_owned(),
                skills: Vec::new(),
                tool: None,
                after: Vec::new(),
                needs: Default::default(),
                secrets: Vec::new(),
            })
            .collect();
        let mut runs = Vec::new();
        for task in work::plan_change(transaction, goal, &tasks, &[]).await? {
            let new = NewRun {
                brief: BRIEF,
                started_by: StartedBy::Plan,
                tool: None,
            };
            runs.push(work::run_queue(transaction, task, new).await?.unwrap());
        }
        Ok(runs)
    })
    .await
}

/// The run's state and the machine that holds it.
async fn run_state(store: &Store, run: RunId) -> (String, Option<Uuid>) {
    shared(store, async |transaction| {
        let row = transaction
            .query_one(
                "SELECT state, machine_id FROM work.runs WHERE run_id = $1",
                &[&run.0],
            )
            .await?;
        Ok((row.get(0), row.get(1)))
    })
    .await
}

/// The names in a folder, sorted.
fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The arguments of the `lina-runner` command that `lina-core machine invite` prints for a machine of this name.
fn invite(database: &support::Database, core: &Core, name: &str) -> Vec<String> {
    let invite = Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(["machine", "invite", name, "--keeper", "alpha", "--core"])
        .arg(lina_runner::base(core))
        .env("LINA_STORE_DSN", database.app_dsn())
        .output()
        .unwrap();
    assert!(
        invite.status.success(),
        "{}",
        String::from_utf8_lossy(&invite.stderr)
    );
    let printed = String::from_utf8(invite.stdout).unwrap();
    let command: Vec<&str> = printed.split_whitespace().collect();
    let [program, args @ ..] = command.as_slice() else {
        panic!("no command printed: {printed:?}");
    };
    assert_eq!(*program, "lina-runner", "{printed:?}");
    assert_eq!(args.first(), Some(&"join"), "{printed:?}");
    args.iter().map(|&arg| arg.to_owned()).collect()
}

/// The process `lina-runner join` started, killed when dropped: a stopped runner is an offline machine.
struct Machine(Child);

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn a_fresh_machine_joins_with_one_command_and_takes_its_first_run_within_a_minute() {
    let database = support::database("runner_join");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    // Three runs for a machine with the default two slots: the third waits for room.
    let runs = queued_runs(&store, 3).await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let scratch = Scratch::new("join");
    let bin = lina_runner::stand_in(&scratch.0);
    let home = scratch.0.join("home");
    fs::create_dir_all(&home).unwrap();

    let args = invite(&database, &core, "box");

    // Only the stand-in: the runner proves every coding tool it finds.
    let path = env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
    let started = Instant::now();
    let machine = Machine(
        Command::new(env!("CARGO_BIN_EXE_lina-runner"))
            .args(args)
            .env("HOME", &home)
            .env("PATH", &path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .spawn()
            .unwrap(),
    );

    // The first run is claimed and its tool started within a minute of the join command.
    let folder = home.join(".lina-runner");
    let tasks = folder.join("tasks");
    loop {
        let started_tool = fs::read_dir(&tasks).ok().is_some_and(|mut entries| {
            entries.any(|entry| entry.unwrap().path().join("tool.pid").exists())
        });
        if started_tool {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "no tool started within a minute of the join"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(names(&home), [".lina-runner"]);
    assert_eq!(names(&folder), ["state.json", "tasks"]);

    // The record holds the machine's facts and tools, and the second slot takes the second run.
    let (box_id, facts, tools, seen): (Uuid, Value, Value, bool) = shared(&store, async |transaction| {
        let row = transaction
            .query_one(
                "SELECT machine_id, facts, tools, seen_at IS NOT NULL FROM work.machines WHERE name = 'box'",
                &[],
            )
            .await?;
        Ok((row.get(0), row.get(1), row.get(2), row.get(3)))
    })
    .await;
    assert_eq!(
        (&facts["slots"], &facts["steady"], &facts["fast_link"]),
        (&json!(2), &json!(true), &json!(true)),
        "{facts}"
    );
    assert_eq!(
        (&facts["os"], &facts["arch"]),
        (&json!(env::consts::OS), &json!(env::consts::ARCH)),
        "{facts}"
    );
    assert!(facts["cpus"].as_u64() > Some(0), "{facts}");
    assert!(facts["memory"].as_u64() > Some(0), "{facts}");
    assert_eq!(facts["gpu_slots"], 1, "{facts}");
    assert!(facts["gpus"].is_array(), "{facts}");
    if cfg!(not(target_os = "macos")) {
        assert_eq!(facts["permissions"], json!([]), "{facts}");
    } else {
        assert!(facts["permissions"].is_array(), "{facts}");
    }
    assert!(tools.get("claude").is_some(), "{tools}");
    assert!(seen);
    let deadline = Instant::now() + Duration::from_secs(30);
    let waiting = loop {
        let mut held = 0;
        let mut queued = Vec::new();
        for &run in &runs {
            match run_state(&store, run).await {
                (state, Some(on)) if state == "running" && on == box_id => held += 1,
                (state, None) if state == "queued" => queued.push(run),
                other => panic!("unexpected run state {other:?}"),
            }
        }
        if held == 2 {
            break queued;
        }
        assert!(Instant::now() < deadline, "the machine holds {held} runs");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let [third] = waiting.as_slice() else {
        panic!("one run waits for room: {waiting:?}");
    };

    // Busy: both slots are taken, so polls over several rounds offer the third run to nobody.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(run_state(&store, *third).await, ("queued".to_owned(), None));

    // Offline: the stopped runner polls no more and takes nothing.
    drop(machine);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(run_state(&store, *third).await, ("queued".to_owned(), None));

    // The two marks set at join reach the record.
    let marked_home = scratch.0.join("marked-home");
    fs::create_dir_all(&marked_home).unwrap();
    let _marked = Machine(
        Command::new(env!("CARGO_BIN_EXE_lina-runner"))
            .args(invite(&database, &core, "marked"))
            .args(["--unsteady", "--slow-link"])
            .env("HOME", &marked_home)
            .env("PATH", &path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    let facts = loop {
        let facts: Value = shared(&store, async |transaction| {
            let sql = "SELECT facts FROM work.machines WHERE name = 'marked'";
            Ok(transaction.query_one(sql, &[]).await?.get(0))
        })
        .await;
        if facts != json!({}) {
            break facts;
        }
        assert!(Instant::now() < deadline, "the marked machine did not poll");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(
        (&facts["steady"], &facts["fast_link"]),
        (&json!(false), &json!(false)),
        "{facts}"
    );
}
