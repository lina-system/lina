//! What the tests of the talk route share: a posted message and its stream, each frame valid against the contract,
//! the history, and the rows a turn leaves. tests/talk.rs runs on the core alone; tests/engine_talk.rs runs each turn
//! on the real engine.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::magpie::Magpie;
use crate::server::{Core, TOKEN};
use crate::support::Database;
pub use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

#[derive(Debug)]
pub struct Frame {
    pub event: String,
    pub data: Value,
}

pub fn validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let contract: Value =
            serde_norway::from_str(include_str!("../../../../docs/api/talk-client.yaml")).unwrap();
        let schema = json!({
            "$ref": "#/components/schemas/AgentTalkEvent",
            "components": contract["components"],
        });
        jsonschema::draft7::new(&schema).unwrap()
    })
}

pub fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// What a search's answer says beside its hits under a mock that was given no embedder.
pub const NO_EMBEDDINGS: &str = "missing: magpie returned HTTP 404: no embeddings";

/// The longest a test waits for one thing a stream should bring, so a turn that waits on nobody fails the test in
/// minutes, not at the CI job's limit.
pub const WAIT: Duration = Duration::from_secs(90);

/// Posts a message and reads the whole response: its frames, each valid against the contract and numbered in turn.
pub async fn post(core: &Core, agent: &str, message: &str) -> Vec<Frame> {
    frames(&whole(send(core, agent, message).await).await)
}

/// The whole body of a streamed response within [`WAIT`], decoded at its end so a character split across chunks
/// stays whole.
pub async fn whole(mut response: reqwest::Response) -> String {
    let deadline = Instant::now() + WAIT;
    let mut bytes = Vec::new();
    loop {
        let Ok(chunk) = tokio::time::timeout_at(deadline.into(), response.chunk()).await else {
            stalled(&String::from_utf8_lossy(&bytes), "the end of the stream");
        };
        let Some(chunk) = chunk.unwrap() else {
            return String::from_utf8_lossy(&bytes).into_owned();
        };
        bytes.extend_from_slice(&chunk);
    }
}

/// Posts a message and returns its accepted stream, unread.
pub async fn send(core: &Core, agent: &str, message: &str) -> reqwest::Response {
    talk(core, agent, json!({"message": message})).await
}

/// Posts this `TalkRequest` and returns its accepted stream, unread.
pub async fn talk(core: &Core, agent: &str, request: Value) -> reqwest::Response {
    let response = client()
        .post(format!("{}/{agent}/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    response
}

/// Reads more of a streamed response into `body`: until it holds `until`, or to its end, within [`WAIT`].
pub async fn read(response: &mut reqwest::Response, body: &mut String, until: Option<&str>) {
    read_within(response, body, until, WAIT).await;
}

/// [`read`] that fails the test after `wait`.
pub async fn read_within(
    response: &mut reqwest::Response,
    body: &mut String,
    until: Option<&str>,
    wait: Duration,
) {
    let deadline = Instant::now() + wait;
    let awaited = until.map_or_else(
        || "the end of the stream".to_owned(),
        |until| format!("{until:?}"),
    );
    while until.is_none_or(|until| !body.contains(until)) {
        if !more(response, body, deadline, &awaited).await {
            break;
        }
    }
}

/// Reads the next chunk of a streamed response into `body`, false at its end; past `deadline` the test fails.
pub async fn more(
    response: &mut reqwest::Response,
    body: &mut String,
    deadline: Instant,
    awaited: &str,
) -> bool {
    let Ok(chunk) = tokio::time::timeout_at(deadline.into(), response.chunk()).await else {
        stalled(body, awaited);
    };
    let Some(chunk) = chunk.unwrap() else {
        return false;
    };
    body.push_str(&String::from_utf8_lossy(&chunk));
    true
}

/// Fails the test with what it waited for and the last frame the stream sent, which is the approval or question a
/// stalled turn waits on.
pub fn stalled(body: &str, awaited: &str) -> ! {
    let last = body
        .rsplit("\n\n")
        .find(|block| !block.trim().is_empty() && !block.starts_with(':'))
        .unwrap_or("none");
    panic!("waited in vain for {awaited}; the stream's last frame: {last}");
}

/// The frames of a whole response body, each valid against the contract and numbered in turn.
pub fn frames(body: &str) -> Vec<Frame> {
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

pub async fn history(core: &Core, agent: &str) -> Value {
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
pub fn events(frames: &[Frame]) -> Vec<&str> {
    let mut events: Vec<&str> = frames.iter().map(|frame| frame.event.as_str()).collect();
    events.dedup_by(|next, previous| *next == "assistant.delta" && next == previous);
    events
}

pub fn data<'a>(frames: &'a [Frame], event: &str) -> Vec<&'a Value> {
    frames
        .iter()
        .filter(|frame| frame.event == event)
        .map(|frame| &frame.data)
        .collect()
}

/// (id, role, content) of each message in a history.
pub fn said(history: &Value) -> Vec<(Value, Value, Value)> {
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

pub fn alpha(database: &Database) {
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

/// LINA's base texts as a system prompt opens with them: in their order, each trimmed, a blank line between.
pub fn base() -> String {
    [
        include_str!("../../../../library/base/how-lina-works.md"),
        include_str!("../../../../library/base/talking-to-the-person.md"),
        include_str!("../../../../library/base/cards-and-questions.md"),
    ]
    .map(str::trim)
    .join("\n\n")
}

/// The start of `system`, for a failure message that does not print the whole prompt.
pub fn opening(system: &str) -> String {
    system.chars().take(300).collect()
}

/// The stored prompt a request's system message carries, without the calendar the core puts before it.
pub fn stored_prompt(system: &str) -> &str {
    system
        .strip_prefix("Today is ")
        .and_then(|rest| rest.split_once("\n\n"))
        .unwrap_or_else(|| panic!("{:?} does not start with the calendar", opening(system)))
        .1
}

/// A message of a request as its row holds it: every field of the message, and a user message's text without the notes
/// a turn on the engine opens its first message with. The lines a compaction writes carry the row alone, so the notes
/// are all that is taken off to compare the two. The engine sends a user message as text parts, the row holds a string.
pub fn as_stored(message: &Value) -> Value {
    let mut stored = message.clone();
    if message["role"] == "user" {
        let text = text_of(message);
        let text = match text.find("\n\n[LINA app] ") {
            Some(at) if text.starts_with("Today is ") => &text[at + 2..],
            _ => &text,
        };
        stored["content"] = json!(text);
    }
    stored
}

/// The state of each turn in the store.
pub async fn turns(database: &Database) -> Vec<String> {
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

/// A fresh directory of this test under the target's temporary directory, made with alpha as its working directory.
pub fn workdir(database: &Database, name: &str) -> PathBuf {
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

/// A fresh Git working folder and LINA home of this test, with alpha working in the folder.
pub fn folders(database: &Database, name: &str) -> (PathBuf, PathBuf) {
    let target = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let home = target.join(format!("{name}_home"));
    let _ = fs::remove_dir_all(target.join(name));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    let workdir = workdir(database, name);
    let init = Command::new("git")
        .current_dir(&workdir)
        .args(["init", "--quiet"])
        .status()
        .unwrap();
    assert!(init.success());
    (workdir, home)
}

/// A connection as the store's owner, which row-level security does not limit.
pub async fn owner(database: &Database) -> Client {
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
}

/// Each insert into memory.messages that matches `when` waits on an advisory lock the owner takes now.
pub async fn hold(owner: &Client, when: &str) {
    owner
        .batch_execute(&format!(
            "CREATE FUNCTION memory.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN IF {when} THEN PERFORM pg_advisory_xact_lock(1089); END IF; RETURN NEW; END $$;
            CREATE TRIGGER hold BEFORE INSERT ON memory.messages FOR EACH ROW
                EXECUTE FUNCTION memory.hold();
            SELECT pg_advisory_lock(1089);"
        ))
        .await
        .unwrap();
}

/// Returns once an insert waits on the held lock.
pub async fn held(owner: &Client) {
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
pub async fn states(database: &Database) -> Vec<(String, String)> {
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
pub fn results(body: &Value) -> Vec<(String, String)> {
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

pub fn call(id: &str, name: &str, arguments: &str) -> (String, String, String) {
    (id.to_owned(), name.to_owned(), arguments.to_owned())
}

/// Posts to the stop path with this token, or with none.
pub async fn stop(core: &Core, agent: &str, token: Option<&str>) -> reqwest::Response {
    let mut request = client().post(format!("{}/{agent}/talk/stop", core.agents));
    if let Some(token) = token {
        request = request.header("x-hermes-session-token", token);
    }
    request.send().await.unwrap()
}

/// A stored message: its role, its content, how many calls it carries, and the call whose result it is.
pub type Stored = (String, String, Option<i32>, Option<String>);

/// The state of each turn in `seq` order, and each stored message in transcript order.
pub async fn stored(database: &Database) -> (Vec<String>, Vec<Stored>) {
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

/// An empty probe log of this name under the target's temporary directory. Not for a `bash` command of a turn on the
/// engine, which writes only in its scratch folder: [`written`] gives the file such a command wrote.
pub fn log(name: &str) -> PathBuf {
    let log = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.log"));
    fs::write(&log, "").unwrap();
    log
}

/// The pid of the process a held call started, once its log has it.
pub async fn pid(log: &Path) -> String {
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
pub async fn gone(pid: &str) {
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

/// The text the model was sent as this message: a plain string, or its text parts joined.
pub fn text_of(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        parts => parts
            .as_array()
            .unwrap_or_else(|| panic!("{message} has no text"))
            .iter()
            .map(|part| part["text"].as_str().unwrap())
            .collect(),
    }
}

/// Checks that this message of a request is what the person said, as a turn on the engine sends it: the stored
/// `content`, after the turn's notes and a blank line when the message opened its turn. Returns the notes.
pub fn heard(message: &Value, content: &Value) -> String {
    assert_eq!(message["role"], "user", "{message}");
    let text = text_of(message);
    let notes = text
        .strip_suffix(content.as_str().unwrap())
        .unwrap_or_else(|| panic!("{text:?} does not end with {content}"));
    // Notes open with the calendar, so a message that came twice, or anything else before it, is not taken for them.
    assert!(
        notes.is_empty() || (notes.starts_with("Today is ") && notes.ends_with("\n\n")),
        "{text:?}"
    );
    notes.trim_end_matches('\n').to_owned()
}

/// A usage object as a turn on the engine stores it and sends it on: the gateway's counts, and how many of the prompt's
/// tokens came from its cache.
pub fn counted(prompt: u64, completion: u64) -> Value {
    json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": prompt + completion,
        "prompt_tokens_details": {"cached_tokens": 0},
    })
}

/// The usage a gateway reports for these counts.
pub fn usage(prompt: u64, completion: u64) -> Value {
    json!({"prompt_tokens": prompt, "completion_tokens": completion, "total_tokens": prompt + completion})
}

/// What the store keeps of the one turn, and what the history shows of its owner's message.
pub struct Failed {
    pub id: String,
    pub text: String,
    pub history: Value,
}

/// Checks that the turn of these frames failed with this cause: the `error` frame says `error` beside its envelope,
/// the turn holds the cause and a text, and neither the frames nor the history hold that text or any of `secrets`.
pub async fn failed(
    database: &Database,
    core: &Core,
    frames: &[Frame],
    error: &Value,
    secrets: &[&str],
) -> Failed {
    let mut told = data(frames, "error")[0].clone();
    let envelope = told.as_object_mut().unwrap();
    for field in ["session_id", "run_id", "seq", "ts"] {
        assert!(envelope.remove(field).is_some(), "no {field}");
    }
    assert_eq!(told, *error);

    let row = owner(database)
        .await
        .query_one(
            "SELECT turn_id::text, state, error, cause FROM memory.turns",
            &[],
        )
        .await
        .unwrap();
    let (state, text, cause): (&str, String, &str) = (row.get(1), row.get(2), row.get(3));
    assert_eq!((state, cause), ("failed", error["cause"].as_str().unwrap()));
    assert!(!text.is_empty());

    let history = history(core, "alpha").await;
    let message = history["messages"][0].clone();
    assert_eq!(message["role"], "user", "{history}");
    assert_eq!(message["cause"], error["cause"], "{history}");

    let streamed: String = frames
        .iter()
        .map(|frame| format!("{} {}\n", frame.event, frame.data))
        .collect();
    for secret in secrets.iter().copied().chain([text.as_str()]) {
        assert!(!streamed.contains(secret), "{secret:?} in {streamed}");
        assert!(
            !history.to_string().contains(secret),
            "{secret:?} in {history}"
        );
    }
    Failed {
        id: row.get(0),
        text,
        history: message,
    }
}

/// A fresh, empty folder of this test under the target's temporary directory.
pub fn scratch(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// A fresh LINA_HOME of this test with no MCP server, for a core whose scratch folders the test reads.
pub fn home(name: &str) -> PathBuf {
    let home = scratch(&format!("{name}-home"));
    fs::write(home.join("mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
    home
}

/// A core with its LINA_HOME at `home`.
pub fn core_at(database: &Database, magpie: &Magpie, home: &Path) -> Core {
    Core::start_with(database, magpie, &[("LINA_HOME", home.to_str().unwrap())])
}

/// The file `name` in the scratch folder of the one conversation of the core at `home`, whether it exists or not.
pub fn in_scratch(home: &Path, name: &str) -> Option<PathBuf> {
    let mut folders = fs::read_dir(home.join("scratch")).ok()?;
    Some(folders.next()?.unwrap().path().join(name))
}

/// The core's app paths, `http://<address>/api/lina`.
pub fn api(core: &Core) -> String {
    core.agents.strip_suffix("/agents").unwrap().to_owned()
}

/// Reads the stream until its whole approval.request frame, and returns that frame's data.
pub async fn asked(stream: &mut reqwest::Response, body: &mut String) -> Value {
    read(stream, body, Some("event: approval.request\n")).await;
    while !body.ends_with("\n\n") {
        read(stream, body, Some("\n\n")).await;
    }
    data(&frames(body), "approval.request")[0].clone()
}

pub async fn decide(api: &str, request: &Value, decision: &str) {
    let id = request["request_id"].as_str().unwrap();
    let response = client()
        .post(format!("{api}/approvals/{id}"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"decision": decision, "content_version": request["content_version"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
}

/// That file once a command wrote it as `"$TMPDIR/<name>"`, within 30 seconds. A command of a turn on the engine writes
/// only in its scratch folder (lina#295), so this is the one way a test gets the path of a file its command leaves.
pub async fn written(home: &Path, name: &str) -> PathBuf {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(file) = in_scratch(home, name).filter(|file| file.exists()) {
            return file;
        }
        assert!(Instant::now() < deadline, "no {name} in a scratch folder");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A core that offers the probe tool beside the file tools.
pub fn probing(database: &Database, magpie: &Magpie) -> Core {
    Core::start_with(database, magpie, &[("LINA_CORE_PROBE", "1")])
}

/// How often a call that logs to `log` ran.
pub fn runs(log: &Path) -> usize {
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter(|line| *line == "run")
        .count()
}

/// A file of this test under the target's temporary directory that is not there yet. Not for a `bash` command of a
/// turn on the engine: see [`written`].
pub fn absent(name: &str) -> PathBuf {
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_file(&file);
    file
}

/// The messages of each request magpie got.
pub fn requests(magpie: &Magpie) -> Vec<Vec<Value>> {
    magpie
        .requests()
        .iter()
        .map(|request| request.body["messages"].as_array().unwrap().clone())
        .collect()
}
