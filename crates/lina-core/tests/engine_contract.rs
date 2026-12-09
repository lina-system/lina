//! The real core pump drives the real engine (`lina-engine lina`, built from `engine/`) through a turn against a
//! scripted model (lina#100). `engine_wire.rs` proves the core against a stand-in engine and the engine's own tests
//! prove the engine against a recorder; this is where the two meet.
//!
//! The ordinary Rust lane does not build the engine, so it does not build these tests: the target needs the `engine`
//! feature. The `Engine contract` job builds the engine and runs them with `--features engine`, with `LINA_ENGINE` set
//! to the binary.

#[expect(
    dead_code,
    reason = "these tests read the long conversation and the read-back's log only"
)]
mod conversations;
mod server;
mod support;

use lina_mock_magpie as magpie;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::wire::before;
use lina_core::wire::frame::{
    CommandEnv, Effort, McpServer, Model, Open, Outcome, Tool, Transport, When,
};
use lina_core::wire::kept;
use lina_core::wire::lines::{self, Conversation, Derived};
use lina_core::wire::pump::{Handle, Launch, Report, start};
use lina_core::wire::session::{End, Event};
use lina_mock_magpie::{Magpie, Reply};
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use serde_json::{Value, json};
use support::Database;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

/// What the sessions of these tests belong to.
const SESSION: &str = "conversation-1";

/// Odd bytes on purpose: a tab, trailing spaces, non-ASCII and no final newline must reach the model unchanged.
const PROMPT: &str = "Be brief.  \n\tIndented ünï ✓ line   \nNo final newline";

/// A hang fails the test instead of blocking the run. Starting the engine alone can take several seconds.
async fn bounded<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(120), work)
        .await
        .expect("the test hung")
}

fn launch(name: &str) -> Launch {
    let engine = server::engine();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("engine-contract-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let mut launch = Launch::new(engine, dir.clone(), dir.join("home"));
    launch.args = vec!["lina".into()];
    launch
}

fn open(magpie: &Magpie) -> Open {
    Open {
        system_prompt: PROMPT.to_owned(),
        tools: vec![Tool {
            name: "search".to_owned(),
            description: "Searches the notes.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"query": {"type": "string"}},
                "required": ["query"],
            }),
        }],
        models: vec![Model {
            id: "scripted".to_owned(),
            api: "openai-completions".to_owned(),
            base_url: magpie.base_url(),
            api_key: Some("invented-key".to_owned()),
            context_window: 32_000,
            max_output: 4096,
            reasoning: false,
            images: false,
        }],
        model: "scripted".to_owned(),
        effort: Effort::None,
        session: SESSION.to_owned(),
        mcp_servers: Vec::new(),
        tool_limit: 0,
        env: CommandEnv::default(),
        ended_lines: 0,
    }
}

fn session(name: &str, magpie: &Magpie) -> (Handle, UnboundedReceiver<Report>, Duration) {
    let launch = launch(name);
    let stop_time = launch.stop_time;
    let (handle, reports) = start(open(magpie), Vec::new(), launch).unwrap();
    (handle, reports, stop_time)
}

async fn event(reports: &mut UnboundedReceiver<Report>) -> Event {
    match reports.recv().await.expect("the session reports its end") {
        Report::Event(event) => event,
        Report::End(end) => panic!("the session ended: {}", end.name()),
    }
}

/// How the turn of the one `say` sent ended.
fn settled(outcome: Outcome) -> Event {
    Event::Settled { says: 1, outcome }
}

/// The events up to and including the next `Settled`.
async fn until_settled(reports: &mut UnboundedReceiver<Report>) -> Vec<Event> {
    let mut events = Vec::new();
    loop {
        let next = event(reports).await;
        let done = matches!(next, Event::Settled { .. });
        events.push(next);
        if done {
            return events;
        }
    }
}

/// What the model was sent as the text of this message: a plain string, or a list of text parts.
fn text_of(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        parts => parts
            .as_array()
            .unwrap()
            .iter()
            .map(|part| part["text"].as_str().unwrap())
            .collect(),
    }
}

fn usage() -> Value {
    json!({"prompt_tokens": 11, "completion_tokens": 3, "total_tokens": 14})
}

#[tokio::test]
async fn a_turn_with_a_host_tool_crosses_the_real_engine() {
    bounded(async {
        let magpie = Magpie::start(vec![
            Reply::Asked(
                vec![(
                    "call_1".to_owned(),
                    "search".to_owned(),
                    json!({"query": "build status"}),
                )],
                usage(),
            ),
            Reply::Stream(
                vec!["The build ".to_owned(), "passed.".to_owned()],
                Some(usage()),
            ),
        ]);
        let (handle, mut reports, _) = session("turn", &magpie);

        handle.say("Is the build green?", When::Now, None);
        let mut events = Vec::new();
        let call = loop {
            match event(&mut reports).await {
                Event::ToolCall(call) => break call,
                other => events.push(other),
            }
        };
        assert_eq!(call.tool, "search");
        assert_eq!(call.arguments["query"], "build status");
        handle.tool_result(call.id.clone(), "The last build passed.", false);
        events.extend(until_settled(&mut reports).await);

        assert!(events.iter().any(|event| matches!(event, Event::Line(_))));
        let pieces: String = events
            .iter()
            .filter_map(|event| match event {
                Event::Piece { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(pieces, "The build passed.");
        assert!(events.iter().any(|event| matches!(event, Event::Usage(_))));
        assert_eq!(events.last(), Some(&settled(Outcome::Completed)));

        let requests = magpie.requests();
        assert_eq!(requests.len(), 2);
        let first = requests[0].body["messages"].as_array().unwrap();
        assert_eq!(first[0]["role"], "system");
        assert_eq!(text_of(&first[0]), PROMPT);
        let second = requests[1].body["messages"].as_array().unwrap();
        let result = second.last().unwrap();
        assert_eq!(result["role"], "tool");
        assert_eq!(text_of(result), "The last build passed.");

        // The engine's binary unpacks its add-on on its first start: into its own home, not the user's.
        let natives =
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("engine-contract-turn/home/natives");
        assert!(natives.is_dir(), "{} is missing", natives.display());

        drop(handle);
        loop {
            if let Report::End(end) = reports.recv().await.expect("the session reports its end") {
                assert_eq!(end.name(), "closed");
                break;
            }
        }
    })
    .await;
}

#[tokio::test]
async fn a_stop_ends_a_turn_that_does_not_end_and_the_next_say_runs() {
    bounded(async {
        // The first answer starts and never finishes: only a stop ends the turn.
        let magpie = Magpie::start(vec![
            Reply::Hold(vec!["working".to_owned()]),
            Reply::Stream(vec!["Done.".to_owned()], Some(usage())),
        ]);
        let (handle, mut reports, stop_time) = session("stop", &magpie);

        handle.say("take your time", When::Now, None);
        while !matches!(event(&mut reports).await, Event::Piece { .. }) {}
        let stopped = Instant::now();
        handle.stop();
        let events = until_settled(&mut reports).await;
        assert_eq!(events.last(), Some(&settled(Outcome::Stopped)));
        assert!(stopped.elapsed() < stop_time);

        handle.say("again", When::Now, None);
        let events = until_settled(&mut reports).await;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Piece { text, .. } if text == "Done."))
        );
        assert_eq!(events.last(), Some(&settled(Outcome::Completed)));
    })
    .await;
}

#[tokio::test]
async fn an_answer_that_repeats_itself_is_one_request_and_completes() {
    bounded(async {
        // The engine's loop guard would cut such an answer and ask again by itself, which takes the reply meant for
        // whoever asks next. Here that is the second one.
        let repeated = "The same line again, ok. ".repeat(1_000);
        let magpie = Magpie::start(vec![
            Reply::Stream(vec![repeated.clone()], Some(usage())),
            Reply::Stream(vec!["Unasked.".to_owned()], Some(usage())),
        ]);
        let (handle, mut reports, _) = session("repeats", &magpie);

        handle.say("repeat after me", When::Now, None);
        let events = until_settled(&mut reports).await;
        assert_eq!(magpie.requests().len(), 1);
        assert_eq!(events.last(), Some(&settled(Outcome::Completed)));
        let said: String = events
            .iter()
            .filter_map(|event| match event {
                Event::Piece { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(said, repeated);
    })
    .await;
}

/// A throwaway database with one conversation, and the store the kept session writes to.
struct Kept {
    _database: Database,
    owner: Client,
    store: Store,
    conversation: Conversation,
}

async fn kept_fixture(name: &str) -> Kept {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let id = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'a', 'app', '')",
            &[&id],
        )
        .await
        .unwrap();
    let store = Store::connect(&database.app_dsn(), 4).await.unwrap();
    Kept {
        _database: database,
        owner,
        store,
        conversation: Conversation {
            agent: AgentId::new("a"),
            id,
        },
    }
}

impl Kept {
    async fn start(&self, name: &str, magpie: &Magpie) -> (Handle, UnboundedReceiver<Report>) {
        kept::start(
            &self.store,
            self.conversation.clone(),
            None,
            open(magpie),
            launch(name),
        )
        .await
        .unwrap()
    }

    async fn rows(&self) -> Vec<String> {
        self.owner
            .query(
                "SELECT line FROM memory.session_lines WHERE conversation_id = $1 ORDER BY seq",
                &[&self.conversation.id],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect()
    }
}

/// The lines a session holds after these reports: each `line` appends, each `rewrite` replaces the tail.
fn replayed(events: &[Event]) -> Vec<String> {
    let mut lines = Vec::new();
    for event in events {
        match event {
            Event::Line(line) => lines.push(line.clone()),
            Event::Rewrite {
                from, lines: new, ..
            } => {
                lines.truncate(usize::try_from(*from).unwrap());
                lines.extend(new.iter().cloned());
            }
            _ => {}
        }
    }
    lines
}

/// No process, or one that was killed and only waits to be reaped.
fn gone(pid: i32) -> bool {
    let killed = fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit(')')
            .next()
            .is_some_and(|rest| rest.trim_start().starts_with('Z'))
    });
    killed || test_kill_process(Pid::from_raw(pid).unwrap()).is_err()
}

#[tokio::test]
async fn an_engine_the_core_kills_takes_its_mcp_server_and_what_that_started() {
    bounded(async {
        let magpie = Magpie::start(vec![Reply::Stream(
            vec!["Hello.".to_owned()],
            Some(usage()),
        )]);
        let launch = launch("mcp-killed");
        let record = launch.dir.join("pids");
        // It ignores the end of its input and has a background child that ignores SIGTERM.
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../engine/lina/test/mcp-fixture.ts"
        );
        let mut open = open(&magpie);
        open.mcp_servers = vec![McpServer {
            name: "stubborn".to_owned(),
            transport: Transport::Stdio {
                command: "bun".to_owned(),
                args: vec![
                    fixture.to_owned(),
                    "stubborn".to_owned(),
                    record.to_str().unwrap().to_owned(),
                ],
                env: Default::default(),
            },
            timeout_ms: None,
        }];
        let (handle, mut reports) = start(open, Vec::new(), launch).unwrap();
        handle.say("Hello.", When::Now, None);
        until_settled(&mut reports).await;
        let pids: Vec<i32> = fs::read_to_string(&record)
            .unwrap()
            .lines()
            .map(|pid| pid.parse().unwrap())
            .collect();
        assert_eq!(pids.len(), 2);
        assert!(!pids.iter().any(|&pid| gone(pid)));

        // An end with an error: the core kills the engine's group at once.
        handle.ender().end(End::Store);
        while !matches!(reports.recv().await, Some(Report::End(_))) {}
        let by = Instant::now() + Duration::from_secs(5);
        while !pids.iter().all(|&pid| gone(pid)) && Instant::now() < by {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let left: Vec<i32> = pids.into_iter().filter(|&pid| !gone(pid)).collect();
        for &pid in &left {
            let _ = kill_process(Pid::from_raw(pid).unwrap(), Signal::KILL);
        }
        assert_eq!(left, Vec::<i32>::new(), "left running");
    })
    .await;
}

/// The first turn of a conversation, cut off: the model asks for the host tool and the engine is killed while the call
/// is open. Returns the lines the test was told of and the end of the session.
async fn killed_mid_turn(kept: &Kept) -> (Vec<String>, String) {
    let magpie = Magpie::start(vec![Reply::Asked(
        vec![(
            "call_1".to_owned(),
            "search".to_owned(),
            json!({"query": "build status"}),
        )],
        usage(),
    )]);
    let (handle, mut reports) = kept.start("kept-first", &magpie).await;
    handle.say("Is the build green?", When::Now, None);
    let mut events = Vec::new();
    loop {
        match event(&mut reports).await {
            Event::ToolCall(call) => {
                assert_eq!(call.tool, "search");
                break;
            }
            other => events.push(other),
        }
    }
    let pid = Pid::from_raw(i32::try_from(handle.pid().unwrap()).unwrap()).unwrap();
    kill_process(pid, Signal::KILL).unwrap();
    let end = loop {
        match reports.recv().await.expect("the session reports its end") {
            Report::Event(event) => events.push(event),
            Report::End(end) => break end.name().to_owned(),
        }
    };
    (replayed(&events), end)
}

#[tokio::test]
async fn an_engine_killed_mid_turn_loses_no_line_it_handed_over() {
    bounded(async {
        let kept = kept_fixture("contract_killed").await;
        let (told, end) = killed_mid_turn(&kept).await;
        assert_eq!(end, "exited");

        let rows = kept.rows().await;
        assert_eq!(rows, told);
        // The engine also writes entries of its own between these (model, thinking level, digest, tool start).
        let shape: Vec<&str> = rows
            .iter()
            .map(|line| {
                if line.contains("\"type\":\"title\"") {
                    "title"
                } else if line.contains("\"type\":\"session\"") {
                    "header"
                } else if line.contains("\"role\":\"user\"") {
                    "user"
                } else if line.contains("\"role\":\"assistant\"") && line.contains("call_1") {
                    "assistant call"
                } else {
                    "other"
                }
            })
            .filter(|kind| *kind != "other")
            .collect();
        assert_eq!(
            shape,
            ["title", "header", "user", "assistant call"],
            "the stored lines: {rows:#?}"
        );
        assert!(
            rows.iter()
                .any(|line| line.contains("Is the build green?") && line.contains("\"user\"")),
            "the person's message is stored"
        );
        assert!(
            rows.iter()
                .any(|line| line.contains("\"assistant\"") && line.contains("call_1")),
            "the assistant line with the tool call is stored"
        );
        assert!(
            !rows.iter().any(|line| line.contains("toolResult")),
            "the open call has no result line"
        );
    })
    .await;
}

#[tokio::test]
async fn a_reopened_session_continues_from_the_stored_lines() {
    bounded(async {
        let kept = kept_fixture("contract_reopened").await;
        let (_, end) = killed_mid_turn(&kept).await;
        assert_eq!(end, "exited");
        let before = kept.rows().await;

        let magpie = Magpie::start(vec![Reply::Stream(
            vec!["Still here.".to_owned()],
            Some(usage()),
        )]);
        let (handle, mut reports) = kept.start("kept-second", &magpie).await;
        handle.say("And now?", When::Now, None);
        let events = until_settled(&mut reports).await;

        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::ToolCall(_))),
            "a call of the old turn is not replayed"
        );
        assert_eq!(events.last(), Some(&settled(Outcome::Completed)));

        let requests = magpie.requests();
        assert_eq!(requests.len(), 1);
        let messages = requests[0].body["messages"].as_array().unwrap();
        assert!(
            messages
                .iter()
                .any(|message| message["role"] == "user"
                    && text_of(message) == "Is the build green?"),
            "the model is sent the first turn"
        );
        let answered: Vec<&str> = messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .filter_map(|message| message["tool_call_id"].as_str())
            .collect();
        for message in messages {
            for call in message["tool_calls"].as_array().into_iter().flatten() {
                let id = call["id"].as_str().unwrap();
                assert!(answered.contains(&id), "call {id} is sent with no result");
            }
        }

        let after = kept.rows().await;
        assert!(after.len() > before.len());
        assert_eq!(after[..before.len()], before[..]);
        assert!(
            after[before.len()..]
                .iter()
                .any(|line| line.contains("And now?")),
            "the new turn follows the old lines"
        );
    })
    .await;
}

#[tokio::test]
async fn a_seeded_title_slot_and_header_are_the_ones_the_engine_writes() {
    bounded(async {
        let magpie = Magpie::start(Vec::new());
        let (_handle, mut reports, _) = session("title", &magpie);
        // A new session writes its title slot and its header as a whole when it opens.
        let written = loop {
            if let Event::Rewrite { lines, .. } = event(&mut reports).await {
                break lines;
            }
        };
        let slot: Value = serde_json::from_str(&written[0]).unwrap();
        assert_eq!(
            before::title_slot(slot["updatedAt"].as_str().unwrap()),
            written[0]
        );
        let header: Value = serde_json::from_str(&written[1]).unwrap();
        let keys: Vec<&String> = header.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["type", "version", "id", "timestamp", "cwd"]);
    })
    .await;
}

#[tokio::test]
async fn backfilled_conversations_read_back_through_the_real_engine() {
    let database = support::database("contract_read_back");
    conversations::seed(&database).await;
    database.lina_core(&["data", "lines"]);
    let engine = server::engine();
    let log = database.lina_core(&["data", "read-back", "--engine", engine.to_str().unwrap()]);
    println!("{log}");
    for agent in ["ko", "long", "stale"] {
        assert!(log.contains(&format!("\n{agent}: pass\n")), "{log}");
    }
    assert!(log.starts_with("ko: "), "{log}");
    assert!(log.contains("none: no app conversation\n"), "{log}");
    assert!(
        log.ends_with("read-back: 4 agents, 0 checks failed\n"),
        "{log}"
    );
}

#[tokio::test]
async fn a_backfilled_long_conversation_takes_a_whole_turn() {
    bounded(async {
        let database = support::database("contract_backfilled_turn");
        let seeded = conversations::seed(&database).await;
        let owner = &seeded.owner;
        let last: i64 = owner
            .query_one("SELECT max(message_id) FROM memory.messages", &[])
            .await
            .unwrap()
            .get(0);
        database.lina_core(&["data", "lines"]);
        let seeded_lines = conversations::lines(owner, seeded.long).await;
        let store = Store::connect(&database.app_dsn(), 4).await.unwrap();
        let magpie = Magpie::start(vec![Reply::Stream(
            vec!["Friday it is.".to_owned()],
            Some(usage()),
        )]);
        let session = Conversation {
            agent: AgentId::new("long"),
            id: seeded.long,
        };
        let (handle, mut reports) =
            kept::start(&store, session, None, open(&magpie), launch("backfilled"))
                .await
                .unwrap();
        handle.say("Is Friday still the date?", When::Now, None);
        let events = until_settled(&mut reports).await;
        assert_eq!(events.last(), Some(&settled(Outcome::Completed)));
        drop(handle);
        while !matches!(reports.recv().await, Some(Report::End(_)) | None) {}

        let after = conversations::lines(owner, seeded.long).await;
        assert_eq!(
            after[..seeded_lines.len()],
            seeded_lines[..],
            "a seeded line changed"
        );
        let derived: Vec<String> = after[seeded_lines.len()..]
            .iter()
            .flat_map(|line| lines::derive(line, None))
            .map(|row| {
                let (id, index) = match row {
                    Derived::Assistant { id, bubble, .. } => (id, bubble),
                    Derived::Tool { id, .. } => (id, 0),
                };
                lines::uid(&AgentId::new("long"), seeded.long, &id, index)
            })
            .collect();
        let added: Vec<String> = owner
            .query(
                "SELECT uid FROM memory.messages WHERE message_id > $1 ORDER BY message_id",
                &[&last],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(
            added, derived,
            "the only new rows are the ones the turn derives"
        );
        assert_eq!(added.len(), 1, "the one answer");

        let requests = magpie.requests();
        assert_eq!(requests.len(), 1);
        let sent: Vec<String> = requests[0].body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(text_of)
            .collect();
        let sent = sent.join("\n");
        for carried in [
            conversations::BLOCK,
            seeded.first_after_cut,
            seeded.newest,
            "Is Friday still the date?",
        ] {
            assert!(
                sent.contains(carried),
                "the request lacks {carried:?}:\n{sent}"
            );
        }
        assert!(
            !sent.contains("Open item 1 is"),
            "a turn under the cut is sent raw:\n{sent}"
        );
    })
    .await;
}

/// `lina-core serve --engine` with the real engine, against the scripted model: the app's side of a turn on the engine.
fn served(database: &Database, magpie: &Magpie) -> server::Core {
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    server::Core::start(database, magpie)
}

/// Posts to alpha's conversation and reads its stream to the end: the (event, data) of each frame.
async fn talk(agents: String, body: Value) -> Vec<(String, Value)> {
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{agents}/alpha/talk"))
        .header("x-hermes-session-token", server::TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response
        .text()
        .await
        .unwrap()
        .split("\n\n")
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

async fn say(core: &server::Core, message: &str) -> Vec<(String, Value)> {
    talk(core.agents.clone(), json!({"message": message})).await
}

async fn owner_of(database: &Database) -> Client {
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
}

/// alpha's turns in order, once there are `count` and none is queued or running.
async fn ended_turns(owner: &Client, count: usize) -> Vec<(Uuid, String)> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let turns: Vec<(Uuid, String)> = owner
            .query(
                "SELECT turn_id, state FROM memory.turns WHERE agent_id = 'alpha' ORDER BY seq",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        if turns.len() == count
            && turns
                .iter()
                .all(|(_, state)| state != "queued" && state != "running")
        {
            return turns;
        }
        assert!(
            Instant::now() < deadline,
            "the turns never ended: {turns:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The message rows of a turn with this role and text, without the notes, in order: (uid, content).
async fn said(owner: &Client, turn: Uuid, role: &str) -> Vec<(String, String)> {
    owner
        .query(
            "SELECT uid, content FROM memory.messages WHERE turn_id = $1 AND role = $2
                 AND (native ?| array['skills', 'note']) IS NOT TRUE AND content <> '' ORDER BY message_id",
            &[&turn, &role],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

fn messages(request: &magpie::Request) -> Vec<Value> {
    request.body["messages"].as_array().unwrap().clone()
}

#[tokio::test]
async fn three_turns_keep_the_prompt_bytes_and_each_turns_notes_stay_in_its_message() {
    bounded(async {
        let database = support::database("contract_three_turns");
        let magpie = Magpie::start(
            ["First.", "Second.", "Third."]
                .map(|text| Reply::Stream(vec![text.to_owned()], Some(usage())))
                .into(),
        );
        let core = served(&database, &magpie);
        for message in ["one", "two", "three"] {
            let stream = say(&core, message).await;
            assert_eq!(stream.last().unwrap().0, "done", "{stream:?}");
        }
        let owner = owner_of(&database).await;
        let turns = ended_turns(&owner, 3).await;
        assert!(
            turns.iter().all(|(_, state)| state == "complete"),
            "{turns:?}"
        );

        let requests = magpie.requests();
        assert_eq!(requests.len(), 3);
        let stored: String = owner
            .query_one(
                "SELECT system_prompt FROM memory.conversations WHERE agent_id = 'alpha'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        for (request, (turn, _)) in requests.iter().zip(&turns) {
            let messages = messages(request);
            assert_eq!(messages[0]["role"], "system");
            assert_eq!(
                text_of(&messages[0]),
                stored,
                "the prompt is the stored one, byte for byte"
            );
            let opening = said(&owner, *turn, "user").await.remove(0).1;
            let asked = messages.last().unwrap();
            assert_eq!(asked["role"], "user");
            let asked = text_of(asked);
            let notes = asked
                .strip_suffix(&format!("\n\n{opening}"))
                .unwrap_or_else(|| {
                    panic!("the user message ends with the stored opening: {asked}")
                });
            assert!(notes.starts_with("Today is "), "{notes}");
            assert!(notes.contains("Model: test-model."), "{notes}");
        }
        for pair in requests.windows(2) {
            let (earlier, later) = (messages(&pair[0]), messages(&pair[1]));
            assert_eq!(
                later[..earlier.len()],
                earlier[..],
                "a later request changes no message an earlier one sent"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn a_steer_joins_the_running_turn_and_a_message_after_this_waits_for_its_end() {
    bounded(async {
        let database = support::database("contract_steer");
        let (release, gate) = std::sync::mpsc::channel();
        let magpie = Magpie::start(vec![
            Reply::Gated(vec!["Working on it.".to_owned()], gate),
            Reply::Stream(vec!["Steered.".to_owned()], Some(usage())),
            Reply::Stream(vec!["Afterwards.".to_owned()], Some(usage())),
        ]);
        let core = served(&database, &magpie);
        let owner = owner_of(&database).await;
        let first = tokio::spawn(talk(
            core.agents.clone(),
            json!({"message": "Start the work."}),
        ));
        let deadline = Instant::now() + Duration::from_secs(60);
        while magpie.requests().is_empty() {
            assert!(Instant::now() < deadline, "the turn never called the model");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let after = tokio::spawn(talk(
            core.agents.clone(),
            json!({"message": "Then tidy up.", "after_this": true}),
        ));
        loop {
            let queued: i64 = owner
                .query_one(
                    "SELECT count(*) FROM memory.turns WHERE agent_id = 'alpha'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if queued == 2 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the message after this was not queued"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let steered = say(&core, "Use the blue folder.").await;
        release.send(()).unwrap();
        let first = first.await.unwrap();
        let after = after.await.unwrap();

        let events: Vec<&str> = steered.iter().map(|(event, _)| event.as_str()).collect();
        assert_eq!(events, ["talk.started", "done"], "{steered:?}");
        assert_eq!(steered[0].1["delivery"], "steered");
        assert_eq!(after[0].1["delivery"], "queued");
        let turns = ended_turns(&owner, 2).await;
        assert!(
            turns.iter().all(|(_, state)| state == "complete"),
            "{turns:?}"
        );
        let users: Vec<String> = said(&owner, turns[0].0, "user")
            .await
            .into_iter()
            .map(|(_, content)| content)
            .collect();
        assert_eq!(users.len(), 2, "{users:?}");
        assert!(users[1].ends_with("Use the blue folder."), "{users:?}");
        let answers: Vec<String> = said(&owner, turns[0].0, "assistant")
            .await
            .into_iter()
            .map(|(_, content)| content)
            .collect();
        assert_eq!(answers, ["Working on it.", "Steered."]);
        let completed = |stream: &[(String, Value)], text: &str| {
            stream
                .iter()
                .any(|(event, data)| event == "assistant.completed" && data["content"] == text)
        };
        assert!(completed(&first, "Steered."), "{first:?}");
        assert!(completed(&after, "Afterwards."), "{after:?}");
        let requests = magpie.requests();
        assert_eq!(requests.len(), 3);
        let steer = messages(&requests[1]);
        assert_eq!(
            text_of(steer.last().unwrap()),
            users[1],
            "the steer reaches the model as stored, with no notes"
        );
    })
    .await;
}

#[tokio::test]
async fn an_answer_streams_in_bubbles_named_as_their_rows_and_its_call_is_a_usage_row() {
    bounded(async {
        let database = support::database("contract_bubbles");
        let magpie = Magpie::start(vec![Reply::Stream(
            vec!["One.\n\nT".to_owned(), "wo.".to_owned()],
            Some(usage()),
        )]);
        let core = served(&database, &magpie);

        let stream = say(&core, "Say two things.").await;

        let owner = owner_of(&database).await;
        let turns = ended_turns(&owner, 1).await;
        assert_eq!(turns[0].1, "complete");
        let rows = said(&owner, turns[0].0, "assistant").await;
        let contents: Vec<&str> = rows.iter().map(|(_, content)| content.as_str()).collect();
        assert_eq!(contents, ["One.", "Two."]);
        let started: Vec<&str> = stream
            .iter()
            .filter(|(event, _)| event == "message.started")
            .map(|(_, data)| data["message"]["id"].as_str().unwrap())
            .collect();
        let uids: Vec<&str> = rows.iter().map(|(uid, _)| uid.as_str()).collect();
        assert_eq!(started, uids, "{stream:?}");
        let first_delta = stream
            .iter()
            .position(|(event, _)| event == "assistant.delta")
            .unwrap();
        let first_completed = stream
            .iter()
            .position(|(event, _)| event == "assistant.completed")
            .unwrap();
        assert!(first_delta < first_completed, "{stream:?}");

        let calls: Vec<(String, bool, Value)> = owner
            .query(
                "SELECT purpose, failed, usage FROM memory.model_calls WHERE turn_id = $1",
                &[&turns[0].0],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .collect();
        assert_eq!(calls.len(), 1, "{calls:?}");
        let (purpose, failed, usage) = &calls[0];
        assert_eq!((purpose.as_str(), *failed), ("turn", false));
        assert_eq!(usage["prompt_tokens"], 11, "{usage}");
        assert_eq!(usage["completion_tokens"], 3, "{usage}");
        assert_eq!(usage["total_tokens"], 14, "{usage}");
        let turn_usage: Value = owner
            .query_one(
                "SELECT usage FROM memory.turns WHERE turn_id = $1",
                &[&turns[0].0],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(&turn_usage, usage);
    })
    .await;
}

/// The texts of the tool results a request carries, in order.
fn tool_results(request: &magpie::Request) -> Vec<String> {
    messages(request)
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(text_of)
        .collect()
}

/// The processes the core started that still run.
fn children(core: &server::Core) -> String {
    let listed = std::process::Command::new("pgrep")
        .args(["-P", &core.pid().to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&listed.stdout).trim().to_owned()
}

fn api(core: &server::Core) -> String {
    core.agents.strip_suffix("/agents").unwrap().to_owned()
}

/// A command the danger rules ask about that changes nothing here, and says when it ran.
const ASKING: &str = "find . -maxdepth 1 -name no-such-file -delete; echo approved-run";

/// A command the hardline rules block that does nothing were it run: no such program exists.
const HARDLINE: &str = "mkfs.linanone /no-such-device";

#[tokio::test]
async fn a_command_that_asks_ends_the_turn_with_one_card_and_runs_once_in_the_turn_after_the_yes() {
    bounded(async {
        let database = support::database("contract_card");
        let command = || {
            Reply::Calls(vec![(
                "call-1".to_owned(),
                "bash".to_owned(),
                json!({"command": ASKING}),
            )])
        };
        let magpie = Magpie::start(vec![
            command(),
            Reply::Stream(vec!["I asked.".to_owned()], Some(usage())),
            command(),
            Reply::Stream(vec!["Done.".to_owned()], Some(usage())),
            command(),
            Reply::Stream(vec!["I asked again.".to_owned()], Some(usage())),
        ]);
        let core = served(&database, &magpie);
        let owner = owner_of(&database).await;

        let stream = say(&core, "Clean up the folder.").await;

        assert_eq!(stream.last().unwrap().0, "done", "{stream:?}");
        assert_eq!(ended_turns(&owner, 1).await[0].1, "complete");
        let requests = magpie.requests();
        assert_eq!(requests.len(), 2);
        let refused = tool_results(&requests[1]);
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(
            refused[0].contains("This call did not run: it needs the person's yes."),
            "{refused:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while !children(&core).is_empty() {
            assert!(
                Instant::now() < deadline,
                "the turn's engine still runs: {}",
                children(&core)
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let items: Value = client
            .get(format!("{}/work/items?on_person=true", api(&core)))
            .header("x-hermes-session-token", server::TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let items = items["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "one card: {items:?}");

        let answered = client
            .post(format!(
                "{}/work/items/{}/answer",
                api(&core),
                items[0]["id"].as_str().unwrap()
            ))
            .header("x-hermes-session-token", server::TOKEN)
            .json(&json!({"option": "approve"}))
            .send()
            .await
            .unwrap();
        assert_eq!(answered.status(), 200);

        // The yes queues a turn that carries it, on a new engine process.
        let turns = ended_turns(&owner, 2).await;
        assert_eq!(turns[1].1, "complete", "{turns:?}");
        let requests = magpie.requests();
        assert_eq!(requests.len(), 4);
        let ran = tool_results(&requests[3]);
        let last = ran.last().unwrap();
        assert!(last.contains("approved-run"), "the command ran: {ran:?}");

        // The yes was used: the same command asks again.
        let stream = say(&core, "Clean up the folder again.").await;
        assert_eq!(stream.last().unwrap().0, "done", "{stream:?}");
        let requests = magpie.requests();
        assert_eq!(requests.len(), 6);
        let refused = tool_results(&requests[5]);
        assert!(
            refused
                .last()
                .unwrap()
                .contains("This call did not run: it needs the person's yes."),
            "{refused:?}"
        );
        let again: Value = client
            .get(format!("{}/work/items?on_person=true", api(&core)))
            .header("x-hermes-session-token", server::TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let again = again["items"].as_array().unwrap();
        assert_eq!(again.len(), 1, "a new card: {again:?}");
        assert_ne!(again[0]["id"], items[0]["id"], "{again:?}");
    })
    .await;
}

#[tokio::test]
async fn a_subagents_hardline_command_is_blocked_with_the_cores_reason() {
    bounded(async {
        let database = support::database("contract_subagent");
        // The session's model starts a task and waits for it; the subagent's model asks for a hardline command. Their
        // requests may come in any order, so each is answered by what it carries.
        let magpie = Magpie::answering(|request| {
            let results = tool_results(request).len();
            if request.body.to_string().contains("How LINA works") {
                match results {
                    0 => Reply::Calls(vec![(
                        "call-task".to_owned(),
                        "task".to_owned(),
                        json!({"context": "Check the build.", "tasks": [
                            {"task": "Look.", "solutionSpace": "one look", "name": "Looker"}
                        ]}),
                    )]),
                    1 => Reply::Calls(vec![("call-wait".to_owned(), "wait".to_owned(), json!({}))]),
                    _ => Reply::Stream(vec!["Done.".to_owned()], Some(usage())),
                }
            } else if results == 0 {
                Reply::Calls(vec![(
                    "call-format".to_owned(),
                    "bash".to_owned(),
                    json!({"command": HARDLINE}),
                )])
            } else {
                Reply::Stream(vec!["It was refused.".to_owned()], Some(usage()))
            }
        });
        let core = served(&database, &magpie);

        let stream = say(&core, "Have a helper look.").await;

        assert_eq!(stream.last().unwrap().0, "done", "{stream:?}");
        let subagent: Vec<String> = magpie
            .requests()
            .iter()
            .filter(|request| !request.body.to_string().contains("How LINA works"))
            .flat_map(tool_results)
            .collect();
        assert!(
            subagent
                .iter()
                .any(|result| result.contains("format filesystem (mkfs)")),
            "the subagent's result carries the core's reason: {subagent:?}"
        );
        // A subagent's requests name the turn's conversation to the gateway, as the session's own do (lina#276).
        let conversation = &stream[0].1["session_id"];
        for request in &magpie.requests() {
            assert_eq!(request.headers["session-id"], *conversation);
            assert_eq!(request.headers.get("x-session-id"), None);
        }
    })
    .await;
}

/// A window whose compaction tail is 3,000 characters and whose trigger is 3,000 prompt tokens.
const WINDOW: i32 = 4_000;
/// Only the oldest turn holds these words.
const OLDEST: &str = "plum dumpling";
const SUMMARY: &str = "The person asked the agent to remember a snack, and it agreed.";
const BLOCK: &str = "## Earlier in this conversation";
/// How the system prompt of the core's own summary request starts.
const SUMMARISING: &str = "You summarise one part of a conversation";
fn answered(text: &str, prompt_tokens: u64) -> Reply {
    Reply::Stream(
        vec![text.to_owned()],
        Some(
            json!({"prompt_tokens": prompt_tokens, "completion_tokens": 3,
                    "total_tokens": prompt_tokens + 3}),
        ),
    )
}

/// The first turn's answer: OLDEST, then enough that the turn alone is larger than the tail. The words differ from each
/// other: the engine stops an answer that repeats itself as a thinking loop and asks again.
fn oldest_answer() -> String {
    let words: Vec<String> = (1..700_u64)
        .map(|n| format!("w{:06x}", n * 2_654_435_761 % 0xff_ffff))
        .collect();
    format!("I will remember the {OLDEST}. {}", words.join(" "))
}

/// alpha on the engine with a window of WINDOW tokens, after two turns that the first two replies answer.
async fn two_turns(database: &Database, magpie: &Magpie) -> (server::Core, Client) {
    let core = served(database, magpie);
    let owner = owner_of(database).await;
    owner
        .execute(
            "UPDATE memory.agents SET context_window = $1 WHERE agent_id = 'alpha'",
            &[&WINDOW],
        )
        .await
        .unwrap();
    say(&core, &format!("Please remember the {OLDEST}.")).await;
    say(&core, "A second request.").await;
    (core, owner)
}

/// The chat requests the scripted model received.
fn chats(magpie: &Magpie) -> Vec<magpie::Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| request.path.ends_with("/chat/completions"))
        .collect()
}

/// The text of every message of a request, joined.
fn sent(request: &magpie::Request) -> String {
    messages(request)
        .iter()
        .map(text_of)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The last request opens from the summary block and the newer turns, without the oldest turn's words, and ends with
/// `asked`.
fn compacted(request: &magpie::Request, asked: &str) {
    let sent = sent(request);
    for carried in [BLOCK, SUMMARY, "A second request."] {
        assert!(
            sent.contains(carried),
            "the request lacks {carried:?}:\n{sent}"
        );
    }
    assert!(
        !sent.contains(OLDEST),
        "the oldest turn is sent raw:\n{sent}"
    );
    assert!(
        text_of(messages(request).last().unwrap()).ends_with(asked),
        "{sent}"
    );
    // The lines stop before the running turn: its message reaches the engine as the `say` alone.
    assert_eq!(sent.matches(asked).count(), 1, "{sent}");
}

#[tokio::test]
async fn the_core_compacts_a_long_conversation_before_the_engine_opens_it() {
    bounded(async {
        let database = support::database("contract_compact");
        let magpie = Magpie::start(vec![
            answered(&oldest_answer(), 500),
            answered("Second answer.", 3_500),
            Reply::Stream(vec![SUMMARY.to_owned()], None),
            answered("Third answer.", 500),
        ]);
        let (core, owner) = two_turns(&database, &magpie).await;

        say(&core, "A third request.").await;

        let turns = ended_turns(&owner, 3).await;
        assert!(
            turns.iter().all(|(_, state)| state == "complete"),
            "{turns:?}"
        );
        let requests = chats(&magpie);
        // Three turns and the core's one summary request.
        assert_eq!(requests.len(), 4);
        compacted(requests.last().unwrap(), "A third request.");
        assert!(sent(requests.last().unwrap()).contains("Second answer."));
        let stored: String = owner
            .query_one(
                "SELECT system_prompt FROM memory.conversations WHERE agent_id = 'alpha'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        for request in &requests {
            let system = text_of(&messages(request)[0]);
            assert!(
                system == stored || system.starts_with(SUMMARISING),
                "a request the core did not make reached the model: {system}"
            );
        }
        let oldest: Vec<String> = said(&owner, turns[0].0, "assistant")
            .await
            .into_iter()
            .map(|(_, content)| content)
            .collect();
        assert!(
            oldest.len() == 1 && oldest[0].contains(OLDEST),
            "the oldest turn's rows stay: {oldest:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_woken_goals_turn_plans_through_the_real_engine() {
    bounded(async {
        let database = support::database("contract_goal_plan");
        let magpie = Magpie::answering(|request| {
            let goals = request.body["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan"));
            if goals && tool_results(request).is_empty() {
                Reply::Calls(vec![(
                    "call-plan".to_owned(),
                    "plan".to_owned(),
                    json!({"add": [{
                        "title": "Collect vendors",
                        "purpose": "Vendors to choose from",
                        "done_when": "RESULT.md names vendors.md, which lists five vendors",
                        "kind": "other",
                        "brief": "Collect vendors."
                    }]}),
                )])
            } else {
                Reply::Stream(vec!["Planned.".to_owned()], Some(usage()))
            }
        });
        database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
        let owner = owner_of(&database).await;
        let conversation: Uuid = owner
            .query_one(
                "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES (gen_random_uuid(), 'alpha', 'goal', 'You drive one goal of alpha.')
                 RETURNING conversation_id",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
        store
            .shared(async |transaction| {
                let agent = AgentId::new("alpha");
                lina_core::work::goal_open(
                    transaction,
                    &agent,
                    conversation,
                    "Find vendors",
                    "Five vendors.",
                    None,
                    None,
                )
                .await?;
                Ok(())
            })
            .await
            .unwrap();
        let _core = server::Core::start_with_args(&database, &magpie, server::GOAL_DRIVER_ON);

        loop {
            let planned: i64 = owner
                .query_one(
                    "SELECT count(*) FROM work.tasks WHERE title = 'Collect vendors'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if planned == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // The core's own loop offers a goal `skills_list`, the engine's host table does not.
        let first = magpie.requests().remove(0).body.to_string();
        for offered in ["goal_set", "plan", "run_note", "search", "verify"] {
            assert!(
                first.contains(&format!("\"name\":\"{offered}\"")),
                "{offered}: {first}"
            );
        }
        assert!(!first.contains("\"name\":\"skills_list\""), "{first}");
    })
    .await;
}

/// A need the plan does not take is an argument its schema does not allow. The engine would take it out of the call
/// and plan the task without it (lina#304): the call is refused by the argument's name, and nothing is planned.
#[tokio::test]
async fn a_plan_with_a_need_it_does_not_take_is_refused_by_name_on_the_real_engine() {
    bounded(async {
        let database = support::database("contract_goal_needs");
        let magpie = Magpie::answering(|request| {
            let goals = request.body["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan"));
            if goals && tool_results(request).is_empty() {
                Reply::Calls(vec![(
                    "call-needs".to_owned(),
                    "plan".to_owned(),
                    json!({"add": [{
                        "title": "Render the clip",
                        "purpose": "A clip to show",
                        "done_when": "RESULT.md names clip.md",
                        "kind": "other",
                        "brief": "Render one.",
                        "tool": "claude",
                        "needs": {"cpus": 8}
                    }]}),
                )])
            } else {
                Reply::Stream(vec!["Nothing is planned.".to_owned()], Some(usage()))
            }
        });
        database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
        let owner = owner_of(&database).await;
        let conversation: Uuid = owner
            .query_one(
                "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES (gen_random_uuid(), 'alpha', 'goal', 'You drive one goal of alpha.')
                 RETURNING conversation_id",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
        store
            .shared(async |transaction| {
                let agent = AgentId::new("alpha");
                lina_core::work::goal_open(
                    transaction,
                    &agent,
                    conversation,
                    "Render a clip",
                    "A clip to watch.",
                    None,
                    None,
                )
                .await?;
                Ok(())
            })
            .await
            .unwrap();
        let _core = server::Core::start_with_args(&database, &magpie, server::GOAL_DRIVER_ON);

        let refused = loop {
            let answered = magpie
                .requests()
                .iter()
                .find_map(|request| tool_results(request).into_iter().next());
            if let Some(answered) = answered {
                break answered;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert!(refused.contains("cpus"), "{refused}");
        let tasks: i64 = owner
            .query_one("SELECT count(*) FROM work.tasks", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(tasks, 0);
    })
    .await;
}

/// The (state of the turn, `failed` of each of its model calls) once the one turn ended.
async fn attempts(database: &Database) -> (String, Vec<bool>) {
    let owner = owner_of(database).await;
    let (turn, state) = ended_turns(&owner, 1).await.remove(0);
    let calls = owner
        .query(
            "SELECT failed FROM memory.model_calls WHERE turn_id = $1 ORDER BY started_at",
            &[&turn],
        )
        .await
        .unwrap();
    (state, calls.iter().map(|row| row.get(0)).collect())
}

/// One message to a core on the real engine whose gateway answers with `replies`.
async fn answered_by(name: &str, replies: Vec<Reply>) -> (Vec<magpie::Request>, String, Vec<bool>) {
    let database = support::database(name);
    let magpie = Magpie::start(replies);
    let core = served(&database, &magpie);
    let stream = say(&core, "Hello.").await;
    assert_eq!(stream.last().unwrap().0, "done", "{stream:?}");
    let (state, failed) = attempts(&database).await;
    (magpie.requests(), state, failed)
}

#[tokio::test]
async fn a_busy_gateway_is_asked_again_with_the_one_user_message() {
    bounded(async {
        let busy = Reply::Status(503, json!({"error": {"message": "busy"}}).to_string());
        let answer = Reply::Stream(vec!["Hi.".to_owned()], Some(usage()));
        let (requests, state, failed) = answered_by("contract_retry", vec![busy, answer]).await;
        assert_eq!((state.as_str(), failed), ("complete", vec![true, false]));
        assert_eq!(requests.len(), 2);
        assert_eq!(messages(&requests[1]), messages(&requests[0]));
    })
    .await;
}

#[tokio::test]
async fn three_busy_answers_fail_the_turn_and_a_refusal_or_a_long_wait_fails_it_at_once() {
    bounded(async {
        let busy = vec![Reply::Busy(0), Reply::Busy(0), Reply::Busy(0)];
        let (requests, state, failed) = answered_by("contract_retry_spent", busy).await;
        assert_eq!((state.as_str(), requests.len()), ("failed", 3));
        assert_eq!(failed, [true, true, true]);

        let refused = Reply::Status(400, json!({"error": {"message": "no"}}).to_string());
        let (requests, state, _) = answered_by("contract_retry_refused", vec![refused]).await;
        assert_eq!((state.as_str(), requests.len()), ("failed", 1));

        // The wait is named in the `Retry-After` header alone.
        let limited = vec![Reply::Limited(60)];
        let (requests, state, _) = answered_by("contract_retry_limited", limited).await;
        assert_eq!((state.as_str(), requests.len()), ("failed", 1));
    })
    .await;
}

#[tokio::test]
async fn a_call_cut_inside_a_tool_call_leaves_no_row_beside_the_retried_answer() {
    bounded(async {
        let database = support::database("contract_retry_cut_call");
        let cut = Reply::BrokenCalls(vec![(
            "call-cut".to_owned(),
            "search".to_owned(),
            json!({"query": "build"}),
        )]);
        let answer = Reply::Stream(vec!["Hi.".to_owned()], Some(usage()));
        let magpie = Magpie::start(vec![cut, answer]);
        let core = served(&database, &magpie);
        say(&core, "Hello.").await;
        assert_eq!(
            attempts(&database).await,
            ("complete".to_owned(), vec![true, false])
        );
        let rows: Vec<(String, String)> = owner_of(&database)
            .await
            .query(
                "SELECT role, content FROM memory.messages WHERE role <> 'user' ORDER BY message_id",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        assert_eq!(rows, [("assistant".to_owned(), "Hi.".to_owned())]);
    })
    .await;
}
