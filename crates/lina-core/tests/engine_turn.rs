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

    /// Every `say` the core sent, in order.
    fn says(&self) -> Vec<Value> {
        self.sent()
            .into_iter()
            .filter(|frame| frame["type"] == "say")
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
    post_body(core.agents.clone(), json!({"message": message})).await
}

async fn post_body(agents: String, body: Value) -> Vec<(String, Value)> {
    let response = client()
        .post(format!("{agents}/alpha/talk"))
        .header("x-hermes-session-token", TOKEN)
        .json(&body)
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
    let mut frame = json!({"type": "ask", "id": id, "call": id, "tool": tool, "arguments": arguments, "tier": tier});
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
    json!({"type": "tool_call", "id": id, "call": id, "tool": tool, "arguments": arguments})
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
#[tokio::test]
async fn the_engine_opens_at_the_turns_effort() {
    let database = support::database("engine_turn_effort");
    database.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "test-model",
        "--reasoning-effort",
        "low",
    ]);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("effort");
    let core = engine.core(&database, &magpie);
    let frames = json!([{"type": "settled", "says": 1, "outcome": "completed"}]);

    post(&core, &format!("send:{frames}")).await;

    let open = engine
        .sent()
        .into_iter()
        .find(|frame| frame["type"] == "open")
        .expect("the core opened a session");
    assert_eq!(open["effort"], "low");
}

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
async fn a_read_of_an_address_on_this_machine_is_a_card() {
    let database = support::database("engine_turn_private_read");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("private-read");
    let core = engine.core(&database, &magpie);
    let address = Path::new("http://127.0.0.1:8080/x");
    let asks = json!([ask(
        "p-1",
        "read",
        json!({"path": address}),
        "read",
        Some(&[address]),
    )]);

    post(&core, &awaiting(&asks)).await;

    let answer = engine.answer("p-1");
    assert_eq!(answer["verdict"], "block");
    assert!(
        answer["reason"].as_str().unwrap().starts_with(CARD),
        "{answer}"
    );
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

/// An engine may write a line after its turn settled. The store takes it before the conversation's next turn reads
/// the lines, or not at all: one that came later would follow lines its engine never saw, and after a compaction it
/// would be the only line the next engine reads back from.
#[tokio::test]
async fn no_line_of_an_engine_reaches_the_store_after_the_next_turn_read_the_lines() {
    let database = support::database("engine_turn_linger");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("linger");
    let core = engine.core(&database, &magpie);
    let owner = owner(&database).await;
    // The first engine holds its last line until the engine of the next turn has started.
    let held = json!([{"type": "line", "line": "held"}]);
    post(&core, &format!("linger:{held}")).await;
    let talking = post(&core, "stoppable");
    tokio::pin!(talking);
    let deadline = Instant::now() + WAIT;
    let first = fs::read_to_string(format!("{}.linger", engine.record.display())).unwrap();
    let gone = || {
        !std::process::Command::new("kill")
            .args(["-0", &first])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    // The second turn is on its engine and the first engine is gone: what it had to write is written.
    while engine.says().len() < 2 || !gone() {
        assert!(
            Instant::now() < deadline,
            "the second turn never ran beside an ended first engine"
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
    talking.await;
    settled(&owner, 2).await;

    let stored: Vec<String> = owner
        .query("SELECT line FROM memory.session_lines ORDER BY seq", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    let opened: Vec<String> =
        serde_json::from_str(&fs::read_to_string(&engine.record).unwrap()).unwrap();
    // After them come only the lines the stop carried for the next turn (lina#282), and never the held one.
    assert_eq!(
        stored[..opened.len()],
        opened,
        "the session changed a line the engine of its last turn was opened with"
    );
    assert!(
        !stored.iter().any(|line| line == "held"),
        "the session holds the line the first engine wrote after the next turn read the lines"
    );
}

#[tokio::test]
async fn a_busy_gateway_is_sent_retry_after_the_named_wait_and_a_refusal_is_not() {
    let database = support::database("engine_turn_retry");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("retry");
    let core = engine.core(&database, &magpie);
    let owner = owner(&database).await;
    let retries = || {
        let sent = engine.sent();
        sent.iter().filter(|frame| frame["type"] == "retry").count()
    };

    let asked = Instant::now();
    post(&core, "refused:503").await;
    assert!(asked.elapsed() >= Duration::from_secs(3), "the named wait");
    assert_eq!(retries(), 1);

    let stream = post(&core, "refused:400").await;
    assert!(events(&stream).contains(&"error"), "{stream:?}");
    assert_eq!(retries(), 1, "a refusal is final");
    let states: Vec<String> = settled(&owner, 2)
        .await
        .into_iter()
        .map(|(_, state)| state)
        .collect();
    assert_eq!(states, ["complete", "failed"]);
}

#[tokio::test]
async fn a_stop_while_a_retry_waits_ends_the_turn_as_interrupted() {
    let database = support::database("engine_turn_retry_stop");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("retry-stop");
    let core = engine.core(&database, &magpie);
    let owner = owner(&database).await;
    let talking = post(&core, "refused:503");
    tokio::pin!(talking);
    let deadline = Instant::now() + WAIT;
    while !engine.sent().iter().any(|frame| frame["type"] == "say") {
        assert!(
            Instant::now() < deadline,
            "the turn never reached the engine"
        );
        tokio::select! {
            _ = &mut talking => panic!("the turn ended without waiting"),
            () = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }
    // The stand-in settles at once; the core then waits three seconds.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let stopped = client()
        .post(format!("{}/alpha/talk/stop", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();

    assert_eq!(stopped.status(), 204);
    let stream = talking.await;
    assert_eq!(
        events(&stream)[events(&stream).len() - 2..],
        ["run.cancelled", "done"]
    );
    assert_eq!(settled(&owner, 1).await[0].1, "interrupted");
    assert!(engine.sent().iter().all(|frame| frame["type"] != "retry"));
}

#[tokio::test]
async fn an_engine_that_dies_leaves_its_last_standard_error_in_the_cores_log_only() {
    let database = support::database("engine_turn_stderr");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("stderr");
    let core = engine.core(&database, &magpie);
    let key = "sk-proj-abcdefghijklmnop123456";

    let stream = post(
        &core,
        &format!("complain-and-die:the add-on failed to load\nOPENAI_API_KEY={key}"),
    )
    .await;

    let (_, error) = stream
        .iter()
        .find(|(event, _)| event == "error")
        .expect("the turn failed");
    assert!(
        !error.to_string().contains("add-on"),
        "the tail never reaches the client: {error}"
    );
    core.logged("the add-on failed to load").await;
    let log = core.stderr().join("\n");
    assert!(log.contains("failed on the engine"), "{log}");
    assert!(!log.contains(key), "the tail is redacted: {log}");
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

/// An answer of the model as the engine writes its line, at `timestamp`.
fn answer_line(id: &str, timestamp: u64, text: &str) -> String {
    json!({
        "type": "message",
        "id": id,
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}], "timestamp": timestamp},
    })
    .to_string()
}

/// A message that makes the stand-in write these frames, then settle the one say it ran.
fn sending(frames: &[Value]) -> String {
    let mut frames = frames.to_vec();
    frames.push(json!({"type": "settled", "says": 1, "outcome": "completed"}));
    format!("send:{}", Value::Array(frames))
}

/// A tool result as the engine writes its line.
fn result_line(id: &str, call: &str, tool: &str, error: bool) -> String {
    json!({
        "type": "message",
        "id": id,
        "message": {"role": "toolResult", "toolCallId": call, "toolName": tool,
            "content": [{"type": "text", "text": "result"}], "isError": error},
    })
    .to_string()
}

#[tokio::test]
async fn the_stream_shows_each_tool_call_from_its_start_to_its_end() {
    let database = support::database("engine_turn_tool_frames");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("tool-frames");
    let core = engine.core(&database, &magpie);
    let push = "git push --force origin main";
    let calls = json!({
        "type": "message",
        "id": "t1",
        "message": {"role": "assistant", "timestamp": 1, "content": [
            {"type": "toolCall", "id": "h-1", "name": "search", "arguments": {"query": "notes"}},
            {"type": "toolCall", "id": "x-1", "name": "bash", "arguments": {"command": push}},
        ]},
    });
    let frames = json!([
        {"type": "line", "line": calls.to_string()},
        tool_call("h-1", "search", json!({"query": "notes"})),
        command("x-1", push),
        {"type": "line", "line": result_line("r1", "h-1", "search", false)},
        {"type": "line", "line": result_line("r2", "x-1", "bash", true)},
        {"type": "line", "line": answer_line("t2", 2, "Asked.")},
    ]);

    let stream = post(&core, &awaiting(&frames)).await;

    let tools: Vec<(&str, &str, &str, &str)> = stream
        .iter()
        .filter(|(event, _)| event.starts_with("tool."))
        .map(|(event, data)| {
            (
                event.as_str(),
                data["call_id"].as_str().unwrap(),
                data["step"].as_str().unwrap(),
                data["preview"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        tools,
        [
            ("tool.started", "h-1", "memory", "notes"),
            ("tool.started", "x-1", "running_a_command", push),
            ("tool.completed", "h-1", "memory", "notes"),
            ("tool.failed", "x-1", "running_a_command", push),
        ],
        "{stream:?}"
    );
    let last_tool = stream
        .iter()
        .rposition(|(event, _)| event.starts_with("tool."))
        .unwrap();
    let completed = stream
        .iter()
        .position(|(event, data)| event == "assistant.completed" && data["content"] == "Asked.")
        .expect("the answer completed");
    assert!(last_tool < completed, "{stream:?}");
}

/// The engine writes a session's lines again in a `rewrite` rather than appending one, a tool result's among them.
#[tokio::test]
async fn a_read_whose_result_line_comes_in_a_rewrite_is_a_source() {
    let database = support::database("engine_turn_read_rewrite");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("read-rewrite");
    let core = engine.core(&database, &magpie);
    let call = json!({
        "type": "message",
        "id": "t1",
        "message": {"role": "assistant", "timestamp": 1, "content": [
            {"type": "toolCall", "id": "f-1", "name": "read", "arguments": {"path": "plan.md"}},
        ]},
    })
    .to_string();
    let result = result_line("r1", "f-1", "read", false);
    let size = call.len() + result.len() + 2;
    let frames = [
        json!({"type": "line", "line": call}),
        json!({"type": "read", "tool": "read", "call": "f-1", "kind": "file",
            "source": "/srv/work/plan.md", "text": "The plan.\n"}),
        json!({"type": "rewrite", "from": 0, "lines": [call, result], "size": size}),
    ];

    post(&core, &sending(&frames)).await;

    let owner = owner(&database).await;
    assert_eq!(settled(&owner, 1).await[0].1, "complete");
    let kept: Vec<(String, String, String)> = owner
        .query(
            "SELECT s.origin, s.body, m.tool_call_id FROM memory.sources s
             JOIN memory.messages m USING (message_id) WHERE s.agent_id = 'alpha' AND s.kind = 'file'",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    let expected = (
        "/srv/work/plan.md".to_owned(),
        "The plan.\n".to_owned(),
        "f-1".to_owned(),
    );
    assert_eq!(kept, [expected]);
}

#[tokio::test]
async fn a_call_the_engine_never_answered_ends_failed_with_the_turn() {
    let database = support::database("engine_turn_open_call");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("open-call");
    let core = engine.core(&database, &magpie);
    let call = json!({
        "type": "message",
        "id": "t1",
        "message": {"role": "assistant", "timestamp": 1, "content": [
            {"type": "toolCall", "id": "x-1", "name": "bash", "arguments": {"command": "make"}},
        ]},
    });
    let frames = Value::Array(vec![json!({"type": "line", "line": call.to_string()})]);

    let stream = post(&core, &format!("send-and-die:{frames}")).await;

    let tools: Vec<(&str, &str)> = stream
        .iter()
        .filter(|(event, _)| event.starts_with("tool."))
        .map(|(event, data)| (event.as_str(), data["call_id"].as_str().unwrap()))
        .collect();
    assert_eq!(
        tools,
        [("tool.started", "x-1"), ("tool.failed", "x-1")],
        "{stream:?}"
    );
    let ended = stream
        .iter()
        .position(|(event, _)| event == "tool.failed")
        .unwrap();
    let error = stream
        .iter()
        .position(|(event, _)| event == "error")
        .expect("the turn failed");
    assert!(ended < error, "{stream:?}");
}

fn events(stream: &[(String, Value)]) -> Vec<&str> {
    stream.iter().map(|(event, _)| event.as_str()).collect()
}

async fn conversation(owner: &Client) -> Uuid {
    owner
        .query_one(
            "SELECT conversation_id FROM memory.conversations WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn the_opening_say_carries_the_turns_notes_and_the_prompt_stays_the_stored_one() {
    let database = support::database("engine_turn_notes");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("notes");
    let core = engine.core(&database, &magpie);
    let skill = core.home.join("skills/tidy");
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: tidy\ndescription: Tidies the notes.\n---\n\nTidy them.\n",
    )
    .unwrap();

    post(&core, &awaiting(&json!([]))).await;
    post(&core, &awaiting(&json!([]))).await;

    let says = engine.says();
    assert_eq!(says.len(), 2, "{says:?}");
    let first = says[0]["notes"]
        .as_str()
        .expect("the opening say has notes");
    assert!(first.starts_with("Today is "), "{first}");
    assert!(
        first.contains("\nModel: test-model. Reasoning effort: "),
        "{first}"
    );
    assert!(first.contains("\n\n[LINA skills]\n"), "{first}");
    assert!(first.contains("- tidy: Tidies the notes."), "{first}");
    let second = says[1]["notes"].as_str().expect("each turn has notes");
    assert!(!second.contains("tidy"), "a skill is told once: {second}");
    let owner = owner(&database).await;
    let turns = settled(&owner, 2).await;
    let noted: i64 = owner
        .query_one(
            "SELECT count(*) FROM memory.messages WHERE turn_id = $1 AND native ? 'skills'",
            &[&turns[0].0],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(noted, 1, "the note is a row of its turn");
    let stored: String = owner
        .query_one(
            "SELECT system_prompt FROM memory.conversations WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let opens: Vec<Value> = engine
        .sent()
        .into_iter()
        .filter(|frame| frame["type"] == "open")
        .collect();
    assert_eq!(opens.len(), 2);
    for open in opens {
        assert_eq!(open["system_prompt"], stored.as_str());
    }
}

fn skill(home: &Path, name: &str, description: &str) -> PathBuf {
    let folder = home.join("skills").join(name);
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join("SKILL.md");
    fs::write(
        &file,
        format!("---\nname: {name}\ndescription: {description}\n---\n\nDo it.\n"),
    )
    .unwrap();
    file
}

#[tokio::test]
async fn the_skills_note_on_the_engine_names_each_skill_file_once_whatever_the_old_loop_told() {
    let database = support::database("engine_turn_skills_note");
    alpha(&database);
    let magpie = Magpie::answering(|_| magpie::Reply::Stream(vec!["Hi.".to_owned()], None));
    let engine = engine("skills-note");
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("engine-turn-skills-note-home");
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    let lina_home = [("LINA_HOME", home.to_str().unwrap())];
    let engine_args = ["--engine", engine.script.to_str().unwrap()];
    let tidy = skill(&home, "tidy", "Tidies the notes.");
    let mut core = Core::launch(&database, &magpie, &lina_home, &[]);
    post(&core, "First.").await;
    core.terminate();
    let sort = skill(&home, "sort", "Sorts the notes.");

    let mut core = Core::launch(&database, &magpie, &lina_home, &engine_args);
    post(&core, &awaiting(&json!([]))).await;
    post(&core, &awaiting(&json!([]))).await;
    core.terminate();

    let says = engine.says();
    let notes = says[0]["notes"]
        .as_str()
        .expect("the opening say has notes");
    assert!(!notes.contains("skill_view"), "{notes}");
    assert!(notes.contains("with read"), "{notes}");
    // The old loop's note named tidy without the file the engine's read needs.
    for (line, file) in [
        ("- tidy: Tidies the notes.", &tidy),
        ("- sort: Sorts the notes.", &sort),
    ] {
        assert!(
            notes.contains(&format!("{line} ({})", file.display())),
            "{notes}"
        );
    }
    let again = says[1]["notes"].as_str().unwrap_or_default();
    assert!(
        !again.contains("tidy") && !again.contains("sort"),
        "the engine's note told them: {again}"
    );
    let core = Core::launch(&database, &magpie, &lina_home, &[]);
    post(&core, "Third.").await;
    let last = magpie.requests().pop().unwrap().body.to_string();
    assert_eq!(
        last.matches("- tidy: Tidies the notes.").count(),
        2,
        "the old loop's note and the engine's note told it: {last}"
    );
    assert_eq!(
        last.matches("- sort: Sorts the notes.").count(),
        1,
        "the engine's note told it: {last}"
    );
}

#[tokio::test]
async fn a_message_during_a_turn_steers_it_and_one_after_this_opens_the_next() {
    let database = support::database("engine_turn_steer");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("steer");
    let core = engine.core(&database, &magpie);
    let owner = owner(&database).await;
    // The stand-in holds the turn until the steer comes, then settles the first say before it runs the steer.
    let holding = post(&core, "hold");
    tokio::pin!(holding);
    let deadline = Instant::now() + WAIT;
    while engine.says().is_empty() {
        assert!(
            Instant::now() < deadline,
            "the turn never reached the engine"
        );
        tokio::select! {
            _ = &mut holding => panic!("the turn ended before the steer"),
            () = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }

    let after = tokio::spawn(post_body(
        core.agents.clone(),
        json!({
            "message": sending(&[json!({"type": "line", "line": answer_line("a1", 2, "Afterwards.")})]),
            "after_this": true,
        }),
    ));
    while turns(&owner).await.len() < 2 {
        assert!(
            Instant::now() < deadline,
            "the message after this was not queued"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let steered = post(
        &core,
        &sending(&[json!({"type": "line", "line": answer_line("s1", 1, "Steered.")})]),
    )
    .await;
    let held = holding.await;
    let after = after.await.unwrap();

    assert_eq!(events(&steered), ["talk.started", "done"], "{steered:?}");
    assert_eq!(steered[0].1["delivery"], "steered");
    let completed: Vec<&Value> = held
        .iter()
        .filter(|(event, _)| event == "assistant.completed")
        .map(|(_, data)| &data["content"])
        .collect();
    assert_eq!(
        completed,
        ["Steered."],
        "the settled the steer crossed did not end the turn: {held:?}"
    );
    assert_eq!(
        events(&held)[events(&held).len() - 2..],
        ["run.completed", "done"]
    );
    assert_eq!(after[0].1["delivery"], "queued");
    assert!(
        after
            .iter()
            .any(|(event, data)| event == "assistant.completed" && data["content"] == "Afterwards."),
        "{after:?}"
    );
    let turns = settled(&owner, 2).await;
    assert!(
        turns.iter().all(|(_, state)| state == "complete"),
        "{turns:?}"
    );
    let users: Vec<String> = owner
        .query(
            "SELECT content FROM memory.messages WHERE turn_id = $1 AND role = 'user'
                 AND native IS NULL ORDER BY message_id",
            &[&turns[0].0],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(
        users.len(),
        2,
        "the steer is a row of the running turn: {users:?}"
    );
    let says = engine.says();
    assert_eq!(says.len(), 3, "{says:?}");
    assert_eq!(says[1]["when"], "now");
    assert_eq!(says[1]["text"], users[1].as_str(), "the steer as stored");
    assert!(says[1].get("notes").is_none(), "a steer carries no notes");
    assert!(
        says[2]["notes"].is_string(),
        "the next turn opens with its notes"
    );
}

#[tokio::test]
async fn each_usage_frame_is_a_model_call_row_and_the_last_is_the_turns() {
    let database = support::database("engine_turn_usage");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("usage");
    let core = engine.core(&database, &magpie);
    let failed = json!({"type": "usage", "model": "test-model", "input": 100, "output": 20, "cache_read": 30,
        "cache_write": 5, "cost": 0.01, "started_at": 1_767_225_600_000_u64, "duration_ms": 1500,
        "first_token_ms": 300, "failed": true});
    let answered = json!({"type": "usage", "model": "test-model", "input": 10, "output": 2, "cache_read": 0,
        "cache_write": 0, "started_at": 1_767_225_602_000_u64, "duration_ms": 800, "failed": false});

    let stream = post(
        &core,
        &sending(&[
            failed,
            json!({"type": "line", "line": answer_line("u1", 1_767_225_602_000, "Done.")}),
            answered,
        ]),
    )
    .await;

    let owner = owner(&database).await;
    let turns = settled(&owner, 1).await;
    let calls: Vec<(String, i64, bool, i32, Option<i32>, Value)> = owner
        .query(
            "SELECT purpose, (extract(epoch FROM started_at) * 1000)::bigint, failed, duration_ms, first_token_ms,
                 usage
             FROM memory.model_calls WHERE turn_id = $1 AND agent_id = 'alpha' ORDER BY started_at",
            &[&turns[0].0],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| {
            (
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get(4),
                row.get(5),
            )
        })
        .collect();
    let last = json!({"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12,
        "prompt_tokens_details": {"cached_tokens": 0}});
    assert_eq!(
        calls,
        [
            (
                "turn".to_owned(),
                1_767_225_600_000,
                true,
                1500,
                Some(300),
                json!({"prompt_tokens": 135, "completion_tokens": 20, "total_tokens": 155,
                    "prompt_tokens_details": {"cached_tokens": 30}, "cost": 0.01}),
            ),
            (
                "turn".to_owned(),
                1_767_225_602_000,
                false,
                800,
                None,
                last.clone()
            ),
        ]
    );
    let usage: Value = owner
        .query_one(
            "SELECT usage FROM memory.turns WHERE turn_id = $1",
            &[&turns[0].0],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(usage, last);
    let completed = stream
        .iter()
        .find(|(event, _)| event == "run.completed")
        .unwrap();
    assert_eq!(completed.1["usage"], last);
}

#[tokio::test]
async fn an_answer_streams_in_bubbles_named_as_their_rows() {
    let database = support::database("engine_turn_bubbles");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine("bubbles");
    let core = engine.core(&database, &magpie);
    let at = 1_767_225_600_000_u64;
    let piece = |text: &str| json!({"type": "piece", "answer": at.to_string(), "text": text});

    let stream = post(
        &core,
        &sending(&[
            piece("One.\n\nT"),
            piece("wo."),
            json!({"type": "line", "line": answer_line("b1", at, "One.\n\nTwo.")}),
        ]),
    )
    .await;

    let owner = owner(&database).await;
    let conversation = conversation(&owner).await.simple();
    let ids: Vec<String> = (0..2)
        .map(|bubble| format!("agent:alpha:{conversation}:{at}:{bubble}"))
        .collect();
    let started: Vec<&str> = stream
        .iter()
        .filter(|(event, _)| event == "message.started")
        .map(|(_, data)| data["message"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(started, ids, "{stream:?}");
    let first_delta = stream
        .iter()
        .position(|(event, _)| event == "assistant.delta")
        .unwrap();
    let first_completed = stream
        .iter()
        .position(|(event, _)| event == "assistant.completed")
        .unwrap();
    assert!(
        first_delta < first_completed,
        "the text streams before the turn ends: {stream:?}"
    );
    let streamed: Vec<(String, String)> = stream
        .iter()
        .filter(|(event, _)| event == "assistant.completed")
        .map(|(_, data)| {
            (
                data["message_id"].as_str().unwrap().to_owned(),
                data["content"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let history = history(&core).await;
    let shown: Vec<(String, String)> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "assistant")
        .map(|message| {
            (
                message["id"].as_str().unwrap().to_owned(),
                message["content"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let expected = vec![
        (ids[0].clone(), "One.".to_owned()),
        (ids[1].clone(), "Two.".to_owned()),
    ];
    assert_eq!(streamed, expected);
    assert_eq!(shown, expected, "{history}");
}

/// A `settled` of a model call that failed with a 503 and names a wait of 10 ms.
fn busy() -> Value {
    json!({"type": "settled", "says": 1, "outcome": "failed",
        "error": {"message": "busy", "status": 503, "retry_after_ms": 10}})
}

/// Posts a turn whose stand-in answers the say and then each `retry` with the next of `turns`: the error the failed
/// turn stored, and how many `retry` frames the core sent.
async fn scripted(name: &str, turns: Value) -> (String, usize) {
    let database = support::database(&format!("engine_turn_{name}"));
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let engine = engine(name);
    let core = engine.core(&database, &magpie);
    post(&core, &format!("script:{turns}")).await;
    let sent = engine.sent();
    let retries = sent.iter().filter(|frame| frame["type"] == "retry").count();
    let owner = owner(&database).await;
    let (turn, state) = settled(&owner, 1).await.remove(0);
    assert_eq!(state, "failed");
    let error = owner
        .query_one(
            "SELECT error FROM memory.turns WHERE turn_id = $1",
            &[&turn],
        )
        .await
        .unwrap()
        .get(0);
    (error, retries)
}

#[tokio::test]
async fn a_failure_that_is_no_model_calls_is_not_retried_and_keeps_its_text() {
    let failed = json!({"type": "settled", "says": 1, "outcome": "failed",
        "error": {"message": "no key for the model", "model_call": false}});
    let (error, retries) = scripted("no_call", json!([[failed]])).await;
    assert_eq!(retries, 0);
    assert_eq!(error, "no key for the model");
}

#[tokio::test]
async fn a_call_that_keeps_failing_is_attempted_three_times() {
    let turns = json!([[busy()], [busy()], [busy()]]);
    let (_, retries) = scripted("spent", turns).await;
    assert_eq!(retries, 2);
}

#[tokio::test]
async fn a_failed_call_that_already_wrote_text_is_not_asked_again() {
    let frames = json!([
        {"type": "piece", "answer": "1", "text": "The build"},
        {"type": "usage", "model": "test-model", "input": 1, "output": 1, "cache_read": 0, "cache_write": 0,
            "started_at": 1, "duration_ms": 2, "failed": true},
        busy(),
    ]);
    let (_, retries) = scripted("heard", json!([frames])).await;
    assert_eq!(retries, 0);
}
