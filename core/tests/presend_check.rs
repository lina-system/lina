//! Invariant tests for #1953: replies needing a pre-send check stream nothing to clients,
//! in-progress history, notices, or receipts before the check passes; retries relaunch from clean
//! session history; stop, interrupt, and restart match a failed check; unavailable checks follow
//! the consumer's safe path; and unchecked turns stream unchanged. The scripted engine also forces turns whose loop waits
//! for what their own calls or cover hold, and what ends or answers a call that outlived such a wait.

#[allow(dead_code, reason = "standalone test uses a subset of support helpers")]
mod support;

use std::fs;
use std::future::Future;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lina_core::application::context::system_clock;
use lina_core::application::inner_layer::StoredInner;
use lina_core::model::Magpie as Gateway;
use lina_core::store::{AgentId, Store};
use lina_core::talk::bond_guard::BondReplyBoundary;
use lina_core::talk::presend::{
    Boundary, CheckOutcome, Disabled, DraftReply, NeedsCheck, SafePath, TurnContext,
};
use lina_core::talk::{self, TestFrame, TestServices, Turn};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

const AGENT: &str = "alpha";
const WAIT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Eq)]
struct StateSnapshot {
    turn_state: String,
    assistant_messages: i64,
    assistant_session_lines: i64,
    notices: i64,
    outgoing: i64,
    figure_checks: i64,
    history_assistant_messages: usize,
    history_has_reply: bool,
    running_bubbles: bool,
}

struct ScriptedEngine {
    dir: PathBuf,
    script: PathBuf,
}

impl ScriptedEngine {
    fn new(name: &str, plan: Value) -> Self {
        // Cargo's target directory can be inside a checkout, widening a snapshot's scope to that repository.
        let dir = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("lina-presend-{name}-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("home")).unwrap();
        fs::write(dir.join("plan.json"), plan.to_string()).unwrap();
        let script = dir.join("engine.py");
        fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, os, sys, time

plan_dir = sys.argv[1]
plan = json.load(open(os.path.join(plan_dir, "plan.json")))
count_path = os.path.join(plan_dir, "starts")
attempt = int(open(count_path).read().strip()) if os.path.exists(count_path) else 0
open(count_path, "w").write(str(attempt + 1))

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

send({"type": "hello", "version": 1})
before = []
while True:
    raw = sys.stdin.readline()
    if not raw:
        sys.exit(0)
    frame = json.loads(raw)
    if frame.get("type") == "line":
        before.append(frame["line"])
        continue
    open(os.path.join(plan_dir, f"before-{attempt}.json"), "w").write(json.dumps(before))
    break

trigger = None
while True:
    raw = sys.stdin.readline()
    if not raw:
        sys.exit(0)
    frame = json.loads(raw)
    if frame.get("type") in ("say", "retry"):
        trigger = frame
        open(os.path.join(plan_dir, f"trigger-{attempt}.json"), "w").write(json.dumps(frame))
        break

steps = plan[min(attempt, len(plan) - 1)]
for step in steps:
    if step["type"] == "echo_user":
        notes = trigger.get("notes")
        body = f"{notes}\n\n{trigger['text']}" if notes else trigger["text"]
        send({"type": "line", "line": json.dumps({
            "type": "message",
            "id": "u-echo",
            "message": {"role": "user", "content": [{"type": "text", "text": body}]}
        })})
    elif step["type"] == "touch":
        open(os.path.join(plan_dir, step["file"]), "w").write("ok")
    elif step["type"] == "wait_file":
        target = os.path.join(plan_dir, step["file"])
        deadline = time.time() + 15
        while not os.path.exists(target):
            if time.time() > deadline:
                sys.exit(2)
            time.sleep(0.01)
    elif step["type"] == "wait_tool_result":
        while True:
            raw = sys.stdin.readline()
            if not raw:
                sys.exit(0)
            frame = json.loads(raw)
            if frame.get("type") == "hold":
                open(os.path.join(plan_dir, "hold-seen"), "w").write("ok")
            if frame.get("type") == "tool_result":
                result = os.path.join(plan_dir, f"tool-{frame['id']}.json")
                open(result + ".part", "w").write(json.dumps(frame))
                os.replace(result + ".part", result)
                break
    elif step["type"] == "wait_frame":
        while True:
            raw = sys.stdin.readline()
            if not raw:
                sys.exit(0)
            if step["frame"].items() <= json.loads(raw).items():
                open(os.path.join(plan_dir, step["file"]), "w").write("ok")
                break
    elif step["type"] == "wait_verdict":
        while True:
            raw = sys.stdin.readline()
            if not raw:
                sys.exit(0)
            frame = json.loads(raw)
            if frame.get("type") == "verdict":
                open(os.path.join(plan_dir, f"verdict-{frame['id']}.json"), "w").write(json.dumps(frame))
                break
    elif step["type"] == "wait_stop":
        while True:
            raw = sys.stdin.readline()
            if not raw:
                sys.exit(0)
            frame = json.loads(raw)
            if frame.get("type") == "stop":
                send({"type": "settled", "says": 1, "outcome": "stopped"})
                break
    elif step["type"] == "sleep_forever":
        while sys.stdin.readline():
            pass
        sys.exit(0)
    else:
        send(step)
"#,
        )
        .unwrap();
        let wrapper = dir.join("engine.sh");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexec python3 '{}' '{}'\n",
                script.display(),
                dir.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            dir,
            script: wrapper,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn touch(&self, name: &str) {
        fs::write(self.path(name), "go").unwrap();
    }

    fn before(&self, attempt: usize) -> Vec<String> {
        let raw = fs::read_to_string(self.path(&format!("before-{attempt}.json"))).unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    fn trigger(&self, attempt: usize) -> Value {
        let raw = fs::read_to_string(self.path(&format!("trigger-{attempt}.json"))).unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    async fn wait_for(&self, name: &str) {
        let target = self.path(name);
        let deadline = Instant::now() + WAIT;
        while !target.exists() {
            assert!(Instant::now() < deadline, "timed out waiting for {name}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Drop for ScriptedEngine {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct ScriptedBoundary {
    outcomes: Mutex<Vec<CheckOutcome>>,
    unavailable_path: SafePath,
    seen: Mutex<Vec<(u32, Vec<String>)>>,
    started: Option<Arc<Notify>>,
    gate: Option<Arc<Notify>>,
}

impl ScriptedBoundary {
    fn new(outcomes: Vec<CheckOutcome>, unavailable_path: SafePath) -> Self {
        Self {
            outcomes: Mutex::new(outcomes),
            unavailable_path,
            seen: Mutex::new(Vec::new()),
            started: None,
            gate: None,
        }
    }

    fn with_gate(mut self, started: Arc<Notify>, gate: Arc<Notify>) -> Self {
        self.started = Some(started);
        self.gate = Some(gate);
        self
    }

    fn seen(&self) -> Vec<(u32, Vec<String>)> {
        self.seen.lock().unwrap().clone()
    }
}

impl Boundary for ScriptedBoundary {
    fn needs_check<'a>(&'a self, turn: &'a TurnContext) -> NeedsCheck<'a> {
        Box::pin(async move { turn.owner_talk && !turn.routine })
    }

    fn check<'a>(
        &'a self,
        turn: &'a TurnContext,
        draft: &'a DraftReply,
    ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
        self.seen
            .lock()
            .unwrap()
            .push((turn.attempt, draft.messages.clone()));
        let next = {
            let mut outcomes = self.outcomes.lock().unwrap();
            if outcomes.is_empty() {
                CheckOutcome::Unavailable
            } else {
                outcomes.remove(0)
            }
        };
        let started = self.started.clone();
        let gate = self.gate.clone();
        Box::pin(async move {
            if let Some(started) = started {
                started.notify_waiters();
            }
            if let Some(gate) = gate {
                gate.notified().await;
            }
            next
        })
    }

    fn unavailable(&self, _turn: &TurnContext) -> SafePath {
        self.unavailable_path.clone()
    }
}

async fn owner(db: &support::Database) -> Client {
    let (client, conn) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
}

async fn seed_turn(own: &Client) -> Turn {
    seed_turn_for(own, AGENT).await
}

async fn seed_turn_for(own: &Client, agent: &str) -> Turn {
    own.execute(
        "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
         VALUES ($1, 'Alpha', 'General', 'Alpha speaks plainly.', 'test-model', 'medium', 'UTC', 4000)
         ON CONFLICT (agent_id) DO NOTHING",
        &[&agent],
    )
    .await
    .unwrap();
    let conversation = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
         VALUES ($1, $2, 'app', 'You are Alpha.', '[]'::jsonb)",
        &[&conversation, &agent],
    )
    .await
    .unwrap();
    queue_turn(own, agent, conversation).await
}

async fn queue_turn(own: &Client, agent: &str, conversation: Uuid) -> Turn {
    let turn_id = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, $2, $3, 'queued', 'test-model', 'medium')",
        &[&turn_id, &agent, &conversation],
    )
    .await
    .unwrap();
    let message = format!("agent:{agent}:{}", turn_id.simple());
    let content = "[LINA app] 2026-12-21 00:00 UTC\n\nhello";
    let native = json!({"input": {"client": "web", "parts": [{"type": "text", "text": "hello"}]}});
    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
             role, speaker, scope, content, content_sha256, ts, native)
         VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'agent', $5,
             encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(), $6)",
        &[
            &message,
            &agent,
            &conversation.to_string(),
            &turn_id,
            &content,
            &native,
        ],
    )
    .await
    .unwrap();
    Turn::test_new(
        AgentId::new(agent),
        conversation,
        turn_id,
        message,
        content.to_owned(),
        false,
    )
}

fn services(store: Store, home: PathBuf, presend: Arc<dyn Boundary>) -> TestServices {
    TestServices::new(store, home, presend)
}

fn clone_turn(turn: &Turn) -> Turn {
    turn.test_clone()
}

fn assistant_line(id: &str, ts: u64, text: &str) -> String {
    json!({
        "type": "message",
        "id": id,
        "message": {
            "role": "assistant",
            "timestamp": ts,
            "content": [{"type": "text", "text": text}]
        }
    })
    .to_string()
}

fn user_line(id: &str, text: &str) -> String {
    json!({
        "type": "message",
        "id": id,
        "message": {
            "role": "user",
            "content": [{"type": "text", "text": text}]
        }
    })
    .to_string()
}

fn frame_name(frame: &TestFrame) -> &'static str {
    match frame {
        TestFrame::TalkStarted { .. } => "talk.started",
        TestFrame::RunStarted { .. } => "run.started",
        TestFrame::MessageStarted { .. } => "message.started",
        TestFrame::AssistantDelta { .. } => "assistant.delta",
        TestFrame::AssistantCompleted { .. } => "assistant.completed",
        TestFrame::RunCompleted { .. } => "run.completed",
        TestFrame::RunCancelled { .. } => "run.cancelled",
        TestFrame::ReportCard(_) => "report.card",
        TestFrame::ToolStarted(_) => "tool.started",
        TestFrame::ToolEnded { .. } => "tool.completed_or_failed",
        TestFrame::Error(_) => "error",
        TestFrame::Done => "done",
    }
}

fn drain_frames(rx: &mut mpsc::UnboundedReceiver<TestFrame>) -> Vec<TestFrame> {
    let mut out = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        out.push(frame);
    }
    out
}

async fn snapshot(own: &Client, services: &TestServices, turn: &Turn) -> StateSnapshot {
    let turn_state: String = own
        .query_one(
            "SELECT state FROM talk.turns WHERE turn_id = $1",
            &[&turn.id],
        )
        .await
        .unwrap()
        .get(0);
    let assistant_messages: i64 = own
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'assistant' AND content <> ''",
            &[&turn.id],
        )
        .await
        .unwrap()
        .get(0);
    let assistant_session_lines: i64 = own
        .query_one(
            "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1 AND line LIKE '%\"role\": \"assistant\"%' OR (conversation_id = $1 AND line LIKE '%\"role\":\"assistant\"%')",
            &[&turn.conversation],
        )
        .await
        .unwrap()
        .get(0);
    let notices: i64 = own
        .query_one("SELECT count(*) FROM talk.notices", &[])
        .await
        .unwrap()
        .get(0);
    let outgoing: i64 = own
        .query_one("SELECT count(*) FROM public.outgoing", &[])
        .await
        .unwrap()
        .get(0);
    let figure_checks: i64 = own
        .query_one(
            "SELECT count(*) FROM talk.figure_checks WHERE turn_id = $1",
            &[&turn.id],
        )
        .await
        .unwrap()
        .get(0);
    let history = talk::test_history_json(services, &turn.agent)
        .await
        .unwrap()
        .unwrap();
    let history_assistant_messages = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "assistant")
        .count();
    let history_has_reply = history.get("reply").is_some();
    let running_bubbles = !history["reply"].is_null() && history.get("reply").is_some();
    StateSnapshot {
        turn_state,
        assistant_messages,
        assistant_session_lines,
        notices,
        outgoing,
        figure_checks,
        history_assistant_messages,
        history_has_reply,
        running_bubbles,
    }
}

#[tokio::test]
async fn checked_reply_holds_fragments_history_and_notices_until_check_passes() {
    let db = support::database("presend_hold_fail");
    let own = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let turn = seed_turn(&own).await;
    let eng = ScriptedEngine::new(
        "hold_fail",
        json!([[
            {"type": "line", "line": user_line("u1", "hello")},
            {"type": "piece", "answer": "100", "text": "cruel "},
            {"type": "piece", "answer": "100", "text": "1. sharp line"},
            {"type": "line", "line": assistant_line("a1", 100, "cruel 1. sharp line")},
            {"type": "touch", "file": "held"},
            {"type": "wait_file", "file": "release"},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ]]),
    );
    let boundary = Arc::new(ScriptedBoundary::new(
        vec![CheckOutcome::SafePath(SafePath::HoldBack)],
        SafePath::HoldBack,
    ));
    let svc = services(store, eng.dir.join("home"), boundary.clone());
    let engine = Arc::new(talk::test_engine(eng.script.clone(), eng.dir.join("home")));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let t = clone_turn(&turn);
    let s = svc.clone();
    let e = engine.clone();
    let task = tokio::spawn(async move {
        talk::test_run_turn(&s, &e, t, tx, std::future::pending()).await;
    });

    eng.wait_for("held").await;
    let mid_frames = drain_frames(&mut rx);
    assert_eq!(
        mid_frames.iter().map(frame_name).collect::<Vec<_>>(),
        vec!["run.started"]
    );
    let mid_snap = snapshot(&own, &svc, &turn).await;
    assert_eq!(mid_snap.turn_state, "running");
    assert_eq!(mid_snap.assistant_messages, 0);
    assert_eq!(mid_snap.assistant_session_lines, 0);
    assert_eq!(mid_snap.notices, 0);
    assert_eq!(mid_snap.outgoing, 0);
    assert_eq!(mid_snap.figure_checks, 0);
    assert_eq!(mid_snap.history_assistant_messages, 0);
    assert!(!mid_snap.history_has_reply);

    eng.touch("release");
    task.await.unwrap();

    let end_frames = drain_frames(&mut rx);
    assert_eq!(
        end_frames.iter().map(frame_name).collect::<Vec<_>>(),
        vec!["run.cancelled", "done"]
    );
    assert_eq!(
        boundary.seen(),
        vec![(0, vec!["cruel 1. sharp line".to_owned()])]
    );
    let final_snap = snapshot(&own, &svc, &turn).await;
    assert_eq!(
        final_snap,
        StateSnapshot {
            turn_state: "interrupted".to_owned(),
            assistant_messages: 0,
            assistant_session_lines: 0,
            notices: 0,
            outgoing: 0,
            figure_checks: 0,
            history_assistant_messages: 0,
            history_has_reply: false,
            running_bubbles: false,
        }
    );
}

#[tokio::test]
async fn held_reply_retries_from_clean_history_and_delivers_only_passing_reply() {
    let db = support::database("presend_retry_pass");
    let own = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let turn = seed_turn(&own).await;
    let eng = ScriptedEngine::new(
        "retry_pass",
        json!([
            [
                {"type": "echo_user"},
                {"type": "piece", "answer": "100", "text": "rude draft"},
                {"type": "line", "line": assistant_line("a1", 100, "rude draft\n\n1. rude item")},
                {"type": "touch", "file": "held"},
                {"type": "wait_file", "file": "release"},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ],
            [
                {"type": "piece", "answer": "200", "text": "calm reply"},
                {"type": "line", "line": assistant_line("a2", 200, "calm reply\n\n1. helpful item")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ]
        ]),
    );
    let boundary = Arc::new(ScriptedBoundary::new(
        vec![CheckOutcome::Retry, CheckOutcome::Pass],
        SafePath::HoldBack,
    ));
    let svc = services(store, eng.dir.join("home"), boundary.clone());
    let engine = Arc::new(talk::test_engine(eng.script.clone(), eng.dir.join("home")));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let t = clone_turn(&turn);
    let s = svc.clone();
    let e = engine.clone();
    let task = tokio::spawn(async move {
        talk::test_run_turn(&s, &e, t, tx, std::future::pending()).await;
    });

    // Reconnect mid-turn during the held attempt before it is checked and retried.
    eng.wait_for("held").await;
    let mid_snap = snapshot(&own, &svc, &turn).await;
    assert_eq!(mid_snap.turn_state, "running");
    assert_eq!(mid_snap.assistant_messages, 0);
    assert_eq!(mid_snap.assistant_session_lines, 0);
    assert_eq!(mid_snap.notices, 0);
    assert_eq!(mid_snap.outgoing, 0);
    assert_eq!(mid_snap.figure_checks, 0);
    assert_eq!(mid_snap.history_assistant_messages, 0);
    assert!(!mid_snap.history_has_reply);

    eng.touch("release");
    task.await.unwrap();

    let frames = drain_frames(&mut rx);
    assert_eq!(
        frames.iter().map(frame_name).collect::<Vec<_>>(),
        vec![
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let serialized = frames
        .iter()
        .filter_map(|f| match f {
            TestFrame::AssistantDelta { delta, .. } => Some(delta.as_str()),
            TestFrame::AssistantCompleted { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!serialized.contains("rude"));
    assert!(serialized.contains("calm reply"));
    assert!(serialized.contains("helpful item"));

    // Relaunch sent only the clean session history and asked the engine to retry.
    assert!(eng.before(1).iter().all(|line| !line.contains("rude")));
    assert_eq!(eng.trigger(1)["type"], "retry");
    assert_eq!(
        boundary.seen(),
        vec![
            (0, vec!["rude draft".to_owned(), "1. rude item".to_owned()]),
            (
                1,
                vec!["calm reply".to_owned(), "1. helpful item".to_owned()]
            ),
        ]
    );

    let final_snap = snapshot(&own, &svc, &turn).await;
    assert_eq!(final_snap.turn_state, "complete");
    assert_eq!(final_snap.assistant_messages, 2);
    assert_eq!(final_snap.assistant_session_lines, 1);
    assert_eq!(final_snap.notices, 1);
    assert_eq!(final_snap.history_assistant_messages, 2);
    assert!(!final_snap.history_has_reply);
}

#[tokio::test]
async fn stop_interrupt_and_restart_match_failed_check_state() {
    // 1. Failed check (HoldBack)
    let db_fail = support::database("presend_eq_fail");
    let own_fail = owner(&db_fail).await;
    let turn_fail = seed_turn(&own_fail).await;
    let eng_fail = ScriptedEngine::new(
        "eq_fail",
        json!([[
            {"type": "piece", "answer": "100", "text": "held text"},
            {"type": "line", "line": assistant_line("a1", 100, "held text\n\n1. item")},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ]]),
    );
    let svc_fail = services(
        Store::connect(&db_fail.app_dsn(), 8).await.unwrap(),
        eng_fail.dir.join("home"),
        Arc::new(ScriptedBoundary::new(
            vec![CheckOutcome::SafePath(SafePath::HoldBack)],
            SafePath::HoldBack,
        )),
    );
    let (tx, _rx) = mpsc::unbounded_channel();
    talk::test_run_turn(
        &svc_fail,
        &talk::test_engine(eng_fail.script.clone(), eng_fail.dir.join("home")),
        clone_turn(&turn_fail),
        tx,
        std::future::pending(),
    )
    .await;
    let expected = snapshot(&own_fail, &svc_fail, &turn_fail).await;
    assert_eq!(expected.turn_state, "interrupted");
    assert_eq!(expected.assistant_messages, 0);
    assert_eq!(expected.assistant_session_lines, 0);
    assert_eq!(expected.notices, 0);

    // 2. Stop during held reply before check runs
    let db_stop = support::database("presend_eq_stop");
    let own_stop = owner(&db_stop).await;
    let turn_stop = seed_turn(&own_stop).await;
    let eng_stop = ScriptedEngine::new(
        "eq_stop",
        json!([[
            {"type": "piece", "answer": "100", "text": "held text"},
            {"type": "line", "line": assistant_line("a1", 100, "held text\n\n1. item")},
            {"type": "touch", "file": "ready"},
            {"type": "wait_stop"}
        ]]),
    );
    let svc_stop = services(
        Store::connect(&db_stop.app_dsn(), 8).await.unwrap(),
        eng_stop.dir.join("home"),
        Arc::new(ScriptedBoundary::new(
            vec![CheckOutcome::Pass],
            SafePath::HoldBack,
        )),
    );
    let stop_notify = Arc::new(Notify::new());
    let (tx, _rx) = mpsc::unbounded_channel();
    let t = clone_turn(&turn_stop);
    let s = svc_stop.clone();
    let e = talk::test_engine(eng_stop.script.clone(), eng_stop.dir.join("home"));
    let stop_wait = stop_notify.clone();
    let task = tokio::spawn(async move {
        talk::test_run_turn(&s, &e, t, tx, stop_wait.notified()).await;
    });
    eng_stop.wait_for("ready").await;
    stop_notify.notify_waiters();
    task.await.unwrap();
    assert_eq!(snapshot(&own_stop, &svc_stop, &turn_stop).await, expected);

    // 3. Interrupt while the pre-send check itself is in flight
    let db_int = support::database("presend_eq_int");
    let own_int = owner(&db_int).await;
    let turn_int = seed_turn(&own_int).await;
    let eng_int = ScriptedEngine::new(
        "eq_int",
        json!([[
            {"type": "piece", "answer": "100", "text": "held text"},
            {"type": "line", "line": assistant_line("a1", 100, "held text\n\n1. item")},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ]]),
    );
    let check_started = Arc::new(Notify::new());
    let check_gate = Arc::new(Notify::new());
    let svc_int = services(
        Store::connect(&db_int.app_dsn(), 8).await.unwrap(),
        eng_int.dir.join("home"),
        Arc::new(
            ScriptedBoundary::new(vec![CheckOutcome::Pass], SafePath::HoldBack)
                .with_gate(check_started.clone(), check_gate),
        ),
    );
    let stop_int = Arc::new(Notify::new());
    let (tx, _rx) = mpsc::unbounded_channel();
    let t = clone_turn(&turn_int);
    let s = svc_int.clone();
    let e = talk::test_engine(eng_int.script.clone(), eng_int.dir.join("home"));
    let stop_wait = stop_int.clone();
    let task = tokio::spawn(async move {
        talk::test_run_turn(&s, &e, t, tx, stop_wait.notified()).await;
    });
    check_started.notified().await;
    stop_int.notify_waiters();
    task.await.unwrap();
    assert_eq!(snapshot(&own_int, &svc_int, &turn_int).await, expected);

    // 4. Restart (`talk.recover_turns()`) while a held reply is buffered in memory
    let db_rst = support::database("presend_eq_restart");
    let own_rst = owner(&db_rst).await;
    let turn_rst = seed_turn(&own_rst).await;
    let eng_rst = ScriptedEngine::new(
        "eq_restart",
        json!([[
            {"type": "piece", "answer": "100", "text": "held text"},
            {"type": "line", "line": assistant_line("a1", 100, "held text\n\n1. item")},
            {"type": "touch", "file": "ready"},
            {"type": "sleep_forever"}
        ]]),
    );
    let svc_rst = services(
        Store::connect(&db_rst.app_dsn(), 8).await.unwrap(),
        eng_rst.dir.join("home"),
        Arc::new(ScriptedBoundary::new(
            vec![CheckOutcome::Pass],
            SafePath::HoldBack,
        )),
    );
    let (tx, _rx) = mpsc::unbounded_channel();
    let t = clone_turn(&turn_rst);
    let s = svc_rst.clone();
    let e = talk::test_engine(eng_rst.script.clone(), eng_rst.dir.join("home"));
    let task = tokio::spawn(async move {
        talk::test_run_turn(&s, &e, t, tx, std::future::pending()).await;
    });
    eng_rst.wait_for("ready").await;
    task.abort();
    let _ = task.await;
    own_rst
        .execute("SELECT talk.recover_turns()", &[])
        .await
        .unwrap();
    assert_eq!(snapshot(&own_rst, &svc_rst, &turn_rst).await, expected);
}

#[tokio::test]
async fn unavailable_check_follows_safe_path_and_never_streams_unchecked() {
    // Default safe path: HoldBack
    let db_hold = support::database("presend_unavail_hold");
    let own_hold = owner(&db_hold).await;
    let turn_hold = seed_turn(&own_hold).await;
    let eng_hold = ScriptedEngine::new(
        "unavail_hold",
        json!([[
            {"type": "piece", "answer": "100", "text": "unchecked reply"},
            {"type": "line", "line": assistant_line("a1", 100, "unchecked reply")},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ]]),
    );
    let svc_hold = services(
        Store::connect(&db_hold.app_dsn(), 8).await.unwrap(),
        eng_hold.dir.join("home"),
        Arc::new(ScriptedBoundary::new(
            vec![CheckOutcome::Unavailable],
            SafePath::HoldBack,
        )),
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    talk::test_run_turn(
        &svc_hold,
        &talk::test_engine(eng_hold.script.clone(), eng_hold.dir.join("home")),
        clone_turn(&turn_hold),
        tx,
        std::future::pending(),
    )
    .await;
    assert_eq!(
        drain_frames(&mut rx)
            .iter()
            .map(frame_name)
            .collect::<Vec<_>>(),
        vec!["run.started", "run.cancelled", "done"]
    );
    let snap = snapshot(&own_hold, &svc_hold, &turn_hold).await;
    assert_eq!(snap.turn_state, "interrupted");
    assert_eq!(snap.assistant_messages, 0);
    assert_eq!(snap.assistant_session_lines, 0);

    // Consumer safe path: Replace
    let db_rep = support::database("presend_unavail_replace");
    let own_rep = owner(&db_rep).await;
    let turn_rep = seed_turn(&own_rep).await;
    let eng_rep = ScriptedEngine::new(
        "unavail_replace",
        json!([[
            {"type": "piece", "answer": "100", "text": "unchecked secret leak"},
            {"type": "line", "line": assistant_line("a1", 100, "unchecked secret leak")},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ]]),
    );
    let safe_line = "The reply could not be checked, so I am withholding it.";
    let svc_rep = services(
        Store::connect(&db_rep.app_dsn(), 8).await.unwrap(),
        eng_rep.dir.join("home"),
        Arc::new(ScriptedBoundary::new(
            vec![CheckOutcome::Unavailable],
            SafePath::Replace(safe_line.to_owned()),
        )),
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    talk::test_run_turn(
        &svc_rep,
        &talk::test_engine(eng_rep.script.clone(), eng_rep.dir.join("home")),
        clone_turn(&turn_rep),
        tx,
        std::future::pending(),
    )
    .await;
    let frames = drain_frames(&mut rx);
    assert_eq!(
        frames.iter().map(frame_name).collect::<Vec<_>>(),
        vec![
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let body = frames
        .iter()
        .filter_map(|f| match f {
            TestFrame::AssistantDelta { delta, .. } => Some(delta.as_str()),
            TestFrame::AssistantCompleted { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!body.contains("unchecked secret leak"));
    assert!(body.contains(safe_line));
    let stored: String = own_rep
        .query_one(
            "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'assistant'",
            &[&turn_rep.id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, safe_line);
}

#[tokio::test]
async fn unchecked_turn_streams_immediately_and_records_check_latency() {
    let db_open = support::database("presend_unchecked");
    let own_open = owner(&db_open).await;
    let turn_open = seed_turn(&own_open).await;
    let eng_open = ScriptedEngine::new(
        "unchecked",
        json!([[
            {"type": "piece", "answer": "100", "text": "live fragment"},
            {"type": "touch", "file": "sent"},
            {"type": "wait_file", "file": "release"},
            {"type": "line", "line": assistant_line("a1", 100, "live fragment")},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ]]),
    );
    let svc_open = services(
        Store::connect(&db_open.app_dsn(), 8).await.unwrap(),
        eng_open.dir.join("home"),
        Arc::new(Disabled),
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    let t = clone_turn(&turn_open);
    let s = svc_open.clone();
    let e = talk::test_engine(eng_open.script.clone(), eng_open.dir.join("home"));
    let task = tokio::spawn(async move {
        talk::test_run_turn(&s, &e, t, tx, std::future::pending()).await;
    });
    eng_open.wait_for("sent").await;
    let mut saw_delta = false;
    let deadline = Instant::now() + WAIT;
    while !saw_delta && Instant::now() < deadline {
        for frame in drain_frames(&mut rx) {
            if matches!(frame, TestFrame::AssistantDelta { delta, .. } if delta.contains("live fragment"))
            {
                saw_delta = true;
            }
        }
        if !saw_delta {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    assert!(saw_delta, "unchecked turn must stream fragments mid-turn");
    let mid_history = talk::test_history_json(&svc_open, &turn_open.agent)
        .await
        .unwrap()
        .unwrap();
    assert!(mid_history.get("reply").is_some());
    eng_open.touch("release");
    task.await.unwrap();

    // Apples-to-apples latency comparison (identical scripted engine, no wait_file, 5 runs each).
    let mut unchecked_samples = Vec::new();
    let mut checked_samples = Vec::new();
    let mut checked_first_delta_samples = Vec::new();
    let mut unchecked_first_delta_samples = Vec::new();
    let db_lat = support::database("presend_latency");
    let own_lat = owner(&db_lat).await;
    let store_lat = Store::connect(&db_lat.app_dsn(), 8).await.unwrap();
    for i in 0..5 {
        for checked in [false, true] {
            let turn_lat = seed_turn_for(&own_lat, &format!("lat-{checked}-{i}")).await;
            let eng_lat = ScriptedEngine::new(
                &format!("lat_{checked}_{i}"),
                json!([[
                    {"type": "piece", "answer": "100", "text": "live fragment"},
                    {"type": "line", "line": assistant_line("a1", 100, "live fragment")},
                    {"type": "settled", "says": 1, "outcome": "completed"}
                ]]),
            );
            let boundary: Arc<dyn Boundary> = if checked {
                Arc::new(ScriptedBoundary::new(
                    vec![CheckOutcome::Pass],
                    SafePath::HoldBack,
                ))
            } else {
                Arc::new(Disabled)
            };
            let svc_lat = services(store_lat.clone(), eng_lat.dir.join("home"), boundary);
            let (tx, mut rx) = mpsc::unbounded_channel();
            let e = talk::test_engine(eng_lat.script.clone(), eng_lat.dir.join("home"));
            let started = Instant::now();
            let task = tokio::spawn(async move {
                talk::test_run_turn(&svc_lat, &e, turn_lat, tx, std::future::pending()).await;
            });
            let mut first_delta_ms = None;
            while let Some(frame) = rx.recv().await {
                if first_delta_ms.is_none() && matches!(frame, TestFrame::AssistantDelta { .. }) {
                    first_delta_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
                }
            }
            task.await.unwrap();
            let total_ms = started.elapsed().as_secs_f64() * 1000.0;
            if checked {
                checked_samples.push(total_ms);
                checked_first_delta_samples.push(first_delta_ms.unwrap());
            } else {
                unchecked_samples.push(total_ms);
                unchecked_first_delta_samples.push(first_delta_ms.unwrap());
            }
        }
    }
    unchecked_samples.sort_by(|a, b| a.total_cmp(b));
    checked_samples.sort_by(|a, b| a.total_cmp(b));
    unchecked_first_delta_samples.sort_by(|a, b| a.total_cmp(b));
    checked_first_delta_samples.sort_by(|a, b| a.total_cmp(b));
    eprintln!(
        "presend latency median (n=5, 0ms scripted check): unchecked total={:.1}ms first_delta={:.1}ms; checked total={:.1}ms first_delta={:.1}ms; delta total={:+.1}ms first_delta={:+.1}ms",
        unchecked_samples[2],
        unchecked_first_delta_samples[2],
        checked_samples[2],
        checked_first_delta_samples[2],
        checked_samples[2] - unchecked_samples[2],
        checked_first_delta_samples[2] - unchecked_first_delta_samples[2],
    );
}

#[tokio::test]
async fn reset_reply_routes_through_pre_send_check_before_committing() {
    let db = support::database("presend_reset_reply");
    let own = owner(&db).await;
    let base_turn = seed_turn(&own).await;
    let turn = base_turn
        .test_clone()
        .test_with_reset_for(base_turn.message.clone());
    let eng = ScriptedEngine::new(
        "reset_reply",
        json!([[
            {"type": "piece", "answer": "100", "text": "held reset text"},
            {"type": "line", "line": assistant_line("a1", 100, "held reset text")},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ]]),
    );
    let boundary = Arc::new(ScriptedBoundary::new(
        vec![CheckOutcome::SafePath(SafePath::HoldBack)],
        SafePath::HoldBack,
    ));
    let svc = services(
        Store::connect(&db.app_dsn(), 8).await.unwrap(),
        eng.dir.join("home"),
        boundary.clone(),
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    talk::test_run_turn(
        &svc,
        &talk::test_engine(eng.script.clone(), eng.dir.join("home")),
        clone_turn(&turn),
        tx,
        std::future::pending(),
    )
    .await;
    assert_eq!(
        drain_frames(&mut rx)
            .iter()
            .map(frame_name)
            .collect::<Vec<_>>(),
        vec!["run.started", "run.cancelled", "done"]
    );
    assert_eq!(
        boundary.seen(),
        vec![(0, vec!["held reset text".to_owned()])]
    );
    let snap = snapshot(&own, &svc, &turn).await;
    assert_eq!(snap.turn_state, "interrupted");
    assert_eq!(snap.assistant_messages, 0);
    assert_eq!(snap.assistant_session_lines, 0);
}

#[tokio::test]
async fn report_tool_holds_row_pointer_and_receipt_until_check_passes() {
    let report_args = json!({
        "title": "Harbor review",
        "summary": "Short summary line.",
        "body": "## Findings\nHeld report body text.",
        "line": "Read the harbor review."
    });
    // 1. HoldBack: nothing persisted, no outgoing receipt, no report frame, and draft holds report text.
    let db_hold = support::database("presend_report_hold");
    let own_hold = owner(&db_hold).await;
    let turn_hold = seed_turn(&own_hold).await;
    let eng_hold = ScriptedEngine::new(
        "report_hold",
        json!([[
            {"type": "line", "line": json!({
                "type": "message",
                "id": "a-report-1",
                "message": {
                    "role": "assistant",
                    "timestamp": 100,
                    "content": [{
                        "type": "toolCall",
                        "id": "r1",
                        "name": "report",
                        "arguments": report_args
                    }]
                }
            }).to_string()},
            {"type": "tool_call", "id": "r1", "call": "r1", "tool": "report", "arguments": report_args},
            {"type": "wait_tool_result"},
            {"type": "touch", "file": "after_tool"},
            {"type": "wait_file", "file": "release"},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ]]),
    );
    let boundary_hold = Arc::new(ScriptedBoundary::new(
        vec![CheckOutcome::SafePath(SafePath::HoldBack)],
        SafePath::HoldBack,
    ));
    let svc_hold = services(
        Store::connect(&db_hold.app_dsn(), 8).await.unwrap(),
        eng_hold.dir.join("home"),
        boundary_hold.clone(),
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    let t = clone_turn(&turn_hold);
    let s = svc_hold.clone();
    let e = talk::test_engine(eng_hold.script.clone(), eng_hold.dir.join("home"));
    let task = tokio::spawn(async move {
        talk::test_run_turn(&s, &e, t, tx, std::future::pending()).await;
    });
    eng_hold.wait_for("after_tool").await;
    let mid_frames = drain_frames(&mut rx);
    assert!(
        !mid_frames.iter().any(|f| matches!(
            f,
            TestFrame::ReportCard(_)
                | TestFrame::MessageStarted { .. }
                | TestFrame::AssistantDelta { .. }
                | TestFrame::AssistantCompleted { .. }
                | TestFrame::RunCompleted { .. }
        )),
        "held report turn leaked a reply frame before check"
    );
    for frame in &mid_frames {
        match frame {
            TestFrame::ToolStarted(call) | TestFrame::ToolEnded { call, .. } => {
                assert!(
                    call.preview.is_empty(),
                    "held turn leaked tool preview: {:?}",
                    call.preview
                );
            }
            _ => {}
        }
    }
    let mid_reports: i64 = own_hold
        .query_one("SELECT count(*) FROM goals.reports", &[])
        .await
        .unwrap()
        .get(0);
    let mid_outgoing: i64 = own_hold
        .query_one("SELECT count(*) FROM public.outgoing", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(mid_reports, 0);
    assert_eq!(mid_outgoing, 0);

    eng_hold.touch("release");
    task.await.unwrap();
    let end_frames = drain_frames(&mut rx);
    assert!(
        !end_frames.iter().any(|f| matches!(f, TestFrame::ToolStarted(call) | TestFrame::ToolEnded { call, .. } if !call.preview.is_empty())),
        "held report turn leaked tool preview on end"
    );
    assert_eq!(
        end_frames
            .iter()
            .rev()
            .take(2)
            .map(frame_name)
            .rev()
            .collect::<Vec<_>>(),
        vec!["run.cancelled", "done"]
    );
    let seen = boundary_hold.seen();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].1[0].contains("Held report body text."));
    assert!(seen[0].1[0].contains("Read the harbor review."));
    let final_reports: i64 = own_hold
        .query_one("SELECT count(*) FROM goals.reports", &[])
        .await
        .unwrap()
        .get(0);
    let final_outgoing: i64 = own_hold
        .query_one("SELECT count(*) FROM public.outgoing", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(final_reports, 0);
    assert_eq!(final_outgoing, 0);
    assert_eq!(
        snapshot(&own_hold, &svc_hold, &turn_hold)
            .await
            .assistant_messages,
        0
    );
    // Neither talk.session_lines nor talk.messages.tool_calls retains the held textless report args.
    let stored_report_lines: i64 = own_hold
        .query_one(
            "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1 AND line LIKE '%Harbor review%'",
            &[&turn_hold.conversation],
        )
        .await
        .unwrap()
        .get(0);
    let stored_tool_calls: i64 = own_hold
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'assistant' AND tool_calls IS NOT NULL",
            &[&turn_hold.id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored_report_lines, 0);
    assert_eq!(stored_tool_calls, 0);

    // 2. Pass: report row, pointing message, and outgoing receipt commit together after approval.
    let db_pass = support::database("presend_report_pass");
    let own_pass = owner(&db_pass).await;
    let turn_pass = seed_turn(&own_pass).await;
    let eng_pass = ScriptedEngine::new(
        "report_pass",
        json!([[
            {"type": "tool_call", "id": "r2", "call": "r2", "tool": "report", "arguments": report_args},
            {"type": "wait_tool_result"},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ]]),
    );
    let boundary_pass = Arc::new(ScriptedBoundary::new(
        vec![CheckOutcome::Pass],
        SafePath::HoldBack,
    ));
    let svc_pass = services(
        Store::connect(&db_pass.app_dsn(), 8).await.unwrap(),
        eng_pass.dir.join("home"),
        boundary_pass,
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    talk::test_run_turn(
        &svc_pass,
        &talk::test_engine(eng_pass.script.clone(), eng_pass.dir.join("home")),
        clone_turn(&turn_pass),
        tx,
        std::future::pending(),
    )
    .await;
    let frames = drain_frames(&mut rx);
    assert_eq!(
        frames.iter().map(frame_name).collect::<Vec<_>>(),
        vec![
            "run.started",
            "message.started",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let final_reports: i64 = own_pass
        .query_one("SELECT count(*) FROM goals.reports", &[])
        .await
        .unwrap()
        .get(0);
    let final_outgoing: i64 = own_pass
        .query_one("SELECT count(*) FROM public.outgoing", &[])
        .await
        .unwrap()
        .get(0);
    let ptr_msgs: i64 = own_pass
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE role = 'assistant' AND native #>> '{ref,kind}' = 'report'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(final_reports, 1);
    assert_eq!(final_outgoing, 1);
    assert_eq!(ptr_msgs, 1);
}

#[tokio::test]
async fn goal_turn_at_round_limit_follows_safe_path_instead_of_uncapped_retry() {
    let db = support::database("presend_goal_limit");
    let own = owner(&db).await;
    own.execute(
        "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
         VALUES ($1, 'Alpha', 'General', 'Alpha speaks plainly.', 'test-model', 'medium', 'UTC', 4000)
         ON CONFLICT (agent_id) DO NOTHING",
        &[&AGENT],
    )
    .await
    .unwrap();
    let conversation = Uuid::new_v4();
    let goal_id = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
         VALUES ($1, $2, 'goal', 'You are Alpha.', '[]'::jsonb)",
        &[&conversation, &AGENT],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state)
         VALUES ($1, $2, $3, 'Goal', 'Check', 'open')",
        &[&goal_id, &AGENT, &conversation],
    )
    .await
    .unwrap();
    let turn_id = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, $2, $3, 'queued', 'test-model', 'medium')",
        &[&turn_id, &AGENT, &conversation],
    )
    .await
    .unwrap();
    let message = format!("agent:{AGENT}:{}", turn_id.simple());
    let content = "[LINA goal] 2026-12-21 00:00 UTC\n\ncheck goal";
    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
             role, speaker, scope, content, content_sha256, ts)
         VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'gateway', 'agent', $5,
             encode(sha256(convert_to($5, 'UTF8')), 'hex'), now())",
        &[
            &message,
            &AGENT,
            &conversation.to_string(),
            &turn_id,
            &content,
        ],
    )
    .await
    .unwrap();
    let turn = Turn::test_new(
        AgentId::new(AGENT),
        conversation,
        turn_id,
        message,
        content.to_owned(),
        false,
    );

    let mut steps = Vec::new();
    for i in 0..lina_core::goals::ROUND_LIMIT.get() {
        steps.push(json!({
            "type": "usage",
            "model": "test-model",
            "started_at": 1000 + i,
            "duration_ms": 1,
            "input": 1,
            "output": 1,
            "cache_read": 0,
            "cache_write": 0,
            "failed": false
        }));
    }
    steps.push(json!({"type": "piece", "answer": "100", "text": "held goal text"}));
    steps.push(json!({"type": "line", "line": assistant_line("a1", 100, "held goal text")}));
    steps.push(json!({"type": "settled", "says": 1, "outcome": "completed"}));
    let eng = ScriptedEngine::new("goal_limit", json!([steps]));

    struct GoalCheck;
    impl Boundary for GoalCheck {
        fn needs_check<'a>(&'a self, _turn: &'a TurnContext) -> NeedsCheck<'a> {
            Box::pin(async { true })
        }
        fn check<'a>(
            &'a self,
            _turn: &'a TurnContext,
            _draft: &'a DraftReply,
        ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
            Box::pin(async { CheckOutcome::Retry })
        }
        fn unavailable(&self, _turn: &TurnContext) -> SafePath {
            SafePath::HoldBack
        }
    }
    let svc = services(
        Store::connect(&db.app_dsn(), 8).await.unwrap(),
        eng.dir.join("home"),
        Arc::new(GoalCheck),
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    talk::test_run_turn(
        &svc,
        &talk::test_engine(eng.script.clone(), eng.dir.join("home")),
        clone_turn(&turn),
        tx,
        std::future::pending(),
    )
    .await;
    assert_eq!(
        drain_frames(&mut rx)
            .iter()
            .map(frame_name)
            .collect::<Vec<_>>(),
        vec!["run.started", "run.cancelled", "done"]
    );
    assert_eq!(fs::read_to_string(eng.path("starts")).unwrap().trim(), "1");
    let state: String = own
        .query_one(
            "SELECT state FROM talk.turns WHERE turn_id = $1",
            &[&turn.id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(state, "interrupted");
    let msgs: i64 = own
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'assistant'",
            &[&turn.id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(msgs, 0);
}

#[tokio::test]
async fn notice_tool_holds_row_and_outgoing_until_check_passes() {
    for (name, outcome, want_count) in [
        (
            "notice_hold",
            CheckOutcome::SafePath(SafePath::HoldBack),
            0_i64,
        ),
        ("notice_pass", CheckOutcome::Pass, 1_i64),
    ] {
        let db = support::database(&format!("presend_{name}"));
        let own = owner(&db).await;
        own.execute(
            "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
             VALUES ($1, 'Alpha', 'General', 'Alpha speaks plainly.', 'test-model', 'medium', 'UTC', 4000)
             ON CONFLICT (agent_id) DO NOTHING",
            &[&AGENT],
        )
        .await
        .unwrap();
        let conversation = Uuid::new_v4();
        let goal_id = Uuid::new_v4();
        own.execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
             VALUES ($1, $2, 'goal', 'You are Alpha.', '[]'::jsonb)",
            &[&conversation, &AGENT],
        )
        .await
        .unwrap();
        own.execute(
            "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state)
             VALUES ($1, $2, $3, 'Goal', 'Check', 'open')",
            &[&goal_id, &AGENT, &conversation],
        )
        .await
        .unwrap();
        let turn_id = Uuid::new_v4();
        own.execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, $2, $3, 'queued', 'test-model', 'medium')",
            &[&turn_id, &AGENT, &conversation],
        )
        .await
        .unwrap();
        let message = format!("agent:{AGENT}:{}", turn_id.simple());
        let content = "[LINA goal] 2026-12-21 00:00 UTC\n\ncheck goal";
        own.execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                 role, speaker, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'gateway', 'agent', $5,
                 encode(sha256(convert_to($5, 'UTF8')), 'hex'), now())",
            &[&message, &AGENT, &conversation.to_string(), &turn_id, &content],
        )
        .await
        .unwrap();
        let turn = Turn::test_new(
            AgentId::new(AGENT),
            conversation,
            turn_id,
            message,
            content.to_owned(),
            false,
        );
        let notice_line = "The harbor note arrived.";
        let eng = ScriptedEngine::new(
            name,
            json!([[
                {"type": "line", "line": json!({
                    "type": "message",
                    "id": "a-notice",
                    "message": {
                        "role": "assistant",
                        "timestamp": 100,
                        "content": [{
                            "type": "toolCall",
                            "id": "n1",
                            "name": "notice",
                            "arguments": {"line": notice_line}
                        }]
                    }
                }).to_string()},
                {"type": "tool_call", "id": "n1", "call": "n1", "tool": "notice", "arguments": {"line": notice_line}},
                {"type": "wait_tool_result"},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ]]),
        );
        struct NoticeCheck {
            outcome: CheckOutcome,
            seen: Mutex<Vec<Vec<String>>>,
        }
        impl Boundary for NoticeCheck {
            fn needs_check<'a>(&'a self, _turn: &'a TurnContext) -> NeedsCheck<'a> {
                Box::pin(async { true })
            }
            fn check<'a>(
                &'a self,
                _turn: &'a TurnContext,
                draft: &'a DraftReply,
            ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
                self.seen.lock().unwrap().push(draft.messages.clone());
                let out = self.outcome.clone();
                Box::pin(async move { out })
            }
        }
        let boundary = Arc::new(NoticeCheck {
            outcome,
            seen: Mutex::new(Vec::new()),
        });
        let svc = services(
            Store::connect(&db.app_dsn(), 8).await.unwrap(),
            eng.dir.join("home"),
            boundary.clone(),
        );
        let (tx, _rx) = mpsc::unbounded_channel();
        talk::test_run_turn(
            &svc,
            &talk::test_engine(eng.script.clone(), eng.dir.join("home")),
            turn,
            tx,
            std::future::pending(),
        )
        .await;
        assert_eq!(
            *boundary.seen.lock().unwrap(),
            vec![vec![notice_line.to_owned()]]
        );
        let notices: i64 = own
            .query_one("SELECT count(*) FROM talk.notices", &[])
            .await
            .unwrap()
            .get(0);
        let outgoing: i64 = own
            .query_one("SELECT count(*) FROM public.outgoing", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(notices, want_count, "{name}");
        assert_eq!(outgoing, want_count, "{name}");
    }
}

#[tokio::test]
async fn goal_retry_preserves_opening_line_when_relay_runs_ahead_of_converse() {
    let db = support::database("presend_goal_relay_order");
    let own = owner(&db).await;
    let locker = owner(&db).await;
    own.execute(
        "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
         VALUES ($1, 'Alpha', 'General', 'Alpha speaks plainly.', 'test-model', 'medium', 'UTC', 4000)
         ON CONFLICT (agent_id) DO NOTHING",
        &[&AGENT],
    )
    .await
    .unwrap();
    let conversation = Uuid::new_v4();
    let goal_id = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
         VALUES ($1, $2, 'goal', 'You are Alpha.', '[]'::jsonb)",
        &[&conversation, &AGENT],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state)
         VALUES ($1, $2, $3, 'Goal', 'Check', 'open')",
        &[&goal_id, &AGENT, &conversation],
    )
    .await
    .unwrap();
    let turn_id = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, $2, $3, 'queued', 'test-model', 'medium')",
        &[&turn_id, &AGENT, &conversation],
    )
    .await
    .unwrap();
    let message = format!("agent:{AGENT}:{}", turn_id.simple());
    let content = "[LINA goal] 2026-12-21 00:00 UTC\n\ncheck goal";
    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
             role, speaker, scope, content, content_sha256, ts)
         VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'gateway', 'agent', $5,
             encode(sha256(convert_to($5, 'UTF8')), 'hex'), now())",
        &[
            &message,
            &AGENT,
            &conversation.to_string(),
            &turn_id,
            &content,
        ],
    )
    .await
    .unwrap();
    let turn = Turn::test_new(
        AgentId::new(AGENT),
        conversation,
        turn_id,
        message,
        content.to_owned(),
        false,
    );
    let marker_tool = json!({
        "type": "message",
        "id": "t0-msg",
        "message": {
            "role": "toolResult",
            "toolCallId": "t0",
            "toolName": "read",
            "isError": false,
            "content": [{"type": "text", "text": "ok"}]
        }
    })
    .to_string();
    let eng = ScriptedEngine::new(
        "goal_relay_order",
        json!([
            [
                {
                    "type": "usage",
                    "model": "test-model",
                    "started_at": 1000,
                    "duration_ms": 1,
                    "input": 1,
                    "output": 1,
                    "cache_read": 0,
                    "cache_write": 0,
                    "failed": false
                },
                {"type": "echo_user"},
                {"type": "line", "line": marker_tool},
                {"type": "piece", "answer": "100", "text": "held goal draft"},
                {"type": "line", "line": assistant_line("a1", 100, "held goal draft")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ],
            [
                {"type": "piece", "answer": "200", "text": "clean goal reply"},
                {"type": "line", "line": assistant_line("a2", 200, "clean goal reply")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ]
        ]),
    );
    struct GoalRetryCheck {
        outcomes: Mutex<Vec<CheckOutcome>>,
        seen: Mutex<Vec<(u32, Vec<String>)>>,
    }
    impl Boundary for GoalRetryCheck {
        fn needs_check<'a>(&'a self, _turn: &'a TurnContext) -> NeedsCheck<'a> {
            Box::pin(async { true })
        }
        fn check<'a>(
            &'a self,
            turn: &'a TurnContext,
            draft: &'a DraftReply,
        ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
            self.seen
                .lock()
                .unwrap()
                .push((turn.attempt, draft.messages.clone()));
            let next = self.outcomes.lock().unwrap().remove(0);
            Box::pin(async move { next })
        }
    }
    let boundary = Arc::new(GoalRetryCheck {
        outcomes: Mutex::new(vec![CheckOutcome::Retry, CheckOutcome::Pass]),
        seen: Mutex::new(Vec::new()),
    });
    let svc = services(
        Store::connect(&db.app_dsn(), 8).await.unwrap(),
        eng.dir.join("home"),
        boundary.clone(),
    );
    // Freeze converse inside record(&usage) while relay persists the user/tool prefix and flips
    // Held::holding on the following assistant line, reproducing relay-ahead-of-converse ordering.
    locker.batch_execute("BEGIN").await.unwrap();
    locker
        .batch_execute("LOCK TABLE public.model_calls IN SHARE ROW EXCLUSIVE MODE")
        .await
        .unwrap();

    let (tx, _rx) = mpsc::unbounded_channel();
    let engine = talk::test_engine(eng.script.clone(), eng.dir.join("home"));
    let task = tokio::spawn(async move {
        talk::test_run_turn(&svc, &engine, turn, tx, std::future::pending()).await;
    });

    let deadline = Instant::now() + WAIT;
    loop {
        let blocked: bool = own
            .query_one(
                "SELECT EXISTS (
                    SELECT 1 FROM pg_stat_activity
                    WHERE wait_event_type = 'Lock' AND query LIKE '%model_calls%'
                )",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        let marker_seen: i64 = own
            .query_one(
                "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'tool'",
                &[&turn_id],
            )
            .await
            .unwrap()
            .get(0);
        if blocked && marker_seen == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for converse lock ({blocked}) and relay marker ({marker_seen})"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let assistant_before_release: i64 = own
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'assistant'",
            &[&turn_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(assistant_before_release, 0);
    locker.batch_execute("ROLLBACK").await.unwrap();
    task.await.unwrap();

    let before_retry = eng.before(1);
    assert!(
        before_retry
            .iter()
            .any(|line| line.contains("\"id\": \"u-echo\"") && line.contains("check goal")),
        "expected opening user line in retry session history, got {before_retry:?}"
    );
    assert!(
        before_retry
            .iter()
            .all(|line| !line.contains("held goal draft")),
        "held assistant line leaked into retry session history: {before_retry:?}"
    );
    assert_eq!(eng.trigger(1)["type"], "retry");
    assert_eq!(
        *boundary.seen.lock().unwrap(),
        vec![
            (0, vec!["held goal draft".to_owned()]),
            (1, vec!["clean goal reply".to_owned()]),
        ]
    );
    let state: String = own
        .query_one(
            "SELECT state FROM talk.turns WHERE turn_id = $1",
            &[&turn_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(state, "complete");
}

/// The `bond_reply` check holds back talk only. Its judge gives no answer here, and each reply is about work the turn
/// itself does not name (lina#181).
#[tokio::test]
async fn a_reply_about_work_is_delivered_though_its_own_message_names_none() {
    let add = "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker,
                   scope, content, content_sha256, ts, native)
               VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'agent', 'Check this.', $1, now(), $5)";
    let mut lost = Vec::new();
    for case in ["carried", "added", "findings"] {
        let db = support::database(&format!("presend_work_{case}"));
        let own = owner(&db).await;
        db.world_on();
        own.batch_execute(
            r#"INSERT INTO public.settings (rev, by, base, settings, changes) VALUES (1, '{"kind": "test"}', 0,
                   '{"model_uses": {"judge": {"model": "test-judge", "reasoning_effort": "low"}}}', '[]')"#,
        )
        .await
        .unwrap();
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let mut turn = seed_turn(&own).await;
        let conversation = turn.conversation;
        let mut steps = vec![json!({"type": "echo_user"})];
        match case {
            // The turn carries a request that an earlier, failed turn had named as work.
            "carried" => {
                own.execute(
                    "UPDATE talk.turns SET state = 'failed', ended_at = now() WHERE turn_id = $1",
                    &[&turn.id],
                )
                .await
                .unwrap();
                let next = queue_turn(&own, AGENT, conversation).await;
                own.execute(
                    "UPDATE talk.messages SET native = native || $2 WHERE turn_id = $1",
                    &[
                        &turn.id,
                        &json!({"kind": {"how": "review", "what": "document"}, "carried": next.id}),
                    ],
                )
                .await
                .unwrap();
                turn = next;
            }
            // The core opened the turn, and the person points at an item while it runs.
            "added" => {
                own.execute(
                    "UPDATE talk.messages SET speaker = 'gateway', native = $2 WHERE turn_id = $1",
                    &[&turn.id, &json!({"awaiting": {}})],
                )
                .await
                .unwrap();
                steps.push(json!({"type": "touch", "file": "running"}));
                steps.push(json!({"type": "wait_file", "file": "added"}));
            }
            _ => steps.push(
                json!({"type": "background_delivered", "ids": [Uuid::new_v4()], "delivered_at": 1}),
            ),
        }
        steps.push(
            json!({"type": "line", "line": assistant_line("a1", 100, "The report is fine.")}),
        );
        steps.push(json!({"type": "settled", "says": 1, "outcome": "completed"}));
        let eng = ScriptedEngine::new(&format!("work_{case}"), json!([steps]));
        let boundary = Arc::new(BondReplyBoundary::new(
            store.clone(),
            Arc::new(Gateway::new("http://127.0.0.1:9/v1", "test-key").unwrap()),
            Arc::new(StoredInner(store.clone())),
            system_clock(),
        ));
        let svc = services(store, eng.dir.join("home"), boundary);
        let engine = talk::test_engine(eng.script.clone(), eng.dir.join("home"));
        let (tx, _rx) = mpsc::unbounded_channel();
        let person = async {
            if case == "added" {
                eng.wait_for("running").await;
                let item = json!({"ref": {"kind": "item", "id": "todo-1"}});
                own.execute(
                    add,
                    &[
                        &"alpha:item",
                        &AGENT,
                        &conversation.to_string(),
                        &turn.id,
                        &item,
                    ],
                )
                .await
                .unwrap();
                eng.touch("added");
            }
        };
        tokio::join!(
            talk::test_run_turn(&svc, &engine, clone_turn(&turn), tx, std::future::pending()),
            person
        );
        let told: i64 = own
            .query_one(
                "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'assistant' AND content = 'The report is fine.'",
                &[&turn.id],
            )
            .await
            .unwrap()
            .get(0);
        if told != 1 {
            lost.push(case);
        }
    }
    assert_eq!(lost, [""; 0], "work replies the person never got");
}

#[tokio::test]
async fn held_mutation_stays_staged_until_commit_and_recovers_if_discarded() {
    for (case, outcome, expected_state, expected_unknown) in [
        (
            "discarded",
            CheckOutcome::SafePath(SafePath::HoldBack),
            "unknown",
            1_i64,
        ),
        ("committed", CheckOutcome::Pass, "done", 0_i64),
    ] {
        let db = support::database(&format!("presend_held_mut_{case}"));
        let own = owner(&db).await;
        let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
        let turn = seed_turn(&own).await;
        let tool_call = json!({
            "type": "message",
            "id": "a_mut",
            "message": {
                "role": "assistant",
                "timestamp": 100,
                "stopReason": "toolUse",
                "content": [
                    {"type": "text", "text": "Checking now."},
                    {"type": "toolCall", "id": "c_held_mut", "name": "bash", "arguments": {"command": "echo hi > \"$TMPDIR/held653.txt\""}}
                ]
            }
        })
        .to_string();
        let tool_result = json!({
            "type": "message",
            "id": "tr_mut",
            "parentId": "a_mut",
            "message": {
                "role": "toolResult",
                "toolCallId": "c_held_mut",
                "toolName": "bash",
                "content": [{"type": "text", "text": "ok"}],
                "isError": false,
                "timestamp": 101
            }
        })
        .to_string();
        let eng = ScriptedEngine::new(
            &format!("held_mut_{case}"),
            json!([[
                {"type": "line", "line": user_line("u1", "hello")},
                {"type": "line", "line": tool_call},
                {"type": "ask", "id": "ask_mut", "call": "c_held_mut", "tool": "bash", "arguments": {"command": "echo hi > \"$TMPDIR/held653.txt\""}, "tier": "exec"},
                {"type": "wait_verdict"},
                {"type": "line", "line": tool_result},
                {"type": "touch", "file": "held"},
                {"type": "wait_file", "file": "release"},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ]]),
        );
        let boundary = Arc::new(ScriptedBoundary::new(vec![outcome], SafePath::HoldBack));
        let svc = services(store, eng.dir.join("home"), boundary);
        let engine = Arc::new(talk::test_engine(eng.script.clone(), eng.dir.join("home")));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let t = clone_turn(&turn);
        let task = tokio::spawn(async move {
            talk::test_run_turn(&svc, &engine, t, tx, std::future::pending()).await;
        });

        eng.wait_for("held").await;
        let mid_state: String = own
            .query_one(
                "SELECT state FROM talk.tool_calls WHERE turn_id = $1 AND call_id = 'c_held_mut'",
                &[&turn.id],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(
            mid_state, "staged",
            "{case}: held mutation must stay staged until Held::commit_in_tx commits"
        );
        // Without Landlock the core keeps a snapshot before it allows the command: of the work folder and nothing else.
        let kept = own
            .query(
                "SELECT undo->'roots' FROM permissions.decisions WHERE kind = 'kept'",
                &[],
            )
            .await
            .unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(kept.len(), 1, "{case}: the command keeps one snapshot");
        }
        let work = eng
            .dir
            .join("home/work")
            .join(turn.conversation.to_string());
        for row in kept {
            let roots: Value = row.get(0);
            let paths: Vec<_> = roots
                .as_array()
                .unwrap()
                .iter()
                .map(|r| &r["path"])
                .collect();
            assert_eq!(paths, [&json!(work)], "{case}: wrong snapshot scope");
        }

        eng.touch("release");
        task.await.unwrap();
        let _ = drain_frames(&mut rx);

        let final_state: String = own
            .query_one(
                "SELECT state FROM talk.tool_calls WHERE turn_id = $1 AND call_id = 'c_held_mut'",
                &[&turn.id],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(
            final_state, expected_state,
            "{case}: wrong final call state"
        );
        let unknown_msgs: i64 = own
            .query_one(
                "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = 'c_held_mut' AND native->>'outcome_unknown' = 'true'",
                &[&turn.id],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(
            unknown_msgs, expected_unknown,
            "{case}: wrong outcome_unknown message count"
        );
        let unknown_lines: i64 = own
            .query_one(
                "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1 AND line::jsonb->'message'->>'role' = 'toolResult' AND line::jsonb->'message'->>'toolCallId' = 'c_held_mut' AND line::jsonb->'message'->'details'->>'source' = 'core_outcome_unknown'",
                &[&turn.conversation],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(
            unknown_lines, expected_unknown,
            "{case}: wrong replay-visible core_outcome_unknown session line count"
        );
    }
}

#[tokio::test]
async fn forget_during_presend_check_revalidates_held_search_result() {
    const FACT_GONE: &str = "Rowan keeps amber beads in the loft.";
    let db = support::database("presend_forget_check");
    let own = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let turn = seed_turn_for(&own, "beta").await;
    own.execute(
        "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
         VALUES ('alpha', 'Alpha', 'General', 'Alpha speaks plainly.', 'test-model', 'medium', 'UTC', 4000)
         ON CONFLICT (agent_id) DO NOTHING",
        &[],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-amber', '*', 'concept', 'Loft', '')",
        &[],
    )
    .await
    .unwrap();
    let gone_id: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             SELECT agent_id, slug, '2026-11-20', 'agent', $1 FROM memory.pages WHERE slug = 'page-amber'
             RETURNING line_id",
            &[&FACT_GONE],
        )
        .await
        .unwrap()
        .get(0);
    let alpha_conv = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
         VALUES ($1, 'alpha', 'app', 'sys', '[]'::jsonb)",
        &[&alpha_conv],
    )
    .await
    .unwrap();
    let alpha_turn = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
        &[&alpha_turn, &alpha_conv],
    )
    .await
    .unwrap();
    let order = format!("Forget line:{gone_id}.");
    let alpha_order: i64 = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'owner', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now())
             RETURNING message_id",
            &[&format!("owner:alpha:{gone_id}"), &alpha_conv.to_string(), &alpha_turn, &order],
        )
        .await
        .unwrap()
        .get(0);

    let search_line = json!({
        "type": "message",
        "id": "t-amber",
        "message": {
            "role": "toolResult",
            "toolCallId": "s1",
            "toolName": "search",
            "isError": false,
            "content": [{"type": "text", "text": FACT_GONE}]
        }
    })
    .to_string();
    let eng = ScriptedEngine::new(
        "presend_forget_check",
        json!([
            [
                {"type": "line", "line": user_line("u1", "search amber")},
                {"type": "line", "line": assistant_line("a1", 100, "Checking amber notes.")},
                {"type": "tool_call", "id": "s1", "call": "s1", "tool": "search", "arguments": {"query": "amber"}},
                {"type": "wait_tool_result"},
                {"type": "line", "line": search_line},
                {"type": "line", "line": assistant_line("a2", 101, "Found amber notes.")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ],
            [
                {"type": "line", "line": assistant_line("a3", 102, "Nothing to share.")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ]
        ]),
    );
    struct FirstCheckGate {
        inner: ScriptedBoundary,
        gated: std::sync::atomic::AtomicBool,
        started: Arc<Notify>,
        gate: Arc<Notify>,
    }

    impl Boundary for FirstCheckGate {
        fn needs_check<'a>(&'a self, turn: &'a TurnContext) -> NeedsCheck<'a> {
            self.inner.needs_check(turn)
        }

        fn check<'a>(
            &'a self,
            turn: &'a TurnContext,
            draft: &'a DraftReply,
        ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
            let fut = self.inner.check(turn, draft);
            let should_gate = !self.gated.swap(true, std::sync::atomic::Ordering::SeqCst);
            let started = self.started.clone();
            let gate = self.gate.clone();
            Box::pin(async move {
                if should_gate {
                    started.notify_waiters();
                    gate.notified().await;
                }
                fut.await
            })
        }

        fn unavailable(&self, turn: &TurnContext) -> SafePath {
            self.inner.unavailable(turn)
        }
    }

    let started = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let boundary = Arc::new(FirstCheckGate {
        inner: ScriptedBoundary::new(
            vec![CheckOutcome::Pass, CheckOutcome::Pass],
            SafePath::HoldBack,
        ),
        gated: std::sync::atomic::AtomicBool::new(false),
        started: started.clone(),
        gate: gate.clone(),
    });
    let svc = services(store, eng.dir.join("home"), boundary.clone());
    let engine = Arc::new(talk::test_engine(eng.script.clone(), eng.dir.join("home")));
    let (tx, _rx) = mpsc::unbounded_channel();
    let t = clone_turn(&turn);
    let s = svc.clone();
    let e = engine.clone();
    let task = tokio::spawn(async move {
        talk::test_run_turn(&s, &e, t, tx, std::future::pending()).await;
    });

    started.notified().await;
    let alpha_conn = owner(&db).await;
    alpha_conn
        .batch_execute(
            "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
        )
        .await
        .unwrap();
    let outcome: String = alpha_conn
        .query_one(
            "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
            &[&gone_id, &alpha_order],
        )
        .await
        .unwrap()
        .get(0);
    alpha_conn.batch_execute("COMMIT").await.unwrap();
    assert_eq!(outcome, "forgotten");
    gate.notify_waiters();
    task.await.unwrap();

    let leaked_msgs: i64 = own
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND content LIKE $2",
            &[&turn.id, &format!("%{FACT_GONE}%")],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        leaked_msgs, 0,
        "stale held search result committed to talk.messages"
    );
    let leaked_lines: i64 = own
        .query_one(
            "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1 AND line LIKE $2",
            &[&turn.conversation, &format!("%{FACT_GONE}%")],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        leaked_lines, 0,
        "stale held search result committed to talk.session_lines"
    );
    assert_eq!(boundary.inner.seen().len(), 2);
}

#[tokio::test]
async fn forget_during_presend_held_continuation_holds_next_tool() {
    const FACT_GONE: &str = "Rowan keeps coral tokens in the loft.";
    let db = support::database("presend_forget_cont");
    let own = owner(&db).await;
    let locker = owner(&db).await;
    let watcher = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let turn = seed_turn_for(&own, "beta").await;
    own.execute(
        "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
         VALUES ('alpha', 'Alpha', 'General', 'Alpha speaks plainly.', 'test-model', 'medium', 'UTC', 4000)
         ON CONFLICT (agent_id) DO NOTHING",
        &[],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-coral', '*', 'concept', 'Loft', '')",
        &[],
    )
    .await
    .unwrap();
    let gone_id: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             SELECT agent_id, slug, '2026-11-20', 'agent', $1 FROM memory.pages WHERE slug = 'page-coral'
             RETURNING line_id",
            &[&FACT_GONE],
        )
        .await
        .unwrap()
        .get(0);
    let alpha_conv = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
         VALUES ($1, 'alpha', 'app', 'sys', '[]'::jsonb)",
        &[&alpha_conv],
    )
    .await
    .unwrap();
    let alpha_turn = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
        &[&alpha_turn, &alpha_conv],
    )
    .await
    .unwrap();
    let order = format!("Forget line:{gone_id}.");
    let alpha_order: i64 = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'owner', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now())
             RETURNING message_id",
            &[&format!("owner:alpha:{gone_id}"), &alpha_conv.to_string(), &alpha_turn, &order],
        )
        .await
        .unwrap()
        .get(0);
    own.batch_execute(
        "CREATE FUNCTION talk.hold_second_tool() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.call_id = 's2' AND NEW.state = 'done' THEN
                 PERFORM pg_advisory_xact_lock(177304);
             END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER hold_second_tool BEFORE UPDATE ON talk.tool_calls
             FOR EACH ROW EXECUTE FUNCTION talk.hold_second_tool();",
    )
    .await
    .unwrap();
    locker
        .batch_execute("SELECT pg_advisory_lock(177304);")
        .await
        .unwrap();

    let search_line = json!({
        "type": "message",
        "id": "t-coral",
        "message": {
            "role": "toolResult",
            "toolCallId": "s1",
            "toolName": "search",
            "isError": false,
            "content": [{"type": "text", "text": FACT_GONE}]
        }
    })
    .to_string();
    let eng = ScriptedEngine::new(
        "presend_forget_cont",
        json!([
            [
                {"type": "line", "line": user_line("u1", "search coral")},
                {"type": "line", "line": assistant_line("a1", 100, "Checking coral notes.")},
                {"type": "tool_call", "id": "s1", "call": "s1", "tool": "search", "arguments": {"query": "coral"}},
                {"type": "wait_tool_result"},
                {"type": "line", "line": search_line},
                {"type": "tool_call", "id": "s2", "call": "s2", "tool": "search", "arguments": {"query": "unrelated"}},
                {"type": "wait_tool_result"},
                {"type": "held"},
                {"type": "sleep_forever"}
            ],
            [
                {"type": "line", "line": assistant_line("a2", 101, "Reopened cleanly.")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ]
        ]),
    );
    let boundary = Arc::new(ScriptedBoundary::new(
        vec![CheckOutcome::Pass],
        SafePath::HoldBack,
    ));
    let svc = services(store, eng.dir.join("home"), boundary);
    let engine = Arc::new(talk::test_engine(eng.script.clone(), eng.dir.join("home")));
    let (tx, _rx) = mpsc::unbounded_channel();
    let t = clone_turn(&turn);
    let s = svc.clone();
    let e = engine.clone();
    let task = tokio::spawn(async move {
        talk::test_run_turn(&s, &e, t, tx, std::future::pending()).await;
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let waiting: i64 = watcher
            .query_one(
                "SELECT count(*) FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
                 WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        if waiting >= 1 {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for s2");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let alpha_conn = owner(&db).await;
    alpha_conn
        .batch_execute(
            "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
        )
        .await
        .unwrap();
    let outcome: String = alpha_conn
        .query_one(
            "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
            &[&gone_id, &alpha_order],
        )
        .await
        .unwrap()
        .get(0);
    alpha_conn.batch_execute("COMMIT").await.unwrap();
    assert_eq!(outcome, "forgotten");
    locker
        .batch_execute("SELECT pg_advisory_unlock(177304);")
        .await
        .unwrap();
    task.await.unwrap();

    assert!(
        eng.path("hold-seen").exists(),
        "expected hold before delivering second tool result after held search target was forgotten"
    );
    let leaked_msgs: i64 = own
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND content LIKE $2",
            &[&turn.id, &format!("%{FACT_GONE}%")],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(leaked_msgs, 0);
}

#[tokio::test]
async fn forget_during_presend_commit_serializes_with_held_tool_result() {
    const FACT_GONE: &str = "Rowan keeps cobalt coins in the vault.";
    const PAUSE_KEY: i64 = 177_305;
    let db = support::database("presend_commit_race");
    let own = owner(&db).await;
    let locker = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let turn = seed_turn_for(&own, "beta").await;
    own.execute(
        "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
         VALUES ('alpha', 'Alpha', 'General', 'Alpha speaks plainly.', 'test-model', 'medium', 'UTC', 4000)
         ON CONFLICT (agent_id) DO NOTHING",
        &[],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-cobalt', '*', 'concept', 'Vault', '')",
        &[],
    )
    .await
    .unwrap();
    let gone_id: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, who)
             VALUES ('*', 'page-cobalt', '2026-11-20', 'owner', $1, 'person:owner')
             RETURNING line_id",
            &[&FACT_GONE],
        )
        .await
        .unwrap()
        .get(0);
    let alpha_conv = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
         VALUES ($1, 'alpha', 'app', 'sys', '[]'::jsonb)",
        &[&alpha_conv],
    )
    .await
    .unwrap();
    let alpha_turn = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'running', 'test-model', 'medium')",
        &[&alpha_turn, &alpha_conv],
    )
    .await
    .unwrap();
    let order = format!("Forget line:{gone_id}.");
    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, speaker_ref, grade, scope, content, content_sha256, ts)
         VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'person:owner', 'owner', 'agent', $4, encode(sha256(convert_to($4, 'UTF8')), 'hex'), now())",
        &[&format!("owner:alpha:{gone_id}"), &alpha_conv.to_string(), &alpha_turn, &order],
    )
    .await
    .unwrap();

    // Pause beta's completed() transaction after commit_in_tx + mark() + turn completion UPDATE,
    // right before COMMIT, so alpha's forget races against the uncommitted held search result.
    own.batch_execute(&format!(
        "CREATE FUNCTION public.pause_presend_turn_commit() RETURNS trigger
         LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.turn_id = '{}' AND NEW.state = 'complete' THEN
                 PERFORM pg_advisory_lock_shared({PAUSE_KEY});
                 PERFORM pg_advisory_unlock_shared({PAUSE_KEY});
             END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER trg_pause_presend_turn_commit
             AFTER UPDATE ON talk.turns
             FOR EACH ROW EXECUTE FUNCTION public.pause_presend_turn_commit();",
        turn.id
    ))
    .await
    .unwrap();
    locker
        .execute("SELECT pg_advisory_lock($1)", &[&PAUSE_KEY])
        .await
        .unwrap();

    let hit_json = json!({
        "hits": [{"ref": format!("line:{gone_id}"), "kind": "line", "excerpt": FACT_GONE}]
    })
    .to_string();
    let search_line = json!({
        "type": "message",
        "id": "t-cobalt",
        "message": {
            "role": "toolResult",
            "toolCallId": "s1",
            "toolName": "search",
            "isError": false,
            "content": [{"type": "text", "text": hit_json}]
        }
    })
    .to_string();
    let eng = ScriptedEngine::new(
        "presend_commit_race",
        json!([
            [
                {"type": "line", "line": user_line("u1", "search cobalt")},
                {"type": "line", "line": assistant_line("a1", 100, "Checking vault notes.")},
                {"type": "tool_call", "id": "s1", "call": "s1", "tool": "search", "arguments": {"query": "cobalt"}},
                {"type": "wait_tool_result"},
                {"type": "line", "line": search_line},
                {"type": "line", "line": assistant_line("a2", 101, "Found vault notes.")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ]
        ]),
    );
    let boundary = Arc::new(ScriptedBoundary::new(
        vec![CheckOutcome::Pass],
        SafePath::HoldBack,
    ));
    let svc = services(store.clone(), eng.dir.join("home"), boundary);
    let engine = Arc::new(talk::test_engine(eng.script.clone(), eng.dir.join("home")));
    let (tx, _rx) = mpsc::unbounded_channel();
    let t = clone_turn(&turn);
    let s = svc.clone();
    let e = engine.clone();
    let beta_task = tokio::spawn(async move {
        talk::test_run_turn(&s, &e, t, tx, std::future::pending()).await;
    });

    let wait_for_lock = async |want: i64| {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let waiting: i64 = own
                .query_one(
                    "SELECT count(*)::bigint FROM pg_stat_activity
                     WHERE datname = current_database() AND wait_event_type = 'Lock'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if waiting >= want {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {want} lock waiter(s), saw {waiting}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    wait_for_lock(1).await;

    let alpha_store = store.clone();
    let alpha_task = tokio::spawn(async move {
        lina_core::memory::forget::run(
            &alpha_store,
            None,
            &lina_core::store::AgentId::new("alpha"),
            alpha_turn,
            &[lina_core::memory::forget::TargetRef::Line(gone_id)],
            lina_core::memory::forget::Scope::Item,
        )
        .await
    });
    // The turn's end holds the scrub lock and has yet to take the events' lock: alpha waits for the first without the second.
    wait_for_lock(2).await;

    locker
        .execute("SELECT pg_advisory_unlock($1)", &[&PAUSE_KEY])
        .await
        .unwrap();
    beta_task.await.unwrap();
    let out = alpha_task.await.unwrap().expect("alpha forget failed");
    assert_eq!(out.forgotten, vec![format!("line:{gone_id}")]);
    let ended: String = own
        .query_one(
            "SELECT state FROM talk.turns WHERE turn_id = $1",
            &[&turn.id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(ended, "complete", "the turn's end lost to the forget");

    let leaked_msgs: i64 = own
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND content LIKE $2",
            &[&turn.id, &format!("%{FACT_GONE}%")],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        leaked_msgs, 0,
        "forgotten held search result committed to talk.messages"
    );
    let leaked_lines: i64 = own
        .query_one(
            "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1 AND line LIKE $2",
            &[&turn.conversation, &format!("%{FACT_GONE}%")],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        leaked_lines, 0,
        "forgotten held search result committed to talk.session_lines"
    );
}

/// What a held reply read is stored after the turn's end, which has erased what the turn withholds by then (lina#2323).
#[tokio::test]
async fn a_page_read_in_a_held_reply_is_not_kept_when_the_turn_withholds_a_detail() {
    let db = support::database("presend_withheld_read");
    let own = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let call = |id: &str| {
        json!({"type": "message", "id": format!("start-{id}"), "message": {"role": "assistant", "timestamp": 100,
            "content": [{"type": "toolCall", "id": id, "name": "read", "arguments": {"path": "https://example.com"}}]}})
        .to_string()
    };
    let result = |id: &str| {
        json!({"type": "message", "id": format!("end-{id}"), "message": {"role": "toolResult", "timestamp": 101,
            "toolCallId": id, "toolName": "read", "isError": false, "content": [{"type": "text", "text": "read"}]}})
        .to_string()
    };
    for (agent, withheld, kept) in [("alpha", false, (1, 2)), ("beta", true, (0, 0))] {
        let turn = seed_turn_for(&own, agent).await;
        if withheld {
            let withhold = "INSERT INTO talk.withheld (turn_id, scope, reach, value) VALUES ($1, 'room number', 'wide', 'QZ4471')";
            own.execute(withhold, &[&turn.id]).await.unwrap();
        }
        let eng = ScriptedEngine::new(
            "presend_withheld_read",
            json!([[
                {"type": "line", "line": user_line("u1", "hello")},
                {"type": "line", "line": assistant_line("a0", 99, "Let me look.")},
                {"type": "line", "line": call("page")},
                {"type": "read", "tool": "read", "call": "page", "kind": "web_page",
                 "source": "https://example.com/room", "text": "The room is QZ4471."},
                {"type": "line", "line": result("page")},
                {"type": "line", "line": call("down")},
                {"type": "read_failed", "tool": "read", "call": "down", "source": "https://example.com/QZ4471",
                 "code": "timeout"},
                {"type": "line", "line": result("down")},
                {"type": "line", "line": assistant_line("a1", 102, "I looked.")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ]]),
        );
        let boundary = Arc::new(ScriptedBoundary::new(
            vec![CheckOutcome::Pass],
            SafePath::HoldBack,
        ));
        let svc = services(store.clone(), eng.dir.join("home"), boundary);
        let (running, _stop) = run_turn(&svc, &eng, &turn);
        tokio::time::timeout(WAIT, running)
            .await
            .expect("the turn ends")
            .unwrap();
        let row = own
            .query_one(
                "SELECT t.state, t.outside_tool,
                     (SELECT count(*) FROM memory.sources AS s WHERE s.turn_id = t.turn_id),
                     (SELECT count(*) FROM memory.source_reads AS r JOIN talk.messages AS m USING (message_id)
                      WHERE m.turn_id = t.turn_id)
                 FROM talk.turns AS t WHERE t.turn_id = $1",
                &[&turn.id],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, String>(0), "complete");
        assert_eq!(row.get::<_, Option<String>>(1).as_deref(), Some("read"));
        let left: (i64, i64) = (row.get(2), row.get(3));
        assert_eq!(left, kept, "withheld: {withheld}");
    }
}

/// The end of a held reply takes the events' lock, then stores its lines. A rewrite among them needs the lock of the
/// forgets, which a forget holds when it asks for the events' lock.
#[tokio::test]
async fn a_held_reply_that_rewrites_its_lines_and_a_forget_both_go_through() {
    const PAUSE: i64 = 177_306;
    let db = support::database("presend_held_rewrite");
    let own = owner(&db).await;
    let locker = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let turn = seed_turn_for(&own, "beta").await;
    let asking = seed_turn_for(&own, "alpha").await;
    let line = seed_line(&own, "Rowan keeps slate whistles in the barn.").await;
    let order = order_of(&own, &asking).await;
    own.execute(
        "UPDATE talk.messages SET content = $2, content_sha256 = encode(sha256(convert_to($2, 'UTF8')), 'hex'),
             native = NULL, speaker_ref = 'person:owner', grade = 'owner' WHERE message_id = $1",
        &[&order, &format!("Forget line:{line}.")],
    )
    .await
    .unwrap();
    holds(&own).await;
    own.batch_execute(&format!(
        "CREATE TRIGGER pause_draft BEFORE INSERT ON talk.session_lines FOR EACH ROW
             WHEN (NEW.line LIKE '%A first draft.%') EXECUTE FUNCTION talk.hold_at('{PAUSE}')"
    ))
    .await
    .unwrap();
    lock(&locker, PAUSE).await;

    let kept = [
        user_line("u1", "hello"),
        assistant_line("a2", 101, "The repaired reply."),
    ];
    let size: usize = kept.iter().map(|line| line.len() + 1).sum();
    let eng = ScriptedEngine::new(
        "presend_held_rewrite",
        json!([[
            {"type": "line", "line": kept[0]},
            {"type": "line", "line": assistant_line("a1", 100, "A first draft.")},
            {"type": "rewrite", "from": 0, "lines": kept, "size": size},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ]]),
    );
    let boundary = Arc::new(ScriptedBoundary::new(
        vec![CheckOutcome::Pass],
        SafePath::HoldBack,
    ));
    let svc = services(store.clone(), eng.dir.join("home"), boundary);
    let (running, _stop) = run_turn(&svc, &eng, &turn);
    let waiting = |sessions: i64| {
        format!(
            "SELECT count(*) >= {sessions} FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'"
        )
    };
    until(&own, &waiting(1), "the held reply is being stored").await;
    let forget = tokio::spawn(async move {
        lina_core::memory::forget::run(
            &store,
            None,
            &lina_core::store::AgentId::new("alpha"),
            asking.id,
            &[lina_core::memory::forget::TargetRef::Line(line)],
            lina_core::memory::forget::Scope::Item,
        )
        .await
    });
    until(&own, &waiting(2), "the forget waits for the reply").await;
    unlock(&locker, PAUSE).await;

    let forgot = tokio::time::timeout(WAIT, forget)
        .await
        .expect("the forget ends")
        .unwrap();
    tokio::time::timeout(WAIT, running)
        .await
        .expect("the turn ends")
        .unwrap();
    let state = snapshot(&own, &svc, &turn).await.turn_state;
    assert!(
        forgot.is_ok() && state == "complete",
        "the reply and the forget block each other: the forget failed: {}, the turn is {state}",
        forgot.is_err()
    );
    let lines: Vec<String> = own
        .query(
            "SELECT line FROM talk.session_lines WHERE conversation_id = $1 ORDER BY seq",
            &[&turn.conversation],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(lines, kept);
}

#[tokio::test]
async fn a_turn_whose_calls_hold_every_store_connection_stores_its_usage_and_ends() {
    let db = support::database("turn_pool");
    let own = owner(&db).await;
    let locker = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let turn = seed_turn(&own).await;
    own.batch_execute(
        "CREATE FUNCTION talk.hold_new_call() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             PERFORM pg_advisory_xact_lock_shared(177306);
             RETURN NEW;
         END $$;
         CREATE TRIGGER hold_new_call BEFORE INSERT ON talk.tool_calls
             FOR EACH ROW EXECUTE FUNCTION talk.hold_new_call();",
    )
    .await
    .unwrap();
    locker
        .batch_execute("SELECT pg_advisory_lock(177306);")
        .await
        .unwrap();

    let eng = ScriptedEngine::new(
        "turn_pool",
        json!([[
            {"type": "line", "line": user_line("u1", "search both")},
            {"type": "tool_call", "id": "s1", "call": "s1", "tool": "search", "arguments": {"query": "amber"}},
            {"type": "tool_call", "id": "s2", "call": "s2", "tool": "search", "arguments": {"query": "cobalt"}},
            {"type": "wait_file", "file": "held"},
            {"type": "usage", "model": "test-model", "input": 100, "output": 10, "cache_read": 0, "cache_write": 0,
             "started_at": 1_767_225_600_000_u64, "duration_ms": 20, "failed": false},
            {"type": "mask", "id": "m1", "texts": ["notes"]},
            {"type": "wait_frame", "frame": {"type": "masked"}, "file": "masked"},
            {"type": "wait_tool_result"},
            {"type": "wait_tool_result"},
            {"type": "line", "line": assistant_line("a1", 100, "Found nothing.")},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ]]),
    );
    let svc = services(store, eng.dir.join("home"), Arc::new(Disabled));
    let engine = talk::test_engine(eng.script.clone(), eng.dir.join("home"));
    let (tx, _rx) = mpsc::unbounded_channel();
    let t = clone_turn(&turn);
    let s = svc.clone();
    let task = tokio::spawn(async move {
        talk::test_run_turn(&s, &engine, t, tx, std::future::pending()).await;
    });

    until(&own, &held(2), "the calls do not hold both connections").await;
    eng.touch("held");
    // The core answers the mask once it has passed on the usage sent before it, which the turn's loop then stores.
    eng.wait_for("masked").await;
    let recorded = async || -> i64 {
        own.query_one(
            "SELECT count(*) FROM public.model_calls WHERE turn_id = $1",
            &[&turn.id],
        )
        .await
        .unwrap()
        .get(0)
    };
    assert_eq!(recorded().await, 0, "the usage has a connection to itself");
    locker
        .batch_execute("SELECT pg_advisory_unlock(177306);")
        .await
        .unwrap();
    tokio::time::timeout(WAIT, task)
        .await
        .expect("the turn ends once its calls go on")
        .unwrap();

    assert!(eng.path("tool-s1.json").exists() && eng.path("tool-s2.json").exists());
    assert_eq!(recorded().await, 1);
    assert_eq!(snapshot(&own, &svc, &turn).await.turn_state, "complete");
}

/// Whether so many calls wait for a lock of the test.
fn held(calls: u32) -> String {
    format!(
        "SELECT count(*) = {calls} FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
         WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted"
    )
}

async fn until(own: &Client, sql: &str, late: &str) {
    let deadline = Instant::now() + WAIT;
    while !own.query_one(sql, &[]).await.unwrap().get::<_, bool>(0) {
        assert!(Instant::now() < deadline, "{late}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Each engine counts its requests from the start, so a call of the first engine can share its id with one of the second.
#[tokio::test]
async fn a_call_that_outlives_its_engine_does_not_answer_a_call_of_the_next() {
    const WORDLESS: &str = "search requires a query with at least one word.";
    let db = support::database("turn_replaced_engine");
    let own = owner(&db).await;
    let locker = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let turn = seed_turn(&own).await;
    own.batch_execute(
        "CREATE FUNCTION talk.hold_new_call() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             PERFORM pg_advisory_xact_lock_shared(CASE NEW.call_id WHEN 'old' THEN 177307 ELSE 177308 END);
             RETURN NEW;
         END $$;
         CREATE TRIGGER hold_new_call BEFORE INSERT ON talk.tool_calls
             FOR EACH ROW EXECUTE FUNCTION talk.hold_new_call();",
    )
    .await
    .unwrap();
    locker
        .batch_execute("SELECT pg_advisory_lock(177307), pg_advisory_lock(177308);")
        .await
        .unwrap();

    let eng = ScriptedEngine::new(
        "turn_replaced_engine",
        json!([
            [
                {"type": "tool_call", "id": "c1", "call": "old", "tool": "search", "arguments": {"query": ""}},
                {"type": "wait_file", "file": "old-held"},
                {"type": "line", "line": assistant_line("a1", 100, "A first try.")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ],
            [
                {"type": "tool_call", "id": "c1", "call": "new", "tool": "search", "arguments": {"query": "cobalt"}},
                {"type": "wait_tool_result"},
                {"type": "line", "line": assistant_line("a2", 200, "Found nothing.")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ]
        ]),
    );
    let boundary = Arc::new(ScriptedBoundary::new(
        vec![CheckOutcome::Retry, CheckOutcome::Pass],
        SafePath::HoldBack,
    ));
    let svc = services(store, eng.dir.join("home"), boundary);
    let engine = talk::test_engine(eng.script.clone(), eng.dir.join("home"));
    let (tx, _rx) = mpsc::unbounded_channel();
    let t = clone_turn(&turn);
    let s = svc.clone();
    let task = tokio::spawn(async move {
        talk::test_run_turn(&s, &engine, t, tx, std::future::pending()).await;
    });

    until(&own, &held(1), "the first engine's call is not held").await;
    eng.touch("old-held");
    until(&own, &held(2), "the second engine's call is not held").await;
    locker
        .batch_execute("SELECT pg_advisory_unlock(177307);")
        .await
        .unwrap();
    let ended =
        "SELECT EXISTS (SELECT FROM talk.tool_calls WHERE call_id = 'old' AND state = 'done')";
    until(&own, ended, "the first engine's call does not end").await;
    // The second call still has its whole search to do, so the first one's answer reaches the loop before.
    locker
        .batch_execute("SELECT pg_advisory_unlock(177308);")
        .await
        .unwrap();
    tokio::time::timeout(WAIT, task)
        .await
        .expect("the turn ends once its calls go on")
        .unwrap();

    let answer = fs::read_to_string(eng.path("tool-c1.json")).unwrap();
    assert!(
        !answer.contains(WORDLESS),
        "the second engine got the answer of the first one's call: {answer}"
    );
    assert_eq!(snapshot(&own, &svc, &turn).await.turn_state, "complete");
}

/// Needs no check when it is first asked and one from then on, as when World is turned on during a turn.
#[derive(Default)]
struct LateCheck {
    asked: AtomicU32,
    checked: AtomicU32,
}

impl Boundary for LateCheck {
    fn needs_check<'a>(&'a self, _turn: &'a TurnContext) -> NeedsCheck<'a> {
        Box::pin(async { self.asked.fetch_add(1, Ordering::SeqCst) > 0 })
    }

    fn check<'a>(
        &'a self,
        _turn: &'a TurnContext,
        _draft: &'a DraftReply,
    ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
        self.checked.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { CheckOutcome::Pass })
    }
}

/// The tools of a turn that started unchecked hold nothing back, so a check that began on its next engine would miss what
/// they sent. Such a turn stays unchecked to its end.
#[tokio::test]
async fn a_turn_that_started_unchecked_stays_so_on_its_next_engine() {
    let db = support::database("presend_late_check");
    let own = owner(&db).await;
    let turn = seed_turn(&own).await;
    let eng = ScriptedEngine::new(
        "late_check",
        json!([
            [
                {"type": "touch", "file": "asked"},
                {"type": "wait_file", "file": "changed"},
                {"type": "settled", "says": 1, "outcome": "failed",
                    "error": {"message": "busy", "status": 429, "retry_after_ms": 1}},
                {"type": "sleep_forever"}
            ],
            [
                {"type": "line", "line": assistant_line("a1", 100, "Here you are.")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ]
        ]),
    );
    let boundary = Arc::new(LateCheck::default());
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let svc = services(store, eng.dir.join("home"), boundary.clone());
    let (task, _stop) = run_turn(&svc, &eng, &turn);
    eng.wait_for("asked").await;
    // New instructions make the retry start another engine.
    own.batch_execute(&format!(
        "INSERT INTO world.responsibility_areas (area, label) VALUES ('accounts', 'Accounts');
         INSERT INTO world.responsibilities (area, agent_id, is_default) VALUES ('accounts', '{AGENT}', true);"
    ))
    .await
    .unwrap();
    eng.touch("changed");
    tokio::time::timeout(WAIT, task)
        .await
        .expect("the turn ends")
        .unwrap();

    assert_eq!(
        fs::read_to_string(eng.path("starts")).unwrap().trim(),
        "2",
        "the retry started no other engine"
    );
    assert_eq!(boundary.checked.load(Ordering::SeqCst), 0, "a late check");
    let end = snapshot(&own, &svc, &turn).await;
    assert_eq!(
        (end.turn_state.as_str(), end.assistant_messages),
        ("complete", 1)
    );
}

/// Runs `turn` on the scripted engine. The turn is stopped once the sender sends; dropping it stops nothing.
fn run_turn(
    svc: &TestServices,
    eng: &ScriptedEngine,
    turn: &Turn,
) -> (JoinHandle<()>, oneshot::Sender<()>) {
    let (stop, stopped) = oneshot::channel();
    let engine = talk::test_engine(eng.script.clone(), eng.dir.join("home"));
    let (svc, turn) = (svc.clone(), clone_turn(turn));
    let running = tokio::spawn(async move {
        let (tx, _rx) = mpsc::unbounded_channel();
        let stopped = async move {
            if stopped.await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        talk::test_run_turn(&svc, &engine, turn, tx, stopped).await;
    });
    (running, stop)
}

/// A line of a page that every agent reads.
async fn seed_line(own: &Client, text: &str) -> i64 {
    own.batch_execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('page-slate', '*', 'concept', 'Barn', '') ON CONFLICT DO NOTHING",
    )
    .await
    .unwrap();
    own.query_one(
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
         VALUES ('*', 'page-slate', '2026-11-20', 'agent', $1) RETURNING line_id",
        &[&text],
    )
    .await
    .unwrap()
    .get(0)
}

/// Has `asking` run, and gives its message, which can order a forget.
async fn order_of(own: &Client, asking: &Turn) -> i64 {
    own.execute(
        "UPDATE talk.turns SET state = 'running' WHERE turn_id = $1",
        &[&asking.id],
    )
    .await
    .unwrap();
    own.query_one(
        "SELECT message_id FROM talk.messages WHERE turn_id = $1",
        &[&asking.id],
    )
    .await
    .unwrap()
    .get(0)
}

/// Forgets the line for alpha in the open transaction of `alpha`.
async fn forget_line(
    alpha: &Client,
    line: i64,
    order: i64,
) -> Result<String, tokio_postgres::Error> {
    alpha
        .batch_execute(
            "SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
        )
        .await?;
    let forgot = alpha
        .query_one(
            "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
            &[&line, &order],
        )
        .await?;
    Ok(forgot.get(0))
}

const EVENTS: &str = "hashtextextended('public.events', 0)";
const QUOTED: &str = "agent:alpha:quoted";

/// A turn of beta whose search result something forgotten overtook before the engine wrote its line, and what alpha
/// needs to forget `line` meanwhile.
struct Overtaken {
    db: support::Database,
    own: Client,
    locker: Client,
    svc: TestServices,
    eng: ScriptedEngine,
    turn: Turn,
    running: JoinHandle<()>,
    line: i64,
    order: i64,
}

impl Overtaken {
    /// `quotes` gives the reference that the stored result holds, for the id of the line.
    async fn start(name: &str, quotes: fn(i64) -> String) -> Self {
        const FACT: &str = "Rowan keeps slate whistles in the barn.";
        let db = support::database(name);
        let own = owner(&db).await;
        let locker = owner(&db).await;
        let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
        let turn = seed_turn_for(&own, "beta").await;
        let asking = seed_turn_for(&own, "alpha").await;
        let line = seed_line(&own, FACT).await;
        let order = order_of(&own, &asking).await;
        let hit = |reference: String| {
            json!({"hits": [{"ref": reference, "kind": "line", "excerpt": FACT}]}).to_string()
        };
        // An older result of alpha that quotes the line, so every forget of it changes this row first.
        own.execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, scope,
                 content, content_sha256, ts, tool_call_id, tool_name)
             VALUES ($1, 'agent', 'alpha', $2, $2, $3, 'tool', 'agent', $4,
                 encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(), 'quoted', 'search')",
            &[
                &QUOTED,
                &asking.conversation.to_string(),
                &asking.id,
                &hit(format!("line:{line}")),
            ],
        )
        .await
        .unwrap();
        let result = json!({"type": "message", "id": "t-slate", "message": {
            "role": "toolResult", "toolCallId": "s1", "toolName": "search", "isError": false,
            "content": [{"type": "text", "text": hit(quotes(line))}]
        }})
        .to_string();
        let eng = ScriptedEngine::new(
            name,
            json!([
                [
                    {"type": "tool_call", "id": "c1", "call": "s1", "tool": "search", "arguments": {"query": "slate"}},
                    {"type": "wait_tool_result"},
                    {"type": "wait_file", "file": "write"},
                    {"type": "line", "line": result},
                    {"type": "held"},
                    {"type": "sleep_forever"}
                ],
                [
                    {"type": "line", "line": assistant_line("a1", 100, "Nothing to share.")},
                    {"type": "settled", "says": 1, "outcome": "completed"}
                ]
            ]),
        );
        let svc = services(store, eng.dir.join("home"), Arc::new(Disabled));
        let (running, _) = run_turn(&svc, &eng, &turn);
        eng.wait_for("tool-c1.json").await;
        // What an earlier forget of something every agent reads leaves for the reads under way.
        own.batch_execute("INSERT INTO memory.shared_forget_marks DEFAULT VALUES")
            .await
            .unwrap();
        Self {
            db,
            own,
            locker,
            svc,
            eng,
            turn,
            running,
            line,
            order,
        }
    }

    /// Alpha forgets the line. Gives the process of its session, and its outcome.
    async fn forget(&self) -> (i32, JoinHandle<Result<String, tokio_postgres::Error>>) {
        let alpha = owner(&self.db).await;
        let pid = alpha
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        let (line, order) = (self.line, self.order);
        let forget = tokio::spawn(async move {
            alpha.batch_execute("BEGIN").await?;
            let outcome = forget_line(&alpha, line, order).await?;
            alpha.batch_execute("COMMIT").await?;
            Ok::<String, tokio_postgres::Error>(outcome)
        });
        (pid, forget)
    }

    /// Checks that both end, and that neither is ended for the other's sake.
    async fn both_end(self, forget: JoinHandle<Result<String, tokio_postgres::Error>>) {
        let forgot = tokio::time::timeout(WAIT, forget)
            .await
            .expect("the forget ends")
            .unwrap();
        tokio::time::timeout(WAIT, self.running)
            .await
            .expect("the turn ends")
            .unwrap();
        let state = snapshot(&self.own, &self.svc, &self.turn).await.turn_state;
        assert!(
            forgot.is_ok() && state == "complete",
            "the scrub and the forget block each other: the forget gave {forgot:?}, the turn is {state}"
        );
        assert_eq!(forgot.unwrap(), "forgotten");
        let result: String = self
            .own
            .query_one(
                "SELECT content FROM talk.messages WHERE tool_call_id = 's1'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(result, SCRUBBED);
    }
}

/// The forget has the events lock from its first pass, and needs the scrubbed result in its second.
#[tokio::test]
async fn a_scrub_beside_a_later_pass_of_a_forget_ends_and_so_does_the_forget() {
    let t = Overtaken::start("scrub_later_pass", |_| format!("msg:{QUOTED}")).await;
    // Named to run after the trigger that takes the events lock.
    t.own
        .batch_execute(&format!(
            "CREATE FUNCTION talk.hold_pass() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN PERFORM pg_advisory_xact_lock(177309); RETURN NEW; END $$;
             CREATE TRIGGER zz_hold_pass AFTER UPDATE OF content ON talk.messages
                 FOR EACH ROW WHEN (NEW.uid = '{QUOTED}') EXECUTE FUNCTION talk.hold_pass();"
        ))
        .await
        .unwrap();
    t.locker
        .batch_execute("SELECT pg_advisory_lock(177309);")
        .await
        .unwrap();
    let (_, forget) = t.forget().await;
    until(
        &t.own,
        &held(1),
        "the forget does not stop after its first pass",
    )
    .await;
    t.eng.touch("write");
    until(&t.own, &held(2), "the scrub does not wait for the forget").await;
    t.locker
        .batch_execute("SELECT pg_advisory_unlock(177309);")
        .await
        .unwrap();
    t.both_end(forget).await;
}

/// The forget locks the scrubbed result in its first pass, before it has the events lock.
#[tokio::test]
async fn a_scrub_beside_the_first_pass_of_a_forget_ends_and_so_does_the_forget() {
    let t = Overtaken::start("scrub_first_pass", |line| format!("line:{line}")).await;
    t.locker
        .batch_execute(&format!("SELECT pg_advisory_lock({EVENTS});"))
        .await
        .unwrap();
    t.eng.touch("write");
    until(
        &t.own,
        &held(1),
        "the scrub does not wait for the events lock",
    )
    .await;
    let (pid, forget) = t.forget().await;
    let waits = format!(
        "SELECT coalesce(bool_or(wait_event_type = 'Lock'), false) FROM pg_stat_activity WHERE pid = {pid}"
    );
    until(&t.own, &waits, "the forget does not wait").await;
    t.locker
        .batch_execute(&format!("SELECT pg_advisory_unlock({EVENTS});"))
        .await
        .unwrap();
    t.both_end(forget).await;
}

const SCRUBBED: &str = "Memory changed while reading; try again.";
/// A stop ends a turn within this (docs/core/engine.md).
const STOPPED: Duration = Duration::from_secs(5);

/// Whether a session waits for the advisory lock `key`.
fn waits_at(key: i64) -> String {
    format!(
        "SELECT count(*) > 0 FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
         WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted
             AND ((classid::bigint << 32) | objid::bigint) = {key}"
    )
}

async fn lock(locker: &Client, key: i64) {
    let sql = format!("SELECT pg_advisory_lock({key})");
    locker.batch_execute(&sql).await.unwrap();
}

async fn unlock(locker: &Client, key: i64) {
    let sql = format!("SELECT pg_advisory_unlock({key})");
    locker.batch_execute(&sql).await.unwrap();
}

/// Creates the function `talk.hold_at`, a trigger that waits for the advisory lock its argument names.
async fn holds(own: &Client) {
    own.batch_execute(
        "CREATE FUNCTION talk.hold_at() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN PERFORM pg_advisory_xact_lock_shared(TG_ARGV[0]::bigint); RETURN NEW; END $$",
    )
    .await
    .unwrap();
}

fn search_call(id: &str, call: &str, query: &str) -> Value {
    json!({"type": "tool_call", "id": id, "call": call, "tool": "search", "arguments": {"query": query}})
}

fn usage(input: u32) -> Value {
    json!({"type": "usage", "model": "test-model", "input": input, "output": 10, "cache_read": 0, "cache_write": 0,
        "started_at": 1_767_225_600_000_u64, "duration_ms": 20, "failed": false})
}

fn result_line(call: &str, tool: &str) -> Value {
    let line = json!({"type": "message", "id": "t-slate", "message": {
        "role": "toolResult", "toolCallId": call, "toolName": tool, "isError": false,
        "content": [{"type": "text", "text": "Rowan keeps slate whistles in the barn."}]
    }});
    json!({"type": "line", "line": line.to_string()})
}

fn last_words() -> Value {
    json!([
        {"type": "line", "line": assistant_line("a9", 900, "Nothing to share.")},
        {"type": "settled", "says": 1, "outcome": "completed"}
    ])
}

/// The cover has the row of the conversation and has not committed. The turn's loop waits for that row, to scrub a
/// result that something forgotten overtook.
struct HeldCover {
    _db: support::Database,
    own: Client,
    locker: Client,
    svc: TestServices,
    /// Its folder, where the running turn has its home, is removed with it.
    _eng: ScriptedEngine,
    turn: Turn,
    running: JoinHandle<()>,
    stop: Option<oneshot::Sender<()>>,
}

impl HeldCover {
    const COMMIT: i64 = 177_310;

    async fn start(name: &str) -> Self {
        let db = support::database(name);
        let own = owner(&db).await;
        let locker = owner(&db).await;
        let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
        // The older turn is longer than what a cover leaves of this small window, and short enough to be its own
        // summary, so no model is asked.
        let older = seed_turn(&own).await;
        let words = "Rowan paints the barn door blue. ".repeat(20);
        own.execute(
            "UPDATE talk.messages SET content = $2, content_sha256 = encode(sha256(convert_to($2, 'UTF8')), 'hex')
             WHERE turn_id = $1",
            &[&older.id, &words],
        )
        .await
        .unwrap();
        own.execute(
            "UPDATE talk.turns SET state = 'complete', ended_at = now() WHERE turn_id = $1",
            &[&older.id],
        )
        .await
        .unwrap();
        holds(&own).await;
        own.batch_execute(&format!(
            "UPDATE world.agents SET context_window = 400;
             CREATE TRIGGER hold_cover BEFORE INSERT ON memory.summaries
                 FOR EACH ROW EXECUTE FUNCTION talk.hold_at({});",
            Self::COMMIT
        ))
        .await
        .unwrap();
        lock(&locker, Self::COMMIT).await;
        let turn = queue_turn(&own, AGENT, older.conversation).await;

        let eng = ScriptedEngine::new(
            name,
            json!([
                [
                    search_call("c1", "s1", "slate"),
                    {"type": "wait_tool_result"},
                    usage(390),
                    search_call("c2", "s2", "cobalt"),
                    {"type": "wait_file", "file": "write"},
                    result_line("s1", "search"),
                    {"type": "wait_tool_result"},
                    {"type": "held"},
                    {"type": "sleep_forever"}
                ],
                last_words()
            ]),
        );
        let svc = services(store, eng.dir.join("home"), Arc::new(Disabled));
        let (running, stop) = run_turn(&svc, &eng, &turn);
        let late = "the cover does not come to its commit";
        until(&own, &waits_at(Self::COMMIT), late).await;
        // What a forget of something every agent reads leaves for the reads under way.
        own.batch_execute("INSERT INTO memory.shared_forget_marks DEFAULT VALUES")
            .await
            .unwrap();
        eng.touch("write");
        let scrub = "SELECT count(*) > 0 FROM pg_stat_activity
            WHERE datname = current_database() AND wait_event_type = 'Lock'
                AND query LIKE 'UPDATE talk.conversations%SET stale = true%'";
        until(&own, scrub, "the scrub does not wait for the cover").await;
        Self {
            _db: db,
            own,
            locker,
            svc,
            _eng: eng,
            turn,
            running,
            stop: Some(stop),
        }
    }

    /// Waits at most `bound` for the end of the turn. Gives its final state, whether the cover was stored, and what is left
    /// of the overtaken result.
    async fn ends(self, bound: Duration, late: &str) -> (String, i64, String) {
        tokio::time::timeout(bound, self.running)
            .await
            .expect(late)
            .unwrap();
        let state = snapshot(&self.own, &self.svc, &self.turn).await.turn_state;
        let sql = "SELECT (SELECT count(*) FROM memory.summaries), content FROM talk.messages WHERE tool_call_id = 's1'";
        let row = self.own.query_one(sql, &[]).await.unwrap();
        (state, row.get(0), row.get(1))
    }
}

#[tokio::test]
async fn a_scrub_that_waits_for_the_turns_own_cover_does_not_block_the_turn() {
    let t = HeldCover::start("turn_cover").await;
    unlock(&t.locker, HeldCover::COMMIT).await;
    assert_eq!(
        t.ends(WAIT, "the turn ends once its cover goes on").await,
        ("complete".to_owned(), 1, SCRUBBED.to_owned())
    );
}

#[tokio::test]
async fn a_stop_ends_a_turn_whose_scrub_waits_for_its_own_cover() {
    let mut t = HeldCover::start("turn_cover_stop").await;
    t.stop.take().unwrap().send(()).unwrap();
    // The cover never went on, so it is not stored. What was read before the forget is gone all the same.
    assert_eq!(
        t.ends(STOPPED, "the stop ends the turn within its bound")
            .await,
        ("interrupted".to_owned(), 0, SCRUBBED.to_owned())
    );
}

/// The search of a turn ended while the turn's loop waited to store a usage. `gate` keeps the forget mark locked, so
/// nothing was read since.
struct EndedSearch {
    _db: support::Database,
    own: Client,
    locker: Client,
    gate: Client,
    svc: TestServices,
    eng: ScriptedEngine,
    turn: Turn,
    running: JoinHandle<()>,
    gone: i64,
    order: i64,
}

impl EndedSearch {
    const SEARCH: i64 = 177_311;
    const USAGE: i64 = 177_312;
    const GONE: &str = "Rowan keeps slate whistles in the barn.";
    const LEFT: &str = "Rowan keeps slate kettles in the barn.";

    async fn start(name: &str) -> Self {
        let db = support::database(name);
        let own = owner(&db).await;
        let locker = owner(&db).await;
        let gate = owner(&db).await;
        let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
        let turn = seed_turn_for(&own, "beta").await;
        let asking = seed_turn_for(&own, "alpha").await;
        let order = order_of(&own, &asking).await;
        let gone = seed_line(&own, Self::GONE).await;
        seed_line(&own, Self::LEFT).await;
        holds(&own).await;
        own.batch_execute(&format!(
            "CREATE TRIGGER hold_search BEFORE INSERT ON talk.tool_calls
                 FOR EACH ROW WHEN (NEW.call_id = 's1') EXECUTE FUNCTION talk.hold_at({});
             CREATE TRIGGER hold_usage BEFORE INSERT ON public.model_calls
                 FOR EACH ROW WHEN (NEW.purpose = 'turn') EXECUTE FUNCTION talk.hold_at({});",
            Self::SEARCH,
            Self::USAGE
        ))
        .await
        .unwrap();
        lock(&locker, Self::SEARCH).await;
        lock(&locker, Self::USAGE).await;

        let eng = ScriptedEngine::new(
            name,
            json!([
                [
                    search_call("c1", "s1", "slate"),
                    usage(100),
                    {"type": "wait_tool_result"},
                    {"type": "wait_file", "file": "pause"},
                    {"type": "held"},
                    {"type": "sleep_forever"}
                ],
                [
                    search_call("c2", "s2", "slate"),
                    {"type": "wait_tool_result"},
                    {"type": "line", "line": assistant_line("a1", 100, "Found the kettles.")},
                    {"type": "settled", "says": 1, "outcome": "completed"}
                ]
            ]),
        );
        let svc = services(store, eng.dir.join("home"), Arc::new(Disabled));
        let (running, _) = run_turn(&svc, &eng, &turn);
        until(&own, &waits_at(Self::SEARCH), "the search is not held").await;
        let late = "the loop does not wait to store the usage";
        until(&own, &waits_at(Self::USAGE), late).await;
        gate.batch_execute(LOCK_MARK).await.unwrap();
        unlock(&locker, Self::SEARCH).await;
        let_one_read_the_mark(&own, &gate).await;
        Self {
            _db: db,
            own,
            locker,
            gate,
            svc,
            eng,
            turn,
            running,
            gone,
            order,
        }
    }

    /// Lets the loop go on, and gives the final state of the turn.
    async fn end(&mut self) -> String {
        self.eng.touch("pause");
        tokio::time::timeout(WAIT, &mut self.running)
            .await
            .expect("the turn ends once its loop goes on")
            .unwrap();
        snapshot(&self.own, &self.svc, &self.turn).await.turn_state
    }
}

const LOCK_MARK: &str = "BEGIN; LOCK TABLE memory.shared_forget_marks IN ACCESS EXCLUSIVE MODE";

/// Lets the one call that waits to read the forget mark read it. `gate` has the mark locked before, and again once
/// the transaction of that read has ended, which is the last a search does in the store.
async fn let_one_read_the_mark(own: &Client, gate: &Client) {
    let waits = "SELECT count(*) > 0 FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
        WHERE datname = current_database() AND NOT granted AND relation = 'memory.shared_forget_marks'::regclass";
    until(own, waits, "the call does not make its last check").await;
    gate.batch_execute("COMMIT").await.unwrap();
    gate.batch_execute(LOCK_MARK).await.unwrap();
}

#[tokio::test]
async fn a_search_that_a_forget_overtook_while_it_waited_hides_nothing_from_the_next() {
    let mut t = EndedSearch::start("turn_search_again").await;
    assert_eq!(
        forget_line(&t.gate, t.gone, t.order).await.unwrap(),
        "forgotten"
    );
    t.gate.batch_execute("COMMIT").await.unwrap();
    unlock(&t.locker, EndedSearch::USAGE).await;
    assert_eq!(t.end().await, "complete");

    let first = fs::read_to_string(t.eng.path("tool-c1.json")).unwrap();
    assert!(first.contains(SCRUBBED), "{first}");
    let second = fs::read_to_string(t.eng.path("tool-c2.json")).unwrap();
    assert!(
        second.contains(EndedSearch::LEFT),
        "the next search leaves out what was not forgotten: {second}"
    );
    assert!(!second.contains(EndedSearch::GONE), "{second}");
}

#[tokio::test]
async fn a_search_whose_second_check_fails_is_answered_and_the_turn_goes_on() {
    let mut t = EndedSearch::start("turn_search_unverified").await;
    t.gate
        .batch_execute("ALTER TABLE memory.shared_forget_marks RENAME TO marks_away; COMMIT")
        .await
        .unwrap();
    unlock(&t.locker, EndedSearch::USAGE).await;
    t.eng.wait_for("tool-c1.json").await;
    t.gate
        .batch_execute("ALTER TABLE memory.marks_away RENAME TO shared_forget_marks")
        .await
        .unwrap();
    let answer = fs::read_to_string(t.eng.path("tool-c1.json")).unwrap();
    assert!(
        answer.contains("Could not verify memory freshness"),
        "{answer}"
    );
    assert_eq!(t.end().await, "complete");
}

/// The late answer of the first engine and a call of the second one share the call id the model gave them.
#[tokio::test]
async fn a_late_answer_leaves_the_result_of_the_next_engine_its_own_mark() {
    const SEARCH: i64 = 177_314;
    let db = support::database("turn_replaced_mark");
    let own = owner(&db).await;
    let locker = owner(&db).await;
    let gate = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let turn = seed_turn(&own).await;
    let line = seed_line(&own, EndedSearch::GONE).await;
    holds(&own).await;
    own.batch_execute(&format!(
        "CREATE TRIGGER hold_search BEFORE INSERT ON talk.tool_calls
             FOR EACH ROW WHEN (NEW.tool_name = 'search') EXECUTE FUNCTION talk.hold_at({SEARCH})"
    ))
    .await
    .unwrap();
    lock(&locker, SEARCH).await;

    let open = json!({"ref": format!("line:{line}")});
    let eng = ScriptedEngine::new(
        "turn_replaced_mark",
        json!([
            [
                search_call("c1", "same", "slate"),
                {"type": "wait_file", "file": "held"},
                {"type": "line", "line": assistant_line("a1", 100, "A first try.")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ],
            [
                {"type": "tool_call", "id": "c1", "call": "same", "tool": "open", "arguments": open},
                {"type": "wait_tool_result"},
                {"type": "wait_file", "file": "late"},
                result_line("same", "open"),
                {"type": "wait_frame", "frame": {"type": "continue", "id": "c1"}, "file": "continued"},
                {"type": "line", "line": assistant_line("a2", 200, "Found the whistles.")},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ]
        ]),
    );
    let boundary = Arc::new(ScriptedBoundary::new(
        vec![CheckOutcome::Retry, CheckOutcome::Pass],
        SafePath::HoldBack,
    ));
    let svc = services(store, eng.dir.join("home"), boundary);
    let (running, _) = run_turn(&svc, &eng, &turn);
    until(
        &own,
        &waits_at(SEARCH),
        "the first engine's call is not held",
    )
    .await;
    eng.touch("held");
    eng.wait_for("tool-c1.json").await;
    let answer = fs::read_to_string(eng.path("tool-c1.json")).unwrap();
    assert!(answer.contains(r#""gate": true"#), "{answer}");
    gate.batch_execute(LOCK_MARK).await.unwrap();
    unlock(&locker, SEARCH).await;
    let_one_read_the_mark(&own, &gate).await;
    gate.batch_execute("COMMIT").await.unwrap();
    eng.touch("late");
    tokio::time::timeout(WAIT, running)
        .await
        .expect("the second engine may go on after its result is stored")
        .unwrap();
    assert_eq!(snapshot(&own, &svc, &turn).await.turn_state, "complete");
}

/// The engine pauses while a call is open. Then the turn is stopped, and only then does the call end. Gives the final
/// state of the turn.
async fn stop_while_an_answer_is_awaited(name: &str, by_person: bool) -> String {
    const SEARCH: i64 = 177_313;
    let db = support::database(name);
    let own = owner(&db).await;
    let locker = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let turn = seed_turn(&own).await;
    holds(&own).await;
    own.batch_execute(&format!(
        "CREATE TRIGGER hold_search BEFORE INSERT ON talk.tool_calls
             FOR EACH ROW EXECUTE FUNCTION talk.hold_at({SEARCH})"
    ))
    .await
    .unwrap();
    lock(&locker, SEARCH).await;

    let mut steps = vec![search_call("c1", "s1", "slate"), json!({"type": "held"})];
    if by_person {
        steps.push(usage(100));
    } else {
        // The fourth such call is refused, and the fifth ends the turn.
        for n in 2..=5 {
            steps.push(search_call(&format!("c{n}"), &format!("s{n}"), "slate"));
        }
    }
    steps.push(json!({"type": "wait_frame", "frame": {"type": "stop"}, "file": "stopped"}));
    steps.push(json!({"type": "sleep_forever"}));
    let eng = ScriptedEngine::new(name, json!([steps, last_words()]));
    let svc = services(store, eng.dir.join("home"), Arc::new(Disabled));
    let (running, stop) = run_turn(&svc, &eng, &turn);
    until(&own, &waits_at(SEARCH), "the call is not held").await;
    if by_person {
        // The loop stores the usage after it took the pause.
        let stored = "SELECT count(*) > 0 FROM public.model_calls WHERE purpose = 'turn'";
        until(&own, stored, "the loop does not take the pause").await;
        stop.send(()).unwrap();
    }
    eng.wait_for("stopped").await;
    unlock(&locker, SEARCH).await;
    let ended = tokio::time::timeout(WAIT, running)
        .await
        .expect("the turn ends once it is stopped");
    assert!(ended.is_ok(), "the stop breaks the turn: {ended:?}");
    assert_eq!(
        fs::read_to_string(eng.path("starts")).unwrap(),
        "1",
        "a turn that is stopping starts an engine"
    );
    snapshot(&own, &svc, &turn).await.turn_state
}

#[tokio::test]
async fn a_stop_while_a_paused_turn_awaits_an_answer_ends_it_as_stopped() {
    let state = stop_while_an_answer_is_awaited("turn_paused_stop", true).await;
    assert_eq!(state, "interrupted");
}

#[tokio::test]
async fn the_limit_on_repeats_ends_a_paused_turn_that_awaits_an_answer() {
    let state = stop_while_an_answer_is_awaited("turn_paused_limit", false).await;
    assert_eq!(state, "failed");
}

/// The tool result of a running turn that a forget has overtaken is scrubbed late, on its own. A second forget then
/// removes what the result quotes, or the result itself.
#[tokio::test]
async fn a_late_scrub_and_a_forget_of_the_same_tool_result_both_go_through() {
    use lina_core::memory::forget::{self, Scope, TargetRef};
    const GATE: i64 = 177_306;
    const FACT: &str = "Rowan keeps cobalt coins in the vault.";
    for name in ["scrub_quoted_line", "scrub_quoted_message", "scrub_itself"] {
        let db = support::database(name);
        let own = owner(&db).await;
        let gate = owner(&db).await;
        let turn = seed_turn_for(&own, "beta").await;
        own.batch_execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth) VALUES ('page-cobalt', '*', 'concept', 'Vault', '')",
        )
        .await
        .unwrap();
        let line = async |text: &str| -> i64 {
            let sql = "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, who)
                VALUES ('*', 'page-cobalt', '2026-11-20', 'owner', $1, 'person:owner') RETURNING line_id";
            own.query_one(sql, &[&text]).await.unwrap().get(0)
        };
        let (gone, other) = (line(FACT).await, line("Rowan likes rain.").await);

        // The person's orders come in another conversation of the same agent.
        let conversation = Uuid::new_v4();
        own.execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'beta', 'goal', 'sys')",
            &[&conversation],
        )
        .await
        .unwrap();
        own.batch_execute(&format!(
            "WITH said AS (INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                VALUES (gen_random_uuid(), 'beta', '{conversation}', 'complete', 'test-model', 'medium') RETURNING turn_id)
             INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, speaker, speaker_ref, scope, content, content_sha256, ts)
                SELECT 'beta:fact', 'agent', 'beta', turn_id, 'user', 'owner', 'person:owner', 'agent', '{FACT}', md5('{FACT}'), now() FROM said"
        ))
        .await
        .unwrap();
        let forget = async |target: TargetRef| {
            let asking = Uuid::new_v4();
            own.execute(
                "UPDATE talk.turns SET state = 'complete' WHERE conversation_id = $1",
                &[&conversation],
            )
            .await
            .unwrap();
            own.execute(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES ($1, 'beta', $2, 'running', 'test-model', 'medium')",
                &[&asking, &conversation],
            )
            .await
            .unwrap();
            own.execute(
                "INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, speaker, speaker_ref, scope, content, content_sha256, ts)
                 VALUES ($1, 'agent', 'beta', $2, 'user', 'owner', 'person:owner', 'agent', $3, md5($3), now())",
                &[&asking.to_string(), &asking, &format!("Forget {}", target.display())],
            )
            .await
            .unwrap();
            let store = Store::connect(&db.app_dsn(), 1).await.unwrap();
            let pid: i32 = store
                .shared(async |tx| Ok(tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0)))
                .await
                .unwrap();
            let task = tokio::spawn(async move {
                forget::run(
                    &store,
                    None,
                    &AgentId::new("beta"),
                    asking,
                    &[target],
                    Scope::Item,
                )
                .await
                .map(|out| out.forgotten.len())
                .map_err(|error| format!("{error:?}"))
            });
            (pid, task)
        };
        let until = async |what: &str, sql: String| {
            let deadline = Instant::now() + WAIT;
            while !own.query_one(&sql, &[]).await.unwrap().get::<_, bool>(0) {
                assert!(Instant::now() < deadline, "{name}: {what}");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };

        // Stops the scrub before it locks a row. A forget updates messages too, but from inside a function.
        own.batch_execute(&format!(
            "CREATE FUNCTION public.stop_scrub() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF ltrim(current_query()) LIKE 'UPDATE talk.messages%role = ''tool''%' THEN
                     PERFORM pg_advisory_lock_shared({GATE});
                     PERFORM pg_advisory_unlock_shared({GATE});
                 END IF;
                 RETURN NULL;
             END $$;
             CREATE TRIGGER stop_scrub BEFORE UPDATE ON talk.messages
                 FOR EACH STATEMENT EXECUTE FUNCTION public.stop_scrub();"
        ))
        .await
        .unwrap();
        gate.execute("SELECT pg_advisory_lock($1)", &[&GATE])
            .await
            .unwrap();
        let gate_pid: i32 = gate
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);

        let result = json!({"hits": [
            {"ref": format!("line:{gone}"), "kind": "line", "excerpt": FACT},
            {"ref": "msg:beta:fact", "kind": "msg", "excerpt": FACT}
        ]});
        let late = json!({"type": "message", "id": "t-cobalt", "message": {
            "role": "toolResult", "toolCallId": "s1", "toolName": "search", "isError": false,
            "content": [{"type": "text", "text": result.to_string()}]}});
        let eng = ScriptedEngine::new(
            name,
            json!([
                [
                    {"type": "line", "line": user_line("u1", "search cobalt")},
                    {"type": "line", "line": assistant_line("a1", 100, "Checking vault notes.")},
                    {"type": "tool_call", "id": "s1", "call": "s1", "tool": "search", "arguments": {"query": "cobalt"}},
                    {"type": "wait_tool_result"},
                    {"type": "wait_file", "file": "go"},
                    {"type": "line", "line": late.to_string()},
                    {"type": "wait_frame", "frame": {"type": "hold"}, "file": "hold"},
                    {"type": "held"},
                    {"type": "sleep_forever"}
                ],
                [
                    {"type": "line", "line": assistant_line("a2", 101, "Read again.")},
                    {"type": "settled", "says": 1, "outcome": "completed"}
                ]
            ]),
        );
        let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
        let svc = services(store, eng.dir.join("home"), Arc::new(Disabled));
        let engine = talk::test_engine(eng.script.clone(), eng.dir.join("home"));
        let (tx, _rx) = mpsc::unbounded_channel();
        let running = clone_turn(&turn);
        let running = tokio::spawn(async move {
            talk::test_run_turn(&svc, &engine, running, tx, std::future::pending()).await;
        });
        let delivered = Instant::now() + WAIT;
        while !eng.path("tool-s1.json").exists() {
            assert!(Instant::now() < delivered, "{name}: no tool result");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Any forget between the result and its line makes the core scrub the line's message.
        let (_, first) = forget(TargetRef::Line(other)).await;
        assert_eq!(first.await.unwrap(), Ok(1), "{name}");
        fs::write(eng.path("go"), "").unwrap();
        let scrubbing = "FROM pg_stat_activity WHERE datname = current_database()
            AND ltrim(query) LIKE 'UPDATE talk.messages%role = ''tool''%' AND cardinality(pg_blocking_pids(pid)) > 0";
        until(
            "the late line was not scrubbed",
            format!(
                "SELECT EXISTS (SELECT {scrubbing} AND {gate_pid} = ANY(pg_blocking_pids(pid)))"
            ),
        )
        .await;

        let uid: String = own
            .query_one(
                "SELECT uid FROM talk.messages WHERE turn_id = $1 AND role = 'tool'",
                &[&turn.id],
            )
            .await
            .unwrap()
            .get(0);
        let target = match name {
            "scrub_quoted_line" => TargetRef::Line(gone),
            "scrub_quoted_message" => TargetRef::Message("beta:fact".into()),
            _ => TargetRef::Message(uid.clone()),
        };
        let locker = owner(&db).await;
        locker
            .batch_execute(
                "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))",
            )
            .await
            .unwrap();
        let (pid, second) = forget(target).await;
        until(
            "the forget never waited",
            format!("SELECT cardinality(pg_blocking_pids({pid})) > 0"),
        )
        .await;
        gate.execute("SELECT pg_advisory_unlock($1)", &[&GATE])
            .await
            .unwrap();
        until(
            "the scrub never waited",
            format!(
                "SELECT EXISTS (SELECT {scrubbing} AND NOT {gate_pid} = ANY(pg_blocking_pids(pid)))"
            ),
        )
        .await;
        locker.batch_execute("COMMIT").await.unwrap();

        assert_eq!(second.await.unwrap(), Ok(1), "{name}");
        running.await.unwrap();
        let row = own
            .query_one(
                "SELECT t.state, m.content FROM talk.turns AS t JOIN talk.messages AS m USING (turn_id) WHERE m.uid = $1",
                &[&uid],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, &str>(0), "complete", "{name}");
        assert!(!row.get::<_, &str>(1).contains(FACT), "{name}");
        let lines: i64 = own
            .query_one(
                "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1 AND strpos(line, $2) > 0",
                &[&turn.conversation, &FACT],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(lines, 0, "{name}: the session lines keep the text");
    }
}

#[tokio::test]
async fn a_held_answer_and_a_message_to_the_same_chat_both_go_through() {
    use lina_core::intake::{self, IntakeConfig, IntakeRequest, Source};
    const TEXT: &str = "Please also look at the lemon tree.";
    for (name, message_first) in [("held_end_second", true), ("held_end_first", false)] {
        let db = support::database(name);
        let own = owner(&db).await;
        let turn = seed_turn(&own).await;
        let eng = ScriptedEngine::new(
            name,
            json!([[
                {"type": "line", "line": user_line("u1", "hello")},
                {"type": "line", "line": assistant_line("a1", 100, "Good morning.")},
                {"type": "touch", "file": "held"},
                {"type": "wait_file", "file": "release"},
                {"type": "settled", "says": 1, "outcome": "completed"}
            ]]),
        );
        let boundary = Arc::new(ScriptedBoundary::new(
            vec![CheckOutcome::Pass],
            SafePath::HoldBack,
        ));
        let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
        let svc = services(store.clone(), eng.dir.join("home"), boundary);
        let (running, _stop) = run_turn(&svc, &eng, &turn);
        eng.wait_for("held").await;

        let request = IntakeRequest {
            request_key: Uuid::new_v4().to_string(),
            agent: AGENT.into(),
            source: Source::Owner,
            sender: "owner".into(),
            text: TEXT.into(),
            outside: None,
            reply_to: None,
            thread_key: None,
            is_bot: false,
            kind: None,
            size: None,
        };
        let message = async move {
            intake::receive(&store, &request, &IntakeConfig::default())
                .await
                .map(drop)
                .map_err(|error| format!("{error:?}"))
        };
        let waiting = async |sides: i64| {
            let sql = format!(
                "SELECT count(*) = {sides} FROM pg_locks JOIN pg_database AS d ON d.oid = database
                 WHERE datname = current_database() AND NOT granted AND locktype = 'advisory'
                    AND ((classid::bigint << 32) | objid::bigint) = hashtextextended('public.events', 0)"
            );
            until(&own, &sql, "a side never waited for the events' lock").await;
        };

        // Both queue up behind the events' lock before either gets it.
        let locker = owner(&db).await;
        locker
            .batch_execute(
                "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))",
            )
            .await
            .unwrap();
        let message = if message_first {
            let message = tokio::spawn(message);
            waiting(1).await;
            eng.touch("release");
            message
        } else {
            eng.touch("release");
            waiting(1).await;
            tokio::spawn(message)
        };
        waiting(2).await;
        locker.batch_execute("COMMIT").await.unwrap();

        assert_eq!(message.await.unwrap(), Ok(()), "{name}");
        running.await.unwrap();
        let ended = snapshot(&own, &svc, &turn).await;
        assert_eq!(ended.turn_state, "complete", "{name}");
        assert_eq!(ended.assistant_messages, 1, "{name}");
        let queued: i64 = own
            .query_one(
                "SELECT count(*) FROM talk.turns JOIN talk.messages USING (turn_id)
                 WHERE talk.turns.conversation_id = $1 AND state = 'queued' AND strpos(content, $2) > 0",
                &[&turn.conversation, &TEXT],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(queued, 1, "{name}");
    }
}
