//! The client contract the core serves (lina#1365, design on lina#1099): the real `lina-core serve`, each turn on the
//! real engine, against a test store and a mock magpie. These tests drive the item read's boxes and the reads, and
//! check each answer against the operation the `docs/api/*-client.yaml` files declare. The one test that holds every
//! operation of those files runs on the core's own loop, in tests/not_on_engine/contract.rs.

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

use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant, UNIX_EPOCH};

use futures_util::StreamExt as _;
use lina_core::store::{AgentId, Store};
use lina_core::work::{
    self, Check, End, GoalId, NewRun, NewTask, NewTodo, OpenedBy, Reading, StartedBy, TaskId,
    TaskKind, TodoId,
};
use magpie::{Magpie, Reply};
use reqwest::RequestBuilder;
use reqwest::header::HeaderMap;
use serde_json::{Map, Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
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

#[tokio::test]
async fn a_write_in_a_goal_session_is_a_tier_2_decision_of_the_agent_that_holds_its_data() {
    let database = support::database("contract_secrets_decision");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Sign up for the newsletter").await;
    let call = |id: &str, name: &str, arguments: Value| {
        Reply::Calls(vec![(id.into(), name.into(), arguments)])
    };
    let magpie = Magpie::start(vec![
        call(
            "call_add",
            "secrets",
            json!({"action": "add", "title": "newsletter", "fields": [{"label": "password", "source": "generate"}]}),
        ),
        call(
            "call_stop",
            "goal_set",
            json!({"state": "stopped", "why": "enough"}),
        ),
        Reply::Stream(vec!["Stopped.".into()], None),
    ]);
    // An empty stand-in vault, read from this test's file.
    let vault = Path::new(env!("CARGO_TARGET_TMPDIR")).join("contract_secrets_decision-vault.json");
    fs::write(&vault, "{}").unwrap();
    let args = [GOAL_DRIVER_ON, &["--secrets", "test-vault"]].concat();
    let core = Core::launch(
        &database,
        &magpie,
        &[("LINA_CORE_STAND_IN", vault.to_str().unwrap())],
        &args,
    );

    // The tool writes the decision in its own transaction, before the round stores its result and sends it on, so
    // the wait is for both.
    let deadline = Instant::now() + Duration::from_secs(40);
    let (read, added) = loop {
        let read = item(&core, goal.0).await;
        let decided = read["goal"]["decisions"]
            .as_array()
            .is_some_and(|decisions| !decisions.is_empty());
        if let (true, Some(added)) = (decided, secrets::result(&magpie, "call_add")) {
            break (read, added);
        }
        assert!(
            Instant::now() < deadline,
            "the session wrote no decision or sent no result for call_add"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    let data = json!({"action": "add", "title": "newsletter", "fields": ["password"], "vault": "test-vault"});
    assert_eq!(added, data);
    assert_eq!(
        read["goal"]["decisions"],
        json!([{"sentence": null, "data": data, "origin": "agent", "tier": 2}])
    );
    assert_eq!(read["goal"]["decided"], json!([]));
    // The same write is the agent's notice, about the goal; its sentence is the agent's to write, never the core's.
    let notices = get(&core, "work", "GET /notices", "/notices").await.json();
    let notice = &notices["notices"][0];
    assert_eq!(
        (
            &notice["kind"],
            &notice["agent"],
            &notice["data"],
            &notice["item_id"]
        ),
        (
            &json!("secret_write"),
            &json!("alpha"),
            &data,
            &json!(goal.0)
        )
    );
}
