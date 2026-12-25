//! Consolidated `lina-node`, staging, secrets, skills, upkeep, GPU proof, and large-files integration tests.

#[allow(dead_code)]
mod lina_node;
#[path = "../../services/node/src/mac_slot.rs"]
pub mod mac_slot;
#[path = "../../services/node/src/owner.rs"]
pub mod owner;
#[path = "../../services/node/src/protocol.rs"]
pub mod protocol;
#[path = "../../services/node/src/reclaim.rs"]
pub mod reclaim;
#[path = "../../services/node/src/slot.rs"]
pub mod slot;
use lina_mock_magpie as magpie;
#[path = "support/releases.rs"]
mod releases;
mod runner;
#[allow(dead_code)]
mod server;
mod support;

#[path = "node_suite/activity.rs"]
mod activity;
#[path = "node_suite/acts.rs"]
mod acts;
#[path = "node_suite/area_repository.rs"]
mod area_repository;
#[cfg(target_os = "linux")]
#[path = "node_suite/browser.rs"]
mod browser;
#[path = "node_suite/built_in_store.rs"]
mod built_in_store;
#[path = "node_suite/button.rs"]
mod button;
#[path = "node_suite/container_slot.rs"]
mod container_slot;
#[path = "node_suite/duty.rs"]
mod duty;
#[path = "node_suite/end_saving.rs"]
mod end_saving;
#[cfg(target_os = "linux")]
#[path = "node_suite/gpu_proof.rs"]
mod gpu_proof;
#[path = "node_suite/kept.rs"]
mod kept;
#[path = "node_suite/large_files.rs"]
mod large_files;
#[path = "node_suite/lessons.rs"]
mod lessons;
#[path = "node_suite/live.rs"]
mod live;
#[cfg(feature = "engine")]
#[path = "node_suite/live_forge.rs"]
mod live_forge;
#[cfg(feature = "engine")]
#[path = "node_suite/live_worker.rs"]
mod live_worker;
#[path = "node_suite/mac_account_slot.rs"]
mod mac_account_slot;
#[path = "node_suite/node.rs"]
mod node;
#[path = "node_suite/owner_labels.rs"]
mod owner_labels;
#[path = "node_suite/preview.rs"]
mod preview;
#[path = "node_suite/progress.rs"]
mod progress;
#[path = "node_suite/reclaim.rs"]
mod reclaim_tests;
#[path = "node_suite/repository_sign_in.rs"]
mod repository_sign_in;
#[path = "node_suite/roster.rs"]
mod roster;
#[path = "node_suite/routing.rs"]
mod routing;
#[path = "node_suite/run_checks.rs"]
mod run_checks;
#[path = "node_suite/secrets.rs"]
mod secrets;
#[path = "node_suite/sends.rs"]
mod sends;
#[path = "node_suite/sizing.rs"]
mod sizing;
#[path = "node_suite/skills.rs"]
mod skills;
#[path = "node_suite/staging.rs"]
mod staging;
#[path = "node_suite/state.rs"]
mod state;
#[path = "node_suite/threshold.rs"]
mod threshold;
#[path = "node_suite/upkeep.rs"]
mod upkeep;
#[path = "node_suite/usage.rs"]
mod usage;
#[path = "node_suite/verify_code.rs"]
mod verify_code;
#[path = "node_suite/wake.rs"]
mod wake;
#[path = "node_suite/worker_model.rs"]
mod worker_model;

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};
use std::{env as std_env, fs};

use lina_core::artifacts;
use lina_core::goals::{
    self, GoalId, Needs, NewRun, NewTask, RunId, StartedBy, TaskId, TaskKind, TaskNeeds,
};
use lina_core::nodes::{self, MachineId};
use lina_core::permissions::secrets::Entry as SecretEntry;
use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_node::Scratch;
use magpie::Magpie;
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::Core;
use support::Database;
use uuid::Uuid;

// A concurrent fork in this test process could inherit a writable script and block exec on Linux.
fn write_executable(path: &Path, body: &str) {
    let mut child = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(body.as_bytes()).unwrap();
    drop(input);
    assert!(child.wait().unwrap().success());
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[allow(dead_code)]
const LEASE: &str = "2";

#[allow(dead_code)]
async fn shared<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.shared(work).await.unwrap()
}

#[allow(dead_code)]
async fn env(db_name: &str) -> (Database, Store, Magpie) {
    let database = support::database(db_name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store, Magpie::start(Vec::new()))
}

#[allow(dead_code)]
async fn eventually<T>(msg: &str, mut probe: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = probe().await {
            return found;
        }
        assert!(Instant::now() < deadline, "{msg}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[allow(dead_code)]
async fn open_goal(store: &Store, title: &str) -> GoalId {
    let owner = AgentId::new("alpha");
    let conv: Uuid = store
        .scoped(&owner, async |tx| {
            let q = "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.') RETURNING conversation_id";
            Ok(tx.query_one(q, &[]).await?.get(0))
        })
        .await
        .unwrap();
    shared(store, async |tx| {
        goals::goal_open(tx, &owner, conv, title, "do it", None, None).await
    })
    .await
}

#[allow(dead_code)]
struct TaskOpts<'a> {
    title: &'a str,
    purpose: &'a str,
    done_when: &'a str,
    kind: TaskKind,
    brief: &'a str,
    skills: &'a [&'a str],
    tool: Option<&'a str>,
    after: Vec<i32>,
    needs: Needs,
    secrets: Vec<SecretEntry>,
    proof: Vec<goals::Proof>,
}

impl Default for TaskOpts<'_> {
    fn default() -> Self {
        Self {
            title: "ship",
            purpose: "ship",
            done_when: "it is shipped",
            kind: TaskKind::Other { doer: None },
            brief: "ship it",
            skills: &[],
            tool: None,
            after: Vec::new(),
            needs: Needs::default(),
            secrets: Vec::new(),
            proof: Vec::new(),
        }
    }
}

#[allow(dead_code)]
async fn queue_one(store: &Store, goal_title: &str, o: TaskOpts<'_>) -> (GoalId, TaskId, RunId) {
    let goal = open_goal(store, goal_title).await;
    let (task, run) = shared(store, async |tx| {
        let nt = NewTask {
            title: o.title.to_owned(),
            purpose: o.purpose.to_owned(),
            done_when: o.done_when.to_owned(),
            kind: o.kind,
            brief: o.brief.to_owned(),
            skills: o.skills.iter().map(|s| (*s).to_owned()).collect(),
            tool: o.tool.map(str::to_owned),
            after: o.after,
            needs: TaskNeeds::own(o.needs),
            secrets: o.secrets,
            proof: o.proof,
            outward: Vec::new(),
        };
        let items: Vec<String> = nt.secrets.iter().map(|e| e.item.clone()).collect();
        if !items.is_empty() {
            person_names(tx, goal, &items).await?;
        }
        let task = goals::plan_change(tx, goal, &[nt], &[]).await?[0];
        let nr = NewRun {
            brief: o.brief,
            started_by: StartedBy::Plan,
            tool: o.tool,
        };
        Ok((task, goals::run_queue(tx, task, nr).await?.unwrap()))
    })
    .await;
    (goal, task, run)
}

/// The person's words on the goal that name the vault items a task uses, which its run is queued on (lina#572).
async fn person_names(
    tx: &Transaction<'_>,
    goal: GoalId,
    items: &[String],
) -> Result<(), StoreError> {
    let words = format!("Use {} for this.", items.join(" and "));
    tx.execute("SELECT set_config('lina.agent_id', 'alpha', true)", &[])
        .await?;
    let said = "INSERT INTO talk.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256)
        VALUES (gen_random_uuid()::text, 'agent', 'alpha', 'agent', 'user', 'owner', $1, 'synthetic') RETURNING message_id";
    let message: i64 = tx.query_one(said, &[&words]).await?.get(0);
    tx.execute("SELECT set_config('lina.agent_id', '', true)", &[])
        .await?;
    let decided = "INSERT INTO goals.decisions (goal_id, agent, sentence, origin, message_id) VALUES ($1, 'alpha', $2, 'person', $3)";
    tx.execute(decided, &[&goal.0, &words, &message]).await?;
    Ok(())
}

#[allow(dead_code)]
async fn queue_run(store: &Store, task: TaskId, brief: &str, tool: Option<&str>) -> RunId {
    shared(store, async |tx| {
        let nr = NewRun {
            brief,
            started_by: StartedBy::Plan,
            tool,
        };
        Ok(goals::run_queue(tx, task, nr).await?.unwrap())
    })
    .await
}

#[allow(dead_code)]
async fn join_machine(store: &Store, name: &str) -> (MachineId, String) {
    let token = format!("synthetic-token-{name}");
    let id = shared(store, async |tx| {
        let keeper = AgentId::new("alpha");
        nodes::machine_invite(tx, name, &keeper, name, Duration::from_secs(600)).await?;
        nodes::machine_join(tx, name, &token).await
    })
    .await
    .unwrap();
    (id, token)
}

#[allow(dead_code)]
async fn run_lease(
    store: &Store,
    run: RunId,
) -> (
    String,
    String,
    Option<Uuid>,
    Option<SystemTime>,
    Option<String>,
) {
    shared(store, async |tx| {
        let r = tx
            .query_one(
                "SELECT state, cause, node_id, lease_until, result FROM goals.runs WHERE run_id = $1",
                &[&run.0],
            )
            .await?;
        Ok((r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
    })
    .await
}

#[allow(dead_code)]
async fn run_info(
    store: &Store,
    run: RunId,
) -> (String, String, Option<i32>, Option<String>, Option<String>) {
    shared(store, async |tx| {
        let r = tx
            .query_one(
                "SELECT state, cause, exit_code, result, head FROM goals.runs WHERE run_id = $1",
                &[&run.0],
            )
            .await?;
        Ok((r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
    })
    .await
}

#[allow(dead_code)]
async fn run_state(store: &Store, run: RunId) -> String {
    shared(store, async |tx| {
        Ok(tx
            .query_one("SELECT state FROM goals.runs WHERE run_id = $1", &[&run.0])
            .await?
            .get(0))
    })
    .await
}

#[allow(dead_code)]
async fn reaches(
    store: &Store,
    run: RunId,
    state: &str,
) -> (String, Option<i32>, Option<String>, Option<String>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (now, cause, exit_code, result, head) = run_info(store, run).await;
        if now == state {
            return (cause, exit_code, result, head);
        }
        assert!(Instant::now() < deadline, "the run is still {now}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[allow(dead_code)]
fn facts() -> Value {
    json!({"os": "linux", "arch": "x86_64", "cpus": 32, "memory": 128000, "gpus": [], "permissions": [], "slots": 1, "gpu_slots": 1, "steady": true, "fast_link": true})
}

#[allow(dead_code)]
async fn polls(store: &Store, machine: MachineId, n: usize) {
    let seen = async || -> Option<SystemTime> {
        shared(store, async |tx| {
            Ok(tx
                .query_one(
                    "SELECT seen_at FROM public.nodes WHERE node_id = $1",
                    &[&machine.0],
                )
                .await?
                .get(0))
        })
        .await
    };
    let mut last = seen().await;
    let mut more = 0;
    eventually("machine did not poll", async || {
        let now = seen().await;
        if now != last {
            last = now;
            more += 1;
        }
        (more >= n).then_some(())
    })
    .await;
}

#[allow(dead_code)]
struct ScriptedRunner {
    client: reqwest::Client,
    base: String,
    token: String,
}

#[allow(dead_code)]
impl ScriptedRunner {
    fn of(core: &Core, token: impl Into<String>) -> Self {
        Self {
            client: lina_core::http_client::new(),
            base: format!("{}/api/lina/node", lina_node::base(core)),
            token: token.into(),
        }
    }

    async fn poll_with(&self, room: u32, claims: &[(&str, &str)], facts: &Value) -> Value {
        let claims: Vec<Value> = claims
            .iter()
            .map(|(r, c)| json!({"run": r, "claim": c}))
            .collect();
        self.poll_and_start(json!({"room":room,"tools":["claude"],"claims":claims,"facts":facts}))
            .await
    }
    async fn poll_and_start(&self, request: Value) -> Value {
        let poll = self
            .client
            .post(format!("{}/poll", self.base))
            .bearer_auth(&self.token);
        runner::poll_and_start(poll, request).await
    }

    async fn poll(&self, room: u32, claims: &[(&str, &str)]) -> Value {
        self.poll_with(room, claims, &facts()).await
    }

    async fn end(&self, run: &str, claim: &str, run_result: &str) -> StatusCode {
        let report = json!({"claim": claim, "cause": "exit", "exit_code": 0, "result": run_result, "head": null});
        let resp = self
            .client
            .post(format!("{}/runs/{run}/end", self.base))
            .bearer_auth(&self.token)
            .json(&report)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        if status == StatusCode::CONFLICT {
            let body: Value = resp.json().await.unwrap();
            assert_eq!(body["error"]["code"], "stale_claim");
        }
        status
    }
}

#[allow(dead_code)]
struct Harness {
    db: Database,
    magpie: Magpie,
    store: Store,
    core: Core,
    scratch: Scratch,
    bin: PathBuf,
}

#[allow(dead_code)]
impl Harness {
    async fn start(name: &str, core: impl FnOnce(&Database, &Magpie) -> Core) -> Self {
        let (db, store, magpie) = env(name).await;
        let core = core(&db, &magpie);
        let scratch = Scratch::new(name);
        let bin = lina_node::stand_in(&scratch.0);
        Self {
            db,
            magpie,
            store,
            core,
            scratch,
            bin,
        }
    }
    async fn new(name: &str) -> Self {
        Self::start(name, Core::start).await
    }
    async fn with_args(name: &str, args: &[&str]) -> Self {
        Self::start(name, |d, m| Core::start_with_args(d, m, args)).await
    }
    async fn with_env(name: &str, vars: &[(&str, &str)]) -> Self {
        Self::start(name, |d, m| Core::start_with(d, m, vars)).await
    }
    fn install(&self, name: &str, script: &str) {
        lina_node::install(&self.bin, name, script);
    }
    async fn join(&self, name: &str) -> (MachineId, String) {
        join_machine(&self.store, name).await
    }
    fn dir(&self, folder: &str) -> PathBuf {
        self.scratch.0.join(folder)
    }
    fn task_dir(&self, folder: &str, task: TaskId) -> PathBuf {
        self.dir(folder).join(format!("tasks/{}", task.0))
    }
    /// Where the node keeps the journal of a run of the task, or of what it set aside under the name `run`.
    fn journal(&self, folder: &str, task: TaskId, run: impl std::fmt::Display) -> PathBuf {
        self.dir(folder)
            .join(format!("journals/{}/{run}.jsonl", task.0))
    }
    fn runner(&self, folder: &str, token: &str, room: u32, extra: &[&str]) -> lina_node::Runner {
        lina_node::Runner::start(&self.dir(folder), &self.core, token, room, &self.bin, extra)
    }
    async fn gate(&self) -> lina_node::Gate {
        lina_node::Gate::start(&self.core).await
    }
    fn scripted(&self, token: &str) -> ScriptedRunner {
        ScriptedRunner::of(&self.core, token)
    }
    async fn shared<R>(
        &self,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> R {
        shared(&self.store, work).await
    }
    async fn goal(&self, title: &str) -> GoalId {
        open_goal(&self.store, title).await
    }
    async fn queue_one(&self, title: &str, o: TaskOpts<'_>) -> (GoalId, TaskId, RunId) {
        queue_one(&self.store, title, o).await
    }
    async fn queue_run(&self, task: TaskId, brief: &str, tool: Option<&str>) -> RunId {
        queue_run(&self.store, task, brief, tool).await
    }
    async fn reaches(
        &self,
        run: RunId,
        state: &str,
    ) -> (String, Option<i32>, Option<String>, Option<String>) {
        reaches(&self.store, run, state).await
    }
    async fn run_state(&self, run: RunId) -> String {
        run_state(&self.store, run).await
    }
    async fn polls(&self, machine: MachineId, n: usize) {
        polls(&self.store, machine, n).await
    }
}

// --- node_join ---

fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

struct JoinedChild(Child);
impl Drop for JoinedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_joined(h: &Harness, name: &str, home: &Path, extra: &[&str]) -> JoinedChild {
    JoinedChild(joined_command(h, name, home, extra).spawn().unwrap())
}

/// The command that joins `name` with a fresh invite and keeps running as its node.
fn joined_command(h: &Harness, name: &str, home: &Path, extra: &[&str]) -> Command {
    let base = lina_node::base(&h.core);
    let out = Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(["node", "invite", name, "--keeper", "alpha", "--core", base])
        .env("LINA_STORE_DSN", h.db.app_dsn())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed = String::from_utf8(out.stdout).unwrap();
    let cmd: Vec<&str> = printed.split_whitespace().collect();
    let [program, args @ ..] = cmd.as_slice() else {
        panic!("no command printed: {printed:?}")
    };
    assert_eq!(*program, "lina-node", "{printed:?}");
    node_command(h, args, home, extra)
}

/// Starts `lina-node` with the arguments of a printed or composed join command, after `lina-node`.
fn spawn_node(h: &Harness, args: &[&str], home: &Path, extra: &[&str]) -> JoinedChild {
    JoinedChild(node_command(h, args, home, extra).spawn().unwrap())
}

fn node_command(h: &Harness, args: &[&str], home: &Path, extra: &[&str]) -> Command {
    assert_eq!(args.first(), Some(&"join"), "{args:?}");
    fs::create_dir_all(home).unwrap();
    let path =
        std_env::join_paths([h.bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
    let mut node = Command::new(support::sibling_bin("lina-node"));
    node.args(args)
        .args(extra)
        .env("HOME", home)
        .env("PATH", path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    node
}

#[tokio::test]
async fn a_machine_joined_as_lina_runner_runs_from_its_folder_under_the_new_name() {
    let h = Harness::with_args("node_moved", &["--lease", LEASE]).await;
    let (id, token) = h.join("box").await;
    let home = h.dir("home");
    let (former, folder) = (home.join(".lina-runner"), home.join(".lina-node"));
    let state = json!({"core": lina_node::base(&h.core), "token": token, "room": 1}).to_string();
    fs::create_dir_all(former.join("tasks/kept/work")).unwrap();
    fs::write(former.join("state.json"), &state).unwrap();
    fs::write(former.join("tasks/kept/work/made"), "so far").unwrap();
    // A large file the task fetched: the cache holds it and the task links to it by the cache's full path.
    fs::create_dir_all(former.join("files")).unwrap();
    fs::create_dir_all(former.join("tasks/kept/work/large/clips")).unwrap();
    fs::write(former.join("files/abc"), "a large file").unwrap();
    std::os::unix::fs::symlink(
        former.join("files/abc"),
        former.join("tasks/kept/work/large/clips/a.mp4"),
    )
    .unwrap();
    let path =
        std_env::join_paths([h.bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
    let _node = JoinedChild(
        Command::new(support::sibling_bin("lina-node"))
            .arg("run")
            .env("HOME", &home)
            .env("PATH", path)
            .spawn()
            .unwrap(),
    );
    h.polls(id, 1).await;
    assert_eq!(
        fs::read_to_string(folder.join("state.json")).unwrap(),
        state
    );
    assert_eq!(
        fs::read_to_string(folder.join("tasks/kept/work/made")).unwrap(),
        "so far"
    );
    let linked = folder.join("tasks/kept/work/large/clips/a.mp4");
    assert_eq!(fs::read_link(&linked).unwrap(), folder.join("files/abc"));
    assert_eq!(fs::read_to_string(&linked).unwrap(), "a large file");
    assert!(!former.exists());
}

#[tokio::test]
async fn a_fresh_machine_joins_with_one_command_and_takes_its_first_run_within_a_minute() {
    const BRIEF: &str = "echo $$ > ../tool.pid; sleep 20\n";
    let h = Harness::with_args("runner_join", &["--lease", LEASE]).await;
    let goal = h.goal("ship").await;
    let runs = h
        .shared(async |tx| {
            let tasks: Vec<NewTask> = (1..=3)
                .map(|i| NewTask {
                    title: format!("part {i}"),
                    purpose: format!("part {i}"),
                    done_when: "it is done".into(),
                    kind: TaskKind::Other { doer: None },
                    brief: BRIEF.into(),
                    skills: vec![],
                    tool: None,
                    after: vec![],
                    needs: Default::default(),
                    secrets: vec![],
                    proof: Vec::new(),
                    outward: Vec::new(),
                })
                .collect();
            let mut runs = Vec::new();
            for t in goals::plan_change(tx, goal, &tasks, &[]).await? {
                let nr = NewRun {
                    brief: BRIEF,
                    started_by: StartedBy::Plan,
                    tool: None,
                };
                runs.push(goals::run_queue(tx, t, nr).await?.unwrap());
            }
            Ok(runs)
        })
        .await;

    let home = h.dir("home");
    let started = Instant::now();
    // Exercise the legacy two-slot contract, including its durable poll timestamp.
    let machine = spawn_joined(&h, "box", &home, &["--room", "2"]);
    let folder = home.join(".lina-node");
    let tasks = folder.join("tasks");
    while !fs::read_dir(&tasks)
        .ok()
        .is_some_and(|mut e| e.any(|x| x.unwrap().path().join("tool.pid").exists()))
    {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "no tool started within a minute of the join"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(names_in(&home), [".lina-node"]);
    assert_eq!(
        names_in(&folder),
        // The disk check before the first run takes both disk locks, and each leaves the name of its holder.
        [
            "downloads.holder",
            "gate.holder",
            "journals",
            "ledger.jsonl",
            "runs",
            "state.json",
            "tasks"
        ]
    );

    let (box_id, facts, tools, seen): (Uuid, Value, Value, bool) = h.shared(async |tx| {
        let r = tx.query_one("SELECT node_id, facts, tools, seen_at IS NOT NULL FROM public.nodes WHERE name = 'box'", &[]).await?;
        Ok((r.get(0), r.get(1), r.get(2), r.get(3)))
    }).await;
    assert_eq!(
        (&facts["slots"], &facts["steady"], &facts["fast_link"]),
        (&json!(2), &json!(true), &json!(true)),
        "{facts}"
    );
    assert_eq!(
        (&facts["os"], &facts["arch"]),
        (&json!(std_env::consts::OS), &json!(std_env::consts::ARCH)),
        "{facts}"
    );
    assert!(
        facts["cpus"].as_u64() > Some(0) && facts["memory"].as_u64() > Some(0),
        "{facts}"
    );
    assert_eq!(facts["gpu_slots"], 1, "{facts}");
    assert!(facts["gpus"].is_array(), "{facts}");
    if cfg!(not(target_os = "macos")) {
        assert_eq!(facts["permissions"], json!([]), "{facts}");
    } else {
        assert!(facts["permissions"].is_array(), "{facts}");
    }
    assert!(tools.get("claude").is_some(), "{tools}");
    assert!(seen);
    // An ssh target may name this machine by its node's name or by the hostname the node reported (lina#614).
    let host = Command::new("hostname").output().unwrap().stdout;
    let host = String::from_utf8(host).unwrap().trim().to_owned();
    assert_eq!(facts["hostname"], json!(host), "{facts}");
    let own = h.shared(async |tx| nodes::own_hosts(tx).await).await;
    assert_eq!(own, ["box".to_owned(), host]);

    let run_owner = async |run: RunId| -> (String, Option<Uuid>) {
        h.shared(async |tx| {
            let r = tx
                .query_one(
                    "SELECT state, node_id FROM goals.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?;
            Ok((r.get(0), r.get(1)))
        })
        .await
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let waiting = loop {
        let (mut held, mut queued) = (0, Vec::new());
        for &r in &runs {
            match run_owner(r).await {
                (s, Some(on)) if s == "running" && on == box_id => held += 1,
                (s, None) if s == "queued" => queued.push(r),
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
        panic!("one run waits for room: {waiting:?}")
    };
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(run_owner(*third).await, ("queued".into(), None));
    drop(machine);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(run_owner(*third).await, ("queued".into(), None));

    let _marked = spawn_joined(
        &h,
        "marked",
        &h.dir("marked-home"),
        &["--unsteady", "--slow-link"],
    );
    let facts = eventually("the marked machine did not poll", async || {
        let f: Value = h
            .shared(async |tx| {
                Ok(tx
                    .query_one("SELECT facts FROM public.nodes WHERE name = 'marked'", &[])
                    .await?
                    .get(0))
            })
            .await;
        (f != json!({})).then_some(f)
    })
    .await;
    assert_eq!(
        (&facts["steady"], &facts["fast_link"]),
        (&json!(false), &json!(false)),
        "{facts}"
    );
}

// --- run_after ---

const RESEARCH: &str = "printf 'Lund has 128000 people.\\n' > lund.md\nprintf 'result: done\\nstands: Lund is researched.\\nnext: Write the report.\\nartifacts: lund.md\\n' > RESULT.md\n";
const REPORT: &str = "cp after/1/lund.md report.md\n{ printf 'result: done\\nstands: The report is written.\\nnext: Send it.\\nartifacts: report.md\\n\\n'; cat report.md; } > RESULT.md\n";

struct Researched {
    h: Harness,
    _runner: Option<lina_node::Runner>,
    token: String,
    goal: GoalId,
    research: TaskId,
    report: TaskId,
}

async fn researched(name: &str) -> Researched {
    research_with(Harness::new(name).await, None).await
}

async fn research_with(h: Harness, report_tool: Option<&str>) -> Researched {
    let goal = h.goal("report").await;
    let tasks = h
        .shared(async |tx| {
            let mk = |title: &str, brief: &str, file: &str, after: Vec<i32>| NewTask {
                title: title.into(),
                purpose: title.into(),
                done_when: json!({"nonempty_files": [file]}).to_string(),
                kind: TaskKind::Other { doer: None },
                brief: brief.into(),
                skills: vec![],
                tool: None,
                after,
                needs: Default::default(),
                secrets: vec![],
                proof: Vec::new(),
                outward: Vec::new(),
            };
            goals::plan_change(
                tx,
                goal,
                &[
                    mk("Research Lund", RESEARCH, "lund.md", vec![]),
                    NewTask {
                        tool: report_tool.map(str::to_owned),
                        ..mk("Write the report", REPORT, "report.md", vec![1])
                    },
                ],
                &[],
            )
            .await
        })
        .await;
    let (research, report) = (tasks[0], tasks[1]);
    h.queue_run(research, RESEARCH, None).await;
    let (_, token) = h.join("writer").await;
    let runner = h.runner("machine", &token, 1, &[]);
    eventually("task 1 is not done", async || {
        let st: Option<String> = h
            .shared(async |tx| {
                Ok(tx
                    .query_opt(
                        "SELECT state FROM goals.tasks WHERE task_id = $1",
                        &[&research.0],
                    )
                    .await?
                    .and_then(|r| r.get(0)))
            })
            .await;
        (st.as_deref() == Some("done")).then_some(())
    })
    .await;
    Researched {
        h,
        _runner: Some(runner),
        token,
        goal,
        research,
        report,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_after_another_starts_with_its_files() {
    let r = researched("run_after").await;
    let run = r.h.queue_run(r.report, REPORT, None).await;
    let result = eventually("task 2's run is not proven", async || {
        r.h.shared(async |tx| {
            Ok(tx
                .query_opt(
                    "SELECT result FROM goals.runs WHERE run_id = $1 AND state = 'proven'",
                    &[&run.0],
                )
                .await?
                .and_then(|x| x.get::<_, Option<String>>(0)))
        })
        .await
    })
    .await;
    assert!(result.contains("Lund has 128000 people."), "{result}");
    let tf = r.h.task_dir("machine", r.report);
    let brief = fs::read_to_string(tf.join("brief.md")).unwrap();
    assert!(
        brief.contains("- after/1/lund.md: from task 1, Research Lund\n"),
        "{brief}"
    );
    let mode = fs::metadata(tf.join("work/after/1/lund.md"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o222, 0, "{mode:o}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_whose_goal_stops_while_its_files_are_read_is_not_handed_out() {
    let mut r = researched("run_after_stopped").await;
    r._runner = None;
    let (run, sha): (Uuid, Vec<u8>) = r.h.shared(async |tx| {
        let row = tx.query_one("SELECT a.run_id, a.sha256 FROM goals.artifacts a JOIN goals.runs r USING (run_id) WHERE r.task_id = $1 AND a.name = 'lund.md'", &[&r.research.0]).await?;
        Ok((row.get(0), row.get(1)))
    }).await;
    let staged = artifacts::blob(&r.h.core.home, RunId(run), &sha);
    let bytes = fs::read(&staged).unwrap();
    fs::remove_file(&staged).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&staged)
            .status()
            .unwrap()
            .success()
    );
    let next = r.h.queue_run(r.report, REPORT, None).await;
    let scripted = r.h.scripted(&r.token);
    let poll = tokio::spawn(async move { scripted.poll(1, &[]).await });
    // The claim alone makes the run `running`. Its files are read only once the node's start is accepted (lina#2989).
    eventually("task 2's run did not start", async || {
        r.h.shared(async |tx| {
            let row = tx
                .query_one(
                    "SELECT start_accepted FROM goals.runs WHERE run_id = $1",
                    &[&next.0],
                )
                .await?;
            Ok(row.get::<_, bool>(0))
        })
        .await
        .then_some(())
    })
    .await;
    assert!(
        r.h.shared(async |tx| goals::goal_stop(tx, r.goal, "the person stopped it").await)
            .await
    );
    tokio::task::spawn_blocking(move || fs::write(&staged, bytes))
        .await
        .unwrap()
        .unwrap();
    let answer = poll.await.unwrap();
    assert!(answer["run"].is_null(), "{answer}");
    assert_eq!(r.h.run_state(next).await, "cancelled");
}

/// What the run of the second task ends with, when `change` has touched the first task's stored file before it starts.
async fn started_after(name: &str, change: impl FnOnce(&Path)) -> (String, String, bool) {
    let mut r = researched(name).await;
    r._runner = None;
    let (run, sha): (Uuid, Vec<u8>) = r.h.shared(async |tx| {
        let row = tx.query_one("SELECT a.run_id, a.sha256 FROM goals.artifacts a JOIN goals.runs r USING (run_id) WHERE r.task_id = $1 AND a.name = 'lund.md'", &[&r.research.0]).await?;
        Ok((row.get(0), row.get(1)))
    }).await;
    change(&artifacts::blob(&r.h.core.home, RunId(run), &sha));
    let next = r.h.queue_run(r.report, REPORT, None).await;
    let _node = r.h.runner("machine", &r.token, 1, &[]);
    eventually("task 2's run did not end", async || {
        let state = r.h.run_state(next).await;
        (!matches!(state.as_str(), "queued" | "running" | "checking")).then_some(())
    })
    .await;
    let handed =
        r.h.task_dir("machine", r.report)
            .join("work/after/1/lund.md");
    let (state, cause, ..) = run_info(&r.h.store, next).await;
    (state, cause, handed.exists())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_is_not_handed_a_stored_file_whose_bytes_changed() {
    let (state, cause, handed) = started_after("run_after_changed", |file| {
        fs::write(file, "Lund has 129000 people.\n").unwrap();
    })
    .await;
    assert!(
        !handed
            && cause.contains("lund.md of task 1 was not read: its staged copy is not the file"),
        "{state}: {cause}, handed over: {handed}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_whose_stored_file_is_gone_ends_with_its_name() {
    let (state, cause, handed) =
        started_after("run_after_gone", |file| fs::remove_file(file).unwrap()).await;
    assert!(
        !handed && cause.contains("lund.md of task 1 was not read: its staged copy is gone"),
        "{state}: {cause}, handed over: {handed}"
    );
}

#[path = "node_suite/end_delivery.rs"]
mod end_delivery;
