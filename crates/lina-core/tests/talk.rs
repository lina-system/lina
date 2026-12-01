//! The talk route of `lina-core serve` (lina#1114): the real binary against a test store and a mock magpie, every
//! streamed frame validated against `AgentTalkEvent` of docs/api/talk-client.yaml.

mod magpie;
mod server;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use magpie::{Magpie, Reply};
use serde_json::{Value, json};
use server::{Core, KEY, TOKEN};
use support::Database;
use tokio_postgres::NoTls;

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

/// Magpie got `count` requests, each with the key, the conversation and the agent's default effort.
fn sent(magpie: &Magpie, frames: &[Frame], count: usize) {
    let requests = magpie.requests();
    assert_eq!(requests.len(), count);
    for request in &requests {
        assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
        assert_eq!(request.headers["session-id"], frames[0].data["session_id"]);
        assert_eq!(request.body["reasoning_effort"], "medium");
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
    sent(&magpie, &frames, 2);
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
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Busy(0), Reply::Busy(0), Reply::Busy(0)]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Hello.").await;

    assert_eq!(
        events(&frames),
        ["talk.started", "run.started", "error", "done"]
    );
    assert_eq!(turns(&database).await, ["failed"]);
    sent(&magpie, &frames, 3);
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

#[tokio::test]
async fn a_read_file_call_is_stored_then_read_then_answered() {
    let database = support::database("talk_tool_round");
    alpha(&database);
    // The core runs in crates/lina-core, whose own Cargo.toml starts with "[package]".
    let file = workdir(&database, "talk_tool_round").join("Cargo.toml");
    fs::write(&file, "first text, before the call row\n").unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_read".into(),
            "read_file".into(),
            json!({"path": "Cargo.toml"}),
        )]),
        Reply::Stream(
            vec!["The file says second.".into()],
            Some(json!({"total_tokens": 9})),
        ),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the call row waits on an advisory lock this test holds.
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
        .batch_execute(
            "CREATE FUNCTION memory.hold_call_row() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_advisory_xact_lock(1089); RETURN NEW; END $$;
            CREATE TRIGGER hold_call_row BEFORE INSERT ON memory.messages FOR EACH ROW
                WHEN (NEW.tool_calls IS NOT NULL) EXECUTE FUNCTION memory.hold_call_row();
            SELECT pg_advisory_lock(1089);",
        )
        .await
        .unwrap();

    let (frames, ()) = tokio::join!(post(&core, "alpha", "Read the file."), async {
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
            assert!(Instant::now() < deadline, "the core never stored a call row");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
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
            "tool.completed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    for event in ["tool.started", "tool.completed"] {
        let tool = data(&frames, event)[0];
        assert_eq!(
            (&tool["call_id"], &tool["tool_name"], &tool["preview"]),
            (
                &json!("call_read"),
                &json!("read_file"),
                &json!("Cargo.toml")
            )
        );
    }
    let reply = &data(&frames, "message.started")[0]["message"]["id"];
    assert_eq!(data(&frames, "run.completed")[0]["message_id"], *reply);

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let offered = sent[0].body["tools"].as_array().unwrap();
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0]["type"], "function");
    assert_eq!(offered[0]["function"]["name"], "read_file");
    let messages = sent[1].body["messages"].as_array().unwrap();
    let [.., call, result] = &messages[..] else {
        panic!("{messages:?}");
    };
    assert_eq!(
        *call,
        json!({"role": "assistant", "content": "", "tool_calls": [{"id": "call_read", "type": "function",
            "function": {"name": "read_file", "arguments": json!({"path": "Cargo.toml"}).to_string()}}]})
    );
    assert_eq!(
        (&result["role"], &result["tool_call_id"]),
        (&json!("tool"), &json!("call_read"))
    );
    let read = result["content"].as_str().unwrap();
    assert!(read.contains("second text, after the call row"), "{read}");
    for absent in ["first text", "[package]"] {
        assert!(!read.contains(absent), "{read}");
    }

    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let rows: Vec<(String, Option<String>, Option<String>)> = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT role, tool_calls -> 0 ->> 'id', tool_call_id FROM memory.messages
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
    let call = Some("call_read".to_owned());
    assert_eq!(
        rows,
        [
            ("user".to_owned(), None, None),
            ("assistant".to_owned(), call.clone(), None),
            ("tool".to_owned(), None, call),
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
