//! A tool whose row needs a GPU has its own proof, on a GPU (lina#1605), through the real `lina-core serve` and the
//! real `lina-runner`, with a stand-in `nvidia-smi` and a stand-in of the row `gpu-stand-in`, which only test builds
//! have. The proof holds the GPU it runs on, and a machine with no GPU that fits neither proves nor reports the tool.
//! Linux only: the runner reads `nvidia-smi` there alone, and Apple silicon's one GPU is the machine's whole memory, so
//! the stand-in's GPUs exist on no other host.
#![cfg(target_os = "linux")]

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
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{
    self, MachineId, Needs, NewRun, NewTask, RunId, StartedBy, TaskKind, TaskNeeds,
};
use lina_runner::{Runner, Scratch};
use magpie::Magpie;
use serde_json::Value;
use server::Core;
use support::Database;
use uuid::Uuid;

const GPU_TOOL: &str = "gpu-stand-in";

/// A GPU program: it notes that it was asked its version, and otherwise notes the GPU it was started on, waits until the
/// test releases it, and runs its brief, which comes on standard input, as a shell script. The wait ends after 20
/// seconds, since a proof under way outlives a runner the test kills.
const GPU_STAND_IN: &str = r#"#!/bin/sh
here=$(dirname "$0")
if [ "$1" = --version ]; then touch "$here/asked"; echo 1; exit 0; fi
echo "$CUDA_DEVICE_ORDER $CUDA_VISIBLE_DEVICES" >> "$here/started"
brief=$(cat)
n=0
while [ ! -e "$here/release" ]; do n=$((n+1)); [ $n -le 200 ] || exit 1; sleep 0.1; done
exec /bin/sh -ec "$brief"
"#;

/// A machine of alpha's with one GPU of this many MiB, a runner on it with the GPU stand-in and claude, and its core.
struct Machine {
    // Dropped first: the runner before the core, and both before the folders and the store.
    _runner: Runner,
    _core: Core,
    _magpie: Magpie,
    bin: PathBuf,
    folder: PathBuf,
    id: MachineId,
    store: Store,
    _scratch: Scratch,
    _database: Database,
}

async fn machine(name: &str, memory: u64) -> Machine {
    let database = support::database(&format!("tool_gpu_{name}"));
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let token = format!("synthetic-token-{name}");
    let id = shared(&store, async |transaction| {
        let keeper = AgentId::new("alpha");
        let hour = Duration::from_secs(600);
        work::machine_invite(transaction, name, &keeper, name, hour).await?;
        work::machine_join(transaction, name, &token).await
    })
    .await
    .unwrap();

    let scratch = Scratch::new(&format!("gpu-{name}"));
    let bin = lina_runner::stand_in(&scratch.0);
    lina_runner::install(&bin, "lina-gpu-stand-in", GPU_STAND_IN);
    let nvidia_smi = format!("#!/bin/sh\necho '0, {memory}'\n");
    lina_runner::install(&bin, "nvidia-smi", &nvidia_smi);

    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &["--lease", "2"]);
    let folder = scratch.0.join("machine");
    let runner = Runner::start(&folder, &core, &token, 2, &bin, &[]);
    Machine {
        _runner: runner,
        _core: core,
        _magpie: magpie,
        bin,
        folder,
        id,
        store,
        _scratch: scratch,
        _database: database,
    }
}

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

/// A queued batch run for claude, with the brief `true`, of a new task of a new goal of alpha.
async fn queued_batch(store: &Store) -> RunId {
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
            "train",
            "train it",
            None,
            None,
        )
        .await?;
        let task = NewTask {
            title: "train".to_owned(),
            purpose: "train".to_owned(),
            done_when: "it is trained".to_owned(),
            kind: TaskKind::Other { doer: None },
            brief: "true".to_owned(),
            skills: Vec::new(),
            tool: Some("claude".to_owned()),
            after: Vec::new(),
            needs: TaskNeeds::own(Needs {
                gpu_memory: Some(8000),
                ..Needs::NONE
            }),
            secrets: Vec::new(),
        };
        let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
        let new = NewRun {
            brief: "true",
            started_by: StartedBy::Plan,
            tool: Some("claude"),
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

/// The tools the machine last reported as taking runs, and the ones it reported as failing.
async fn reported(machine: &Machine) -> (Value, Value) {
    shared(&machine.store, async |transaction| {
        let sql = "SELECT tools::text, failing::text FROM work.machines WHERE machine_id = $1";
        let row = transaction.query_one(sql, &[&machine.id.0]).await?;
        let read = |column| serde_json::from_str(&row.get::<_, String>(column)).unwrap();
        Ok((read(0), read(1)))
    })
    .await
}

/// Returns once the machine reports the tool as taking runs.
async fn takes(machine: &Machine, tool: &str) {
    eventually(async || reported(machine).await.0.get(tool).map(|_| ())).await;
}

/// Returns once the machine has polled `n` more times.
async fn polls(machine: &Machine, n: usize) {
    let seen = async || -> Option<SystemTime> {
        shared(&machine.store, async |transaction| {
            let sql = "SELECT seen_at FROM work.machines WHERE machine_id = $1";
            Ok(transaction.query_one(sql, &[&machine.id.0]).await?.get(0))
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
async fn a_gpu_tools_own_proof_holds_the_gpu_it_runs_on_until_it_passes() {
    let machine = machine("fits", 16000).await;
    let started = machine.bin.join("started");

    // The proof is started on the one GPU, numbered as nvidia-smi numbers it.
    let on = eventually(async || {
        let text = fs::read_to_string(&started).ok()?;
        text.ends_with('\n').then_some(text)
    })
    .await;
    assert_eq!(on, "PCI_BUS_ID 0\n");

    // While it runs, a batch run of another tool, which the machine takes runs for, is not given that GPU.
    takes(&machine, "claude").await;
    let batch = queued_batch(&machine.store).await;
    polls(&machine, 3).await;
    assert_eq!(state(&machine.store, batch).await, "queued");
    assert!(reported(&machine).await.0.get(GPU_TOOL).is_none());

    // The proof leaves its file and ends with 0: the tool takes runs, and the GPU is free for the batch run.
    fs::write(machine.bin.join("release"), "").unwrap();
    takes(&machine, GPU_TOOL).await;
    eventually(async || (state(&machine.store, batch).await != "queued").then_some(())).await;
    assert!(reported(&machine).await.1.get(GPU_TOOL).is_none());
}

#[tokio::test]
async fn a_machine_with_no_gpu_that_fits_neither_proves_nor_reports_the_tool() {
    let machine = machine("small", 4000).await;

    takes(&machine, "claude").await;
    polls(&machine, 3).await;
    let (tools, failing) = reported(&machine).await;
    assert!(tools.get(GPU_TOOL).is_none(), "{tools}");
    assert!(failing.get(GPU_TOOL).is_none(), "{failing}");
    // Never so much as asked its version, and no proof folder was made.
    assert!(!machine.bin.join("asked").exists());
    assert!(!machine.folder.join(format!("proof-{GPU_TOOL}")).exists());
}
