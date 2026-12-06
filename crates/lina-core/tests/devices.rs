//! What the owner asks of a work machine (lina#1107): a restart of one of its services or a sign-in of one of its
//! runners, recorded for the machine's own runner to carry out. The real `lina-core serve` behind the owner-device gate,
//! against a test store and a mock magpie; the machine's runner side is the record functions the test calls.

use lina_mock_magpie as magpie;
#[expect(
    dead_code,
    reason = "these tests start every core with its output in files"
)]
mod server;
mod support;

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, Ask, Claimed, End, MachineId, NewRun, NewTask, StartedBy, TaskKind};
use magpie::Magpie;
use serde_json::{Value, json};
use server::{Core, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN, owner_args};
use support::Database;
use uuid::Uuid;

/// Long enough for the core to bind, so a broken build fails instead of hanging.
const WAIT: Duration = Duration::from_secs(10);

/// A sign-in address with a code in it, which a runner might wrongly try to end its ask with.
const ADDRESS: &str = "https://sign.in/?code=1";

/// A core behind the gate, its output in files of its own folder.
struct Running {
    core: Core,
    _magpie: Magpie,
    folder: PathBuf,
}

fn start(database: &Database, name: &str) -> Running {
    let folder =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("devices-{name}-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let magpie = Magpie::start(Vec::new());
    let stdout = folder.join("stdout");
    let child = server::command(database, &magpie)
        .args(owner_args(&folder))
        .stdout(File::create(&stdout).unwrap())
        .stderr(File::create(folder.join("stderr")).unwrap())
        .spawn()
        .unwrap();
    let core = Core::listening(child, &first_line(&stdout));
    Running {
        core,
        _magpie: magpie,
        folder,
    }
}

/// The first line the core wrote to this file, once it is there.
fn first_line(path: &Path) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        let text = fs::read_to_string(path).unwrap();
        if let Some((line, _)) = text.split_once('\n') {
            return line.to_owned();
        }
        assert!(Instant::now() < deadline, "lina-core serve wrote no line");
        thread::sleep(Duration::from_millis(20));
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn url(core: &Core, path: &str) -> String {
    format!("{}{path}", core.agents.strip_suffix("/agents").unwrap())
}

/// Posts `body` with the token, from the tailnet address `from` when one is given; the status and the body.
async fn post(core: &Core, path: &str, from: Option<&str>, body: &Value) -> (u16, String) {
    let mut request = client()
        .post(url(core, path))
        .header("x-hermes-session-token", TOKEN)
        .json(body);
    if let Some(from) = from {
        request = request.header("x-forwarded-for", from);
    }
    let response = request.send().await.unwrap();
    (response.status().as_u16(), response.text().await.unwrap())
}

/// The runners of the machine `box` in the devices read, and the read's body.
async fn runners(core: &Core) -> (Value, String) {
    let response = client()
        .get(url(core, "/devices"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    let read: Value = serde_json::from_str(&body).unwrap();
    let machine = read["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|machine| machine["name"] == "box")
        .unwrap_or_else(|| panic!("no machine box: {read}"))
        .clone();
    (machine["runners"].clone(), body)
}

fn error_code(body: &str) -> Value {
    serde_json::from_str::<Value>(body).unwrap()["error"]["code"].clone()
}

async fn store(database: &Database) -> Store {
    Store::connect(&database.app_dsn(), 1).await.unwrap()
}

/// The machine `box`, kept by alpha, whose runner reports the runners claude and codex.
async fn machine(database: &Database, store: &Store) -> MachineId {
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let alpha = AgentId::new("alpha");
    store
        .shared(async |transaction| {
            let machine = work::machine_invite(
                transaction,
                "box",
                &alpha,
                "code-1",
                Duration::from_secs(60),
            )
            .await?;
            // The machine has not polled, so the test writes the `tools` its poll would report.
            transaction
                .execute(
                    "UPDATE work.machines SET tools = '{\"codex\": {}, \"claude\": {}}'
                     WHERE machine_id = $1",
                    &[&machine.0],
                )
                .await?;
            Ok(machine)
        })
        .await
        .unwrap()
}

/// A run of a new goal's one task, running on `machine`.
async fn running(store: &Store, machine: MachineId) -> Claimed {
    let alpha = AgentId::new("alpha");
    // No core function opens a goal's conversation yet, so the test inserts it.
    let conversation: Uuid = store
        .scoped(&alpha, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), $1, 'goal', 'You are a LINA agent.')
                     RETURNING conversation_id",
                    &[&alpha.as_str()],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    let task = NewTask {
        title: "Write it".to_owned(),
        purpose: "Write it".to_owned(),
        done_when: "it is written".to_owned(),
        kind: TaskKind::Other { doer: None },
        brief: "write it".to_owned(),
        skills: Vec::new(),
        tool: None,
        after: Vec::new(),
        needs: Default::default(),
        secrets: Vec::new(),
    };
    store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &alpha,
                conversation,
                "Ship it",
                "do it",
                None,
                None,
            )
            .await?;
            let tasks = work::plan_change(transaction, goal, &[task], &[]).await?;
            let new = NewRun {
                brief: "go",
                started_by: StartedBy::Plan,
                tool: None,
            };
            work::run_queue(transaction, tasks[0], new).await?;
            let tools = ["codex".to_owned()];
            work::run_claim(transaction, machine, &tools, &[], Duration::from_secs(60)).await
        })
        .await
        .unwrap()
        .expect("the machine takes the run")
}

/// Every ask of the record as (action, target, state), oldest first.
async fn asks(store: &Store) -> Vec<(String, String, String)> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT action, target, state FROM work.machine_asks ORDER BY asked_at, ask_id",
                    &[],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect())
        })
        .await
        .unwrap()
}

/// The ids of the `work` events of kind `machine`, in `seq` order.
async fn machine_events(store: &Store) -> Vec<String> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT id FROM memory.events WHERE source = 'work' AND kind = 'machine' ORDER BY seq",
                    &[],
                )
                .await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
        .unwrap()
}

/// Every event row, whole, as text.
async fn event_rows(store: &Store) -> Vec<String> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query("SELECT row_to_json(e)::text FROM memory.events e", &[])
                .await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_restart_is_refused_while_a_run_is_active_and_asking_again_is_the_same_ask() {
    let database = support::database("devices_restart");
    let store = store(&database).await;
    let machine = machine(&database, &store).await;
    let run = running(&store, machine).await;
    let served = start(&database, "restart");
    let core = &served.core;
    let events = machine_events(&store).await;
    let restart = json!({"service": "worker"});

    let (status, body) = post(core, "/devices/box/restart", Some(OWNER_ADDRESS), &restart).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(error_code(&body), "run_active");
    assert_eq!(asks(&store).await, []);
    assert_eq!(machine_events(&store).await, events);

    store
        .shared(async |transaction| {
            let end = End {
                cause: "exit",
                exit_code: Some(0),
                result: None,
                head: None,
            };
            work::run_end(transaction, run.run, run.claim, end).await
        })
        .await
        .unwrap();
    let started = json!({"ok": true, "device": "box", "action": "restart", "state": "started"});
    for _ in 0..2 {
        let (status, body) =
            post(core, "/devices/box/restart", Some(OWNER_ADDRESS), &restart).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), started);
    }
    let open = (
        "restart".to_owned(),
        "worker".to_owned(),
        "started".to_owned(),
    );
    assert_eq!(asks(&store).await, [open]);
}

#[tokio::test]
async fn a_sign_in_answers_at_once_and_its_end_shows_in_the_runner_with_no_address_anywhere() {
    let database = support::database("devices_sign_in");
    let store = store(&database).await;
    let machine = machine(&database, &store).await;
    let served = start(&database, "sign_in");
    let core = &served.core;
    let box_events = |count: usize| vec![machine.0.to_string(); count];
    // The invite was the machine's first event.
    assert_eq!(machine_events(&store).await, box_events(1));
    let mut answers = Vec::new();
    let codex = json!({"runner": "codex"});

    let (status, body) = post(core, "/devices/box/sign-in", Some(OWNER_ADDRESS), &codex).await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"ok": true, "device": "box", "action": "sign-in", "state": "started"})
    );
    answers.push(body);
    assert_eq!(machine_events(&store).await, box_events(2));
    let (read, body) = runners(core).await;
    assert_eq!(
        read,
        json!([
            {"name": "claude", "state": "passing", "failure": null, "signIn": null, "signingIn": false},
            {"name": "codex", "state": "passing", "failure": null, "signIn": null, "signingIn": true},
        ])
    );
    answers.push(body);

    let (status, body) = post(core, "/devices/box/sign-in", Some(OWNER_ADDRESS), &codex).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(error_code(&body), "sign_in_running");
    answers.push(body);
    assert_eq!(machine_events(&store).await, box_events(2));

    let end = async |state: &str| {
        store
            .shared(async |transaction| {
                let ask = Ask::SignIn { runner: "codex" };
                work::machine_ask_end(transaction, "box", ask, state).await
            })
            .await
            .unwrap()
    };
    assert!(!end(ADDRESS).await, "an address is not one word");
    assert_eq!(machine_events(&store).await, box_events(2));
    assert!(end("signed_in").await);
    assert_eq!(machine_events(&store).await, box_events(3));
    let (read, body) = runners(core).await;
    assert_eq!(
        read,
        json!([
            {"name": "claude", "state": "passing", "failure": null, "signIn": null, "signingIn": false},
            {"name": "codex", "state": "passing", "failure": null, "signIn": "signed_in", "signingIn": false},
        ])
    );
    answers.push(body);

    drop(served.core);
    let output =
        ["stdout", "stderr"].map(|file| fs::read_to_string(served.folder.join(file)).unwrap());
    let searched = answers
        .into_iter()
        .chain(output)
        .chain(event_rows(&store).await);
    for text in searched {
        assert!(
            !text.contains("sign.in") && !text.contains("code=1"),
            "{text}"
        );
    }
}

#[tokio::test]
async fn a_restart_and_a_sign_in_from_a_device_that_is_not_the_owner_s_are_refused() {
    let database = support::database("devices_not_owner");
    let store = store(&database).await;
    machine(&database, &store).await;
    let served = start(&database, "not_owner");
    let events = machine_events(&store).await;

    for (path, body) in [
        ("/devices/box/restart", json!({"service": "worker"})),
        ("/devices/box/sign-in", json!({"runner": "codex"})),
    ] {
        for from in [Some(OTHER_ADDRESS), None] {
            let (status, answer) = post(&served.core, path, from, &body).await;
            assert_eq!(status, 403, "{path} from {from:?}: {answer}");
            assert_eq!(error_code(&answer), "not_owner_device");
        }
    }
    assert_eq!(asks(&store).await, []);
    assert_eq!(machine_events(&store).await, events);
}
