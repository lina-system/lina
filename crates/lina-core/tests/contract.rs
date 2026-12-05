//! The client contract the core serves (lina#1365, design on lina#1099): the real `lina-core serve` against a test
//! store and a mock magpie. One test holds every operation of the seven `docs/api/*-client.yaml` files, served or
//! not yet; the others drive the item read's boxes. Every answer is checked against the operation the files declare.

#[path = "contract/desk.rs"]
mod desk;
#[path = "contract/local.rs"]
mod local;
#[path = "contract/no_machine.rs"]
mod no_machine;
use lina_mock_magpie as magpie;
#[path = "contract/magpie.rs"]
mod magpie_reads;
#[path = "contract/notices.rs"]
mod notices;
#[path = "contract/secrets.rs"]
mod secrets;
mod server;
// The crate root looks for a module beside it, so this one names its file.
#[path = "contract/seed.rs"]
mod seed;
#[path = "contract/store.rs"]
mod store;
pub(crate) use seed::goal;
mod support;

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::Path;
use std::process;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt as _;
use lina_core::routine;
use lina_core::store::{AgentId, Store};
use lina_core::work::{
    self, Check, End, EndedBy, GoalId, NewRun, NewTask, NewTodo, OpenedBy, Reading, RoutineChange,
    StartedBy, TaskId, TaskKind, TodoId,
};
use magpie::{Magpie, Reply};
use reqwest::header::HeaderMap;
use reqwest::{Method, RequestBuilder};
use serde_json::{Map, Value, json};
use server::{Core, KEY, OWNER_ADDRESS, TOKEN};
use support::Database;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use uuid::Uuid;

const FILES: [(&str, &str); 7] = [
    (
        "approval",
        include_str!("../../../docs/api/approval-client.yaml"),
    ),
    ("board", include_str!("../../../docs/api/board-client.yaml")),
    ("desk", include_str!("../../../docs/api/desk-client.yaml")),
    ("push", include_str!("../../../docs/api/push-client.yaml")),
    (
        "settings",
        include_str!("../../../docs/api/settings-client.yaml"),
    ),
    ("talk", include_str!("../../../docs/api/talk-client.yaml")),
    ("work", include_str!("../../../docs/api/work-client.yaml")),
];

/// The operations of the seven files the core does not serve yet, each with the issue that brings it.
const NOT_YET: &[(&str, &str, u32)] = &[];

/// A VAPID private key no core uses: 32 bytes of 1 as base64url.
const PUSH_KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE";

/// A uuid no row has.
const NO_ITEM: &str = "00000000-0000-4000-8000-000000000000";

/// Long enough for the core to bind, so a broken build fails instead of hanging.
const WAIT: Duration = Duration::from_secs(10);

/// OpenAPI 3.0 `nullable: true` beside a `type`, as JSON Schema's `type: [t, "null"]`.
fn json_schema(node: &Value) -> Value {
    match node {
        Value::Array(nodes) => nodes.iter().map(json_schema).collect(),
        Value::Object(node) => {
            let mut out: Map<String, Value> = node
                .iter()
                .filter(|(key, _)| *key != "nullable")
                .map(|(key, value)| (key.clone(), json_schema(value)))
                .collect();
            if node.get("nullable") == Some(&json!(true))
                && let Some(kind) = out.get_mut("type")
            {
                *kind = json!([kind.clone(), "null"]);
            }
            Value::Object(out)
        }
        _ => node.clone(),
    }
}

/// One of the seven files by its short name, nullable turned into JSON Schema.
fn contract(file: &str) -> &'static Value {
    static CONTRACTS: OnceLock<Vec<(&str, Value)>> = OnceLock::new();
    let contracts = CONTRACTS.get_or_init(|| {
        FILES
            .iter()
            .map(|(name, text)| {
                let contract: Value = serde_norway::from_str(text).unwrap();
                (*name, json_schema(&contract))
            })
            .collect()
    });
    &contracts
        .iter()
        .find(|(name, _)| *name == file)
        .unwrap_or_else(|| panic!("no contract file {file}"))
        .1
}

/// Every operation of the seven files, as (file, "METHOD /path").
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

/// The response the file declares for this operation and status, a `$ref` into `components.responses` resolved.
fn declared(file: &str, operation: &str, status: u16) -> Option<&'static Value> {
    let contract = contract(file);
    let (method, path) = operation.split_once(' ').unwrap();
    let response =
        contract["paths"][path][method.to_lowercase()]["responses"].get(status.to_string())?;
    Some(match response["$ref"].as_str() {
        Some(reference) => {
            let name = reference.strip_prefix("#/components/responses/").unwrap();
            &contract["components"]["responses"][name]
        }
        None => response,
    })
}

/// The frames of a server-sent event stream, each as `{event, data}`.
fn frames(body: &str) -> Vec<Value> {
    body.split("\n\n")
        .filter(|block| !block.trim().is_empty() && !block.starts_with(':'))
        .map(|block| {
            let field = |name: &str| {
                block
                    .lines()
                    .find_map(|line| line.strip_prefix(name))
                    .unwrap_or_else(|| panic!("no {name:?} in {block:?}"))
            };
            json!({"event": field("event: "), "data": serde_json::from_str::<Value>(field("data: ")).unwrap()})
        })
        .collect()
}

/// One answer of the core, read whole.
struct Answer {
    status: u16,
    headers: HeaderMap,
    body: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }

    /// Its status, headers and body as text, for a search.
    fn text(&self) -> String {
        let headers: String = self
            .headers
            .iter()
            .map(|(name, value)| format!("{name}: {}\n", String::from_utf8_lossy(value.as_bytes())))
            .collect();
        format!("{}\n{headers}\n{}", self.status, self.body)
    }

    /// The status is one the file declares for the operation, and the body is valid against that status's schema.
    fn conforms(&self, file: &str, operation: &str) -> &Self {
        let response = declared(file, operation, self.status).unwrap_or_else(|| {
            panic!(
                "{file}: {operation} declares no {}: {}",
                self.status, self.body
            )
        });
        // A declared status with no content has no body to validate.
        let Some(content) = response.get("content") else {
            return self;
        };
        // A file of the Desk is bytes of its own type.
        if content.get("*/*").is_some() {
            return self;
        }
        let media = self.headers["content-type"].to_str().unwrap();
        let media = media.split(';').next().unwrap().trim();
        let schema = &content
            .get(media)
            .unwrap_or_else(|| panic!("{file}: {operation} {} declares no {media}", self.status))["schema"];
        // A picture or a file is bytes, not JSON, so its declared media type is all there is to check.
        if media.starts_with("image/") || media == "application/octet-stream" {
            return self;
        }
        let instances = match media {
            "text/event-stream" => frames(&self.body),
            _ => vec![self.json()],
        };
        let mut schema = schema.as_object().unwrap().clone();
        schema.insert("components".into(), contract(file)["components"].clone());
        let validator = jsonschema::draft7::new(&Value::Object(schema)).unwrap();
        for instance in instances {
            if let Err(error) = validator.validate(&instance) {
                panic!(
                    "{file}: {operation} {}: {instance} is not valid: {error}",
                    self.status
                );
            }
        }
        self
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn url(core: &Core, path: &str) -> String {
    format!("{}{path}", core.agents.strip_suffix("/agents").unwrap())
}

async fn send(request: RequestBuilder) -> Answer {
    let response = request.send().await.unwrap();
    Answer {
        status: response.status().as_u16(),
        headers: response.headers().clone(),
        body: response.text().await.unwrap(),
    }
}

/// A GET with the token, checked against the operation.
async fn get(core: &Core, file: &str, operation: &str, path: &str) -> Answer {
    let answer = send(
        client()
            .get(url(core, path))
            .header("x-hermes-session-token", TOKEN),
    )
    .await;
    answer.conforms(file, operation);
    answer
}

/// The items of a list read, which answers 200.
async fn items(core: &Core, query: &str) -> Vec<Value> {
    let answer = get(
        core,
        "work",
        "GET /work/items",
        &format!("/work/items{query}"),
    )
    .await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    answer.json()["items"].as_array().unwrap().clone()
}

async fn item(core: &Core, id: Uuid) -> Value {
    let answer = get(
        core,
        "work",
        "GET /work/items/{id}",
        &format!("/work/items/{id}"),
    )
    .await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    answer.json()
}

/// Posts a message and reads the whole turn, which must complete: `done` after `run.completed` means its answer is in
/// the history.
async fn talk(core: &Core, agent: &str, message: &str) {
    let answer = send(
        client()
            .post(url(core, &format!("/agents/{agent}/talk")))
            .header("x-hermes-session-token", TOKEN)
            .json(&json!({"message": message})),
    )
    .await;
    assert_eq!(answer.status, 200);
    answer.conforms("talk", "POST /agents/{agent}/talk");
    let frames = frames(&answer.body);
    let events: Vec<&str> = frames
        .iter()
        .map(|frame| frame["event"].as_str().unwrap())
        .collect();
    assert!(
        events.ends_with(&["run.completed", "done"]),
        "the turn of {agent} did not complete: {frames:?}"
    );
}

/// Posts a message whose turn asks the person, and returns the data of the frame that asks. The turn waits on: a
/// client that left does not stop it.
async fn asked(core: &Core, agent: &str, event: &str) -> Value {
    let mut response = client()
        .post(url(core, &format!("/agents/{agent}/talk")))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Ask me."}))
        .send()
        .await
        .unwrap();
    let mut body = String::new();
    loop {
        // Only the frames that arrived whole.
        let whole = body.rsplit_once("\n\n").map_or("", |(whole, _)| whole);
        if let Some(frame) = frames(whole)
            .into_iter()
            .find(|frame| frame["event"] == event)
        {
            return frame["data"].clone();
        }
        let chunk = response.chunk().await.unwrap();
        let chunk = chunk.unwrap_or_else(|| panic!("the turn of {agent} ended with no {event}"));
        body.push_str(&String::from_utf8_lossy(&chunk));
    }
}

/// alpha and beta, each with a name and a specialty.
fn agents(database: &Database) {
    for (id, name, specialty) in [
        ("alpha", "Alpha", "Keeps the calendar."),
        ("beta", "Beta", "Reviews the code."),
    ] {
        database.lina_core(&[
            "agent",
            "set",
            id,
            "--model",
            "test-model",
            "--display-name",
            name,
            "--specialty",
            specialty,
        ]);
    }
}

async fn store(database: &Database) -> Store {
    Store::connect(&database.app_dsn(), 1).await.unwrap()
}

fn task(title: &str, doer: Option<&str>) -> NewTask {
    NewTask {
        title: title.to_owned(),
        purpose: title.to_owned(),
        done_when: format!("{title} is done"),
        kind: TaskKind::Other {
            doer: doer.map(AgentId::new),
        },
        brief: format!("do {title}"),
        skills: Vec::new(),
        tool: None,
        after: Vec::new(),
        needs: Default::default(),
        secrets: Vec::new(),
    }
}

async fn plan(store: &Store, goal: GoalId, tasks: &[NewTask]) -> Vec<TaskId> {
    store
        .shared(async |transaction| work::plan_change(transaction, goal, tasks, &[]).await)
        .await
        .unwrap()
}

/// An open to-do on the person, kept by `keeper`.
async fn todo(store: &Store, keeper: &str, goal: Option<GoalId>, what: &str) -> TodoId {
    ask(store, keeper, goal, what, "", &[], "").await
}

/// An open to-do that offers `options` and recommends one of them, or none when `recommend` is empty.
async fn ask(
    store: &Store,
    keeper: &str,
    goal: Option<GoalId>,
    what: &str,
    why: &str,
    options: &[&str],
    recommend: &str,
) -> TodoId {
    let options: Vec<String> = options.iter().map(|option| (*option).to_owned()).collect();
    let new = NewTodo {
        goal,
        task: None,
        what,
        why,
        recommend,
        material: "",
        once_key: None,
        options: &options,
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    store
        .shared(async |transaction| work::todo_open(transaction, &AgentId::new(keeper), new).await)
        .await
        .unwrap()
        .unwrap()
}

/// The goal's state, detail and time as `work::stand` reads them, in the item's words.
async fn stand(store: &Store, goal: GoalId) -> Value {
    let stand = store
        .shared(async |transaction| work::stand(transaction, goal).await)
        .await
        .unwrap()
        .unwrap();
    let state = match stand.reading {
        Reading::NotStarted => "not_started",
        Reading::Running => "running",
        Reading::Waiting => "waiting",
        Reading::Stopped => "stopped",
        Reading::Stuck => "stuck",
        Reading::Done => "done",
    };
    let since = stand.since.duration_since(UNIX_EPOCH).unwrap().as_secs();
    json!({"state": state, "detail": stand.detail, "since": since})
}

fn ids(items: &[Value]) -> Vec<&str> {
    items
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect()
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
    store::report(
        &store,
        "alpha",
        "rep_000000000001",
        Some(goal.0),
        false,
        &[("Trip", "The plan.", "Take the train.")],
    )
    .await;
    store::revisions(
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
    let (garden, _) = crate::goal(&store, "alpha", "Water the plants").await;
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
    // beta's turn asks for approval and gamma's asks a question, through the probe tool of the test builds; each waits
    // until its row answers it. The two talk rows consume a stream each, the agent's and then the goal's; each magpie
    // read after them takes the next reply, the model check two. The question rows come last: an answered turn goes
    // back to the model, for one of the two streams at the end.
    database.lina_core(&["agent", "set", "gamma", "--model", "test-model"]);
    let log = output.join("probe");
    let probe = |id: &str, question: Value| {
        let mut arguments = question;
        arguments["log"] = json!(log);
        Reply::Calls(vec![(id.into(), "probe".into(), arguments)])
    };
    let stream = || Reply::Stream(vec!["Hello.".into()], None);
    let magpie = Magpie::start(vec![
        probe("call_approval", json!({"approve": "Send the report."})),
        probe(
            "call_clarify",
            json!({"ask": "Which day suits you?", "choices": ["Friday", "Monday"]}),
        ),
        stream(),
        stream(),
        magpie_reads::quotas(),
        magpie_reads::usage(),
        magpie_reads::models(),
        magpie_reads::models(),
        magpie_reads::quotas(),
        stream(),
        stream(),
        // The run now row queues a turn of alpha's routine, which reads one of the last streams.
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
        .env("LINA_CORE_PROBE", "1")
        .env("LINA_LARGE_FILES_KEY_ID", "synthetic-key-id")
        .env("LINA_LARGE_FILES_SECRET", "synthetic-secret")
        .env("LINA_HOME", &home)
        .env("LINA_PUSH_VAPID_PRIVATE_KEY", PUSH_KEY)
        .stdout(File::create(&stdout).unwrap())
        .stderr(File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let core = Core::listening(child, &first_line(&stdout));
    let approval = asked(&core, "beta", "approval.request").await;
    let decision = json!({"decision": "approve", "content_version": approval["content_version"]});
    let clarify = asked(&core, "gamma", "clarify.request").await;
    let answer = json!({"answer": "Friday"});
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
            file: "approval",
            operation: "GET /approvals",
            succeeds: Call::to("/approvals"),
            // It takes no input, so with the token it cannot fail.
            fails: None,
        },
        Row {
            file: "approval",
            operation: "POST /approvals/{request_id}",
            succeeds: Call::with(
                format!("/approvals/{}", approval["request_id"].as_str().unwrap()),
                decision.clone(),
            ),
            fails: Some(Call::with("/approvals/nothing", decision)),
        },
        Row {
            file: "approval",
            operation: "POST /clarify/{request_id}",
            succeeds: Call::with(
                format!("/clarify/{}", clarify["request_id"].as_str().unwrap()),
                answer.clone(),
            ),
            fails: Some(Call::with("/clarify/nothing", answer)),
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

#[tokio::test]
async fn a_goal_and_its_tasks_read_as_items_and_an_unchanged_read_is_304() {
    let database = support::database("contract_goal_items");
    agents(&database);
    let store = store(&database).await;
    let (goal, conversation) = goal(&store, "alpha", "Plan the trip").await;
    let tasks = plan(
        &store,
        goal,
        &[task("Book the train", None), task("Book the hotel", None)],
    )
    .await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let path = format!("/work/items?conversation={conversation}");
    let read = get(&core, "work", "GET /work/items", &path).await;
    assert_eq!(read.status, 200);
    let items = read.json()["items"].as_array().unwrap().clone();
    let expected: Vec<String> = [goal.0]
        .into_iter()
        .chain(tasks.iter().map(|task| task.0))
        .map(|id| id.to_string())
        .collect();
    assert_eq!(ids(&items), expected);
    let read_goal = &items[0];
    assert_eq!(
        json!({"state": read_goal["state"], "detail": read_goal["detail"], "since": read_goal["since"]}),
        stand(&store, goal).await
    );
    for (item, title) in items[1..].iter().zip(["Book the train", "Book the hotel"]) {
        assert_eq!(item["task"]["done_when"], format!("{title} is done"));
    }

    let etag = read.headers["etag"].to_str().unwrap();
    let again = send(
        client()
            .get(url(&core, &path))
            .header("x-hermes-session-token", TOKEN)
            .header("if-none-match", etag),
    )
    .await;
    again.conforms("work", "GET /work/items");
    assert_eq!(again.status, 304);
    assert_eq!(again.body, "");
}

fn goal_missing_the_counts_fails(item: &Value) {
    let mut broken = item.clone();
    let goal = broken.get_mut("goal").unwrap().as_object_mut().unwrap();
    assert!(goal.remove("tasks_verified").is_some());
    assert!(goal.remove("tasks_planned").is_some());
    let response = declared("work", "GET /work/items/{id}", 200).unwrap();
    let schema = &response["content"]["application/json"]["schema"];
    let mut schema = schema.as_object().unwrap().clone();
    schema.insert("components".into(), contract("work")["components"].clone());
    let validator = jsonschema::draft7::new(&Value::Object(schema)).unwrap();
    assert!(validator.validate(&broken).is_err());
}

fn counts(item: &Value) -> (Option<i64>, Option<i64>) {
    (
        item["goal"]["tasks_verified"].as_i64(),
        item["goal"]["tasks_planned"].as_i64(),
    )
}

#[tokio::test]
async fn a_goal_item_counts_tasks_proven_out_of_those_not_dropped() {
    let database = support::database("contract_goal_ring");
    agents(&database);
    let store = store(&database).await;
    let (goal, conversation) = goal(&store, "alpha", "Plan the trip").await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let lease = Duration::from_secs(600);
    let read = async |verified: Option<i64>, planned: Option<i64>| {
        let one = item(&core, goal.0).await;
        let listed = items(&core, &format!("?conversation={conversation}")).await;
        let from_list = listed.iter().find(|row| row["id"] == one["id"]).unwrap();
        assert_eq!(counts(&one), (verified, planned));
        assert_eq!(counts(from_list), (verified, planned));
        one
    };

    goal_missing_the_counts_fails(&read(None, None).await);
    let tasks = plan(
        &store,
        goal,
        &[
            task("Book the train", None),
            task("Book the hotel", None),
            task("Pack the bag", None),
        ],
    )
    .await;
    read(Some(0), Some(3)).await;

    store
        .shared(async |transaction| {
            let new = NewRun {
                brief: "go",
                started_by: StartedBy::Plan,
                tool: None,
            };
            let queued = work::run_queue(transaction, tasks[0], new).await?.unwrap();
            let machine =
                work::machine_invite(transaction, "box", &AgentId::new("alpha"), "box", lease)
                    .await?;
            let tools = vec!["codex".to_owned()];
            let claimed = work::run_claim(transaction, machine, &tools, &[], lease)
                .await?
                .unwrap();
            assert_eq!(claimed.run, queued);
            let end = End {
                cause: "exit",
                exit_code: Some(0),
                result: Some("done"),
                head: None,
            };
            assert!(work::run_end(transaction, claimed.run, claimed.claim, end).await?);
            assert!(work::run_check(transaction, claimed.run, Check::Proven).await?);
            Ok(())
        })
        .await
        .unwrap();
    read(Some(1), Some(3)).await;

    store
        .shared(async |transaction| {
            work::plan_change(transaction, goal, &[], &[(tasks[1], "not needed")]).await
        })
        .await
        .unwrap();
    read(Some(1), Some(2)).await;
}

#[tokio::test]
async fn each_agent_s_goal_shows_in_the_list_and_each_history_holds_only_its_own_talk() {
    let database = support::database("contract_two_agents");
    agents(&database);
    let store = store(&database).await;
    let (alpha_goal, _) = goal(&store, "alpha", "Plan the trip").await;
    let (beta_goal, _) = goal(&store, "beta", "Review the code").await;
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["Alpha here.".into()], None),
        Reply::Stream(vec!["Beta here.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let goals: Vec<(Value, Value)> = items(&core, "")
        .await
        .into_iter()
        .filter(|item| item["kind"] == "goal")
        .map(|item| (item["id"].clone(), item["agent"].clone()))
        .collect();
    assert_eq!(
        goals,
        [
            (json!(alpha_goal.0.to_string()), json!("alpha")),
            (json!(beta_goal.0.to_string()), json!("beta")),
        ]
    );

    talk(&core, "alpha", "Hi, Alpha.").await;
    talk(&core, "beta", "Hi, Beta.").await;
    for (agent, said, reply) in [
        ("alpha", "Hi, Alpha.", "Alpha here."),
        ("beta", "Hi, Beta.", "Beta here."),
    ] {
        let path = format!("/agents/{agent}/talk");
        let history = get(&core, "talk", "GET /agents/{agent}/talk", &path).await;
        assert_eq!(history.status, 200);
        let messages = history.json()["messages"].as_array().unwrap().clone();
        assert_eq!(messages.len(), 2, "{agent}: {messages:?}");
        assert_eq!(messages[0]["role"], "user");
        assert!(
            messages[0]["content"].as_str().unwrap().ends_with(said),
            "{agent}: {messages:?}"
        );
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"], reply);
    }
}

#[tokio::test]
async fn the_agents_read_lists_each_agent_with_its_name_and_specialty() {
    let database = support::database("contract_agents");
    agents(&database);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let answer = get(&core, "board", "GET /agents", "/agents").await;

    assert_eq!(answer.status, 200);
    assert_eq!(
        answer.json(),
        json!({"agents": [
            {"id": "alpha", "name": "Alpha", "specialty": "Keeps the calendar.", "model": "test-model", "reasoning_effort": "medium", "color": null},
            {"id": "beta", "name": "Beta", "specialty": "Reviews the code.", "model": "test-model", "reasoning_effort": "medium", "color": null},
        ]})
    );
}

#[tokio::test]
async fn the_agents_read_gives_the_model_and_the_effort_and_null_when_no_model_is_set() {
    let database = support::database("contract_agents_model");
    database.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "picky",
        "--reasoning-effort",
        "high",
        "--display-name",
        "Alpha",
        "--specialty",
        "Keeps the calendar.",
    ]);
    database.lina_core(&[
        "agent",
        "set",
        "beta",
        "--display-name",
        "Beta",
        "--specialty",
        "Reviews the code.",
    ]);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let answer = get(&core, "board", "GET /agents", "/agents").await;

    assert_eq!(answer.status, 200);
    assert_eq!(
        answer.json(),
        json!({"agents": [
            {"id": "alpha", "name": "Alpha", "specialty": "Keeps the calendar.", "model": "picky", "reasoning_effort": "high", "color": null},
            {"id": "beta", "name": "Beta", "specialty": "Reviews the code.", "model": null, "reasoning_effort": null, "color": null},
        ]})
    );
}

/// 2030-01-01T00:00:00Z, later than a message stored while this test runs.
const ON_ITS_OWN: f64 = 1_893_456_000.0;

fn listed<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["id"] == id)
        .unwrap()
}

async fn assistant_at(store: &Store, agent: &str, conversation: &str, uid: &str, at: &str) {
    let id = AgentId::new(agent);
    store
        .scoped(&id, async |transaction| {
            transaction
                .execute(
                    "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, role,
                                                  scope, content, content_sha256, ts)
                     VALUES ($1, 'agent', $2, $3, $3, 'assistant', 'agent', 'On my own.',
                             encode(sha256(convert_to('On my own.', 'UTF8')), 'hex'), $4::text::timestamptz)",
                    &[&uid, &agent, &conversation, &at],
                )
                .await?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn the_agents_read_gives_each_conversation_s_last_message_time() {
    let database = support::database("contract_agents_last_message");
    agents(&database);
    let store = store(&database).await;
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Alpha here.".into()], None)]);
    let core = Core::start(&database, &magpie);

    talk(&core, "alpha", "Hi, Alpha.").await;
    let history = get(
        &core,
        "talk",
        "GET /agents/{agent}/talk",
        "/agents/alpha/talk",
    )
    .await;
    let messages = history.json()["messages"].as_array().unwrap().clone();
    let user_at = messages
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap()["timestamp"]
        .as_f64()
        .unwrap();
    let agent_at = messages
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap()["timestamp"]
        .as_f64()
        .unwrap();
    assert!(agent_at > user_at);

    let answer = get(&core, "board", "GET /agents", "/agents").await;
    assert_eq!(answer.status, 200);
    let body = answer.json();
    assert_eq!(
        listed(&body, "alpha")["last_message_at"].as_f64(),
        Some(agent_at)
    );
    assert!(listed(&body, "beta").get("last_message_at").is_none());

    let app: String = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT conversation_id::text FROM memory.conversations
                     WHERE agent_id = 'alpha' AND kind = 'app'",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assistant_at(
        &store,
        "alpha",
        &app,
        "agent:alpha:on-its-own",
        "2030-01-01 00:00:00+00",
    )
    .await;

    let answer = get(&core, "board", "GET /agents", "/agents").await;
    let body = answer.json();
    assert_eq!(
        listed(&body, "alpha")["last_message_at"].as_f64(),
        Some(ON_ITS_OWN)
    );
    assert!(listed(&body, "beta").get("last_message_at").is_none());

    let (_, goal_conversation) = goal(&store, "alpha", "Plan the trip").await;
    assistant_at(
        &store,
        "alpha",
        &goal_conversation.to_string(),
        "agent:alpha:in-a-goal",
        "2031-01-01 00:00:00+00",
    )
    .await;

    let answer = get(&core, "board", "GET /agents", "/agents").await;
    assert_eq!(
        listed(&answer.json(), "alpha")["last_message_at"].as_f64(),
        Some(ON_ITS_OWN)
    );
}

#[tokio::test]
async fn a_task_handed_to_another_agent_shows_its_agent_and_its_doer() {
    let database = support::database("contract_doer");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Ship the release").await;
    let [handed] = plan(&store, goal, &[task("Review the diff", Some("beta"))])
        .await
        .try_into()
        .unwrap();
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let read = item(&core, handed.0).await;

    assert_eq!(read["kind"], "task");
    assert_eq!(read["agent"], "alpha");
    assert_eq!(read["doer"], "beta");
}

#[tokio::test]
async fn a_task_reads_the_to_do_it_waits_for_and_the_time_of_that_to_do() {
    let database = support::database("contract_task_since");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Plan the trip").await;
    let [planned] = plan(&store, goal, &[task("Book the train", None)])
        .await
        .try_into()
        .unwrap();
    // The task was planned an hour ago, so the time of the to-do is not the task's own.
    store
        .shared(async |transaction| {
            Ok(transaction
                .execute(
                    "UPDATE work.tasks SET state_at = state_at - interval '1 hour' WHERE task_id = $1",
                    &[&planned.0],
                )
                .await?)
        })
        .await
        .unwrap();
    let new = NewTodo {
        goal: None,
        task: Some(planned),
        what: "Which class?",
        why: "",
        recommend: "",
        material: "",
        once_key: None,
        options: &[],
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    let asked = store
        .shared(async |transaction| work::todo_open(transaction, &AgentId::new("alpha"), new).await)
        .await
        .unwrap()
        .unwrap();
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let read = item(&core, planned.0).await;

    assert_eq!(read["state"], "waiting");
    assert_eq!(read["detail"], json!(["Which class?"]));
    assert_eq!(read["since"], item(&core, asked.0).await["since"]);
}

#[tokio::test]
async fn the_person_s_list_holds_each_agent_s_open_to_do_under_its_agent() {
    let database = support::database("contract_person");
    agents(&database);
    let store = store(&database).await;
    let alpha_todo = todo(&store, "alpha", None, "Sign the lease.").await;
    let beta_todo = todo(&store, "beta", None, "Approve the budget.").await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let held: Vec<(Value, Value, Value)> = items(&core, "?on_person=true")
        .await
        .into_iter()
        .map(|item| {
            (
                item["id"].clone(),
                item["agent"].clone(),
                item["on_person"].clone(),
            )
        })
        .collect();

    assert_eq!(
        held,
        [
            (json!(alpha_todo.0.to_string()), json!("alpha"), json!(true)),
            (json!(beta_todo.0.to_string()), json!("beta"), json!(true)),
        ]
    );
}

#[tokio::test]
async fn at_each_moment_of_a_goal_the_item_reads_its_state_what_it_waits_for_and_its_line() {
    let database = support::database("contract_moments");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Plan the trip").await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let line = async |line: &str| {
        let written = store
            .shared(async |transaction| work::line_set(transaction, goal.0, line).await)
            .await
            .unwrap();
        assert!(written);
    };
    let read = async |state: &str, line: &str| {
        let read = item(&core, goal.0).await;
        let stand = stand(&store, goal).await;
        assert_eq!(stand["state"], state);
        assert_eq!(read["state"], stand["state"]);
        assert_eq!(read["detail"], stand["detail"]);
        assert_eq!(read["line"], line);
        read
    };

    line("Working out a plan.").await;
    read("running", "Working out a plan.").await;

    plan(&store, goal, &[task("Book the train", None)]).await;
    todo(&store, "alpha", Some(goal), "Which day suits you?").await;
    line("Waiting on the day.").await;
    let waiting = read("waiting", "Waiting on the day.").await;
    assert_ne!(waiting["detail"], json!([]));

    store
        .shared(async |transaction| work::goal_stop(transaction, goal, "The trip is off.").await)
        .await
        .unwrap();
    line("Stopped as asked.").await;
    let stopped = read("stopped", "Stopped as asked.").await;
    assert_eq!(stopped["detail"], json!(["The trip is off."]));
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A POST with the token, checked against the operation.
async fn post(core: &Core, file: &str, operation: &str, path: &str, body: Value) -> Answer {
    let answer = send(
        client()
            .post(url(core, path))
            .header("x-hermes-session-token", TOKEN)
            .json(&body),
    )
    .await;
    answer.conforms(file, operation);
    answer
}

/// Adds an item for alpha and returns it.
async fn add(core: &Core, text: &str) -> Value {
    let answer = post(
        core,
        "work",
        "POST /work/items",
        "/work/items",
        json!({"agent": "alpha", "text": text}),
    )
    .await;
    assert_eq!(answer.status, 201, "{}", answer.body);
    answer.json()
}

async fn answer(core: &Core, id: impl std::fmt::Display, body: Value) -> Answer {
    post(
        core,
        "work",
        "POST /work/items/{id}/answer",
        &format!("/work/items/{id}/answer"),
        body,
    )
    .await
}

/// The ids of the items an answer returns.
fn answered(answer: &Answer) -> Vec<String> {
    answer.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect()
}

/// Opens the events socket with the token in its header.
async fn connect(core: &Core, since: Option<&str>) -> Socket {
    let query = since.map_or(String::new(), |since| format!("?since={since}"));
    let base = core.agents.strip_suffix("/agents").unwrap();
    let address = format!("ws{}/events{query}", base.strip_prefix("http").unwrap());
    let mut request = address.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("x-hermes-session-token", HeaderValue::from_static(TOKEN));
    let (socket, _) = timeout(WAIT, connect_async(request))
        .await
        .expect("no handshake answer")
        .unwrap();
    socket
}

/// The next message of the socket.
async fn next(socket: &mut Socket) -> Value {
    loop {
        let message = timeout(WAIT, socket.next())
            .await
            .expect("no message")
            .expect("the socket ended")
            .unwrap();
        if let Message::Text(text) = message {
            return serde_json::from_str(text.as_str()).unwrap();
        }
    }
}

/// The next batch that holds a change; an idle socket sends an empty batch at its cursor at any time.
async fn next_change(socket: &mut Socket) -> Value {
    loop {
        let message = next(socket).await;
        assert!(message.get("resync").is_none(), "{message}");
        if message["events"] != json!([]) {
            return message;
        }
    }
}

/// The events of a batch without their time.
fn changes(batch: &Value) -> Vec<Value> {
    batch["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| {
            let mut event = event.clone();
            event.as_object_mut().unwrap().remove("at");
            event
        })
        .collect()
}

/// The `work` event of a to-do.
fn todo_event(id: impl std::fmt::Display) -> Value {
    json!({"source": "work", "kind": "todo", "id": id.to_string()})
}

/// How many rows of `memory.events` the store holds after `cursor`.
async fn events_after(store: &Store, cursor: i64) -> usize {
    store.events_after(cursor).await.unwrap().len()
}

#[tokio::test]
async fn an_added_item_and_its_answer_each_reach_an_open_socket_once_and_a_reconnect_gets_the_missed_ones_in_order()
 {
    let database = support::database("contract_write_events");
    agents(&database);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let mut socket = connect(&core, None).await;
    assert_eq!(next(&mut socket).await["events"], json!([]));

    let added = add(&core, "Buy milk").await["id"].clone();
    let batch = next_change(&mut socket).await;
    assert_eq!(changes(&batch), [todo_event(added.as_str().unwrap())]);

    answer(&core, added.as_str().unwrap(), json!({"text": ""})).await;
    let batch = next_change(&mut socket).await;
    assert_eq!(changes(&batch), [todo_event(added.as_str().unwrap())]);
    drop(socket);

    let first = add(&core, "Call the bank").await["id"].clone();
    let second = add(&core, "Book the train").await["id"].clone();
    let mut missed = connect(&core, batch["cursor"].as_str()).await;
    let replayed = next_change(&mut missed).await;
    assert_eq!(
        changes(&replayed),
        [
            todo_event(first.as_str().unwrap()),
            todo_event(second.as_str().unwrap())
        ]
    );
}

#[tokio::test]
async fn one_added_item_is_one_new_event_that_a_socket_at_the_old_cursor_gets_and_the_person_s_list_shows()
 {
    let database = support::database("contract_write_cursor");
    agents(&database);
    let store = store(&database).await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let cursor = store.last_event().await.unwrap();

    let added = add(&core, "Buy milk").await["id"].clone();

    assert_eq!(events_after(&store, cursor).await, 1);
    let mut socket = connect(&core, Some(&cursor.to_string())).await;
    assert_eq!(
        changes(&next_change(&mut socket).await),
        [todo_event(added.as_str().unwrap())]
    );
    let held = items(&core, "?on_person=true").await;
    assert_eq!(ids(&held), [added.as_str().unwrap()]);
}

#[tokio::test]
async fn each_write_path_appends_one_event_for_each_to_do_it_changes() {
    let database = support::database("contract_write_counts");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Plan the trip").await;
    let colours = ask(
        &store,
        "alpha",
        Some(goal),
        "Which colour?",
        "",
        &["Red", "Blue"],
        "Red",
    )
    .await;
    let sizes = ask(
        &store,
        "alpha",
        Some(goal),
        "Which size?",
        "",
        &["Small", "Large"],
        "Large",
    )
    .await;
    let day = todo(&store, "alpha", None, "Which day?").await;
    let note = ask(&store, "alpha", None, "Pick one.", "", &["A", "B"], "").await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let mut cursor = store.last_event().await.unwrap();
    let mut appended = async || {
        let after = events_after(&store, cursor).await;
        cursor = store.last_event().await.unwrap();
        after
    };

    add(&core, "Buy milk").await;
    assert_eq!(appended().await, 1);

    answer(&core, note.0, json!({"option": "B"})).await;
    assert_eq!(appended().await, 1);

    answer(&core, day.0, json!({"text": "Tuesday"})).await;
    assert_eq!(appended().await, 1);

    let rest = answer(&core, colours.0, json!({"rest": "as_recommended"})).await;
    assert_eq!(
        answered(&rest),
        [colours.0.to_string(), sizes.0.to_string()]
    );
    // Each of the two also records a decision of the goal, with the goal's event.
    assert_eq!(appended().await, 4);
}

#[tokio::test]
async fn each_to_do_the_person_s_answer_ends_is_one_decision_of_the_person_on_its_goal() {
    let database = support::database("contract_write_decisions");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Plan the trip").await;
    let day = todo(&store, "alpha", Some(goal), "Which day?").await;
    let colours = ask(&store, "alpha", Some(goal), "Which colour?", "", &[], "Red").await;
    let sizes = ask(&store, "alpha", Some(goal), "Which size?", "", &[], "Large").await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let decision = |sentence: &str| json!({"sentence": sentence, "data": null, "origin": "person", "tier": null});

    let first = answer(&core, day.0, json!({"text": "Tuesday"})).await;
    assert_eq!(first.status, 200, "{}", first.body);
    let read = item(&core, goal.0).await;
    assert_eq!(
        read["goal"]["decisions"],
        json!([decision("Which day? -> Tuesday")])
    );

    let rest = answer(&core, colours.0, json!({"rest": "as_recommended"})).await;
    assert_eq!(rest.status, 200, "{}", rest.body);
    let read = item(&core, goal.0).await;
    assert_eq!(
        read["goal"]["decisions"],
        json!([
            decision("Which day? -> Tuesday"),
            decision("Which colour? -> Red"),
            decision("Which size? -> Large"),
        ])
    );
    assert_eq!(
        read["goal"]["decided"],
        json!([
            "Which day? -> Tuesday",
            "Which colour? -> Red",
            "Which size? -> Large"
        ])
    );
    let named: Vec<Uuid> = store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT todo_id FROM work.decisions WHERE goal_id = $1 ORDER BY decision_id",
                    &[&goal.0],
                )
                .await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
        .unwrap();
    assert_eq!(named, [day.0, colours.0, sizes.0]);
}

#[tokio::test]
async fn a_to_do_the_person_adds_reads_as_opened_by_the_person_with_no_recommendation() {
    let database = support::database("contract_write_opened_by");
    agents(&database);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let added = add(&core, "Buy milk").await;

    assert_eq!(added["todo"]["opened_by"], "person");
    assert!(added["todo"].get("recommend").is_none(), "{added}");
}

#[tokio::test]
async fn an_answered_to_do_reads_as_done_with_the_answer_and_the_person_as_who_answered() {
    let database = support::database("contract_write_answered");
    agents(&database);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let added = add(&core, "Buy milk").await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(item(&core, added.parse().unwrap()).await["on_person"], true);

    let done = answer(&core, &added, json!({"text": "Tuesday"})).await;

    assert_eq!(done.status, 200, "{}", done.body);
    let read = item(&core, added.parse().unwrap()).await;
    assert_eq!(read["state"], "done");
    assert_eq!(read["todo"]["answer"], "Tuesday");
    assert_eq!(read["todo"]["answered_by"], "person");
    assert_eq!(read["on_person"], false);
}

#[tokio::test]
async fn a_to_do_shows_its_options_and_each_answer_is_one_of_them_or_the_rest_as_recommended() {
    let database = support::database("contract_write_options");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Plan the trip").await;
    let reason = "A night train costs less.";
    let train = ask(
        &store,
        "alpha",
        Some(goal),
        "How do we travel?",
        reason,
        &["Train", "Plane"],
        "Train",
    )
    .await;
    let hotel = ask(
        &store,
        "alpha",
        Some(goal),
        "Which hotel?",
        "",
        &["Inn", "Resort"],
        "Inn",
    )
    .await;
    let visa = ask(
        &store,
        "alpha",
        Some(goal),
        "Which visa?",
        "",
        &["Tourist", "Work"],
        "",
    )
    .await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let read = item(&core, train.0).await;
    assert_eq!(read["todo"]["options"], json!(["Train", "Plane"]));
    assert_eq!(read["todo"]["recommend"], "Train");
    assert_eq!(read["todo"]["reason"], reason);

    let unknown = answer(&core, train.0, json!({"option": "nope"})).await;
    assert_eq!(
        (unknown.status, unknown.json()["error"]["code"].clone()),
        (400, json!("not_an_option"))
    );
    let bare = answer(&core, visa.0, json!({"rest": "as_recommended"})).await;
    assert_eq!(
        (bare.status, bare.json()["error"]["code"].clone()),
        (400, json!("no_recommendation"))
    );

    for body in [
        json!({"text": null, "rest": "as_recommended"}),
        json!({"rest": "as_recommended", "author": "alpha"}),
        json!({"rest": "later"}),
        json!({}),
    ] {
        let refused = answer(&core, hotel.0, body.clone()).await;
        assert_eq!(
            (refused.status, refused.json()["error"]["code"].clone()),
            (400, json!("invalid_answer")),
            "{body}"
        );
    }
    assert_eq!(item(&core, hotel.0).await["state"], "waiting");

    let first = answer(&core, train.0, json!({"option": "Plane"})).await;
    assert_eq!(
        (first.status, answered(&first)),
        (200, vec![train.0.to_string()])
    );
    let rest = answer(&core, hotel.0, json!({"rest": "as_recommended"})).await;
    assert_eq!(
        (rest.status, answered(&rest)),
        (200, vec![hotel.0.to_string()])
    );

    assert_eq!(item(&core, train.0).await["todo"]["answer"], "Plane");
    assert_eq!(item(&core, hotel.0).await["todo"]["answer"], "Inn");
    assert_eq!(item(&core, visa.0).await["state"], "waiting");
    let again = answer(&core, train.0, json!({"option": "Train"})).await;
    assert_eq!(
        (again.status, again.json()["error"]["code"].clone()),
        (409, json!("not_open"))
    );
}

#[tokio::test]
async fn a_to_do_the_agent_opens_as_a_judgement_reads_as_one_and_the_person_s_own_does_not() {
    let database = support::database("contract_write_judgement");
    agents(&database);
    let arguments = json!({"what": "Pay the deposit?", "why": "The hall waits on it.", "recommend": "Pay it.",
        "judgement": true});
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![("call_todo".into(), "todo_open".into(), arguments)]),
        Reply::Stream(vec!["Asked.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    talk(&core, "alpha", "Book the hall.").await;
    let added = add(&core, "Buy milk").await;

    assert_eq!(added["todo"]["judgement"], false);
    let listed = get(
        &core,
        "work",
        "GET /work/items",
        "/work/items?on_person=true",
    )
    .await
    .json();
    let opened = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["title"] == "Pay the deposit?")
        .unwrap();
    let id = opened["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(item(&core, id).await["todo"]["judgement"], true);
}

#[tokio::test]
async fn rest_never_ends_a_judgement_and_the_person_s_answer_to_one_is_a_tier_3_decision() {
    let database = support::database("contract_write_judgement_rest");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Plan the trip").await;
    let new = NewTodo {
        goal: Some(goal),
        task: None,
        what: "Pay the deposit?",
        why: "",
        recommend: "Pay",
        material: "",
        once_key: None,
        options: &[],
        due: None,
        judgement: true,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    let deposit = store
        .shared(async |transaction| work::todo_open(transaction, &AgentId::new("alpha"), new).await)
        .await
        .unwrap()
        .unwrap();
    let colours = ask(&store, "alpha", Some(goal), "Which colour?", "", &[], "Red").await;
    let sizes = ask(&store, "alpha", Some(goal), "Which size?", "", &[], "Large").await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let refused = answer(&core, deposit.0, json!({"rest": "as_recommended"})).await;
    assert_eq!(
        (refused.status, refused.json()["error"]["code"].clone()),
        (400, json!("judgement"))
    );
    assert_eq!(item(&core, deposit.0).await["state"], "waiting");

    let rest = answer(&core, colours.0, json!({"rest": "as_recommended"})).await;
    assert_eq!(
        (rest.status, answered(&rest)),
        (200, vec![colours.0.to_string(), sizes.0.to_string()])
    );
    assert_eq!(item(&core, deposit.0).await["state"], "waiting");

    let own = answer(&core, deposit.0, json!({"text": "Hold it."})).await;
    assert_eq!(own.status, 200, "{}", own.body);
    assert_eq!(
        item(&core, goal.0).await["goal"]["decisions"][2],
        json!({"sentence": "Pay the deposit? -> Hold it.", "data": null, "origin": "person", "tier": 3})
    );
}

#[tokio::test]
async fn a_revised_to_do_keeps_its_id_and_card_one_event_arrives_and_a_new_option_ends_it() {
    let database = support::database("contract_write_revise");
    agents(&database);
    let store = store(&database).await;
    let magpie = Magpie::start(vec![Reply::Stream(
        vec!["One.\n[next]\nTwo.\n[next]\nThree.".into()],
        None,
    )]);
    let core = Core::start(&database, &magpie);

    talk(&core, "alpha", "Tell me three things.").await;
    let history = get(
        &core,
        "talk",
        "GET /agents/{agent}/talk",
        "/agents/alpha/talk",
    )
    .await;
    let roles: Vec<Value> = history.json()["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["role"].clone())
        .collect();
    assert_eq!(roles, ["user", "assistant", "assistant", "assistant"]);

    let asked = ask(
        &store,
        "alpha",
        None,
        "When do we leave?",
        "",
        &["Mon", "Tue", "Wed"],
        "",
    )
    .await;
    let pushed = answer(&core, asked.0, json!({"text": "Maybe Friday?"})).await;
    assert_eq!(pushed.status, 200, "{}", pushed.body);
    let mut socket = connect(&core, None).await;
    assert_eq!(next(&mut socket).await["events"], json!([]));

    let options = ["Thu".to_owned(), "Fri".to_owned()];
    let revision = work::Revision {
        what: "When do we leave?",
        why: "Friday was asked for.",
        recommend: "Fri",
        material: "",
        options: &options,
    };
    let revised = store
        .shared(async |transaction| work::todo_revise(transaction, asked, revision).await)
        .await
        .unwrap();
    assert!(revised);

    assert_eq!(
        changes(&next_change(&mut socket).await),
        [todo_event(asked.0)]
    );
    let read = item(&core, asked.0).await;
    assert_eq!(read["id"], asked.0.to_string());
    assert_eq!(read["state"], "waiting");
    assert_eq!(read["todo"]["options"], json!(["Thu", "Fri"]));
    assert_eq!(read["todo"]["answer"], Value::Null);
    let ended = answer(&core, asked.0, json!({"option": "Fri"})).await;
    assert_eq!(
        (ended.status, answered(&ended)),
        (200, vec![asked.0.to_string()])
    );
}

#[tokio::test]
async fn a_to_do_added_with_no_agent_is_kept_by_lina_agent() {
    let database = support::database("contract_lina_agent");
    agents(&database);
    let store = store(&database).await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let todos = async || -> i64 {
        store
            .shared(async |transaction| {
                let count: i64 = transaction
                    .query_one("SELECT count(*)::bigint FROM work.todos", &[])
                    .await?
                    .get(0);
                Ok(count)
            })
            .await
            .unwrap()
    };

    let before = todos().await;
    let missing = post(
        &core,
        "work",
        "POST /work/items",
        "/work/items",
        json!({"text": "Buy milk"}),
    )
    .await;
    assert_eq!(missing.status, 400, "{}", missing.body);
    assert_eq!(missing.json()["error"]["code"], "no_agent");
    assert_eq!(todos().await, before);

    database.lina_core(&["person", "set", "--lina-agent", "beta"]);
    let kept = post(
        &core,
        "work",
        "POST /work/items",
        "/work/items",
        json!({"text": "Buy milk"}),
    )
    .await;
    assert_eq!(kept.status, 201, "{}", kept.body);
    assert_eq!(kept.json()["kind"], "todo");
    assert_eq!(kept.json()["agent"], "beta");
}
