//! The talk route of `lina-core serve` (lina#1114): the real binary against a test store and a mock magpie, every
//! streamed frame validated against `AgentTalkEvent` of docs/api/talk-client.yaml.

#[cfg(target_os = "macos")]
mod macos;
mod magpie;
mod server;
mod support;

use std::fs;
use std::iter;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

use lina_core::point;
use lina_core::store::{AgentId, Store, StoreError};
use lina_core::work;
use magpie::{Magpie, Reply};
use serde_json::{Value, json};
use server::{Core, KEY, TOKEN};
use support::Database;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

#[derive(Debug)]
struct Frame {
    event: String,
    data: Value,
}

fn validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let contract: Value =
            serde_norway::from_str(include_str!("../../../docs/api/talk-client.yaml")).unwrap();
        let schema = json!({
            "$ref": "#/components/schemas/AgentTalkEvent",
            "components": contract["components"],
        });
        jsonschema::draft7::new(&schema).unwrap()
    })
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// Posts a message and reads the whole response: its frames, each valid against the contract and numbered in turn.
async fn post(core: &Core, agent: &str, message: &str) -> Vec<Frame> {
    frames(&send(core, agent, message).await.text().await.unwrap())
}

/// Posts a message and returns its accepted stream, unread.
async fn send(core: &Core, agent: &str, message: &str) -> reqwest::Response {
    let response = client()
        .post(format!("{}/{agent}/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": message}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    response
}

/// Reads more of a streamed response into `body`: until it holds `until`, or to its end.
async fn read(response: &mut reqwest::Response, body: &mut String, until: Option<&str>) {
    while until.is_none_or(|until| !body.contains(until)) {
        let Some(chunk) = response.chunk().await.unwrap() else {
            break;
        };
        body.push_str(&String::from_utf8_lossy(&chunk));
    }
}

/// The frames of a whole response body, each valid against the contract and numbered in turn.
fn frames(body: &str) -> Vec<Frame> {
    let frames: Vec<Frame> = body
        .split("\n\n")
        .filter(|block| !block.trim().is_empty() && !block.starts_with(':'))
        .map(|block| {
            let field = |name: &str| {
                block
                    .lines()
                    .find_map(|line| line.strip_prefix(name))
                    .unwrap_or_else(|| panic!("no {name:?} in {block:?}"))
            };
            Frame {
                event: field("event: ").to_owned(),
                data: serde_json::from_str(field("data: ")).unwrap(),
            }
        })
        .collect();
    for frame in &frames {
        let instance = json!({"event": frame.event, "data": frame.data});
        if let Err(error) = validator().validate(&instance) {
            panic!("{instance} is not an AgentTalkEvent: {error}");
        }
    }
    assert_eq!(frames[0].event, "talk.started");
    for (seq, frame) in frames.iter().enumerate().skip(1) {
        assert_eq!(frame.data["session_id"], frames[0].data["session_id"]);
        assert_eq!(frame.data["run_id"], frames[1].data["run_id"]);
        assert_eq!(frame.data["seq"], json!(seq));
    }
    frames
}

async fn history(core: &Core, agent: &str) -> Value {
    let response = client()
        .get(format!("{}/{agent}/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response.json().await.unwrap()
}

/// The event names, a run of deltas counted once.
fn events(frames: &[Frame]) -> Vec<&str> {
    let mut events: Vec<&str> = frames.iter().map(|frame| frame.event.as_str()).collect();
    events.dedup_by(|next, previous| *next == "assistant.delta" && next == previous);
    events
}

fn data<'a>(frames: &'a [Frame], event: &str) -> Vec<&'a Value> {
    frames
        .iter()
        .filter(|frame| frame.event == event)
        .map(|frame| &frame.data)
        .collect()
}

/// (id, role, content) of each message in a history.
fn said(history: &Value) -> Vec<(Value, Value, Value)> {
    history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| {
            assert!(message["timestamp"].is_number());
            (
                message["id"].clone(),
                message["role"].clone(),
                message["content"].clone(),
            )
        })
        .collect()
}

fn alpha(database: &Database) {
    database.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "test-model",
        "--display-name",
        "Alpha",
        "--specialty",
        "Keeps the calendar.",
        "--persona",
        "Alpha answers warmly.",
    ]);
}

#[tokio::test]
async fn a_posted_message_runs_one_turn_and_is_kept() {
    let database = support::database("talk_one_turn");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Stream(
        vec!["Hello, ".into(), "owner.".into()],
        Some(json!({"total_tokens": 7})),
    )]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "  Hi, Alpha.  ").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let talk = &frames[0].data;
    let content = frames[1].data["user_message"]["content"].as_str().unwrap();
    assert!(content.starts_with("[LINA app] "), "{content:?}");
    assert!(content.ends_with(" UTC\n\nHi, Alpha."), "{content:?}");
    let reply = &frames[2].data["message"]["id"];
    let deltas: String = data(&frames, "assistant.delta")
        .iter()
        .map(|delta| {
            assert_eq!(delta["message_id"], *reply);
            delta["delta"].as_str().unwrap()
        })
        .collect();
    assert_eq!(deltas, "Hello, owner.");
    let completed = data(&frames, "assistant.completed");
    assert_eq!(
        (&completed[0]["message_id"], &completed[0]["content"]),
        (reply, &json!("Hello, owner."))
    );
    let run = data(&frames, "run.completed");
    assert_eq!(run[0]["message_id"], *reply);
    assert_eq!(run[0]["usage"], json!({"total_tokens": 7}));

    let sent = magpie.requests();
    assert_eq!(
        (sent[0].method.as_str(), sent[0].path.as_str()),
        ("POST", "/v1/chat/completions")
    );
    assert_eq!(sent[0].headers["authorization"], format!("Bearer {KEY}"));
    assert_eq!(sent[0].headers["session-id"], talk["session_id"]);
    assert_eq!(
        sent[0].body["messages"][1],
        json!({"role": "user", "content": content})
    );

    let history = history(&core, "alpha").await;
    assert_eq!(history["agent"], "alpha");
    assert_eq!(history["session_id"], talk["session_id"]);
    assert_eq!(
        said(&history),
        [
            (talk["message_id"].clone(), json!("user"), json!(content)),
            (reply.clone(), json!("assistant"), json!("Hello, owner.")),
        ]
    );

    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let (turns, messages) = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let turns: Vec<String> = transaction
                .query("SELECT state FROM memory.turns", &[])
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect();
            let messages: Vec<(String, String, String)> = transaction
                .query(
                    "SELECT uid, role, content FROM memory.messages ORDER BY message_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect();
            Ok((turns, messages))
        })
        .await
        .unwrap();
    assert_eq!(turns, ["complete"]);
    let ids = (
        talk["message_id"].as_str().unwrap(),
        reply.as_str().unwrap(),
    );
    assert_eq!(
        messages,
        [
            (ids.0.to_owned(), "user".to_owned(), content.to_owned()),
            (
                ids.1.to_owned(),
                "assistant".to_owned(),
                "Hello, owner.".to_owned()
            ),
        ]
    );
}

#[tokio::test]
async fn each_request_is_the_one_before_it_and_its_answer() {
    let database = support::database("talk_replay");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["First answer.".into()], None),
        Reply::Status(
            400,
            json!({"error": {"message": "upstream down"}}).to_string(),
        ),
        Reply::Stream(vec!["Third answer.\n[next]\nAnd more.".into()], None),
        Reply::Stream(vec!["Fourth answer.".into()], None),
    ]);
    // Per turn: the owner's stored message, and the messages the turn completed with.
    let mut turns: Vec<(Value, Vec<Value>)> = Vec::new();
    let mut record = |frames: &[Frame]| {
        let completed = data(frames, "assistant.completed")
            .iter()
            .map(|message| json!({"role": "assistant", "content": message["content"]}))
            .collect();
        turns.push((frames[1].data["user_message"].clone(), completed));
    };

    let core = Core::start(&database, &magpie);
    record(&post(&core, "alpha", "one").await);
    let failed = post(&core, "alpha", "two").await;
    assert_eq!(
        events(&failed),
        ["talk.started", "run.started", "error", "done"]
    );
    assert!(
        data(&failed, "error")[0]["message"]
            .as_str()
            .unwrap()
            .contains("upstream down")
    );
    record(&failed);
    database.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--persona",
        "Alpha now speaks in verse.",
    ]);
    drop(core);
    let core = Core::start(&database, &magpie);
    record(&post(&core, "alpha", "three").await);
    record(&post(&core, "alpha", "four").await);

    let sent: Vec<Vec<Value>> = magpie
        .requests()
        .iter()
        .map(|request| request.body["messages"].as_array().unwrap().clone())
        .collect();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0][1..], [turns[0].0.clone()]);
    for (index, pair) in sent.windows(2).enumerate() {
        let mut expected = pair[0].clone();
        expected.extend(turns[index].1.iter().cloned());
        expected.push(turns[index + 1].0.clone());
        assert_eq!(pair[1], expected, "request {}", index + 2);
    }
    assert_eq!(turns[2].1.len(), 2);
    assert!(sent.iter().all(|messages| messages[0] == sent[0][0]));
    assert_eq!(sent[0][0]["role"], "system");
}

#[tokio::test]
async fn a_reply_cut_at_a_marker_line_is_two_messages() {
    let database = support::database("talk_several");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Stream(
        vec!["One.\n[ne".into(), "xt]\nTwo.".into()],
        None,
    )]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Tell me twice.").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let ids: Vec<&Value> = data(&frames, "message.started")
        .iter()
        .map(|started| &started["message"]["id"])
        .collect();
    assert_ne!(ids[0], ids[1]);
    for (id, text) in ids.iter().zip(["One.", "Two."]) {
        let deltas: String = data(&frames, "assistant.delta")
            .iter()
            .filter(|delta| delta["message_id"] == **id)
            .map(|delta| delta["delta"].as_str().unwrap())
            .collect();
        assert_eq!(deltas, text);
    }
    let completed: Vec<(&Value, &Value)> = data(&frames, "assistant.completed")
        .iter()
        .map(|completed| (&completed["message_id"], &completed["content"]))
        .collect();
    assert_eq!(
        completed,
        [(ids[0], &json!("One.")), (ids[1], &json!("Two."))]
    );
    let run = data(&frames, "run.completed");
    assert_eq!(run[0]["message_id"], *ids[1]);
    assert!(run[0].get("usage").is_none());

    let history = history(&core, "alpha").await;
    let said = said(&history);
    assert_eq!(said[0].0, frames[0].data["message_id"]);
    assert_eq!(
        said[1..],
        [
            (ids[0].clone(), json!("assistant"), json!("One.")),
            (ids[1].clone(), json!("assistant"), json!("Two.")),
        ]
    );
}

#[tokio::test]
async fn a_second_agent_is_a_row() {
    let database = support::database("talk_second_agent");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["Alpha here.".into()], None),
        Reply::Stream(vec!["Beta here.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Hello, Alpha.").await;

    database.lina_core(&[
        "agent",
        "set",
        "beta",
        "--model",
        "test-model",
        "--display-name",
        "Beta",
        "--specialty",
        "Reviews the plans.",
        "--persona",
        "Beta speaks plainly.",
    ]);
    let frames = post(&core, "beta", "Hello, Beta.").await;

    assert_eq!(frames[0].data["agent"], "beta");
    assert_eq!(
        data(&frames, "assistant.completed")[0]["content"],
        "Beta here."
    );
    let sent = &magpie.requests()[1].body["messages"];
    assert_eq!(sent.as_array().unwrap().len(), 2);
    let system = sent[0]["content"].as_str().unwrap();
    assert!(system.contains("You are Beta, a LINA agent.\nYour field: Reviews the plans."));
    assert!(system.ends_with("\n\nBeta speaks plainly."));
    for part in ["Alpha", "Keeps the calendar.", "Alpha answers warmly."] {
        assert!(!system.contains(part), "{system:?} holds {part:?}");
    }
    let alpha = history(&core, "alpha").await;
    assert_ne!(alpha["session_id"], frames[0].data["session_id"]);
    let contents: Vec<Value> = said(&alpha).into_iter().map(|said| said.2).collect();
    assert_eq!(contents.len(), 2);
    assert_eq!(contents[1], "Alpha here.");
}

/// The state of each turn in the store.
async fn turns(database: &Database) -> Vec<String> {
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query("SELECT state FROM memory.turns", &[])
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect())
        })
        .await
        .unwrap()
}

/// Magpie got `count` requests, each with the key, the conversation and the agent's effort.
fn sent(magpie: &Magpie, frames: &[Frame], count: usize, effort: &str) {
    let requests = magpie.requests();
    assert_eq!(requests.len(), count);
    for request in &requests {
        assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
        assert_eq!(request.headers["session-id"], frames[0].data["session_id"]);
        assert_eq!(request.body["reasoning_effort"], effort);
    }
}

/// A turn whose first call fails with `first` completes on the second.
async fn completes_after(name: &str, first: Reply) {
    let database = support::database(name);
    alpha(&database);
    let magpie = Magpie::start(vec![first, Reply::Stream(vec!["Here.".into()], None)]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Hello.").await;

    let events = events(&frames);
    assert_eq!(
        events[events.len() - 3..],
        ["assistant.completed", "run.completed", "done"]
    );
    assert_eq!(turns(&database).await, ["complete"]);
    sent(&magpie, &frames, 2, "medium");
}

#[tokio::test]
async fn a_busy_magpie_is_called_again() {
    completes_after(
        "talk_retry_busy",
        Reply::Status(
            503,
            json!({"error": {"message": "magpie is busy"}}).to_string(),
        ),
    )
    .await;
}

#[tokio::test]
async fn a_stream_cut_before_any_text_is_called_again() {
    completes_after("talk_retry_cut", Reply::Cut).await;
}

#[tokio::test]
async fn three_refusals_fail_the_turn() {
    let database = support::database("talk_retry_spent");
    database.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "test-model",
        "--reasoning-effort",
        "high",
    ]);
    let magpie = Magpie::start(vec![Reply::Busy(0), Reply::Busy(0), Reply::Busy(0)]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Hello.").await;

    assert_eq!(
        events(&frames),
        ["talk.started", "run.started", "error", "done"]
    );
    assert_eq!(turns(&database).await, ["failed"]);
    sent(&magpie, &frames, 3, "high");
}

#[tokio::test]
async fn a_message_sent_while_a_turn_runs_waits_and_runs_next() {
    let database = support::database("talk_queue");
    alpha(&database);
    let (release, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![
        Reply::Gated(vec!["First ".into(), "answer.".into()], gate),
        Reply::Stream(vec!["Second answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some("event: assistant.delta")).await;

    let mut second = send(&core, "alpha", "Second.").await;
    let mut second_body = String::new();
    read(&mut second, &mut second_body, Some("event: talk.started")).await;
    assert_eq!(magpie.requests().len(), 1);

    release.send(()).unwrap();
    read(&mut first, &mut first_body, None).await;
    read(&mut second, &mut second_body, None).await;
    let (first, second) = (frames(&first_body), frames(&second_body));
    let turn = [
        "talk.started",
        "run.started",
        "message.started",
        "assistant.delta",
        "assistant.completed",
        "run.completed",
        "done",
    ];
    assert_eq!(events(&first), turn);
    assert_eq!(events(&second), turn);

    let owner = |frames: &[Frame]| frames[1].data["user_message"]["content"].clone();
    let answer = |frames: &[Frame]| data(frames, "assistant.completed")[0].clone();
    let history = history(&core, "alpha").await;
    assert_eq!(
        said(&history),
        [
            (
                first[0].data["message_id"].clone(),
                json!("user"),
                owner(&first)
            ),
            (
                answer(&first)["message_id"].clone(),
                json!("assistant"),
                json!("First answer.")
            ),
            (
                second[0].data["message_id"].clone(),
                json!("user"),
                owner(&second)
            ),
            (
                answer(&second)["message_id"].clone(),
                json!("assistant"),
                json!("Second answer.")
            ),
        ]
    );
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let messages = sent[1].body["messages"].as_array().unwrap();
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(
        messages[1..],
        [
            json!({"role": "user", "content": owner(&first)}),
            json!({"role": "assistant", "content": "First answer."}),
            json!({"role": "user", "content": owner(&second)}),
        ]
    );
}

#[tokio::test]
async fn a_turn_killed_with_its_core_is_interrupted_at_the_next_start() {
    let database = support::database("talk_recovery");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Hold(vec!["Half of ".into(), "an answer".into()]),
        Reply::Stream(vec!["A whole answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut held = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "First."}))
        .send()
        .await
        .unwrap();
    let mut body = String::new();
    while !body.contains("event: assistant.delta") {
        let chunk = held.chunk().await.unwrap().unwrap();
        body.push_str(&String::from_utf8_lossy(&chunk));
    }
    // Drop kills the core with SIGKILL.
    drop(core);

    let core = Core::start(&database, &magpie);
    let frames = post(&core, "alpha", "Second.").await;

    assert_eq!(
        data(&frames, "assistant.completed")[0]["content"],
        "A whole answer."
    );
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let (turns, messages) = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let turns: Vec<String> = transaction
                .query("SELECT state FROM memory.turns ORDER BY seq", &[])
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect();
            let messages: Vec<(String, String)> = transaction
                .query(
                    "SELECT role, content FROM memory.messages JOIN memory.turns USING (turn_id)
                    ORDER BY seq, message_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect();
            Ok((turns, messages))
        })
        .await
        .unwrap();
    assert_eq!(turns, ["interrupted", "complete"]);
    let roles: Vec<&str> = messages.iter().map(|(role, _)| role.as_str()).collect();
    assert_eq!(roles, ["user", "user", "assistant"]);
    let owner: Vec<Value> = messages[..2]
        .iter()
        .map(|(_, content)| json!({"role": "user", "content": content}))
        .collect();
    let sent = magpie.requests()[1].body["messages"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(sent[1..], owner);
}

/// A fresh directory of this test under the target's temporary directory, made with alpha as its working directory.
fn workdir(database: &Database, name: &str) -> PathBuf {
    let workdir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&workdir).unwrap();
    database.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--workdir",
        workdir.to_str().unwrap(),
    ]);
    workdir
}

/// A connection as the store's owner, which row-level security does not limit.
async fn owner(database: &Database) -> Client {
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
}

/// Each insert into memory.messages that matches `when` waits on an advisory lock the owner takes now.
async fn hold(owner: &Client, when: &str) {
    owner
        .batch_execute(&format!(
            "CREATE FUNCTION memory.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_advisory_xact_lock(1089); RETURN NEW; END $$;
            CREATE TRIGGER hold BEFORE INSERT ON memory.messages FOR EACH ROW
                WHEN ({when}) EXECUTE FUNCTION memory.hold();
            SELECT pg_advisory_lock(1089);"
        ))
        .await
        .unwrap();
}

/// Returns once an insert waits on the held lock.
async fn held(owner: &Client) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !owner
        .query_one(
            "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
                WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted)",
            &[],
        )
        .await
        .unwrap()
        .get::<_, bool>(0)
    {
        assert!(Instant::now() < deadline, "no insert waited on the lock");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Each call of the store's tool_calls table with its state.
async fn states(database: &Database) -> Vec<(String, String)> {
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT call_id, state FROM memory.tool_calls ORDER BY call_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect())
        })
        .await
        .unwrap()
}

/// The tool results of a request body, `(tool_call_id, content)` in order.
fn results(body: &Value) -> Vec<(String, String)> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            (
                message["tool_call_id"].as_str().unwrap().to_owned(),
                message["content"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn call(id: &str, name: &str, arguments: &str) -> (String, String, String) {
    (id.to_owned(), name.to_owned(), arguments.to_owned())
}

#[tokio::test]
async fn a_read_file_call_is_stored_then_read_then_answered() {
    let database = support::database("talk_tool_round");
    alpha(&database);
    // The core runs in crates/lina-core, whose own Cargo.toml starts with "[package]".
    let file = workdir(&database, "talk_tool_round").join("Cargo.toml");
    fs::write(&file, "first text, before the call row\n").unwrap();
    // The two reads differ only in spacing, so one of them is dropped.
    let magpie = Magpie::start(vec![
        Reply::Said(
            Vec::new(),
            vec![
                call("call_write", "write_file", r#"{"path": "Cargo.toml"}"#),
                call("call_read", "read_file", r#"{"path": "Cargo.toml"}"#),
                call("call_again", "read_file", r#"{ "path":"Cargo.toml" }"#),
            ],
        ),
        Reply::Stream(
            vec!["The file says second.".into()],
            Some(json!({"total_tokens": 9})),
        ),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the call row waits on an advisory lock this test holds.
    let owner = owner(&database).await;
    hold(&owner, "NEW.tool_calls IS NOT NULL").await;

    let (frames, ()) = tokio::join!(post(&core, "alpha", "Read the file."), async {
        held(&owner).await;
        fs::write(&file, "second text, after the call row\n").unwrap();
        assert_eq!(magpie.requests().len(), 1);
        let tools: i64 = owner
            .query_one(
                "SELECT count(*) FROM memory.messages WHERE role = 'tool'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(tools, 0);
        owner
            .batch_execute("SELECT pg_advisory_unlock(1089)")
            .await
            .unwrap();
    });

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "tool.failed",
            "tool.started",
            "tool.completed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let tools: Vec<(&Value, &Value, &Value)> = frames
        .iter()
        .filter(|frame| frame.event.starts_with("tool."))
        .map(|frame| {
            (
                &frame.data["call_id"],
                &frame.data["tool_name"],
                &frame.data["preview"],
            )
        })
        .collect();
    let (write, read) = (
        (&json!("call_write"), &json!("write_file"), &json!("")),
        (
            &json!("call_read"),
            &json!("read_file"),
            &json!("Cargo.toml"),
        ),
    );
    assert_eq!(tools, [write, write, read, read]);
    let reply = &data(&frames, "message.started")[0]["message"]["id"];
    assert_eq!(data(&frames, "run.completed")[0]["message_id"], *reply);

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let offered = sent[0].body["tools"].as_array().unwrap();
    assert_eq!(offered.len(), 2);
    assert_eq!(offered[0]["type"], "function");
    assert_eq!(offered[0]["function"]["name"], "read_file");
    assert_eq!(offered[1]["function"]["name"], "report");
    let messages = sent[1].body["messages"].as_array().unwrap();
    let [.., call, _, _] = &messages[..] else {
        panic!("{messages:?}");
    };
    assert_eq!(
        *call,
        json!({"role": "assistant", "content": "", "tool_calls": [
            {"id": "call_write", "type": "function",
                "function": {"name": "write_file", "arguments": r#"{"path": "Cargo.toml"}"#}},
            {"id": "call_read", "type": "function",
                "function": {"name": "read_file", "arguments": r#"{"path": "Cargo.toml"}"#}}]})
    );
    let results = results(&sent[1].body);
    let calls: Vec<&str> = results.iter().map(|(call, _)| call.as_str()).collect();
    assert_eq!(calls, ["call_write", "call_read"]);
    let refused: Value = serde_json::from_str(&results[0].1).unwrap();
    assert_eq!(
        refused["error"],
        "Tool 'write_file' does not exist. Available tools: read_file, report"
    );
    let read = &results[1].1;
    assert!(read.contains("second text, after the call row"), "{read}");
    for absent in ["first text", "[package]"] {
        assert!(!read.contains(absent), "{read}");
    }

    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let rows: Vec<(String, Option<i32>, Option<String>)> = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT role, jsonb_array_length(tool_calls), tool_call_id FROM memory.messages
                    ORDER BY message_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect())
        })
        .await
        .unwrap();
    let tool = |id: &str| ("tool".to_owned(), None, Some(id.to_owned()));
    assert_eq!(
        rows,
        [
            ("user".to_owned(), None, None),
            ("assistant".to_owned(), Some(2), None),
            tool("call_write"),
            tool("call_read"),
            ("assistant".to_owned(), None, None),
        ]
    );

    let history = history(&core, "alpha").await;
    let said = said(&history);
    assert_eq!(said.len(), 2);
    assert_eq!(said[0].0, frames[0].data["message_id"]);
    assert_eq!(
        said[1],
        (
            reply.clone(),
            json!("assistant"),
            json!("The file says second.")
        )
    );
}

#[tokio::test]
async fn a_denied_path_is_refused_and_a_read_file_is_redacted() {
    let database = support::database("talk_tool_refusals");
    alpha(&database);
    let workdir = workdir(&database, "talk_tool_refusals");
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("talk_tool_refusals_home");
    fs::create_dir_all(&home).unwrap();
    fs::write(workdir.join(".env"), "ENV_MARKER=env-file-marker-4121\n").unwrap();
    fs::write(
        home.join("auth.json"),
        r#"{"marker": "auth-store-marker-7730"}"#,
    )
    .unwrap();
    // Built from parts, so no literal here has the shape a secret scanner flags.
    let github = ["ghp", "_", "QwErTyUiOpAsDfGhJkLzXcVbNmQwErTyUiOp"].concat();
    let key = "c3ludGhldGljIGtleSBib2R5IG9ubHk";
    let password = "synthetic-db-pass-5519";
    let bearer = "synthetic-bearer-value-2264";
    let notes = [
        "Plain line before.".to_owned(),
        format!("github {github}"),
        ["-----BEGIN ", "PRIVATE KEY-----"].concat(),
        key.to_owned(),
        ["-----END ", "PRIVATE KEY-----"].concat(),
        format!("db postgres://reader:{password}@db.example:5432/app"),
        format!("Authorization: Bearer {bearer}"),
        "Plain line after.".to_owned(),
    ]
    .join("\n");
    fs::write(workdir.join("notes.txt"), notes).unwrap();
    let read =
        |id: &str, path: &str| (id.to_owned(), "read_file".to_owned(), json!({"path": path}));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            read("call_env", ".env"),
            read("call_store", home.join("auth.json").to_str().unwrap()),
            read("call_device", "/dev/zero"),
            read("call_notes", "notes.txt"),
        ]),
        Reply::Stream(vec!["Three refused, one read.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    let frames = post(&core, "alpha", "Read these.").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "tool.failed",
            "tool.started",
            "tool.failed",
            "tool.started",
            "tool.failed",
            "tool.started",
            "tool.completed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let ended: Vec<&Value> = frames
        .iter()
        .filter(|frame| ["tool.failed", "tool.completed"].contains(&frame.event.as_str()))
        .map(|frame| &frame.data["call_id"])
        .collect();
    assert_eq!(
        ended,
        ["call_env", "call_store", "call_device", "call_notes"]
    );

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results: Vec<(&Value, Value)> = sent[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            let content = message["content"].as_str().unwrap();
            (
                &message["tool_call_id"],
                serde_json::from_str(content).unwrap(),
            )
        })
        .collect();
    assert_eq!(results.len(), 4);
    for ((call, result), reason) in results.iter().zip([
        "secret-bearing environment file",
        "LINA credential store",
        "device file",
    ]) {
        let error = result["error"].as_str().unwrap();
        assert!(error.contains(reason), "{call}: {result}");
        for marker in ["env-file-marker-4121", "auth-store-marker-7730"] {
            assert!(!result.to_string().contains(marker), "{call}: {result}");
        }
    }
    let (call, result) = &results[3];
    assert_eq!(*call, "call_notes");
    assert!(result.get("error").is_none(), "{result}");
    let page = result.to_string();
    for kept in [
        "Plain line before.",
        "Plain line after.",
        "github «redacted:ghp_…»",
        "[REDACTED PRIVATE KEY]",
        "db postgres://reader:***@db.example:5432/app",
        "Authorization: Bearer «redacted-secret»",
    ] {
        assert!(page.contains(kept), "{kept:?} not in {page}");
    }
    for (name, secret) in [
        ("the GitHub token", github.as_str()),
        ("the private key body", key),
        ("the database password", password),
        ("the bearer value", bearer),
    ] {
        assert!(!page.contains(secret), "{name} is in the page");
    }
}

#[tokio::test]
async fn a_private_key_cut_by_a_page_is_masked_on_every_line() {
    let database = support::database("talk_tool_key_pages");
    alpha(&database);
    let workdir = workdir(&database, "talk_tool_key_pages");
    // Built from parts, so no literal here has the shape a secret scanner flags.
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    let bodies = [
        "c3ludGhldGljIGJvZHkgQQ",
        "c3ludGhldGljIGJvZHkgQg",
        "c3ludGhldGljIGJvZHkgQw",
    ];
    let mut lines = vec![begin.clone(), bodies[0].to_owned(), end.clone()];
    lines.extend((4..=1998).map(|n| format!("filler {n}")));
    lines.extend([begin, bodies[1].to_owned(), bodies[2].to_owned(), end]);
    lines.push("Plain line after.".to_owned());
    fs::write(workdir.join("keys.txt"), lines.join("\n") + "\n").unwrap();
    let read = |id: &str, args: Value| (id.to_owned(), "read_file".to_owned(), args);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            read(
                "call_inside",
                json!({"path": "keys.txt", "offset": 2, "limit": 1}),
            ),
            read("call_first", json!({"path": "keys.txt"})),
            read("call_rest", json!({"path": "keys.txt", "offset": 2001})),
        ]),
        Reply::Stream(vec!["Three pages read.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the keys.").await;

    assert_eq!(events(&frames).last(), Some(&"done"));
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let pages: Vec<(String, String)> = sent[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            let result: Value = serde_json::from_str(message["content"].as_str().unwrap()).unwrap();
            (
                message["tool_call_id"].as_str().unwrap().to_owned(),
                result["content"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let calls: Vec<&str> = pages.iter().map(|(call, _)| call.as_str()).collect();
    assert_eq!(calls, ["call_inside", "call_first", "call_rest"]);
    for (call, page) in &pages {
        for body in bodies {
            assert!(!page.contains(body), "a key body in {call}");
        }
    }
    let mask = "[REDACTED PRIVATE KEY]";
    assert!(pages[0].1 == format!("2|{mask}"), "call_inside");
    let first: Vec<&str> = pages[1].1.split('\n').collect();
    assert_eq!(first.len(), 2000, "call_first");
    for number in [1, 2, 3, 1999, 2000] {
        assert!(
            first[number - 1] == format!("{number}|{mask}"),
            "call_first line {number}"
        );
    }
    assert!(first[3] == "4|filler 4", "call_first line 4");
    assert!(
        pages[2].1 == format!("2001|{mask}\n2002|{mask}\n2003|Plain line after."),
        "call_rest"
    );
}

#[tokio::test]
async fn a_reply_whose_arguments_are_not_json_is_asked_again() {
    let database = support::database("talk_invalid_json");
    alpha(&database);
    let invalid = |id: &str| {
        Reply::Said(
            Vec::new(),
            vec![call(id, "read_file", r#"{"path": "notes.txt""#)],
        )
    };
    let magpie = Magpie::start(vec![
        invalid("call_1"),
        invalid("call_2"),
        invalid("call_3"),
        Reply::Stream(vec!["Moving on.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    assert_eq!(turns(&database).await, ["complete"]);
    let sent: Vec<Value> = magpie
        .requests()
        .iter()
        .map(|request| request.body["messages"].clone())
        .collect();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[1], sent[0]);
    assert_eq!(sent[2], sent[0]);
    let first = sent[0].as_array().unwrap();
    let [stored @ .., call, result] = &sent[3].as_array().unwrap()[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(stored, first);
    assert_eq!(
        *call,
        json!({"role": "assistant", "content": "", "tool_calls": [{"id": "call_3", "type": "function",
            "function": {"name": "read_file", "arguments": "{}"}}]})
    );
    assert_eq!(result["tool_call_id"], "call_3");
    let content: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
    let error = content["error"].as_str().unwrap();
    assert!(
        error.starts_with("Invalid JSON arguments. ")
            && error.ends_with(
                ". For tools with no required parameters, use an empty object: {}. Please retry with valid JSON."
            ),
        "{error}"
    );
    // Nothing of the first two replies was ever stored.
    assert_eq!(states(&database).await, [("call_3".into(), "done".into())]);
}

#[tokio::test]
async fn a_bare_marker_beside_a_call_is_not_said() {
    let database = support::database("talk_bare_marker");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Said(
            vec!["[read_".into(), "file]\n".into()],
            vec![call("call_read", "read_file", r#"{"path": "notes.txt"}"#)],
        ),
        Reply::Stream(vec!["The answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "tool.failed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let call = &magpie.requests()[1].body["messages"][2];
    assert_eq!(
        (&call["content"], &call["tool_calls"][0]["id"]),
        (&json!(""), &json!("call_read"))
    );
    let history = history(&core, "alpha").await;
    let contents: Vec<Value> = said(&history).into_iter().map(|said| said.2).collect();
    assert_eq!(contents.len(), 2);
    assert_eq!(contents[1], "The answer.");
}

#[tokio::test]
async fn a_call_id_stored_as_done_is_answered_from_the_store() {
    let database = support::database("talk_call_done");
    alpha(&database);
    fs::write(
        workdir(&database, "talk_call_done").join("notes.txt"),
        "the notes\n",
    )
    .unwrap();
    let read = || {
        Reply::Calls(vec![(
            "call_read".into(),
            "read_file".into(),
            json!({"path": "notes.txt"}),
        )])
    };
    let magpie = Magpie::start(vec![
        read(),
        read(),
        Reply::Stream(vec!["Read once.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    let ran: Vec<&str> = frames
        .iter()
        .filter(|frame| frame.event.starts_with("tool."))
        .map(|frame| frame.event.as_str())
        .collect();
    assert_eq!(ran, ["tool.started", "tool.completed"]);
    let results = results(&magpie.requests()[2].body);
    assert_eq!(results.len(), 2);
    assert!(results[0].1.contains("the notes"), "{}", results[0].1);
    assert_eq!(results[1], results[0]);
    assert_eq!(
        states(&database).await,
        [("call_read".into(), "done".into())]
    );
}

#[tokio::test]
async fn a_call_left_staged_by_a_dead_core_never_runs_again() {
    let database = support::database("talk_call_unknown");
    alpha(&database);
    let notes = workdir(&database, "talk_call_unknown").join("notes.txt");
    fs::write(&notes, "the notes\n").unwrap();
    let read = || {
        Reply::Calls(vec![(
            "call_read".into(),
            "read_file".into(),
            json!({"path": "notes.txt"}),
        )])
    };
    let magpie = Magpie::start(vec![
        read(),
        read(),
        Reply::Stream(vec!["Not read again.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the tool row waits on an advisory lock this test holds, after the read ran.
    let owner = owner(&database).await;
    hold(&owner, "NEW.role = 'tool'").await;
    let _held = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "First."}))
        .send()
        .await
        .unwrap();
    held(&owner).await;
    assert_eq!(
        states(&database).await,
        [("call_read".into(), "staged".into())]
    );
    // Drop kills the core with SIGKILL.
    drop(core);

    let core = Core::start(&database, &magpie);
    assert_eq!(
        states(&database).await,
        [("call_read".into(), "unknown".into())]
    );
    // The killed core's insert still waits on the lock; it ends, and the trigger goes.
    owner
        .batch_execute(
            "SELECT pg_terminate_backend(pid) FROM pg_locks
                WHERE locktype = 'advisory' AND NOT granted
                    AND database = (SELECT oid FROM pg_database WHERE datname = current_database());
            DROP TRIGGER hold ON memory.messages;
            SELECT pg_advisory_unlock(1089);",
        )
        .await
        .unwrap();
    fs::remove_file(&notes).unwrap();
    let frames = post(&core, "alpha", "Second.").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let results = results(&magpie.requests()[2].body);
    assert_eq!(results.len(), 1);
    let result: Value = serde_json::from_str(&results[0].1).unwrap();
    assert_eq!(result["code"], "outcome_unknown");
    assert_eq!(
        states(&database).await,
        [("call_read".into(), "unknown".into())]
    );
    let mut turns = turns(&database).await;
    turns.sort();
    assert_eq!(turns, ["complete", "interrupted"]);
}

#[tokio::test]
async fn the_results_of_one_reply_are_kept_in_its_order() {
    let database = support::database("talk_call_order");
    alpha(&database);
    let workdir = workdir(&database, "talk_call_order");
    // The first file is the larger, so its read is the one to end last.
    fs::write(workdir.join("a.txt"), "file a\n".repeat(20_000)).unwrap();
    fs::write(workdir.join("b.txt"), "file b\n").unwrap();
    let read =
        |id: &str, path: &str| (id.to_owned(), "read_file".to_owned(), json!({"path": path}));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![read("call_a", "a.txt"), read("call_b", "b.txt")]),
        Reply::Stream(vec!["Both read.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Read both.").await;

    let results = results(&magpie.requests()[1].body);
    let calls: Vec<&str> = results.iter().map(|(call, _)| call.as_str()).collect();
    assert_eq!(calls, ["call_a", "call_b"]);
    assert!(results[0].1.contains("file a"));
    assert!(results[1].1.contains("file b"));
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let stored: Vec<String> = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT tool_call_id FROM memory.messages WHERE role = 'tool' ORDER BY message_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect())
        })
        .await
        .unwrap();
    assert_eq!(stored, ["call_a", "call_b"]);
}

#[tokio::test]
async fn the_results_of_a_round_stay_under_its_budget() {
    let database = support::database("talk_round_budget");
    alpha(&database);
    let workdir = workdir(&database, "talk_round_budget");
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("talk_round_budget_home");
    fs::create_dir_all(&home).unwrap();
    let names = ["a", "b", "c"];
    for name in names {
        let line = format!("{name}{}\n", "-".repeat(88));
        fs::write(workdir.join(format!("{name}.txt")), line.repeat(1_000)).unwrap();
    }
    let magpie = Magpie::start(vec![
        Reply::Calls(
            names
                .iter()
                .map(|name| {
                    (
                        format!("call_{name}"),
                        "read_file".to_owned(),
                        json!({"path": format!("{name}.txt")}),
                    )
                })
                .collect(),
        ),
        Reply::Stream(vec!["All read.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    post(&core, "alpha", "Read all three.").await;

    let results = results(&magpie.requests()[1].body);
    assert_eq!(results.len(), 3);
    let sizes: Vec<usize> = results
        .iter()
        .map(|(_, content)| content.chars().count())
        .collect();
    assert!(sizes.iter().sum::<usize>() < 200_000, "{sizes:?}");
    let shortened: Vec<(&String, &String)> = results
        .iter()
        .filter(|(_, content)| content.starts_with("<persisted-output>"))
        .map(|(call, content)| (call, content))
        .collect();
    let [(call, note)] = shortened[..] else {
        panic!("{shortened:?}");
    };
    let path = note
        .lines()
        .find_map(|line| line.strip_prefix("Full output saved to: "))
        .expect("the note names the saved file");
    assert!(Path::new(path).starts_with(&home), "{path}");

    // The model pages the saved file with read_file, near its end.
    drop(core);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_page".to_owned(),
            "read_file".to_owned(),
            json!({"path": path, "offset": 990, "limit": 20}),
        )]),
        Reply::Stream(vec!["Paged.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    post(&core, "alpha", "Read the end of it.").await;

    let (_, page) = crate::results(&magpie.requests()[1].body)
        .into_iter()
        .find(|(call, _)| call == "call_page")
        .unwrap();
    let page: Value = serde_json::from_str(&page).unwrap();
    let last = format!(
        "1000|{}{}",
        call.strip_prefix("call_").unwrap(),
        "-".repeat(88)
    );
    assert!(
        page["content"]
            .as_str()
            .unwrap()
            .lines()
            .any(|line| line.split_once('|').map(|(_, rest)| rest) == Some(last.as_str())),
        "{page}"
    );
}

#[tokio::test]
async fn a_call_that_makes_no_progress_ends_the_turn_with_a_plain_reply() {
    let database = support::database("talk_guardrail");
    alpha(&database);
    fs::write(
        workdir(&database, "talk_guardrail").join("notes.txt"),
        "the notes\n",
    )
    .unwrap();
    // The first read, then an unchanged answer, then four refusals: the fifth call in a row without progress.
    let mut replies: Vec<Reply> = (1..=6)
        .map(|n| {
            Reply::Calls(vec![(
                format!("call_{n}"),
                "read_file".into(),
                json!({"path": "notes.txt"}),
            )])
        })
        .collect();
    replies.push(Reply::Stream(vec!["Next answer.".into()], None));
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    let events = events(&frames);
    assert_eq!(
        events[events.len() - 5..],
        [
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    assert!(!events.contains(&"error"));
    assert_eq!(data(&frames, "tool.started").len(), 6);
    let halt = data(&frames, "assistant.completed")[0]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        halt.starts_with("I stopped retrying because I kept running read_file 5 times"),
        "{halt}"
    );
    assert_eq!(turns(&database).await, ["complete"]);

    let frames = post(&core, "alpha", "Go on.").await;

    assert_eq!(
        data(&frames, "assistant.completed")[0]["content"],
        "Next answer."
    );
    let sent = magpie.requests();
    assert_eq!(sent.len(), 7);
    let messages = sent[6].body["messages"].as_array().unwrap();
    assert_eq!(
        messages[messages.len() - 2],
        json!({"role": "assistant", "content": halt})
    );
}

#[tokio::test]
async fn a_call_id_repeated_without_end_ends_the_turn_with_a_plain_reply() {
    let database = support::database("talk_guardrail_stored");
    alpha(&database);
    fs::write(
        workdir(&database, "talk_guardrail_stored").join("notes.txt"),
        "the notes\n",
    )
    .unwrap();
    // The first runs; the next four are answered from the store with the same result.
    let mut replies: Vec<Reply> = (1..=5)
        .map(|_| {
            Reply::Calls(vec![(
                "call_read".into(),
                "read_file".into(),
                json!({"path": "notes.txt"}),
            )])
        })
        .collect();
    replies.push(Reply::Stream(vec!["Next answer.".into()], None));
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    let events = events(&frames);
    assert_eq!(
        events[events.len() - 5..],
        [
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    assert!(!events.contains(&"error"));
    assert_eq!(data(&frames, "tool.started").len(), 1);
    let halt = data(&frames, "assistant.completed")[0]["content"].clone();
    assert!(
        halt.as_str()
            .unwrap()
            .starts_with("I stopped retrying because I kept running read_file 5 times"),
        "{halt}"
    );
    assert_eq!(turns(&database).await, ["complete"]);
    assert_eq!(magpie.requests().len(), 5);
}

#[tokio::test]
async fn arguments_that_are_never_json_end_the_turn_with_a_plain_reply() {
    let database = support::database("talk_guardrail_invalid");
    alpha(&database);
    // Every third reply is stored with an error result; the fifth stored one halts the turn.
    let replies: Vec<Reply> = (1..=15)
        .map(|n| {
            Reply::Said(
                Vec::new(),
                vec![call(&format!("call_{n}"), "read_file", r#"{"path": "#)],
            )
        })
        .collect();
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    let events = events(&frames);
    assert!(!events.iter().any(|event| event.starts_with("tool.")));
    let halt = data(&frames, "assistant.completed")[0]["content"].clone();
    assert!(
        halt.as_str()
            .unwrap()
            .starts_with("I stopped retrying because I kept running read_file 5 times"),
        "{halt}"
    );
    assert_eq!(turns(&database).await, ["complete"]);
    assert_eq!(magpie.requests().len(), 15);
}

/// The OpenAPI `nullable: true` of the contract files as the JSON Schema type list draft 7 reads.
fn nullable(node: Value) -> Value {
    match node {
        Value::Array(items) => Value::Array(items.into_iter().map(nullable).collect()),
        Value::Object(members) => {
            let null = members.get("nullable") == Some(&json!(true));
            let mut out: serde_json::Map<String, Value> = members
                .into_iter()
                .filter(|(key, _)| key != "nullable")
                .map(|(key, value)| (key, nullable(value)))
                .collect();
            if let Some(kind) = out.get_mut("type").filter(|_| null) {
                *kind = json!([kind.clone(), "null"]);
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn report_validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let contract: Value =
            serde_norway::from_str(include_str!("../../../docs/api/work-client.yaml")).unwrap();
        let schema = json!({
            "$ref": "#/components/schemas/Report",
            "components": nullable(contract["components"].clone()),
        });
        jsonschema::draft7::new(&schema).unwrap()
    })
}

/// The address of a report, beside the agents' paths.
fn report_url(core: &Core, id: &str) -> String {
    let base = core.agents.strip_suffix("/agents").unwrap();
    format!("{base}/reports/{id}")
}

/// The position of the first frame of this event that names this message.
fn position(frames: &[Frame], event: &str, message: &Value) -> usize {
    frames
        .iter()
        .position(|frame| {
            frame.event == event
                && (frame.data["message_id"] == *message || frame.data["message"]["id"] == *message)
        })
        .unwrap_or_else(|| panic!("no {event} for {message}"))
}

#[tokio::test]
async fn a_report_is_a_document_and_one_message_that_points_at_it() {
    let database = support::database("talk_report");
    alpha(&database);
    let plan = json!({
        "title": "Plan for the calendar move",
        "summary": "Three steps move the calendar to the new server without a lost event.",
        "body": "# Plan\n\n1. Copy the events.\n2. Check the copy.\n3. Switch the address.",
        "line": "Read the plan and tell me yes or no.",
    });
    let magpie = Magpie::start(vec![
        Reply::Said(
            vec!["I wrote the plan.".into()],
            vec![call("call_report", "report", &plan.to_string())],
        ),
        Reply::Stream(vec!["Tell me when you have read it.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Plan the calendar move.").await;

    let started = data(&frames, "message.started");
    let pointing: Vec<&Value> = started
        .iter()
        .map(|started| &started["message"])
        .filter(|message| message.get("ref").is_some())
        .collect();
    assert_eq!(pointing.len(), 1, "{started:?}");
    let report = pointing[0]["ref"]["id"].as_str().unwrap().to_owned();
    assert_eq!(pointing[0]["ref"], json!({"kind": "report", "id": report}));
    let hex = report.strip_prefix("rep_").unwrap();
    assert!(
        hex.len() == 12
            && hex
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "{report}"
    );
    let pointed = &pointing[0]["id"];
    let short = &started[0]["message"]["id"];
    let last = &data(&frames, "run.completed")[0]["message_id"];
    let at_started = position(&frames, "message.started", pointed);
    let at_completed = position(&frames, "assistant.completed", pointed);
    assert_eq!(frames[at_completed].data["content"], plan["line"]);
    assert_eq!(at_completed, at_started + 1);
    assert!(at_completed < position(&frames, "message.started", last));

    let history = history(&core, "alpha").await;
    assert_eq!(
        said(&history),
        [
            (
                frames[0].data["message_id"].clone(),
                json!("user"),
                frames[1].data["user_message"]["content"].clone()
            ),
            (
                short.clone(),
                json!("assistant"),
                json!("I wrote the plan.")
            ),
            (pointed.clone(), json!("assistant"), plan["line"].clone()),
            (
                last.clone(),
                json!("assistant"),
                json!("Tell me when you have read it.")
            ),
        ]
    );
    let messages = history["messages"].as_array().unwrap();
    assert_eq!(messages[2]["ref"], json!({"kind": "report", "id": report}));
    for index in [1, 3] {
        assert!(messages[index].get("ref").is_none(), "{}", messages[index]);
    }

    let response = client()
        .get(report_url(&core, &report))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let served: Value = response.json().await.unwrap();
    if let Err(error) = report_validator().validate(&served) {
        panic!("{served} is not a Report: {error}");
    }
    assert_eq!(
        [
            &served["id"],
            &served["title"],
            &served["summary"],
            &served["body"],
            &served["agent"],
            &served["item_id"],
            &served["version"],
        ],
        [
            &json!(report),
            &plan["title"],
            &plan["summary"],
            &plan["body"],
            &json!("alpha"),
            &Value::Null,
            &json!(1),
        ]
    );
}

#[tokio::test]
async fn a_card_is_written_once_and_its_item_changes_without_it() {
    let database = support::database("talk_card");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Hello.".into()], None)]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Hi.").await;
    let conversation: Uuid = history(&core, "alpha").await["session_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let owner = AgentId::new("alpha");
    // A goal lives in a conversation of kind goal, which no core function makes yet.
    let goal = store
        .scoped(&owner, async |transaction| {
            let place: Uuid = transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0);
            work::goal_open(transaction, &owner, place, "Move the calendar", "do it", None).await
        })
        .await
        .unwrap();
    let card = async || {
        store
            .scoped(&owner, async |transaction| {
                point::card(transaction, conversation, goal.0).await
            })
            .await
            .unwrap()
    };
    let text = async || {
        client()
            .get(format!("{}/alpha/talk", core.agents))
            .header("x-hermes-session-token", TOKEN)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    };
    let state = async || {
        let base = core.agents.strip_suffix("/agents").unwrap();
        let response = client()
            .get(format!("{base}/work/items/{}", goal.0))
            .header("x-hermes-session-token", TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        response.json::<Value>().await.unwrap()["state"].clone()
    };

    let uid = card().await.expect("the first card is written");
    let source: String = store
        .scoped(&owner, async |transaction| {
            Ok(transaction
                .query_one("SELECT source FROM memory.messages WHERE uid = $1", &[&uid])
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(source, "core");
    assert!(uid.starts_with("core:alpha:"), "{uid}");

    let before = text().await;
    let history: Value = serde_json::from_str(&before).unwrap();
    let mut last = history["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert!(
        last.as_object_mut()
            .unwrap()
            .remove("timestamp")
            .unwrap()
            .is_number()
    );
    assert_eq!(
        last,
        json!({"id": uid, "role": "assistant", "content": "",
            "ref": {"kind": "item", "id": goal.0.to_string()}})
    );
    assert_eq!(card().await, None);
    assert_eq!(text().await, before);

    assert_eq!(state().await, "running");
    let stopped = store
        .scoped(&owner, async |transaction| {
            work::goal_stop(transaction, goal, "person said stop").await
        })
        .await
        .unwrap();
    assert!(stopped);
    assert_eq!(text().await, before);
    assert_eq!(state().await, "stopped");

    let refused = store
        .scoped(&owner, async |transaction| {
            transaction
                .execute(
                    "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, role, scope,
                                                  content, content_sha256, native)
                     VALUES ('agent:alpha:second-card', 'agent', 'alpha', $1, $1, 'assistant', 'agent', '', '',
                             jsonb_build_object('ref', jsonb_build_object('kind', 'item', 'id', $2::text)))",
                    &[&conversation.to_string(), &goal.0.to_string()],
                )
                .await?;
            Ok(())
        })
        .await;
    let Err(StoreError::Postgres(error)) = refused else {
        panic!("a second card was stored: {refused:?}");
    };
    let error = error.as_db_error().unwrap();
    assert_eq!(*error.code(), SqlState::UNIQUE_VIOLATION);
    assert_eq!(error.constraint(), Some("messages_one_card"));
}

/// Posts to the stop path with this token, or with none.
async fn stop(core: &Core, agent: &str, token: Option<&str>) -> reqwest::Response {
    let mut request = client().post(format!("{}/{agent}/talk/stop", core.agents));
    if let Some(token) = token {
        request = request.header("x-hermes-session-token", token);
    }
    request.send().await.unwrap()
}

/// A stored message: its role, its content, how many calls it carries, and the call whose result it is.
type Stored = (String, String, Option<i32>, Option<String>);

/// The state of each turn in `seq` order, and each stored message in transcript order.
async fn stored(database: &Database) -> (Vec<String>, Vec<Stored>) {
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let turns = transaction
                .query("SELECT state FROM memory.turns ORDER BY seq", &[])
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect();
            let messages = transaction
                .query(
                    "SELECT role, content, jsonb_array_length(tool_calls), tool_call_id
                    FROM memory.messages JOIN memory.turns USING (turn_id) ORDER BY seq, message_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
                .collect();
            Ok((turns, messages))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_stop_ends_the_running_turn_and_every_turn_that_waits() {
    let database = support::database("talk_stop_stream");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Hold(vec!["Half of ".into(), "an answer".into()]),
        Reply::Stream(vec!["A whole answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some("event: assistant.delta")).await;
    let mut second = send(&core, "alpha", "Second.").await;
    let mut second_body = String::new();
    read(&mut second, &mut second_body, Some("event: talk.started")).await;

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);

    read(&mut first, &mut first_body, None).await;
    read(&mut second, &mut second_body, None).await;
    let (first, second) = (frames(&first_body), frames(&second_body));
    assert_eq!(
        events(&first),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "run.cancelled",
            "done"
        ]
    );
    assert_eq!(events(&second), ["talk.started", "run.cancelled", "done"]);
    for stream in [&first, &second] {
        assert_eq!(
            data(stream, "run.cancelled")[0]["message_id"],
            stream[0].data["message_id"]
        );
    }
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["interrupted", "interrupted"]);
    let roles: Vec<&str> = messages.iter().map(|message| message.0.as_str()).collect();
    assert_eq!(roles, ["user", "user"]);

    let third = post(&core, "alpha", "Third.").await;

    assert_eq!(
        data(&third, "assistant.completed")[0]["content"],
        "A whole answer."
    );
    let owner: Vec<Value> = messages
        .iter()
        .map(|message| json!({"role": "user", "content": message.1}))
        .chain(iter::once(third[1].data["user_message"].clone()))
        .collect();
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].body["messages"].as_array().unwrap()[1..], owner);
}

/// A stop without the token, or with a wrong one, is refused.
async fn refused(core: &Core) {
    for token in [None, Some("wrong-token")] {
        let response = stop(core, "alpha", token).await;
        assert_eq!(response.status(), 401);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"error": {"code": "unauthorized", "message": "the session token is missing or wrong"}})
        );
    }
}

#[tokio::test]
async fn the_stop_path_takes_the_token_and_changes_nothing_when_no_turn_runs() {
    let database = support::database("talk_stop_idle");
    alpha(&database);
    let (release, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![Reply::Gated(vec!["An answer.".into()], gate)]);
    let core = Core::start(&database, &magpie);
    refused(&core).await;
    let mut running = send(&core, "alpha", "Hello.").await;
    let mut body = String::new();
    read(&mut running, &mut body, Some("event: assistant.delta")).await;
    refused(&core).await;
    release.send(()).unwrap();
    read(&mut running, &mut body, None).await;
    let frames = frames(&body);
    let events = events(&frames);
    assert_eq!(
        events[events.len() - 3..],
        ["assistant.completed", "run.completed", "done"]
    );
    let before = history(&core, "alpha").await;

    // beta never talked; it is not even an agent.
    for agent in ["alpha", "beta"] {
        assert_eq!(stop(&core, agent, Some(TOKEN)).await.status(), 204);
    }

    assert_eq!(turns(&database).await, ["complete"]);
    assert_eq!(history(&core, "alpha").await, before);
}

/// A core that offers the probe tool beside read_file.
fn probing(database: &Database, magpie: &Magpie) -> Core {
    Core::start_with(database, magpie, &[("LINA_CORE_PROBE", "1")])
}

/// An empty probe log of this name under the target's temporary directory.
fn log(name: &str) -> PathBuf {
    let log = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.log"));
    fs::write(&log, "").unwrap();
    log
}

/// A call of the probe tool that logs to `log`.
fn probe(id: &str, log: &Path, writes: bool, hold: bool) -> (String, String, Value) {
    (
        id.to_owned(),
        "probe".to_owned(),
        json!({"log": log, "writes": writes, "hold": hold}),
    )
}

/// How often the probe ran with this log.
fn runs(log: &Path) -> usize {
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter(|line| *line == "run")
        .count()
}

/// The pid of the process a held probe started, once its log has it.
async fn pid(log: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(pid) = fs::read_to_string(log)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("pid "))
        {
            return pid.to_owned();
        }
        assert!(Instant::now() < deadline, "no pid in {}", log.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Returns once no process has this pid.
async fn gone(pid: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
    {
        assert!(Instant::now() < deadline, "process {pid} still runs");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A turn whose probe call has its result stored ends while its final answer streams, by a kill of the core or by a
/// stop: the call and its result stay, the next request carries them, and the probe ran once.
async fn a_stored_result_stays(name: &str, kill: bool) {
    let database = support::database(name);
    alpha(&database);
    let log = log(name);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![probe("call_probe", &log, true, false)]),
        Reply::Hold(vec!["Half of ".into(), "an answer".into()]),
        Reply::Stream(vec!["A whole answer.".into()], None),
    ]);
    let core = probing(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut body = String::new();
    // The final answer streams once the round's results are stored.
    read(&mut first, &mut body, Some("event: assistant.delta")).await;
    let core = if kill {
        // Drop kills the core with SIGKILL.
        drop(core);
        probing(&database, &magpie)
    } else {
        assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
        read(&mut first, &mut body, None).await;
        let first = frames(&body);
        assert_eq!(
            events(&first),
            [
                "talk.started",
                "run.started",
                "tool.started",
                "tool.completed",
                "message.started",
                "assistant.delta",
                "run.cancelled",
                "done"
            ]
        );
        assert_eq!(
            data(&first, "run.cancelled")[0]["message_id"],
            first[0].data["message_id"]
        );
        assert_eq!(turns(&database).await, ["interrupted"]);
        core
    };

    let second = post(&core, "alpha", "Second.").await;

    let events = events(&second);
    assert_eq!(
        events[events.len() - 3..],
        ["assistant.completed", "run.completed", "done"]
    );
    assert_eq!(stored(&database).await.0, ["interrupted", "complete"]);
    let sent: Vec<Vec<Value>> = magpie
        .requests()
        .iter()
        .map(|request| request.body["messages"].as_array().unwrap().clone())
        .collect();
    assert_eq!(sent.len(), 3);
    // The request whose answer was cut: the owner's message, the call and its result.
    let roles: Vec<&str> = sent[1][1..]
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool"]);
    assert_eq!(sent[1][2]["tool_calls"][0]["id"], "call_probe");
    assert_eq!(
        sent[1][3],
        json!({"role": "tool", "tool_call_id": "call_probe", "content": r#"{"ran":true}"#})
    );
    let mut carried = sent[1].clone();
    carried.push(second[1].data["user_message"].clone());
    assert_eq!(sent[2], carried);
    assert_eq!(runs(&log), 1);
    assert_eq!(
        states(&database).await,
        [("call_probe".into(), "done".into())]
    );
}

#[tokio::test]
async fn a_tool_result_stored_before_a_kill_stays_and_the_tool_ran_once() {
    a_stored_result_stays("talk_kill_after_result", true).await;
}

#[tokio::test]
async fn a_stop_after_a_stored_tool_result_keeps_the_call_and_its_result() {
    a_stored_result_stays("talk_stop_after_result", false).await;
}

#[tokio::test]
async fn a_stop_ends_running_tools_and_keeps_only_a_call_with_an_effect() {
    let database = support::database("talk_stop_tools");
    alpha(&database);
    let (effect, reads) = (log("talk_stop_tools_effect"), log("talk_stop_tools_read"));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            probe("call_effect", &effect, true, true),
            probe("call_read", &reads, false, true),
        ]),
        Reply::Calls(vec![probe("call_effect", &effect, true, true)]),
        Reply::Stream(vec!["Moving on.".into()], None),
    ]);
    let core = probing(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let pids = [pid(&effect).await, pid(&reads).await];

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);

    let mut body = String::new();
    read(&mut first, &mut body, None).await;
    assert_eq!(
        events(&frames(&body)),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "tool.started",
            "run.cancelled",
            "done"
        ]
    );
    for pid in &pids {
        gone(pid).await;
    }
    assert_eq!(
        states(&database).await,
        [
            ("call_effect".into(), "unknown".into()),
            ("call_read".into(), "unknown".into())
        ]
    );
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["interrupted"]);
    let rows: Vec<(&str, Option<i32>, Option<&str>)> = messages
        .iter()
        .map(|(role, _, calls, call)| (role.as_str(), *calls, call.as_deref()))
        .collect();
    assert_eq!(
        rows,
        [
            ("user", None, None),
            ("assistant", Some(2), None),
            ("tool", None, Some("call_effect"))
        ]
    );
    let unknown = &messages[2].1;
    let result: Value = serde_json::from_str(unknown).unwrap();
    assert_eq!(result["code"], "outcome_unknown");

    let second = post(&core, "alpha", "Second.").await;

    // The call sent again is answered from the store; it never starts.
    assert_eq!(
        events(&second),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    assert_eq!(stored(&database).await.0, ["interrupted", "complete"]);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    let arguments = probe("call_effect", &effect, true, true).2.to_string();
    assert_eq!(
        sent[1].body["messages"].as_array().unwrap()[1..],
        [
            json!({"role": "user", "content": messages[0].1}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": "call_effect", "type": "function",
                "function": {"name": "probe", "arguments": arguments}}]}),
            json!({"role": "tool", "tool_call_id": "call_effect", "content": unknown}),
            second[1].data["user_message"].clone(),
        ]
    );
    let answered = ("call_effect".to_owned(), unknown.clone());
    assert_eq!(results(&sent[2].body), [answered.clone(), answered]);
    assert_eq!((runs(&effect), runs(&reads)), (1, 1));
}

/// A stop ends its turn within this, however long the stall it meets lasts.
const STOPPED_WITHIN: Duration = Duration::from_secs(5);

/// Posts a stop, and waits for the store to show the turn interrupted; both within STOPPED_WITHIN.
async fn stopped_within(core: &Core, database: &Database) {
    tokio::time::timeout(STOPPED_WITHIN, async {
        assert_eq!(stop(core, "alpha", Some(TOKEN)).await.status(), 204);
        while turns(database).await != ["interrupted"] {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the stop did not end the turn within STOPPED_WITHIN");
}

/// The text of a reply many times larger than the socket buffers between the core and a reader that reads none of it.
const UNREAD: usize = 16 << 20;

#[tokio::test]
async fn a_stop_ends_the_turn_while_its_reader_reads_nothing() {
    let database = support::database("talk_stop_stalled_reader");
    alpha(&database);
    let chunk = "x".repeat(32 << 10);
    let chunks = UNREAD / chunk.len();
    let magpie = Magpie::start(vec![Reply::Hold(vec![chunk; chunks])]);
    let core = Core::start(&database, &magpie);
    let mut unread = send(&core, "alpha", "Say a lot.").await;
    // magpie sent the whole reply, so the core has streamed far more of it than the sockets to the reader hold.
    let deadline = Instant::now() + Duration::from_secs(30);
    while magpie.written() == 0 {
        assert!(
            Instant::now() < deadline,
            "magpie never sent the whole reply"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    stopped_within(&core, &database).await;

    let mut body = String::new();
    read(&mut unread, &mut body, None).await;
    let frames = frames(&body);
    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.cancelled", "done"]);
}

#[tokio::test]
async fn a_stop_ends_the_turn_while_its_results_wait_to_be_stored() {
    let database = support::database("talk_stop_storing");
    alpha(&database);
    let workdir = workdir(&database, "talk_stop_storing");
    for name in ["a", "b"] {
        fs::write(
            workdir.join(format!("{name}.txt")),
            format!("file {name}\n"),
        )
        .unwrap();
    }
    let read =
        |id: &str, path: &str| (id.to_owned(), "read_file".to_owned(), json!({"path": path}));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![read("call_a", "a.txt"), read("call_b", "b.txt")]),
        Reply::Stream(vec!["Next answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the second tool row waits on an advisory lock this test holds, the first already inserted in the
    // same transaction.
    let owner = owner(&database).await;
    hold(&owner, "NEW.tool_call_id = 'call_b'").await;
    let _stream = send(&core, "alpha", "First.").await;
    held(&owner).await;

    stopped_within(&core, &database).await;

    // The stop cancelled the insert that waited on the lock, with its connection; the trigger goes.
    owner
        .batch_execute("DROP TRIGGER hold ON memory.messages; SELECT pg_advisory_unlock(1089);")
        .await
        .unwrap();
    let second = post(&core, "alpha", "Second.").await;

    let events = events(&second);
    assert_eq!(
        events[events.len() - 3..],
        ["assistant.completed", "run.completed", "done"]
    );
    let (_, messages) = stored(&database).await;
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[1].body["messages"].as_array().unwrap()[1..],
        [
            json!({"role": "user", "content": messages[0].1}),
            second[1].data["user_message"].clone(),
        ]
    );
}

#[tokio::test]
async fn a_stop_ends_the_turn_while_its_answer_waits_to_be_stored() {
    let database = support::database("talk_stop_answering");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["A first answer.".into()], None),
        Reply::Stream(vec!["A second answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the final answer waits on an advisory lock this test holds, the turn already marked complete in the
    // same transaction.
    let owner = owner(&database).await;
    hold(&owner, "NEW.role = 'assistant'").await;
    let mut first = send(&core, "alpha", "First.").await;
    held(&owner).await;

    stopped_within(&core, &database).await;

    // The lock is still held, and the stream ends all the same.
    let mut body = String::new();
    tokio::time::timeout(STOPPED_WITHIN, read(&mut first, &mut body, None))
        .await
        .expect("the stream did not end within STOPPED_WITHIN");
    let first = frames(&body);
    assert_eq!(
        events(&first),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "run.cancelled",
            "done"
        ]
    );
    assert_eq!(
        data(&first, "run.cancelled")[0]["message_id"],
        first[0].data["message_id"]
    );
    owner
        .batch_execute("DROP TRIGGER hold ON memory.messages; SELECT pg_advisory_unlock(1089);")
        .await
        .unwrap();
    let second = post(&core, "alpha", "Second.").await;

    assert_eq!(
        data(&second, "assistant.completed")[0]["content"],
        "A second answer."
    );
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["interrupted", "complete"]);
    let roles: Vec<&str> = messages.iter().map(|message| message.0.as_str()).collect();
    assert_eq!(roles, ["user", "user", "assistant"]);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[1].body["messages"].as_array().unwrap()[1..],
        [
            json!({"role": "user", "content": messages[0].1}),
            second[1].data["user_message"].clone(),
        ]
    );
}
