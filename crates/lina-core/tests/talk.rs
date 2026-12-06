//! The talk route of `lina-core serve` (lina#1114): the real binary against a test store and a mock magpie, every
//! streamed frame validated against `AgentTalkEvent` of docs/api/talk-client.yaml.

#[cfg(target_os = "macos")]
mod macos;
use lina_mock_magpie as magpie;
mod server;
mod support;

// The parts load by #[path]: a bare `mod x;` would load tests/x.rs, also a test binary of its own.
#[path = "talk/brain.rs"]
mod brain;
#[path = "talk/briefing.rs"]
mod briefing;
#[path = "talk/channels.rs"]
mod channels;
#[path = "talk/checklist.rs"]
mod checklist;
#[path = "talk/clarify.rs"]
mod clarify;
#[path = "talk/compress.rs"]
mod compress;
#[path = "talk/compress_order.rs"]
mod compress_order;
#[path = "talk/desk_inbox.rs"]
mod desk_inbox;
#[path = "talk/ended.rs"]
mod ended;
#[path = "talk/external.rs"]
mod external;
#[path = "talk/failure.rs"]
mod failure;
#[path = "talk/hooks.rs"]
mod hooks;
#[path = "talk/hooks_turn.rs"]
mod hooks_turn;
#[path = "talk/hooks_webhook.rs"]
mod hooks_webhook;
#[path = "talk/images.rs"]
mod images;
#[path = "talk/look_up.rs"]
mod look_up;
#[path = "talk/mcp.rs"]
mod mcp;
#[path = "talk/mcp_elicit.rs"]
mod mcp_elicit;
#[path = "talk/mcp_gate.rs"]
mod mcp_gate;
#[path = "talk/mcp_oauth.rs"]
mod mcp_oauth;
#[path = "talk/mcp_refresh.rs"]
mod mcp_refresh;
#[path = "talk/memory.rs"]
mod memory;
#[path = "talk/model_calls.rs"]
mod model_calls;
#[path = "talk/nightly.rs"]
mod nightly;
#[path = "talk/pages.rs"]
mod pages;
#[path = "talk/parts.rs"]
mod parts;
#[path = "talk/patch.rs"]
mod patch;
#[path = "talk/point.rs"]
mod point;
#[path = "talk/question_limit.rs"]
mod question_limit;
#[path = "talk/queue.rs"]
mod queue;
#[path = "talk/read_file.rs"]
mod read_file;
#[path = "talk/references.rs"]
mod references;
#[path = "talk/refine.rs"]
mod refine;
#[path = "talk/remember.rs"]
mod remember;
#[path = "talk/roles.rs"]
mod roles;
#[path = "talk/round.rs"]
mod round;
#[path = "talk/search_files.rs"]
mod search_files;
#[path = "talk/secrets.rs"]
mod secrets;
#[path = "talk/skills.rs"]
mod skills;
#[path = "talk/sources.rs"]
mod sources;
#[path = "talk/steer.rs"]
mod steer;
#[path = "talk/stop.rs"]
mod stop;
#[path = "talk/telegram.rs"]
mod telegram;
#[path = "talk/terminal.rs"]
mod terminal;
#[path = "talk/terminal_secrets.rs"]
mod terminal_secrets;
#[path = "talk/todo_close.rs"]
mod todo_close;
#[path = "talk/todo_own.rs"]
mod todo_own;
#[path = "talk/turn.rs"]
mod turn;
#[path = "talk/vectors.rs"]
mod vectors;
#[path = "talk/web.rs"]
mod web;
#[path = "talk/work_list.rs"]
mod work_list;
#[path = "talk/work_search.rs"]
mod work_search;
#[path = "talk/write_file.rs"]
mod write_file;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};
use server::{Core, TOKEN};
use support::Database;
use tokio_postgres::{Client, NoTls};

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

/// What a search's answer says beside its hits under a mock that was given no embedder.
const NO_EMBEDDINGS: &str = "missing: magpie returned HTTP 404: no embeddings";

/// The longest a test waits for one thing a stream should bring, so a turn that waits on nobody fails the test in
/// minutes, not at the CI job's limit.
const WAIT: Duration = Duration::from_secs(90);

/// Posts a message and reads the whole response: its frames, each valid against the contract and numbered in turn.
async fn post(core: &Core, agent: &str, message: &str) -> Vec<Frame> {
    frames(&whole(send(core, agent, message).await).await)
}

/// The whole body of a streamed response within [`WAIT`], decoded at its end so a character split across chunks
/// stays whole.
async fn whole(mut response: reqwest::Response) -> String {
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
async fn send(core: &Core, agent: &str, message: &str) -> reqwest::Response {
    talk(core, agent, json!({"message": message})).await
}

/// Posts this `TalkRequest` and returns its accepted stream, unread.
async fn talk(core: &Core, agent: &str, request: Value) -> reqwest::Response {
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
async fn read(response: &mut reqwest::Response, body: &mut String, until: Option<&str>) {
    read_within(response, body, until, WAIT).await;
}

/// [`read`] that fails the test after `wait`.
async fn read_within(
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
async fn more(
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
fn stalled(body: &str, awaited: &str) -> ! {
    let last = body
        .rsplit("\n\n")
        .find(|block| !block.trim().is_empty() && !block.starts_with(':'))
        .unwrap_or("none");
    panic!("waited in vain for {awaited}; the stream's last frame: {last}");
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

/// LINA's base texts as a system prompt opens with them: in their order, each trimmed, a blank line between.
fn base() -> String {
    [
        include_str!("../../../library/base/how-lina-works.md"),
        include_str!("../../../library/base/talking-to-the-person.md"),
        include_str!("../../../library/base/cards-and-questions.md"),
    ]
    .map(str::trim)
    .join("\n\n")
}

/// The start of `system`, for a failure message that does not print the whole prompt.
fn opening(system: &str) -> String {
    system.chars().take(300).collect()
}

/// The stored prompt a request's system message carries, without the calendar the core puts before it.
fn stored_prompt(system: &str) -> &str {
    system
        .strip_prefix("Today is ")
        .and_then(|rest| rest.split_once("\n\n"))
        .unwrap_or_else(|| panic!("{:?} does not start with the calendar", opening(system)))
        .1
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
                BEGIN IF {when} THEN PERFORM pg_advisory_xact_lock(1089); END IF; RETURN NEW; END $$;
            CREATE TRIGGER hold BEFORE INSERT ON memory.messages FOR EACH ROW
                EXECUTE FUNCTION memory.hold();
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

/// An empty probe log of this name under the target's temporary directory.
fn log(name: &str) -> PathBuf {
    let log = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.log"));
    fs::write(&log, "").unwrap();
    log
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
