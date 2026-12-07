//! A turn of an app conversation on the engine (lina#106): `lina-core serve --engine` against a test store, with the
//! stand-in engine in place of the real one. The stand-in writes the frames a message names (tests/fixtures/
//! engine_stand_in.rs) and keeps every frame the core sent it, so each test reads what the core answered as the engine
//! heard it, beside the talk stream, the history, the to-do routes and the rows.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use magpie::Magpie;
use serde_json::{Value, json};
use server::{Core, TOKEN};
use support::Database;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

/// How the core answers a call that waits for the person's yes: the card sentence of crate::host.
const CARD: &str = "This call did not run: it needs the person's yes.";
/// What a call of a tool the table does not hold reads.
const MISSING: &str = "does not exist";
/// The longest a test waits for one thing.
const WAIT: Duration = Duration::from_secs(60);

/// The stand-in as `--engine` names it: a script that starts it with the arguments it reads, whatever the core passes.
struct Engine {
    script: PathBuf,
    record: PathBuf,
}

fn engine(name: &str) -> Engine {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("engine-turn-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let record = dir.join("record");
    let script = dir.join("engine");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nexec '{}' '{}' '{}' hello '{}'\n",
            env!("CARGO_BIN_EXE_engine-stand-in"),
            dir.join("env").display(),
            dir.join("pids").display(),
            record.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    Engine { script, record }
}

impl Engine {
    fn core(&self, database: &Database, magpie: &Magpie) -> Core {
        Core::start_with_args(
            database,
            magpie,
            &["--engine", self.script.to_str().unwrap()],
        )
    }

    /// Every frame the core sent the stand-in from `open` on, across its processes, in order.
    fn sent(&self) -> Vec<Value> {
        let path = format!("{}.sent", self.record.display());
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The answer the core sent to the request `id`.
    fn answer(&self, id: &str) -> Value {
        self.sent()
            .into_iter()
            .rfind(|frame| {
                frame["id"] == id && (frame["type"] == "tool_result" || frame["type"] == "verdict")
            })
            .unwrap_or_else(|| panic!("the core sent no answer to {id}"))
    }

    /// The names of the host tools the last `open` offered.
    fn tools(&self) -> Vec<String> {
        let open = self
            .sent()
            .into_iter()
            .rfind(|frame| frame["type"] == "open")
            .expect("the core opened a session");
        open["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }
}

fn alpha(database: &Database) {
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn api(core: &Core) -> String {
    core.agents.strip_suffix("/agents").unwrap().to_owned()
}

/// Posts a message to alpha and reads its stream to the end: the (event, data) of each frame.
async fn post(core: &Core, message: &str) -> Vec<(String, Value)> {
    let response = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": message}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = tokio::time::timeout(WAIT, response.text())
        .await
        .expect("the stream ended")
        .unwrap();
    body.split("\n\n")
        .filter(|block| !block.trim().is_empty() && !block.starts_with(':'))
        .map(|block| {
            let field = |name: &str| {
                block
                    .lines()
                    .find_map(|line| line.strip_prefix(name))
                    .unwrap_or_else(|| panic!("no {name:?} in {block:?}"))
                    .to_owned()
            };
            (
                field("event: "),
                serde_json::from_str(&field("data: ")).unwrap(),
            )
        })
        .collect()
}

/// A message that makes the stand-in write these frames, wait for the answer to each request among them, and settle.
fn awaiting(frames: &Value) -> String {
    format!("await:{frames}")
}

async fn exchange(request: reqwest::RequestBuilder) -> (u16, Value) {
    let response = request
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

/// The person's open items.
async fn on_person(core: &Core) -> Vec<Value> {
    let url = format!("{}/work/items?on_person=true", api(core));
    let (status, listed) = exchange(client().get(url)).await;
    assert_eq!(status, 200);
    listed["items"].as_array().unwrap().clone()
}

async fn history(core: &Core) -> Value {
    let url = format!("{}/alpha/talk", core.agents);
    let (status, history) = exchange(client().get(url)).await;
    assert_eq!(status, 200);
    history
}

async fn owner(database: &Database) -> Client {
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
}

/// The (turn, state) of each turn of alpha's conversations, in order.
async fn turns(owner: &Client) -> Vec<(Uuid, String)> {
    owner
        .query(
            "SELECT turn_id, state FROM memory.turns WHERE agent_id = 'alpha' ORDER BY seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

/// Waits until alpha has `count` turns and none of them is queued or running.
async fn settled(owner: &Client, count: usize) -> Vec<(Uuid, String)> {
    let deadline = Instant::now() + WAIT;
    loop {
        let turns = turns(owner).await;
        if turns.len() == count
            && turns
                .iter()
                .all(|(_, state)| state != "queued" && state != "running")
        {
            return turns;
        }
        assert!(
            Instant::now() < deadline,
            "the turns never settled: {turns:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// An `ask` as the engine sends it for its own tool: the tier and the targets the tool reports, when it reports any.
fn ask(id: &str, tool: &str, arguments: Value, tier: &str, targets: Option<&[&Path]>) -> Value {
    let mut frame =
        json!({"type": "ask", "id": id, "tool": tool, "arguments": arguments, "tier": tier});
    if let Some(targets) = targets {
        frame["targets"] = json!(targets);
    }
    frame
}

/// The ask of a command: the engine's terminal reports no targets.
fn command(id: &str, text: &str) -> Value {
    ask(id, "bash", json!({"command": text}), "exec", None)
}

fn tool_call(id: &str, tool: &str, arguments: Value) -> Value {
    json!({"type": "tool_call", "id": id, "tool": tool, "arguments": arguments})
}

#[tokio::test]
async fn a_message_is_answered_by_a_turn_on_the_engine() {
    let database = support::database("engine_turn_answer");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("answer");
    let core = engine.core(&database, &magpie);
    let line = json!({
        "type": "message",
        "id": "e1",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "The build is green."}]},
    });
    let frames = json!([
        {"type": "line", "line": line.to_string()},
        {"type": "settled", "says": 1, "outcome": "completed"},
    ]);

    let stream = post(&core, &format!("send:{frames}")).await;

    let events: Vec<&str> = stream.iter().map(|(event, _)| event.as_str()).collect();
    assert_eq!(
        events,
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ],
        "{stream:?}"
    );
    let (_, completed) = &stream[4];
    assert_eq!(completed["content"], "The build is green.");
    assert_eq!(stream[5].1["message_id"], completed["message_id"]);
    let history = history(&core).await;
    let said: Vec<&Value> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "assistant")
        .collect();
    assert_eq!(said.len(), 1, "{history}");
    assert_eq!(said[0]["content"], "The build is green.");
    assert_eq!(said[0]["id"], completed["message_id"]);
    let owner = owner(&database).await;
    let turns = settled(&owner, 1).await;
    assert_eq!(turns[0].1, "complete");
    let rows: Vec<Option<Uuid>> = owner
        .query(
            "SELECT turn_id FROM memory.messages WHERE agent_id = 'alpha' AND role = 'assistant'",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(rows, [Some(turns[0].0)]);
    let say = engine
        .sent()
        .into_iter()
        .find(|frame| frame["type"] == "say")
        .unwrap();
    let opening: String = owner
        .query_one(
            "SELECT content FROM memory.messages WHERE turn_id = $1 AND role = 'user'",
            &[&turns[0].0],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        say["text"], opening,
        "the say is the stored message as it is"
    );
}

/// Small valid arguments for each host tool. A tool the table gains fails the test until it has a line here.
fn arguments(tool: &str) -> Value {
    match tool {
        "clarify" => json!({"question": "Which day?", "choices": ["Monday", "Friday"]}),
        "goal_open" => {
            json!({"title": "Tidy the notes", "purpose": "Keep the notes short", "direction": "Cut old entries"})
        }
        "goal_tell" => json!({"goal": "no-such-goal"}),
        "open" => json!({"ref": "no-such-ref"}),
        "remember" => json!({"text": "The person likes short notes."}),
        "report" => {
            json!({"title": "Notes", "summary": "Short", "body": "The notes are short.", "line": "Short notes"})
        }
        "routine_set" => json!({"name": "daily-notes"}),
        "search" => json!({"query": "notes"}),
        "secrets" => json!({"action": "list"}),
        "todo_close" => json!({"todo": "no-such-todo", "answer": "done", "source": "the notes"}),
        "todo_open" => json!({"what": "Read the notes"}),
        "work_list" => json!({}),
        other => panic!("no arguments for the host tool {other}: add a line for it"),
    }
}

#[tokio::test]
async fn each_host_tool_answers_through_the_boundary() {
    let database = support::database("engine_turn_host_tools");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("host-tools");
    let core = engine.core(&database, &magpie);
    post(&core, &awaiting(&json!([]))).await;
    let tools = engine.tools();
    assert!(tools.contains(&"search".to_owned()), "{tools:?}");
    assert!(!tools.contains(&"terminal".to_owned()), "{tools:?}");
    let mut calls: Vec<Value> = tools
        .iter()
        .map(|tool| tool_call(&format!("h-{tool}"), tool, arguments(tool)))
        .collect();
    calls.push(tool_call(
        "h-terminal",
        "terminal",
        json!({"command": "ls"}),
    ));

    post(&core, &awaiting(&Value::Array(calls))).await;

    for tool in &tools {
        let answer = engine.answer(&format!("h-{tool}"));
        assert_eq!(answer["type"], "tool_result");
        let text = answer["text"].as_str().unwrap();
        assert!(!text.contains(MISSING), "{tool}: {text}");
        let result: Value = serde_json::from_str(text).unwrap();
        assert_eq!(answer["is_error"], result.get("error").is_some(), "{tool}");
    }
    let refused = engine.answer("h-terminal");
    assert!(
        refused["text"].as_str().unwrap().contains(MISSING),
        "{refused}"
    );
    assert_eq!(refused["is_error"], true);
}

#[tokio::test]
async fn a_hardline_command_and_a_credential_write_are_blocked_with_the_rules_reason() {
    let database = support::database("engine_turn_blocked");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("blocked");
    let core = engine.core(&database, &magpie);
    let credential = core.home.join(".env");
    let asks = json!([
        command("b-rm", "rm -rf /"),
        // The engine reports the file it resolved, whatever the path argument spells.
        ask(
            "b-env",
            "write",
            json!({"path": "@~/.env", "content": "TOKEN=x"}),
            "write",
            Some(&[&credential]),
        ),
        ask(
            "b-none",
            "write",
            json!({"path": "notes.md"}),
            "write",
            None
        ),
    ]);

    post(&core, &awaiting(&asks)).await;

    let rm = engine.answer("b-rm");
    assert_eq!(rm["verdict"], "block");
    assert_eq!(rm["reason"], "recursive delete of root filesystem");
    let env = engine.answer("b-env");
    assert_eq!(env["verdict"], "block");
    let reason = env["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("Write denied:")
            && reason.ends_with("is a protected system/credential file."),
        "{reason}"
    );
    let none = engine.answer("b-none");
    assert_eq!(none["verdict"], "block");
    assert!(
        none["reason"]
            .as_str()
            .unwrap()
            .contains("not available here"),
        "{none}"
    );
    assert!(on_person(&core).await.is_empty(), "a block opens no card");
}

#[tokio::test]
async fn a_command_that_asks_is_a_card_whose_approval_lets_it_run_once_after_a_restart() {
    let database = support::database("engine_turn_card");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("card");
    let push = "git push --force origin main";
    let mut core = engine.core(&database, &magpie);

    post(
        &core,
        &awaiting(&json!([command("c-1", push), command("c-2", push)])),
    )
    .await;

    for id in ["c-1", "c-2"] {
        let answer = engine.answer(id);
        assert_eq!(answer["verdict"], "block");
        assert!(
            answer["reason"].as_str().unwrap().starts_with(CARD),
            "{answer}"
        );
    }
    let todos = on_person(&core).await;
    assert_eq!(
        todos.len(),
        1,
        "the same call asked twice is one to-do: {todos:?}"
    );
    assert_eq!(todos[0]["todo"]["options"], json!(["approve", "reject"]));
    let history = history(&core).await;
    let cards: Vec<&Value> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["ref"]["kind"] == "item")
        .collect();
    assert_eq!(cards.len(), 1, "{history}");
    assert_eq!(cards[0]["ref"]["id"], todos[0]["id"]);

    let url = format!(
        "{}/work/items/{}/answer",
        api(&core),
        todos[0]["id"].as_str().unwrap()
    );
    let (status, _) = exchange(client().post(url).json(&json!({"option": "approve"}))).await;
    assert_eq!(status, 200);
    let owner = owner(&database).await;
    let turns = settled(&owner, 2).await;
    let answered: i64 = owner
        .query_one(
            "SELECT count(*) FROM memory.messages WHERE turn_id = $1 AND native ? 'answers'",
            &[&turns[1].0],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(answered, 1, "the answer queued a turn that carries it");

    core.terminate();
    let core = engine.core(&database, &magpie);
    post(&core, &awaiting(&json!([command("c-3", push)]))).await;
    post(&core, &awaiting(&json!([command("c-4", push)]))).await;

    assert_eq!(engine.answer("c-3")["verdict"], "allow");
    let again = engine.answer("c-4");
    assert_eq!(again["verdict"], "block");
    assert!(
        again["reason"].as_str().unwrap().starts_with(CARD),
        "{again}"
    );
}

#[tokio::test]
async fn a_write_to_an_instruction_file_is_a_card_named_by_the_file_the_engine_resolved() {
    let database = support::database("engine_turn_write_card");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("write-card");
    let core = engine.core(&database, &magpie);
    let folder = engine.record.parent().unwrap();
    let agents = folder.join("AGENTS.md");
    let notes = folder.join("notes.md");
    // The engine unwrapped `[AGENTS.md]` itself; the core reads only the file it reports.
    let asks = json!([
        ask(
            "w-agents",
            "write",
            json!({"path": "[AGENTS.md]", "content": "be kind"}),
            "write",
            Some(&[&agents]),
        ),
        ask(
            "w-notes",
            "write",
            json!({"path": "notes.md", "content": "hello"}),
            "write",
            Some(&[&notes]),
        ),
    ]);

    post(&core, &awaiting(&asks)).await;

    let carded = engine.answer("w-agents");
    assert_eq!(carded["verdict"], "block");
    assert!(
        carded["reason"].as_str().unwrap().starts_with(CARD),
        "{carded}"
    );
    assert_eq!(engine.answer("w-notes")["verdict"], "allow");
    let todos = on_person(&core).await;
    assert_eq!(todos.len(), 1, "{todos:?}");
    assert_eq!(todos[0]["todo"]["options"], json!(["approve", "reject"]));
}

#[tokio::test]
async fn a_stop_ends_the_turn_on_the_engine_as_interrupted() {
    let database = support::database("engine_turn_stop");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("stop");
    let core = engine.core(&database, &magpie);
    let owner = owner(&database).await;
    let talking = post(&core, "stoppable");
    tokio::pin!(talking);
    let deadline = Instant::now() + WAIT;
    // The stop goes out once the turn runs on the engine, so it meets a turn the engine is in.
    while !engine.sent().iter().any(|frame| frame["type"] == "say") {
        assert!(
            Instant::now() < deadline,
            "the turn never reached the engine"
        );
        tokio::select! {
            _ = &mut talking => panic!("the turn ended before the stop"),
            () = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }

    let stopped = client()
        .post(format!("{}/alpha/talk/stop", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();

    assert_eq!(stopped.status(), 204);
    let stream = talking.await;
    let events: Vec<&str> = stream.iter().map(|(event, _)| event.as_str()).collect();
    assert_eq!(
        events[events.len() - 2..],
        ["run.cancelled", "done"],
        "{events:?}"
    );
    assert_eq!(settled(&owner, 1).await[0].1, "interrupted");
    assert!(
        engine.sent().iter().any(|frame| frame["type"] == "stop"),
        "the engine was told to stop"
    );
}

#[tokio::test]
async fn a_clarify_call_answers_at_once_and_is_the_persons_todo() {
    let database = support::database("engine_turn_clarify");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("clarify");
    let core = engine.core(&database, &magpie);
    let question = json!({"question": "Which day?", "choices": ["Monday", "Friday"]});

    let stream = post(
        &core,
        &awaiting(&json!([tool_call("q-1", "clarify", question)])),
    )
    .await;

    assert_eq!(stream.last().unwrap().0, "done");
    let answer = engine.answer("q-1");
    assert_eq!(answer["type"], "tool_result");
    assert_eq!(answer["is_error"], false);
    let result: Value = serde_json::from_str(answer["text"].as_str().unwrap()).unwrap();
    assert!(result["asked"].is_string(), "{result}");
    let todos = on_person(&core).await;
    assert_eq!(todos.len(), 1, "{todos:?}");
    assert_eq!(todos[0]["title"], "Which day?");
    assert_eq!(todos[0]["todo"]["options"], json!(["Monday", "Friday"]));
}
