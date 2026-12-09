//! Every operation of the client contract, each served as the files declare, on the real engine: the rows the core
//! serves with a request that succeeds and one that fails, and the operations named as not served yet.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::Path;
use std::process;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use lina_core::routine;
use lina_core::store::AgentId;
use lina_core::work::{self, EndedBy, NewRun, RoutineChange, StartedBy};
use reqwest::{Method, RequestBuilder};
use serde_json::{Value, json};

use super::desk;
use super::magpie_reads::{models, quotas, usage};
use super::server::{self, Core, KEY, OWNER_ADDRESS, TOKEN};
use super::store::{report, revisions};
use super::{
    Answer, FILES, Magpie, NO_ITEM, Reply, WAIT, agents, client, contract, get, goal, plan, seed,
    send, store, support, task, todo, url,
};

/// The operations of the six files the core does not serve yet, each with the issue that brings it.
const NOT_YET: &[(&str, &str, u32)] = &[];

/// A VAPID private key no core uses: 32 bytes of 1 as base64url.
const PUSH_KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE";

/// Every operation of the six files, as (file, "METHOD /path").
fn operations() -> BTreeSet<(String, String)> {
    let methods = ["get", "put", "post", "delete", "patch", "head", "options"];
    let mut operations = BTreeSet::new();
    for (file, _) in FILES {
        for (path, item) in contract(file)["paths"].as_object().unwrap() {
            for method in item.as_object().unwrap().keys() {
                if methods.contains(&method.as_str()) {
                    let operation = format!("{} {path}", method.to_uppercase());
                    operations.insert((file.to_owned(), operation));
                }
            }
        }
    }
    operations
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

/// One request the test sends: its path below `/api/lina` and its JSON body, if any.
struct Call {
    path: String,
    body: Option<Value>,
    /// A body of bytes instead, as a file is written.
    bytes: Option<&'static [u8]>,
    /// It carries the ETag of the settings as they are when it is sent, as `If-Match`.
    on_newest: bool,
    /// It is sent without the token, which its path does not take.
    open: bool,
}

impl Call {
    fn to(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            body: None,
            bytes: None,
            on_newest: false,
            open: false,
        }
    }

    fn with(path: impl Into<String>, body: Value) -> Self {
        Self {
            body: Some(body),
            ..Self::to(path)
        }
    }

    fn bytes(path: impl Into<String>, bytes: &'static [u8]) -> Self {
        Self {
            bytes: Some(bytes),
            ..Self::to(path)
        }
    }

    fn on_newest(mut self) -> Self {
        self.on_newest = true;
        self
    }

    fn open(mut self) -> Self {
        self.open = true;
        self
    }

    fn request(&self, core: &Core, method: &str) -> RequestBuilder {
        let method = Method::from_bytes(method.as_bytes()).unwrap();
        // The owner's phone: the gate checks the settings and device writes by it, and no other path reads it.
        let request = client()
            .request(method, url(core, &self.path))
            .header("x-forwarded-for", OWNER_ADDRESS);
        match (&self.body, self.bytes) {
            (Some(body), _) => request.json(body),
            (None, Some(bytes)) => request.body(bytes),
            (None, None) => request,
        }
    }
}

/// One operation the core serves, a request that succeeds and a request that fails.
struct Row {
    file: &'static str,
    operation: &'static str,
    succeeds: Call,
    fails: Option<Call>,
}

#[tokio::test]
async fn every_operation_of_the_contract_is_served_as_declared_or_named_as_not_yet() {
    let database = support::database("contract");
    agents(&database);
    let store = store(&database).await;
    // A goal the person can mark done: no task. Its open to-do keeps it waiting, so the driver wakes no turn of it.
    let (packed, _) = goal(&store, "alpha", "Pack the bags").await;
    todo(&store, "alpha", Some(packed), "Which bag?").await;
    let (goal, conversation) = goal(&store, "alpha", "Plan the trip").await;
    let book = plan(&store, goal, &[task("Book the train", None)]).await[0];
    let open_todo = todo(&store, "alpha", Some(goal), "Which day suits you?").await;
    let reopen = todo(&store, "alpha", None, "Buy stamps").await;
    assert!(
        store
            .shared(async |transaction| {
                work::todo_close(transaction, reopen, Some(""), EndedBy::Person, None).await
            })
            .await
            .unwrap()
    );
    report(
        &store,
        "alpha",
        "rep_000000000001",
        Some(goal.0),
        false,
        &[("Trip", "The plan.", "Take the train.")],
    )
    .await;
    revisions(
        &database,
        &[json!({"worker": {"default_runner": "claude"}})],
    )
    .await;
    let notice = store
        .shared(async |transaction| {
            let told = work::Notice::Word("The train leaves at nine.");
            work::notice_add(transaction, &AgentId::new("alpha"), told, Some(goal.0)).await
        })
        .await
        .unwrap();
    store
        .shared(async |transaction| {
            let keeper = AgentId::new("alpha");
            work::machine_invite(transaction, "box", &keeper, "code", Duration::from_secs(60))
                .await?;
            // The machine has not polled, so the test writes the runner the sign-in row names, as its poll would.
            let tools = json!({"claude": {}});
            transaction
                .execute(
                    "UPDATE work.machines SET tools = $1 WHERE name = 'box'",
                    &[&tools],
                )
                .await?;
            Ok(())
        })
        .await
        .unwrap();
    // A routine of alpha for the automations rows; yearly, so no slot comes due while the test runs.
    let yearly = routine::set(
        &store,
        &AgentId::new("alpha"),
        "yearly",
        RoutineChange {
            cron: Some("0 0 1 1 *"),
            zone: Some("UTC"),
            prompt: Some("Write down what changed."),
            on: None,
        },
        SystemTime::now().into(),
    )
    .await
    .unwrap()
    .unwrap();
    // A device to pair at `/pair`, whose code the row types as a person might.
    let pairing = store
        .shared(async |transaction| {
            work::pairing_start(transaction, "phone", "ABCDEFGHJK", Duration::from_secs(60)).await
        })
        .await
        .unwrap();
    // The core's whole output goes to files, so the end of the test can search it.
    let output = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("contract-{}", process::id()));
    fs::create_dir_all(&output).unwrap();
    // Its LINA home holds a picture of alpha and one status file.
    let home = output.join("home");
    fs::create_dir_all(home.join("profiles/alpha/assets")).unwrap();
    fs::write(
        home.join("profiles/alpha/assets/avatar.png"),
        b"\x89PNG\r\n\x1a\n a picture",
    )
    .unwrap();
    fs::create_dir_all(home.join("person")).unwrap();
    fs::write(
        home.join("person/avatar.png"),
        b"\x89PNG\r\n\x1a\n a picture",
    )
    .unwrap();
    // A run whose machine is silent, for the person to cancel: its lease is nothing, and the core's hold is 0.
    let (garden, _) = seed::goal(&store, "alpha", "Water the plants").await;
    let water = plan(&store, garden, &[task("Water them", None)]).await[0];
    let silent = store
        .shared(async |transaction| {
            let new = NewRun {
                brief: "water",
                started_by: StartedBy::Plan,
                tool: None,
            };
            let run = work::run_queue(transaction, water, new).await?.unwrap();
            let keeper = AgentId::new("alpha");
            let machine = work::machine_invite(
                transaction,
                "shed",
                &keeper,
                "shed-code",
                Duration::from_secs(60),
            )
            .await?;
            work::run_claim(
                transaction,
                machine,
                &["codex".to_owned()],
                &[],
                Duration::ZERO,
            )
            .await?;
            Ok(run)
        })
        .await
        .unwrap();
    // A run of that task holds one uploaded file.
    let run = store
        .shared(async |transaction| {
            let new = NewRun {
                brief: "book it",
                started_by: StartedBy::Plan,
                tool: None,
            };
            work::run_queue(transaction, book, new).await
        })
        .await
        .unwrap()
        .unwrap();
    let sha256 = lina_core::artifacts::sha256(b"the notes");
    let staged = lina_core::artifacts::blob(&home, run, &sha256);
    fs::create_dir_all(staged.parent().unwrap()).unwrap();
    fs::write(&staged, b"the notes").unwrap();
    store
        .shared(async |transaction| {
            transaction
                .execute(
                    "INSERT INTO work.artifacts (run_id, name, sha256, bytes) VALUES ($1, 'notes.md', $2, 9)",
                    &[&run.0, &sha256.as_slice()],
                )
                .await?;
            Ok(())
        })
        .await
        .unwrap();
    fs::create_dir_all(home.join("status")).unwrap();
    fs::write(
        home.join("status/backup.json"),
        json!({"name": "backup", "ok": true, "line": "done", "at": 1, "stale_after": 60})
            .to_string(),
    )
    .unwrap();
    let forge = desk::forge(&output);
    let large_files = desk::empty_store().await;
    let (stdout, stderr) = (output.join("stdout"), output.join("stderr"));
    // The two talk rows consume a stream each, the agent's and then the goal's; each magpie read after them takes the
    // next reply, the model check two. The run now row queues a turn of alpha's routine, which reads the last stream.
    let stream = || Reply::Stream(vec!["Hello.".into()], None);
    let magpie = Magpie::start(vec![
        stream(),
        stream(),
        quotas(),
        usage(),
        models(),
        models(),
        quotas(),
        stream(),
    ]);
    let child = server::command(&database, &magpie)
        .args(server::owner_args(&output))
        .args([
            "--forge",
            &forge.url,
            "--hold",
            "0",
            "--large-files",
            &large_files,
        ])
        .env("LINA_LARGE_FILES_KEY_ID", "synthetic-key-id")
        .env("LINA_LARGE_FILES_SECRET", "synthetic-secret")
        .env("LINA_HOME", &home)
        .env("LINA_PUSH_VAPID_PRIVATE_KEY", PUSH_KEY)
        .stdout(File::create(&stdout).unwrap())
        .stderr(File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let core = Core::listening(child, &first_line(&stdout));
    // A device's key is any P-256 point, and the core's own public key is one.
    let push_key = get(&core, "push", "GET /push/key", "/push/key")
        .await
        .json();
    let endpoint = "https://fcm.googleapis.com/fcm/send/synthetic";
    let subscription = |endpoint: &str| {
        json!({
            "endpoint": endpoint,
            "keys": {"p256dh": push_key["publicKey"], "auth": "AAAAAAAAAAAAAAAAAAAAAA"},
        })
    };
    let runner = json!({"worker": {"runners": {"codex": {"type": "command", "argv": ["codex"]}}}});

    let rows = [
        Row {
            file: "board",
            operation: "GET /agents",
            succeeds: Call::to("/agents"),
            // It takes no input, so with the token it cannot fail.
            fails: None,
        },
        Row {
            file: "board",
            operation: "PATCH /agents/{agent}",
            succeeds: Call::with("/agents/alpha", json!({"color": "#112233"})),
            fails: Some(Call::with("/agents/nobody", json!({"color": "#112233"}))),
        },
        Row {
            file: "board",
            operation: "GET /usage/agents",
            succeeds: Call::to("/usage/agents"),
            fails: None,
        },
        Row {
            file: "board",
            operation: "GET /devices",
            succeeds: Call::to("/devices"),
            // It takes no input, so with the token it cannot fail.
            fails: None,
        },
        Row {
            file: "board",
            operation: "GET /status/checks",
            succeeds: Call::to("/status/checks"),
            // A file that cannot be read is a row, not a failure.
            fails: None,
        },
        Row {
            file: "board",
            operation: "GET /agents/{agent}/avatar",
            succeeds: Call::to("/agents/alpha/avatar"),
            fails: Some(Call::to("/agents/nobody/avatar")),
        },
        Row {
            file: "board",
            operation: "GET /person/avatar",
            succeeds: Call::to("/person/avatar"),
            fails: None,
        },
        Row {
            file: "push",
            operation: "GET /push/key",
            succeeds: Call::to("/push/key"),
            // It takes no input, so with the token it cannot fail.
            fails: None,
        },
        Row {
            file: "talk",
            operation: "POST /agents/{agent}/talk",
            succeeds: Call::with("/agents/alpha/talk", json!({"message": "Hi."})),
            fails: Some(Call::with("/agents/nobody/talk", json!({"message": "Hi."}))),
        },
        Row {
            file: "talk",
            operation: "GET /agents/{agent}/talk",
            succeeds: Call::to("/agents/alpha/talk"),
            fails: Some(Call::to("/agents/nobody/talk")),
        },
        Row {
            file: "talk",
            operation: "POST /work/items/{item_id}/talk",
            succeeds: Call::with(
                format!("/work/items/{}/talk", goal.0),
                json!({"message": "Hi."}),
            ),
            fails: Some(Call::with(
                format!("/work/items/{NO_ITEM}/talk"),
                json!({"message": "Hi."}),
            )),
        },
        Row {
            file: "talk",
            operation: "GET /work/items/{item_id}/talk",
            succeeds: Call::to(format!("/work/items/{}/talk", goal.0)),
            fails: Some(Call::to(format!("/work/items/{NO_ITEM}/talk"))),
        },
        Row {
            file: "talk",
            operation: "POST /agents/{agent}/talk/stop",
            succeeds: Call::to("/agents/alpha/talk/stop"),
            // It takes any agent and no body, so with the token it cannot fail.
            fails: None,
        },
        Row {
            file: "work",
            operation: "GET /work/items",
            succeeds: Call::to(format!("/work/items?conversation={conversation}")),
            fails: Some(Call::to("/work/items?conversation=not-a-uuid")),
        },
        Row {
            file: "work",
            operation: "GET /work/items/{id}",
            succeeds: Call::to(format!("/work/items/{}", goal.0)),
            fails: Some(Call::to(format!("/work/items/{NO_ITEM}"))),
        },
        Row {
            file: "work",
            operation: "POST /work/items",
            succeeds: Call::with(
                "/work/items",
                json!({"agent": "alpha", "text": "Buy milk", "due": "2026-12-24"}),
            ),
            fails: Some(Call::with(
                "/work/items",
                json!({"agent": "nobody", "text": "Buy milk"}),
            )),
        },
        Row {
            file: "work",
            operation: "POST /work/items/{id}/answer",
            succeeds: Call::with(
                format!("/work/items/{}/answer", open_todo.0),
                json!({"text": "Tuesday"}),
            ),
            fails: Some(Call::with(
                format!("/work/items/{NO_ITEM}/answer"),
                json!({"text": "Tuesday"}),
            )),
        },
        Row {
            file: "work",
            operation: "POST /work/items/{id}/done",
            succeeds: Call::to(format!("/work/items/{}/done", packed.0)),
            // Its task's run has no verdict.
            fails: Some(Call::to(format!("/work/items/{}/done", goal.0))),
        },
        Row {
            file: "work",
            operation: "POST /work/items/{id}/title",
            succeeds: Call::with(
                format!("/work/items/{}/title", packed.0),
                json!({"title": "Bags are packed"}),
            ),
            fails: Some(Call::with(
                format!("/work/items/{NO_ITEM}/title"),
                json!({"title": "A title"}),
            )),
        },
        Row {
            file: "work",
            operation: "POST /work/items/{id}/reopen",
            succeeds: Call::to(format!("/work/items/{}/reopen", reopen.0)),
            fails: Some(Call::to(format!("/work/items/{NO_ITEM}/reopen"))),
        },
        Row {
            file: "work",
            operation: "POST /runs/{run}/cancel",
            succeeds: Call::to(format!("/runs/{}/cancel", silent.0)),
            // The run is queued.
            fails: Some(Call::to(format!("/runs/{}/cancel", run.0))),
        },
        Row {
            file: "work",
            operation: "GET /notices",
            succeeds: Call::to("/notices"),
            fails: Some(Call::to(format!("/notices?before={NO_ITEM}"))),
        },
        Row {
            file: "work",
            operation: "POST /notices/{id}/read",
            succeeds: Call::to(format!("/notices/{}/read", notice.0)),
            fails: Some(Call::to(format!("/notices/{NO_ITEM}/read"))),
        },
        Row {
            file: "work",
            operation: "POST /notices/read",
            succeeds: Call::with("/notices/read", json!({"through": notice.0})),
            fails: Some(Call::with("/notices/read", json!({"through": NO_ITEM}))),
        },
        Row {
            file: "work",
            operation: "GET /reports",
            succeeds: Call::to(format!("/reports?item={}", goal.0)),
            // It takes no input it refuses, so with the token it cannot fail.
            fails: None,
        },
        Row {
            file: "work",
            operation: "GET /reports/{id}",
            succeeds: Call::to("/reports/rep_000000000001"),
            fails: Some(Call::to("/reports/rep_0000000000ff")),
        },
        Row {
            file: "work",
            operation: "GET /runs/{run}/artifacts/{name}",
            succeeds: Call::to(format!("/runs/{}/artifacts/notes.md", run.0)),
            fails: Some(Call::to(format!("/runs/{}/artifacts/none.md", run.0))),
        },
        Row {
            file: "settings",
            operation: "GET /work/settings",
            succeeds: Call::to("/work/settings"),
            fails: None,
        },
        Row {
            file: "settings",
            operation: "GET /work/settings/history",
            succeeds: Call::to("/work/settings/history?limit=5"),
            fails: Some(Call::to("/work/settings/history?limit=0")),
        },
        Row {
            file: "settings",
            operation: "GET /work/settings/history/{rev}",
            succeeds: Call::to("/work/settings/history/r1"),
            fails: Some(Call::to("/work/settings/history/r9")),
        },
        Row {
            file: "settings",
            operation: "POST /work/settings/route",
            succeeds: Call::with(
                "/work/settings/route",
                json!({"labels": ["docs"], "size": "S"}),
            ),
            fails: Some(Call::with(
                "/work/settings/route",
                json!({"labels": "docs"}),
            )),
        },
        Row {
            file: "board",
            operation: "GET /quota",
            succeeds: Call::to("/quota"),
            // It takes no input, and an unreadable magpie is a 200.
            fails: None,
        },
        Row {
            file: "board",
            operation: "GET /usage",
            succeeds: Call::to("/usage?range=30d"),
            fails: Some(Call::to("/usage?range=year")),
        },
        Row {
            file: "board",
            operation: "GET /models/state",
            succeeds: Call::to("/models/state"),
            fails: None,
        },
        Row {
            file: "settings",
            operation: "GET /work/settings/models",
            succeeds: Call::to("/work/settings/models"),
            fails: None,
        },
        Row {
            file: "settings",
            operation: "PATCH /work/settings",
            succeeds: Call::with("/work/settings", runner.clone()).on_newest(),
            // No If-Match.
            fails: Some(Call::with("/work/settings", runner)),
        },
        Row {
            file: "settings",
            operation: "POST /work/settings/rollback",
            succeeds: Call::to("/work/settings/rollback").on_newest(),
            // No If-Match.
            fails: Some(Call::to("/work/settings/rollback")),
        },
        Row {
            file: "settings",
            operation: "GET /pairings",
            succeeds: Call::to("/pairings"),
            // It takes no input, so with the token it cannot fail.
            fails: None,
        },
        Row {
            file: "settings",
            operation: "GET /connections",
            succeeds: Call::to("/connections"),
            // It takes no input, so with the token it cannot fail.
            fails: None,
        },
        Row {
            file: "settings",
            operation: "POST /pairings",
            succeeds: Call::with("/pairings", json!({"name": "laptop"})),
            fails: Some(Call::with("/pairings", json!({"name": " "}))),
        },
        Row {
            file: "settings",
            operation: "POST /pair",
            succeeds: Call::with("/pair", json!({"code": "abcde-fghjk"})).open(),
            // The code is used.
            fails: Some(Call::with("/pair", json!({"code": "abcde-fghjk"})).open()),
        },
        Row {
            file: "settings",
            operation: "POST /pairings/{id}/remove",
            succeeds: Call::to(format!("/pairings/{}/remove", pairing.0)),
            // An id that names no pairing removes nothing, so with the token it cannot fail.
            fails: None,
        },
        // The device is removed by the next row, before any to-do changes, so the sender has nothing to send it.
        Row {
            file: "push",
            operation: "POST /push/subscriptions",
            succeeds: Call::with("/push/subscriptions", subscription(endpoint)),
            fails: Some(Call::with(
                "/push/subscriptions",
                subscription("https://push.example.com/synthetic"),
            )),
        },
        Row {
            file: "push",
            operation: "POST /push/subscriptions/remove",
            succeeds: Call::with("/push/subscriptions/remove", json!({"endpoint": endpoint})),
            fails: Some(Call::with("/push/subscriptions/remove", json!({}))),
        },
        Row {
            file: "board",
            operation: "POST /devices/{name}/restart",
            succeeds: Call::with("/devices/box/restart", json!({"service": "worker"})),
            fails: Some(Call::with(
                "/devices/nowhere/restart",
                json!({"service": "worker"}),
            )),
        },
        Row {
            file: "board",
            operation: "POST /devices/{name}/sign-in",
            succeeds: Call::with("/devices/box/sign-in", json!({"runner": "claude"})),
            fails: Some(Call::with(
                "/devices/box/sign-in",
                json!({"runner": "nothing"}),
            )),
        },
        Row {
            file: "desk",
            operation: "GET /desk/tree",
            succeeds: Call::to("/desk/tree"),
            // It takes no input, so with the token it cannot fail.
            fails: None,
        },
        Row {
            file: "desk",
            operation: "GET /desk/file",
            succeeds: Call::to(format!(
                "/desk/file?repo=inbox&path={}&commit={}",
                desk::PLAN,
                forge.first
            )),
            fails: Some(Call::to("/desk/file?repo=inbox&path=none.md")),
        },
        Row {
            file: "desk",
            operation: "GET /desk/history",
            succeeds: Call::to(format!("/desk/history?repo=inbox&path={}", desk::PLAN)),
            fails: Some(Call::to("/desk/history?repo=inbox&path=none.md")),
        },
        Row {
            file: "desk",
            operation: "GET /desk/diff",
            succeeds: Call::to(format!(
                "/desk/diff?repo=inbox&path={}&from={}&to={}",
                desk::PLAN,
                forge.first,
                forge.second
            )),
            fails: Some(Call::to(format!(
                "/desk/diff?repo=inbox&path={}&from=head&to={}",
                desk::PLAN,
                forge.second
            ))),
        },
        Row {
            file: "desk",
            operation: "GET /desk/lookup",
            // The run's goal names no area, so its file is in the inbox.
            succeeds: Call::to(format!("/desk/lookup?repo=inbox&path={}/notes.md", goal.0)),
            fails: Some(Call::to("/desk/lookup?repo=nowhere&path=notes.md")),
        },
        Row {
            file: "desk",
            operation: "POST /desk/accept",
            succeeds: Call::with(
                "/desk/accept",
                json!({"repo": "inbox", "path": format!("{}/notes.md", goal.0)}),
            ),
            fails: Some(Call::with("/desk/accept", json!({}))),
        },
        Row {
            file: "desk",
            operation: "GET /desk/search",
            succeeds: Call::to("/desk/search?q=train"),
            fails: Some(Call::to("/desk/search?q=")),
        },
        Row {
            file: "desk",
            operation: "PUT /desk/file",
            succeeds: Call::bytes(
                format!("/desk/file?repo=inbox&path={}", desk::PLAN),
                b"Take the bus.\n",
            ),
            fails: Some(Call::bytes(
                "/desk/file?repo=nowhere&path=notes.md",
                b"Take the bus.\n",
            )),
        },
        Row {
            file: "desk",
            operation: "POST /desk/large-file",
            succeeds: Call::with(
                "/desk/large-file?repo=inbox&path=talk.mp4",
                json!({"sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08", "size": 9_000_000}),
            ),
            fails: Some(Call::with(
                "/desk/large-file?repo=inbox&path=talk.mp4",
                json!({"sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08", "size": 9}),
            )),
        },
        Row {
            file: "desk",
            operation: "POST /desk/restore",
            succeeds: Call::with(
                "/desk/restore",
                json!({"repo": "inbox", "path": desk::PLAN, "commit": forge.first}),
            ),
            fails: Some(Call::with("/desk/restore", json!({}))),
        },
        // After the desk lookup, which needs this goal to name no area. The goal is still open.
        Row {
            file: "work",
            operation: "POST /work/items/{id}/area",
            succeeds: Call::with(
                format!("/work/items/{}/area", goal.0),
                json!({"area": "album"}),
            ),
            fails: Some(Call::with(
                format!("/work/items/{NO_ITEM}/area"),
                json!({"area": "album"}),
            )),
        },
        // The routine's rows, the delete last: after it the routine is no automation of alpha.
        Row {
            file: "work",
            operation: "GET /agents/{agent}/automations",
            succeeds: Call::to("/agents/alpha/automations"),
            fails: Some(Call::to("/agents/nobody/automations")),
        },
        Row {
            file: "work",
            operation: "POST /agents/{agent}/automations/{id}/pause",
            succeeds: Call::to(format!("/agents/alpha/automations/{}/pause", yearly.0)),
            // The routine is alpha's, not beta's.
            fails: Some(Call::to(format!(
                "/agents/beta/automations/{}/pause",
                yearly.0
            ))),
        },
        Row {
            file: "work",
            operation: "POST /agents/{agent}/automations/{id}/resume",
            succeeds: Call::to(format!("/agents/alpha/automations/{}/resume", yearly.0)),
            fails: Some(Call::to(format!(
                "/agents/alpha/automations/{NO_ITEM}/resume"
            ))),
        },
        Row {
            file: "work",
            operation: "POST /agents/{agent}/automations/{id}/run",
            succeeds: Call::to(format!("/agents/alpha/automations/{}/run", yearly.0)),
            fails: Some(Call::to(format!("/agents/alpha/automations/{NO_ITEM}/run"))),
        },
        Row {
            file: "work",
            operation: "DELETE /agents/{agent}/automations/{id}",
            succeeds: Call::to(format!("/agents/alpha/automations/{}", yearly.0)),
            fails: Some(Call::to(format!("/agents/alpha/automations/{}", yearly.0))),
        },
    ];

    let named: Vec<(String, String)> = rows
        .iter()
        .map(|row| (row.file, row.operation))
        .chain(
            NOT_YET
                .iter()
                .map(|(file, operation, _)| (*file, *operation)),
        )
        .map(|(file, operation)| (file.to_owned(), operation.to_owned()))
        .collect();
    let unique: BTreeSet<(String, String)> = named.iter().cloned().collect();
    assert_eq!(unique.len(), named.len(), "an operation is named twice");
    assert_eq!(unique, operations());

    let mut answers = Vec::new();
    for row in &rows {
        let method = row.operation.split_once(' ').unwrap().0;
        let calls = [Some(&row.succeeds), row.fails.as_ref()];
        for (succeeds, call) in [true, false].into_iter().zip(calls) {
            let Some(call) = call else { continue };
            let mut request = call.request(&core, method);
            if !call.open {
                let refused = send(call.request(&core, method)).await;
                assert_eq!(refused.status, 401, "{} {}", row.operation, call.path);
                answers.push(refused);
                request = request.header("x-hermes-session-token", TOKEN);
            }
            if call.on_newest {
                // Read as the owner's phone reads: only a caller that may write is given the tag to write on.
                let read = Call::to("/work/settings")
                    .request(&core, "GET")
                    .header("x-hermes-session-token", TOKEN);
                request = request.header("if-match", &send(read).await.headers["etag"]);
            }
            let answer = send(request).await;
            answer.conforms(row.file, row.operation);
            let class = if succeeds { 200..300 } else { 400..500 };
            assert!(
                class.contains(&answer.status),
                "{} {}: {} {}",
                row.operation,
                call.path,
                answer.status,
                answer.body
            );
            if row.operation == "GET /work/items" && succeeds {
                let kinds: BTreeSet<String> = answer.json()["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|item| item["kind"].as_str().unwrap().to_owned())
                    .collect();
                assert_eq!(
                    kinds,
                    BTreeSet::from(["goal", "task", "todo"].map(String::from))
                );
            }
            answers.push(answer);
        }
    }

    // A2: the core held the key, since it called the model with it, and the push key, yet no output, event or answer
    // shows a secret.
    assert!(
        magpie
            .requests()
            .iter()
            .any(|request| request.headers["authorization"] == format!("Bearer {KEY}"))
    );
    drop(core);
    let events: Vec<String> = store
        .shared(async |transaction| {
            let rows = transaction
                .query("SELECT row_to_json(e)::text FROM memory.events e", &[])
                .await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
        .unwrap();
    assert!(!events.is_empty());
    let output = [
        fs::read_to_string(&stdout).unwrap(),
        fs::read_to_string(&stderr).unwrap(),
    ];
    let searched = output
        .into_iter()
        .chain(events)
        .chain(answers.iter().map(Answer::text));
    for text in searched {
        for secret in [TOKEN, KEY, PUSH_KEY] {
            // A fixed message, so a failure does not print the secret it found.
            assert!(
                !text.contains(secret),
                "the token, the model key or the push key is in the core's output, an event or an answer"
            );
        }
    }
}
