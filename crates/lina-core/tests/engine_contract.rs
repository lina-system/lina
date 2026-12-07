//! The real core pump drives the real engine (`lina-engine lina`, built from `engine/`) through a turn against a
//! scripted model (lina#100). `engine_wire.rs` proves the core against a stand-in engine and the engine's own tests
//! prove the engine against a recorder; this is where the two meet.
//!
//! The ordinary Rust lane does not build the engine, so these tests are ignored there. The `Engine contract` job
//! builds it and runs them with `--ignored`, with `LINA_ENGINE` set to the binary.

#[expect(
    dead_code,
    reason = "these tests read the long conversation and the read-back's log only"
)]
mod conversations;
mod support;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::wire::before;
use lina_core::wire::frame::{Model, Open, Outcome, Tool, When};
use lina_core::wire::kept;
use lina_core::wire::lines::{self, Conversation, Derived};
use lina_core::wire::pump::{Handle, Launch, Report, start};
use lina_core::wire::session::Event;
use lina_mock_magpie::{Magpie, Reply};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use support::Database;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

/// Odd bytes on purpose: a tab, trailing spaces, non-ASCII and no final newline must reach the model unchanged.
const PROMPT: &str = "Be brief.  \n\tIndented ünï ✓ line   \nNo final newline";

/// A hang fails the test instead of blocking the run. Starting the engine alone can take several seconds.
async fn bounded<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(120), work)
        .await
        .expect("the test hung")
}

fn launch(name: &str) -> Launch {
    let engine = std::env::var_os("LINA_ENGINE")
        .expect("LINA_ENGINE names the lina-engine binary built from engine/");
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("engine-contract-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let mut launch = Launch::new(engine.into(), dir.clone(), dir.join("home"));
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
        }],
        model: "scripted".to_owned(),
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

/// The events up to and including the next `Settled`.
async fn until_settled(reports: &mut UnboundedReceiver<Report>) -> Vec<Event> {
    let mut events = Vec::new();
    loop {
        let next = event(reports).await;
        let done = matches!(next, Event::Settled(_));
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
#[ignore = "needs lina-engine built from the tree: the Engine contract job runs it"]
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

        handle.say("Is the build green?", When::Now);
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
                Event::Piece(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(pieces, "The build passed.");
        assert!(events.iter().any(|event| matches!(event, Event::Usage(_))));
        assert_eq!(events.last(), Some(&Event::Settled(Outcome::Completed)));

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
#[ignore = "needs lina-engine built from the tree: the Engine contract job runs it"]
async fn a_stop_ends_a_turn_that_does_not_end_and_the_next_say_runs() {
    bounded(async {
        // The first answer starts and never finishes: only a stop ends the turn.
        let magpie = Magpie::start(vec![
            Reply::Hold(vec!["working".to_owned()]),
            Reply::Stream(vec!["Done.".to_owned()], Some(usage())),
        ]);
        let (handle, mut reports, stop_time) = session("stop", &magpie);

        handle.say("take your time", When::Now);
        while !matches!(event(&mut reports).await, Event::Piece(_)) {}
        let stopped = Instant::now();
        handle.stop();
        let events = until_settled(&mut reports).await;
        assert_eq!(events.last(), Some(&Event::Settled(Outcome::Stopped)));
        assert!(stopped.elapsed() < stop_time);

        handle.say("again", When::Now);
        let events = until_settled(&mut reports).await;
        assert!(events.contains(&Event::Piece("Done.".to_owned())));
        assert_eq!(events.last(), Some(&Event::Settled(Outcome::Completed)));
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
    handle.say("Is the build green?", When::Now);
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
#[ignore = "needs lina-engine built from the tree: the Engine contract job runs it"]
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
#[ignore = "needs lina-engine built from the tree: the Engine contract job runs it"]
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
        handle.say("And now?", When::Now);
        let events = until_settled(&mut reports).await;

        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::ToolCall(_))),
            "a call of the old turn is not replayed"
        );
        assert_eq!(events.last(), Some(&Event::Settled(Outcome::Completed)));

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
#[ignore = "needs lina-engine built from the tree: the Engine contract job runs it"]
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
#[ignore = "needs lina-engine built from the tree: the Engine contract job runs it"]
async fn backfilled_conversations_read_back_through_the_real_engine() {
    let database = support::database("contract_read_back");
    conversations::seed(&database).await;
    database.lina_core(&["data", "lines"]);
    let engine = std::env::var("LINA_ENGINE")
        .expect("LINA_ENGINE names the lina-engine binary built from engine/");
    let log = database.lina_core(&["data", "read-back", "--engine", &engine]);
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
#[ignore = "needs lina-engine built from the tree: the Engine contract job runs it"]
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
        handle.say("Is Friday still the date?", When::Now);
        let events = until_settled(&mut reports).await;
        assert_eq!(events.last(), Some(&Event::Settled(Outcome::Completed)));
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
            .flat_map(|line| lines::derive(line).into_iter().enumerate())
            .map(|(index, row)| {
                let id = match row {
                    Derived::Assistant { id, .. } | Derived::Tool { id, .. } => id,
                };
                format!("agent:long:{}:{id}:{index}", seeded.long.simple())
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
