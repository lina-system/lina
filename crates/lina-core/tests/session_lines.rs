//! The core is the only store of a session's lines (lina#102): each line the engine sends is one row, kept with the
//! message rows it says, a `rewrite` becomes row changes, and a reopened session sends the stored lines to its engine.

mod support;

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use lina_core::store::{AgentId, Store, StoreError};
use lina_core::wire::frame::{CommandEnv, Effort, Open};
use lina_core::wire::kept;
use lina_core::wire::lines::{self, Conversation, Fit};
use lina_core::wire::pump::{Launch, Report};
use lina_core::wire::session::{End, Event};
use serde_json::{Value, json};
use support::Database;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

struct Fixture {
    _database: Database,
    owner: Client,
    store: Store,
    session: Conversation,
}

async fn fixture(name: &str) -> Fixture {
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
    Fixture {
        _database: database,
        owner,
        store,
        session: Conversation {
            agent: AgentId::new("a"),
            id,
        },
    }
}

impl Fixture {
    async fn append(&self, line: &str) {
        self.store
            .scoped(&self.session.agent, async |transaction| {
                lines::append(transaction, &self.session, None, line).await
            })
            .await
            .unwrap();
    }

    async fn rewrite(&self, from: u64, new: &[String], size: u64) -> Fit {
        self.store
            .scoped(&self.session.agent, async |transaction| {
                lines::rewrite(transaction, &self.session, None, from, new, size).await
            })
            .await
            .unwrap()
    }

    /// The stored lines in order, and the size the database computes for them.
    async fn rows(&self) -> (Vec<String>, i64) {
        let rows = self
            .owner
            .query(
                "SELECT line, octet_length(line) FROM memory.session_lines WHERE conversation_id = $1 ORDER BY seq",
                &[&self.session.id],
            )
            .await
            .unwrap();
        let size = self
            .owner
            .query_one(
                "SELECT coalesce(sum(octet_length(line) + 1), 0)::bigint FROM memory.session_lines
                 WHERE conversation_id = $1",
                &[&self.session.id],
            )
            .await
            .unwrap()
            .get(0);
        (rows.iter().map(|row| row.get(0)).collect(), size)
    }

    /// The message rows: role, content, tool calls, tool call id, tool name and turn.
    async fn messages(
        &self,
    ) -> Vec<(
        String,
        String,
        Option<Value>,
        Option<String>,
        Option<String>,
        bool,
    )> {
        self.owner
            .query(
                "SELECT role, content, tool_calls, tool_call_id, tool_name, turn_id IS NULL FROM memory.messages
                 WHERE conversation_id = $1 ORDER BY message_id",
                &[&self.session.id.to_string()],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| {
                (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4), row.get(5))
            })
            .collect()
    }
}

fn size_of(lines: &[String]) -> u64 {
    lines.iter().map(|line| line.len() as u64 + 1).sum()
}

fn assistant(id: &str, text: &str) -> String {
    json!({"type": "message", "id": id, "message": {"role": "assistant", "content": [
        {"type": "text", "text": text},
        {"type": "toolCall", "id": "call_1", "name": "search", "arguments": {"query": "build status"}},
    ]}})
    .to_string()
}

fn tool_result(id: &str) -> String {
    json!({"type": "message", "id": id, "message": {"role": "toolResult", "toolCallId": "call_1",
        "toolName": "search", "isError": false, "content": [{"type": "text", "text": "passed"}]}})
    .to_string()
}

fn tool_result_with(id: &str, text: &str) -> String {
    json!({"type": "message", "id": id, "message": {"role": "toolResult", "toolCallId": "call_1",
        "toolName": "search", "isError": false, "content": [{"type": "text", "text": text}]}})
    .to_string()
}

fn user(id: &str) -> String {
    json!({"type": "message", "id": id, "message": {"role": "user", "content": "Is the build green?"}}).to_string()
}

#[tokio::test]
async fn a_line_is_one_row_byte_for_byte_with_the_message_rows_it_says() {
    let fixture = fixture("lines_one_row").await;
    // A tab, trailing spaces, non-ASCII text and an escaped NUL inside the JSON, and no newline at its end.
    let odd = "{\"type\":\"note\",\"text\":\"tab\there \\u0000 한글 é  \"}  ".to_owned();
    let said = assistant("m1", "on it");
    let result = tool_result("m2");
    for line in [&odd, &user("m0"), &said, &result] {
        fixture.append(line).await;
    }
    let (rows, size) = fixture.rows().await;
    assert_eq!(rows, [odd.clone(), user("m0"), said, result]);
    assert_eq!(size as u64, size_of(&rows));
    let stored: i32 = fixture
        .owner
        .query_one(
            "SELECT octet_length(line) FROM memory.session_lines WHERE seq = 0",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        stored as usize,
        odd.len(),
        "the row holds the bytes of the line"
    );

    let messages = fixture.messages().await;
    let by_session: i64 = fixture
        .owner
        .query_one(
            "SELECT count(*) FROM memory.messages
             WHERE session_id = $1::uuid::text AND conversation_id = $1::uuid::text",
            &[&fixture.session.id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(by_session, 2, "the rows are found as the core's own are");
    let uids: Vec<String> = fixture
        .owner
        .query("SELECT uid FROM memory.messages ORDER BY message_id", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    let conversation = fixture.session.id.simple();
    assert_eq!(
        uids,
        [
            format!("agent:a:{conversation}:m1:0"),
            format!("agent:a:{conversation}:m2:0")
        ]
    );
    assert_eq!(
        messages.len(),
        2,
        "the note and the person's words say no row"
    );
    assert_eq!(
        messages[0],
        (
            "assistant".to_owned(),
            "on it".to_owned(),
            Some(json!([{"id": "call_1", "type": "function",
                "function": {"name": "search", "arguments": "{\"query\":\"build status\"}"}}])),
            None,
            None,
            true,
        )
    );
    assert_eq!(
        messages[1],
        (
            "tool".to_owned(),
            "passed".to_owned(),
            None,
            Some("call_1".to_owned()),
            Some("search".to_owned()),
            true,
        )
    );
}

#[tokio::test]
async fn a_nul_in_a_result_is_kept_in_the_line_and_dropped_from_the_message_row() {
    let fixture = fixture("lines_nul").await;
    let line = tool_result_with("m2", "a\0b");
    assert!(line.contains("a\\u0000b"), "the NUL is escaped in the line");
    fixture.append(&line).await;
    assert_eq!(fixture.rows().await.0, [line]);
    let messages = fixture.messages().await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].1, "ab");
}

#[tokio::test]
async fn a_line_and_its_message_rows_commit_together() {
    let fixture = fixture("lines_one_transaction").await;
    let failed = fixture
        .store
        .scoped(&fixture.session.agent, async |transaction| {
            lines::append(
                transaction,
                &fixture.session,
                None,
                &assistant("m1", "on it"),
            )
            .await?;
            transaction.execute("SELECT 1 / 0", &[]).await?;
            Ok::<(), StoreError>(())
        })
        .await;
    assert!(failed.is_err());
    assert!(fixture.rows().await.0.is_empty());
    assert!(fixture.messages().await.is_empty());
}

fn lines_of(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

#[tokio::test]
async fn the_first_write_is_a_rewrite_from_zero() {
    let fixture = fixture("lines_first_write").await;
    let all = lines_of(&["title", "header"]);
    assert_eq!(fixture.rewrite(0, &all, size_of(&all)).await, Fit::Applied);
    let (rows, size) = fixture.rows().await;
    assert_eq!(rows, all);
    assert_eq!(size as u64, size_of(&all));
}

#[tokio::test]
async fn a_rewrite_from_the_middle_replaces_the_tail_and_adds_lines() {
    let fixture = fixture("lines_failed_write").await;
    for line in ["title", "header", "half-writ", "lost"] {
        fixture.append(line).await;
    }
    let new = lines_of(&["entry two", "entry three", "entry four"]);
    let all = lines_of(&["title", "header", "entry two", "entry three", "entry four"]);
    assert_eq!(fixture.rewrite(2, &new, size_of(&all)).await, Fit::Applied);
    let (rows, size) = fixture.rows().await;
    assert_eq!(rows, all);
    assert_eq!(size as u64, size_of(&all));
}

#[tokio::test]
async fn a_move_carries_the_whole_session_again_and_changes_nothing() {
    let fixture = fixture("lines_move").await;
    let all = vec![
        "title".to_owned(),
        user("m0"),
        assistant("m1", "on it"),
        tool_result("m2"),
    ];
    for line in &all {
        fixture.append(line).await;
    }
    let messages = fixture.messages().await;
    assert_eq!(messages.len(), 2);
    assert_eq!(fixture.rewrite(0, &all, size_of(&all)).await, Fit::Applied);
    let (rows, size) = fixture.rows().await;
    assert_eq!(rows, all);
    assert_eq!(size as u64, size_of(&all));
    assert_eq!(fixture.messages().await, messages, "no message row twice");
}

fn engine_open() -> Open {
    Open {
        system_prompt: "You are the build helper.".to_owned(),
        tools: Vec::new(),
        models: Vec::new(),
        model: "example-large".to_owned(),
        effort: Effort::None,
        session: "conversation".to_owned(),
        mcp_servers: Vec::new(),
        tool_limit: 0,
        env: CommandEnv::default(),
        ended_lines: 0,
    }
}

/// The stand-in engine, which writes `record` the lines it read before `open`.
fn stand_in(name: &str) -> (Launch, PathBuf) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("session-lines-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let record = dir.join("record");
    let mut launch = Launch::new(
        env!("CARGO_BIN_EXE_engine-stand-in").into(),
        dir.clone(),
        dir.join("home"),
    );
    launch.args = vec![
        dir.join("env").into(),
        dir.join("pids").into(),
        "hello".into(),
        record.clone().into(),
    ];
    (launch, record)
}

async fn ended(reports: &mut UnboundedReceiver<Report>) -> (Vec<Event>, String) {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut events = Vec::new();
        loop {
            match reports.recv().await.expect("the session reports its end") {
                Report::Event(event) => events.push(event),
                Report::End(end) => return (events, end.name().to_owned()),
            }
        }
    })
    .await
    .expect("the test hung")
}

#[tokio::test]
async fn a_rewrite_of_the_wrong_size_ends_the_session_and_changes_nothing() {
    let fixture = fixture("lines_wrong_size").await;
    for line in ["title", "header", "entry"] {
        fixture.append(line).await;
    }
    let (launch, _) = stand_in("wrong-size");
    let (handle, mut reports) = kept::start(
        &fixture.store,
        fixture.session.clone(),
        None,
        engine_open(),
        launch,
    )
    .await
    .unwrap();
    let wrong = json!([{"type": "rewrite", "from": 1, "lines": ["changed", "more"], "size": 1}]);
    handle.say(
        format!("send:{wrong}"),
        lina_core::wire::frame::When::Now,
        None,
    );
    let (_, end) = ended(&mut reports).await;
    assert_eq!(end, "size");
    let (rows, _) = fixture.rows().await;
    assert_eq!(rows, ["title", "header", "entry"]);
}

#[tokio::test]
async fn a_rewrite_from_beyond_the_stored_lines_changes_nothing() {
    let fixture = fixture("lines_beyond").await;
    for line in ["title", "header"] {
        fixture.append(line).await;
    }
    let new = lines_of(&["entry"]);
    let size = size_of(&lines_of(&["title", "header", "x", "entry"]));
    assert_eq!(fixture.rewrite(3, &new, size).await, Fit::Size);
    assert_eq!(fixture.rows().await.0, ["title", "header"]);

    let (launch, _) = stand_in("beyond");
    let (handle, mut reports) = kept::start(
        &fixture.store,
        fixture.session.clone(),
        None,
        engine_open(),
        launch,
    )
    .await
    .unwrap();
    let beyond = json!([{"type": "rewrite", "from": 3, "lines": ["entry"], "size": size}]);
    handle.say(
        format!("send:{beyond}"),
        lina_core::wire::frame::When::Now,
        None,
    );
    let (_, end) = ended(&mut reports).await;
    assert_eq!(end, "size");
    assert_eq!(fixture.rows().await.0, ["title", "header"]);
}

fn late_lines() -> (Vec<String>, String) {
    let written = vec!["late one".to_owned(), "late two".to_owned()];
    let frames: Vec<Value> = written
        .iter()
        .map(|line| json!({"type": "line", "line": line}))
        .collect();
    (written, format!("late:{}", Value::Array(frames)))
}

#[tokio::test]
async fn lines_in_the_pipe_are_kept_when_the_caller_is_gone() {
    let fixture = fixture("lines_caller_gone").await;
    let (written, say) = late_lines();
    let (launch, _) = stand_in("caller-gone");
    let (handle, reports) = kept::start(
        &fixture.store,
        fixture.session.clone(),
        None,
        engine_open(),
        launch,
    )
    .await
    .unwrap();
    // Nobody reads the reports, and the engine writes its lines only once its input is closed.
    drop(reports);
    handle.say(say, lina_core::wire::frame::When::Now, None);
    let rows = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let (rows, _) = fixture.rows().await;
            if rows.len() >= written.len() {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the lines are stored");
    assert_eq!(rows, written);
    drop(handle);
}

/// An engine may hand over its lines for a while after a stop. A line that comes more than a second after the stop
/// is kept when the store takes it at once (lina#477).
#[tokio::test]
async fn a_line_that_comes_late_after_a_stop_is_kept_when_the_store_is_quick() {
    let fixture = fixture("lines_late_after_stop").await;
    let (launch, _) = stand_in("late-after-stop");
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("session-lines-late-after-stop");
    let (first, second) = (dir.join("first"), dir.join("second"));
    let frames = json!([
        {"type": "piece", "answer": "1", "text": "working"},
        {"type": "wait", "file": first},
        {"type": "piece", "answer": "1", "text": " still"},
        {"type": "line", "line": "early"},
        {"type": "wait", "file": second},
        {"type": "line", "line": "late"},
    ]);
    let (handle, mut reports) = kept::start(
        &fixture.store,
        fixture.session.clone(),
        None,
        engine_open(),
        launch,
    )
    .await
    .unwrap();
    let mut next = async || {
        tokio::time::timeout(Duration::from_secs(30), reports.recv())
            .await
            .expect("the test hung")
    };
    handle.say(
        format!("await:{frames}"),
        lina_core::wire::frame::When::Now,
        None,
    );
    assert!(matches!(
        next().await,
        Some(Report::Event(Event::Piece { .. }))
    ));
    handle.stop();
    fs::write(&first, "").unwrap();
    // A piece after the stop is not a write, and starts no wait.
    assert!(matches!(
        next().await,
        Some(Report::Event(Event::Piece { .. }))
    ));
    assert_eq!(
        next().await,
        Some(Report::Event(Event::Line("early".into())))
    );
    // Longer after the stop, and after the first line was stored, than a line may wait for the store.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    fs::write(&second, "").unwrap();
    assert_eq!(
        next().await,
        Some(Report::Event(Event::Line("late".into())))
    );
    drop(handle);
    assert_eq!(fixture.rows().await.0, ["early", "late"]);
}

/// A line whose write the store holds after a stop gets a second of its own, however long after the stop it comes,
/// and then ends the session as the store's failure: the line is not kept (lina#477).
#[tokio::test]
async fn a_line_the_store_holds_after_a_stop_ends_the_session_a_second_later() {
    let fixture = fixture("lines_held_after_stop").await;
    let (launch, _) = stand_in("held-after-stop");
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("session-lines-held-after-stop");
    let (first, second) = (dir.join("first"), dir.join("second"));
    let frames = json!([
        {"type": "piece", "answer": "1", "text": "working"},
        {"type": "wait", "file": first},
        {"type": "line", "line": "early"},
        {"type": "wait", "file": second},
        {"type": "line", "line": "held"},
    ]);
    fixture
        .owner
        .batch_execute(
            "CREATE FUNCTION memory.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN IF NEW.line = 'held' THEN PERFORM pg_advisory_xact_lock(477); END IF; RETURN NEW; END $$;
            CREATE TRIGGER hold BEFORE INSERT ON memory.session_lines FOR EACH ROW
                EXECUTE FUNCTION memory.hold();
            SELECT pg_advisory_lock(477);",
        )
        .await
        .unwrap();
    let (handle, mut reports) = kept::start(
        &fixture.store,
        fixture.session.clone(),
        None,
        engine_open(),
        launch,
    )
    .await
    .unwrap();
    let mut next = async || {
        tokio::time::timeout(Duration::from_secs(30), reports.recv())
            .await
            .expect("the test hung")
    };
    handle.say(
        format!("await:{frames}"),
        lina_core::wire::frame::When::Now,
        None,
    );
    assert!(matches!(
        next().await,
        Some(Report::Event(Event::Piece { .. }))
    ));
    handle.stop();
    fs::write(&first, "").unwrap();
    assert_eq!(
        next().await,
        Some(Report::Event(Event::Line("early".into())))
    );
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let handed = std::time::Instant::now();
    fs::write(&second, "").unwrap();
    assert_eq!(next().await, Some(Report::End(End::Store)));
    let waited = handed.elapsed();
    assert!(
        waited >= Duration::from_millis(900),
        "the held line was cut after {waited:?}"
    );
    assert_eq!(fixture.rows().await.0, ["early"]);
    fixture
        .owner
        .batch_execute("DROP TRIGGER hold ON memory.session_lines; SELECT pg_advisory_unlock(477);")
        .await
        .unwrap();
    drop(handle);
}

#[tokio::test]
async fn every_line_an_engine_wrote_before_it_died_is_kept_and_sent_to_the_next_engine() {
    let fixture = fixture("lines_killed").await;
    let written = vec![
        "title".to_owned(),
        user("m0"),
        "tab\there  한글 ".to_owned(),
        assistant("m1", "on it"),
    ];
    let frames: Vec<Value> = written
        .iter()
        .map(|line| json!({"type": "line", "line": line}))
        .collect();
    let (launch, _) = stand_in("killed-first");
    let (handle, mut reports) = kept::start(
        &fixture.store,
        fixture.session.clone(),
        None,
        engine_open(),
        launch,
    )
    .await
    .unwrap();
    handle.say(
        format!("send-and-die:{}", Value::Array(frames)),
        lina_core::wire::frame::When::Now,
        None,
    );
    let (events, end) = ended(&mut reports).await;
    assert_eq!(end, "exited", "the engine died in the middle of its turn");
    assert!(events.contains(&Event::Piece {
        answer: "1".to_owned(),
        text: "mid-turn".to_owned()
    }));
    assert_eq!(
        fixture.rows().await.0,
        written,
        "every line it wrote is a row"
    );

    let (launch, record) = stand_in("killed-second");
    let (handle, mut reports) = kept::start(
        &fixture.store,
        fixture.session.clone(),
        None,
        engine_open(),
        launch,
    )
    .await
    .unwrap();
    // The session is ended by hanging up once the engine has read its lines.
    tokio::time::timeout(Duration::from_secs(30), async {
        while !record.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the engine reads its lines");
    drop(handle);
    ended(&mut reports).await;
    let sent: Vec<String> = serde_json::from_str(&fs::read_to_string(record).unwrap()).unwrap();
    assert_eq!(sent, written, "the same lines, in order, before open");
}

#[test]
fn an_answer_that_ended_in_an_error_says_its_text_and_none_of_its_calls() {
    let line = |content: serde_json::Value| {
        serde_json::json!({"type": "message", "id": "e1", "message": {
            "role": "assistant", "timestamp": 1, "stopReason": "error", "content": content,
        }})
        .to_string()
    };
    let call =
        serde_json::json!({"type": "toolCall", "id": "c1", "name": "search", "arguments": {}});
    let said = serde_json::json!({"type": "text", "text": "Looking."});
    assert_eq!(
        lines::derive(&line(serde_json::json!([said, call])), None),
        [lines::Derived::Assistant {
            id: "1".to_owned(),
            bubble: 0,
            content: "Looking.".to_owned(),
            calls: Vec::new(),
        }]
    );
}
