//! A goal's turn on the engine (lina#106): `lina-core serve --engine --goal-driver on` against a test store, with the
//! stand-in engine in place of the real one. A goal's `say` is the core's digest, so a test leaves the turn's frames
//! for the stand-in to take (tests/fixtures/engine_stand_in.rs).

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work;
use magpie::{Magpie, Reply};
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

/// The host tools a goal's turn is offered.
const GOAL_TOOLS: [&str; 12] = [
    "goal_set",
    "notice",
    "open",
    "plan",
    "report",
    "run_note",
    "search",
    "secrets",
    "todo_close",
    "todo_open",
    "verify",
    "work_list",
];
/// The longest a test waits for one thing.
const WAIT: Duration = Duration::from_secs(60);

/// A goal of alpha with one skill in the home, and the stand-in as `--engine` names it.
struct Fixture {
    database: Database,
    magpie: Magpie,
    owner: Client,
    conversation: Uuid,
    home: PathBuf,
    script: PathBuf,
    record: PathBuf,
}

async fn fixture(name: &str) -> Fixture {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("engine-goal-{name}"));
    let _ = fs::remove_dir_all(&dir);
    let home = dir.join("home");
    let skill = home.join("skills").join("tidy");
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: tidy-notes\ndescription: Tidies the notes.\n---\n\nDo it.\n",
    )
    .unwrap();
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

    let database = support::database(&format!("engine_goal_{name}"));
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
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
            work::goal_open(
                transaction,
                &agent,
                conversation,
                "Find chair vendors",
                "Five vendors.",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap();
    Fixture {
        database,
        magpie: Magpie::answering(|_| Reply::Stream(vec!["Noted.".to_owned()], None)),
        owner,
        conversation,
        home,
        script,
        record,
    }
}

impl Fixture {
    /// The core with the engine; `args` after it.
    fn core(&self, args: &[&str]) -> Core {
        let mut all = vec!["--engine", self.script.to_str().unwrap()];
        all.extend(args);
        Core::launch(
            &self.database,
            &self.magpie,
            &[("LINA_HOME", self.home.to_str().unwrap())],
            &all,
        )
    }

    /// The frames the next `say` of any session is answered with.
    fn next(&self, frames: &[Value]) {
        let path = format!("{}.next", self.record.display());
        fs::write(path, Value::from(frames.to_vec()).to_string()).unwrap();
    }

    /// Every frame of this type the core sent, in order.
    fn sent(&self, kind: &str) -> Vec<Value> {
        let path = format!("{}.sent", self.record.display());
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|frame| frame["type"] == kind)
            .collect()
    }

    /// The answer the core sent to the request `id`.
    fn answer(&self, id: &str) -> Value {
        let mut answers = self.sent("tool_result");
        answers.extend(self.sent("verdict"));
        answers
            .into_iter()
            .find(|frame| frame["id"] == id)
            .unwrap_or_else(|| panic!("the core sent no answer to {id}"))
    }

    /// The goal's turns in order, once there are at least `count` and the first `count` have ended.
    async fn ended(&self, count: usize) -> Vec<(Uuid, String)> {
        let deadline = Instant::now() + WAIT;
        loop {
            let turns: Vec<(Uuid, String)> = self
                .owner
                .query(
                    "SELECT turn_id, state FROM memory.turns WHERE conversation_id = $1 ORDER BY seq",
                    &[&self.conversation],
                )
                .await
                .unwrap()
                .iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect();
            if turns.len() >= count
                && turns[..count]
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

    /// The contents of the turn's rows of this role, in order.
    async fn rows(&self, turn: Uuid, role: &str) -> Vec<String> {
        self.owner
            .query(
                "SELECT content FROM memory.messages WHERE turn_id = $1 AND role = $2 ORDER BY message_id",
                &[&turn, &role],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect()
    }

    async fn count(&self, sql: &str) -> i64 {
        self.owner
            .query_one(sql, &[&self.conversation])
            .await
            .unwrap()
            .get(0)
    }
}

/// A line of the engine's session: an answer with this text.
fn answered(id: &str, timestamp: u64, text: &str) -> Value {
    let line = json!({"type": "message", "id": id, "message": {
        "role": "assistant", "timestamp": timestamp, "content": [{"type": "text", "text": text}],
    }});
    json!({"type": "line", "line": line.to_string()})
}

#[tokio::test]
async fn a_woken_goal_runs_on_a_new_engine_session_each_time_and_keeps_rows_without_lines() {
    let fixture = fixture("wake").await;
    fixture.next(&[
        answered("a1", 1_767_225_600_000, "One.\n\nTwo."),
        json!({"type": "usage", "model": "test-model", "input": 10, "output": 2, "cache_read": 0,
            "cache_write": 0, "started_at": 1_767_225_600_000_u64, "duration_ms": 800, "failed": false}),
    ]);
    // Over compaction's trigger, which is an app conversation's: a goal's turn has no lines to shorten.
    fixture
        .owner
        .execute(
            "UPDATE memory.conversations SET stale = true WHERE conversation_id = $1",
            &[&fixture.conversation],
        )
        .await
        .unwrap();
    let _core = fixture.core(GOAL_DRIVER_ON);

    // The goal changed nothing, so the driver wakes it again.
    let turns = fixture.ended(2).await;

    assert_eq!(turns[0].1, "complete");
    assert_eq!(turns[1].1, "complete");
    let says = fixture.sent("say");
    let digest = fixture.rows(turns[0].0, "user").await.remove(0);
    assert!(digest.starts_with("[LINA goal]"), "{digest}");
    assert!(digest.contains("Goal: Find chair vendors"), "{digest}");
    assert!(digest.contains("Why you are woken:"), "{digest}");
    assert_eq!(says[0]["text"], digest.as_str());
    for say in &says[..2] {
        let notes = say["notes"].as_str().unwrap();
        assert!(notes.contains("- tidy: Tidies the notes."), "{notes}");
        assert!(!notes.contains("Goal: Find chair vendors"), "{notes}");
    }
    let mut offered: Vec<String> = fixture.sent("open")[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    offered.sort();
    assert_eq!(offered, GOAL_TOOLS);
    // The answer is one row of its turn: a goal's text is not cut into bubbles.
    assert_eq!(
        fixture.rows(turns[0].0, "assistant").await,
        ["One.\n\nTwo."]
    );
    assert_eq!(
        fixture
            .count("SELECT count(*) FROM memory.session_lines WHERE conversation_id = $1")
            .await,
        0
    );
    // What the last session was sent before `open`: no line of the first.
    assert_eq!(fs::read_to_string(&fixture.record).unwrap(), "[]");
    let purposes: Vec<String> = fixture
        .owner
        .query(
            "SELECT purpose FROM memory.model_calls WHERE turn_id = $1",
            &[&turns[0].0],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(purposes, ["goal_turn"]);
}

#[tokio::test]
async fn a_goal_turn_hears_the_library_names_a_task_may_carry_and_plan_takes_no_other() {
    let fixture = fixture("library").await;
    let plan = |name: &str| {
        let mut plan = arguments("plan");
        plan["add"][0]["skills"] = json!([name]);
        json!({"type": "tool_call", "id": format!("p-{name}"), "call": format!("p-{name}"), "tool": "plan", "arguments": plan})
    };
    // The frontmatter's name is what an agent's own skills note shows, and not what a task may carry.
    fixture.next(&[plan("tidy-notes"), plan("tidy")]);
    let _core = fixture.core(GOAL_DRIVER_ON);
    fixture.ended(1).await;

    let say = &fixture.sent("say")[0];
    let notes = say["notes"].as_str().unwrap();
    assert!(notes.contains("\n- tidy: Tidies the notes."), "{notes}");
    assert!(notes.contains("a task in plan may carry"), "{notes}");
    let refused = fixture.answer("p-tidy-notes");
    assert_eq!(refused["is_error"], true, "{refused}");
    let taken = fixture.answer("p-tidy");
    assert_eq!(taken["is_error"], false, "{taken}");
}

/// Small arguments for each goal host tool.
fn arguments(tool: &str) -> Value {
    match tool {
        "goal_set" => json!({"title": "Find office chair vendors"}),
        "notice" => json!({"line": "The goal is planned."}),
        "open" => json!({"ref": "no-such-ref"}),
        "plan" => json!({"add": [{"title": "Collect vendors", "purpose": "Vendors to choose from",
            "done_when": "RESULT.md names vendors.md", "kind": "other", "brief": "Collect vendors."}]}),
        "report" => {
            json!({"title": "Vendors", "summary": "None yet", "body": "No vendor yet.", "line": "No vendor yet"})
        }
        "run_note" => json!({"task": 1, "words": "Look at the notes first."}),
        "search" => json!({"query": "vendors"}),
        "secrets" => json!({"action": "list"}),
        "todo_close" => json!({"todo": "no-such-todo", "answer": "done", "source": "the notes"}),
        "todo_open" => json!({"what": "Name a budget", "why": "The vendors differ by price."}),
        "verify" => json!({"task": 1, "verdict": "accept", "note": "Read the result."}),
        "work_list" => json!({}),
        other => panic!("no arguments for the goal tool {other}"),
    }
}

#[tokio::test]
async fn each_goal_tool_answers_a_goal_turn_does_no_work_itself_and_the_persons_words_join_the_digest()
 {
    let fixture = fixture("tools").await;
    let mut frames: Vec<Value> = GOAL_TOOLS
        .iter()
        .map(|tool| {
            json!({"type": "tool_call", "id": format!("h-{tool}"), "call": format!("h-{tool}"), "tool": tool, "arguments": arguments(tool)})
        })
        .collect();
    let notes = fixture.home.join("skills/tidy/SKILL.md");
    frames.extend([
        json!({"type": "ask", "id": "a-bash", "call": "a-bash", "tool": "bash", "arguments": {"command": "ls"}, "tier": "exec"}),
        json!({"type": "ask", "id": "a-write", "call": "a-write", "tool": "write", "arguments": {}, "tier": "write",
            "targets": [fixture.home.join("made")]}),
        json!({"type": "ask", "id": "a-read", "call": "a-read", "tool": "read", "arguments": {}, "tier": "read", "targets": [notes]}),
    ]);
    fixture.next(&frames);
    let mut core = fixture.core(GOAL_DRIVER_ON);
    fixture.ended(1).await;
    core.terminate();

    for tool in GOAL_TOOLS {
        let answer = fixture.answer(&format!("h-{tool}"));
        let text = answer["text"].as_str().unwrap();
        assert!(!text.contains("does not exist"), "{tool}: {text}");
        let result: Value = serde_json::from_str(text).unwrap();
        assert_eq!(answer["is_error"], result.get("error").is_some(), "{tool}");
    }
    for id in ["h-plan", "h-notice", "h-todo_open", "h-goal_set"] {
        assert_eq!(
            fixture.answer(id)["is_error"],
            false,
            "{}",
            fixture.answer(id)
        );
    }
    for id in ["a-bash", "a-write"] {
        let verdict = fixture.answer(id);
        assert_eq!(verdict["verdict"], "block", "{verdict}");
        assert!(
            verdict["reason"]
                .as_str()
                .unwrap()
                .contains("never does the work itself"),
            "{verdict}"
        );
    }
    assert_eq!(fixture.answer("a-read")["verdict"], "allow");

    // The person answers about the goal's to-do: their turn opens on the digest and their words, as one message.
    let todo: Uuid = fixture
        .owner
        .query_one(
            "SELECT item_id FROM work.items WHERE conversation_id = $1 LIMIT 1",
            &[&fixture.conversation],
        )
        .await
        .unwrap()
        .get(0);
    let before = fixture.ended(1).await.len();
    // With no driver, no wake takes the frames meant for the person's turn.
    fixture
        .owner
        .execute(
            "UPDATE memory.turns SET state = 'interrupted' WHERE conversation_id = $1 AND state IN ('queued', 'running')",
            &[&fixture.conversation],
        )
        .await
        .unwrap();
    let said = fixture.sent("say").len();
    let core = fixture.core(&[]);
    fixture.next(&[answered("a2", 1_767_225_700_000, "Noted.")]);
    let url = format!(
        "{}/work/items/{todo}/talk",
        core.agents.strip_suffix("/agents").unwrap()
    );
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(url)
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Under two hundred."}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let stream = tokio::time::timeout(WAIT, response.text())
        .await
        .unwrap()
        .unwrap();
    assert!(stream.contains("event: run.completed"), "{stream}");

    let turns = fixture.ended(before + 1).await;
    let rows = fixture.rows(turns.last().unwrap().0, "user").await;
    // The digest and the words, then the turn's skills note, which goes as the say's notes.
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows[2].starts_with("[LINA skills]"), "{rows:?}");
    assert!(rows[0].starts_with("[LINA goal]"), "{rows:?}");
    assert!(rows[1].ends_with("Under two hundred."), "{rows:?}");
    assert_eq!(
        fixture.sent("say")[said]["text"],
        rows[..2].join("\n\n").as_str()
    );
}

#[tokio::test]
async fn a_running_goal_turn_is_said_the_persons_words_before_its_next_step() {
    let fixture = fixture("hears").await;
    let words = "Only vendors that deliver to Berlin.";
    let gate = fixture.home.join("gate");
    // The turn's one call waits for the gate, so the words come while the turn runs.
    fixture.next(&[
        json!({"type": "wait", "file": gate}),
        json!({"type": "tool_call", "id": "h-list", "call": "h-list", "tool": "work_list", "arguments": arguments("work_list")}),
    ]);
    let mut core = fixture.core(GOAL_DRIVER_ON);
    let deadline = Instant::now() + WAIT;
    while fixture.sent("say").is_empty() {
        assert!(Instant::now() < deadline, "the goal was not woken");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The person's words in their conversation with the agent, pointed at the goal as goal_tell points them.
    let goal: Uuid = fixture
        .owner
        .query_one(
            "SELECT item_id FROM work.items WHERE conversation_id = $1 AND kind = 'goal'",
            &[&fixture.conversation],
        )
        .await
        .unwrap()
        .get(0);
    let said: i64 = fixture
        .owner
        .query_one(
            "WITH app AS (
                INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                VALUES (gen_random_uuid(), 'alpha', 'app', 'You are alpha.') RETURNING conversation_id)
             INSERT INTO memory.messages (uid, source, agent_id, conversation_id, role, speaker, scope, content,
                                          content_sha256, ts, native)
             SELECT 'alpha:said', 'agent', 'alpha', conversation_id, 'user', 'owner', 'agent', $1, 'x', now(), $2
             FROM app RETURNING message_id",
            &[
                &format!("[LINA app] 2026-01-01 10:00 UTC\n\n{words}"),
                &json!({"ref": {"kind": "item", "id": goal.to_string()}}),
            ],
        )
        .await
        .unwrap()
        .get(0);
    fs::write(&gate, "").unwrap();

    let turns = fixture.ended(1).await;
    core.terminate();

    let says = fixture.sent("say");
    let steers: Vec<&Value> = says
        .iter()
        .filter(|say| say["text"].as_str().unwrap().starts_with("[LINA note]"))
        .collect();
    assert_eq!(steers.len(), 1, "{says:?}");
    let note = steers[0]["text"].as_str().unwrap();
    assert_eq!(steers[0]["when"], "now");
    assert!(
        note.ends_with(&format!(
            "The person said about this goal:\n- message {said}: {words}"
        )),
        "{note}"
    );
    assert!(steers[0].get("notes").is_none(), "{}", steers[0]);
    // Said before the call's result, so the engine has it when the round ends.
    let sent = fs::read_to_string(format!("{}.sent", fixture.record.display())).unwrap();
    let at = |needle: &str| {
        sent.find(needle)
            .unwrap_or_else(|| panic!("no {needle}: {sent}"))
    };
    assert!(
        at("The person said about this goal") < at(r#""type":"tool_result""#),
        "{sent}"
    );
    // The note is a row of the turn, and the words are told by it: no wake follows for them.
    assert_eq!(turns[0].1, "complete");
    let rows = fixture.rows(turns[0].0, "user").await;
    assert_eq!(rows.last().map(String::as_str), Some(note), "{rows:?}");
    let told: Option<String> = fixture
        .owner
        .query_one(
            "SELECT native ->> 'told' FROM memory.messages WHERE message_id = $1",
            &[&said],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(told, Some(turns[0].0.to_string()));
}

#[tokio::test]
async fn two_wakes_whose_lines_repeat_an_id_each_keep_their_rows() {
    let fixture = fixture("repeat").await;
    let result = json!({"type": "message", "id": "5eed5eed", "message": {
        "role": "toolResult", "toolCallId": "c1", "toolName": "search",
        "content": [{"type": "text", "text": "found"}], "isError": false,
    }});
    let frames = json!([
        {"type": "line", "line": result.to_string()},
        answered("a1", 1_767_225_600_000, "Looked."),
    ]);
    let every = format!("{}.every", fixture.record.display());
    fs::write(every, frames.to_string()).unwrap();
    let _core = fixture.core(GOAL_DRIVER_ON);

    let turns = fixture.ended(2).await;

    for (turn, _) in &turns[..2] {
        assert_eq!(fixture.rows(*turn, "tool").await, ["found"]);
        assert_eq!(fixture.rows(*turn, "assistant").await, ["Looked."]);
    }
}
