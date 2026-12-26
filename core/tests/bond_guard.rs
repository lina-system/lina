//! Integration tests for `BondReplyBoundary` wiring `memory::bonds` into the #1953 pre-send
//! delivery boundary (lina#179): insults are never stored, retry omits the held mood on the wire,
//! unheld feelings and repeated admissions are held back, and unavailable judges fail closed.

#[allow(dead_code, reason = "standalone test uses a subset of support helpers")]
mod support;

use std::fs;
use std::future::Future;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use chrono::{DateTime, NaiveDate, Utc};
use lina_core::application::affection;
use lina_core::application::context::{Clock, Provider as _};
use lina_core::application::inner_layer::{LiveInner, StoredInner};
use lina_core::memory::bonds::{BondEventInput, EventKind};
use lina_core::memory::inner::{self, InnerSource, NewInnerNote};
use lina_core::model::Magpie;
use lina_core::store::{AgentId, Store, StoreError};
use lina_core::talk::bond_guard::{BondReplyBoundary, InnerStateReader};
use lina_core::talk::presend::{Boundary, CheckOutcome, DraftReply, SafePath, TurnContext};
use lina_core::talk::{self, TestServices, Turn};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

const AGENT: &str = "alpha";
const WAIT: Duration = Duration::from_secs(15);

fn ts(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339).unwrap().to_utc()
}

struct MockInner(Vec<String>);

impl InnerStateReader for MockInner {
    fn admitted_for<'a>(
        &'a self,
        _agent: &'a AgentId,
        _person: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, StoreError>> + Send + 'a>> {
        let out = self.0.clone();
        Box::pin(async move { Ok(out) })
    }
}

#[derive(Clone)]
struct MockJudgeState {
    replies: Arc<Mutex<Vec<(String, String)>>>,
    seen: Arc<Mutex<Vec<Value>>>,
    /// The person has the message `quoted` forgotten while the judge reads the reply.
    forgets: Option<Arc<Client>>,
}

/// The lock every forget takes first (`core/src/memory/forget.rs`).
const FORGET_LOCK: &str = "hashtextextended('talk.forget_quoted_results', 0)";
const FORGET_QUOTED: &str = "UPDATE talk.messages SET forgotten_at = now() WHERE uid = 'quoted'";

async fn mock_chat(
    State(state): State<MockJudgeState>,
    Json(body): Json<Value>,
) -> ([(&'static str, &'static str); 1], String) {
    let input_str = body["messages"][1]["content"].as_str().unwrap_or("{}");
    let parsed: Value = serde_json::from_str(input_str).unwrap_or(Value::Null);
    state.seen.lock().unwrap().push(parsed);
    if let Some(own) = &state.forgets {
        own.execute(FORGET_QUOTED, &[]).await.unwrap();
    }
    let (answer, reason) = {
        let mut q = state.replies.lock().unwrap();
        if q.is_empty() {
            ("ok".to_owned(), "default test ok".to_owned())
        } else {
            q.remove(0)
        }
    };
    let text = json!({ "answer": answer, "reason": reason }).to_string();
    let chunk = json!({
        "id": "chatcmpl-test",
        "object": "chat.completion.chunk",
        "created": 1,
        "model": "test-judge",
        "choices": [{
            "index": 0,
            "delta": { "role": "assistant", "content": text },
            "finish_reason": Value::Null
        }]
    });
    let done = json!({
        "id": "chatcmpl-test",
        "object": "chat.completion.chunk",
        "created": 1,
        "model": "test-judge",
        "choices": [{
            "index": 0,
            "delta": {},
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
    });
    (
        [("content-type", "text/event-stream")],
        format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n"),
    )
}

async fn spawn_mock_judge(replies: Vec<(&str, &str)>) -> (Arc<Magpie>, Arc<Mutex<Vec<Value>>>) {
    spawn_judge(replies, None).await
}

async fn spawn_judge(
    replies: Vec<(&str, &str)>,
    forgets: Option<Client>,
) -> (Arc<Magpie>, Arc<Mutex<Vec<Value>>>) {
    let state = MockJudgeState {
        replies: Arc::new(Mutex::new(
            replies
                .into_iter()
                .map(|(a, r)| (a.to_owned(), r.to_owned()))
                .collect(),
        )),
        seen: Arc::new(Mutex::new(Vec::new())),
        forgets: forgets.map(Arc::new),
    };
    let seen = Arc::clone(&state.seen);
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let magpie = Arc::new(Magpie::new(&format!("http://{addr}/v1"), "test-key").unwrap());
    (magpie, seen)
}

fn fixed_clock(at: DateTime<Utc>) -> Clock {
    Arc::new(move || at)
}

async fn set_judge_model(own: &Client) {
    own.execute(
        r#"INSERT INTO public.settings (rev, by, base, settings, changes)
           VALUES (1, '{"kind": "test"}', 0,
               '{"model_uses": {"judge": {"model": "test-judge", "reasoning_effort": "low"}}}', '[]')"#,
        &[],
    )
    .await
    .unwrap();
}

/// Rough words that leave the agent strongly hurt.
async fn hurt(store: &Store, agent: &AgentId, at: DateTime<Utc>) {
    let mut event = BondEventInput::deriver_reading(
        EventKind::RoughWords,
        "bg-ep-1",
        NaiveDate::from_ymd_opt(2026, 12, 21).unwrap(),
        at,
    );
    event.about_phrase = Some("sharp dismissal during check-in".to_owned());
    event.expected_phrase = Some("calm feedback".to_owned());
    store
        .scoped(agent, async |tx| {
            affection::apply(tx, &event).await.unwrap();
            Ok(())
        })
        .await
        .unwrap();
}

const HELD_LINE: &str = "With beta (familiar): Enjoyed comparing maps.";

/// A note about another agent, which the live request renders as a held line.
async fn friend(own: &Client) {
    own.execute(
        "INSERT INTO memory.friendships (agent_id, peer_agent_id, stance, note)
         VALUES ($1, 'beta', 'familiar', 'Enjoyed comparing maps.')",
        &[&AGENT],
    )
    .await
    .unwrap();
}

/// Runs `turn` through the same provider and guard the server uses.
async fn run_live(
    store: Store,
    gateway: Arc<Magpie>,
    engine: &ScriptedEngine,
    turn: &Turn,
    at: DateTime<Utc>,
) {
    let boundary = Arc::new(BondReplyBoundary::new(
        store.clone(),
        gateway,
        Arc::new(StoredInner(store.clone())),
        fixed_clock(at),
    ));
    let world = Arc::new(LiveInner::new(store.clone(), fixed_clock(at)));
    let services = TestServices::with_world_state(store, engine.dir.join("home"), boundary, world);
    let program = talk::test_engine(engine.script.clone(), engine.dir.join("home"));
    let (tx_frames, _rx_frames) = mpsc::unbounded_channel();
    tokio::time::timeout(
        WAIT,
        talk::test_run_turn(
            &services,
            &program,
            turn.test_clone(),
            tx_frames,
            std::future::pending(),
        ),
    )
    .await
    .unwrap();
}

async fn stored_replies(own: &Client, turn_id: Uuid) -> Vec<String> {
    own.query(
        "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'assistant' ORDER BY message_id",
        &[&turn_id],
    )
    .await
    .unwrap()
    .into_iter()
    .map(|r| r.get(0))
    .collect()
}

struct ScriptedEngine {
    dir: PathBuf,
    script: PathBuf,
}

impl ScriptedEngine {
    fn new(name: &str, replies: &[&str]) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("bond-guard-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home")).unwrap();
        let plan: Vec<String> = replies.iter().map(|s| (*s).to_owned()).collect();
        fs::write(dir.join("plan.json"), serde_json::to_string(&plan).unwrap()).unwrap();
        let script = dir.join("engine.py");
        fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, os, sys

plan_dir = os.path.dirname(os.path.abspath(__file__))
plan = json.load(open(os.path.join(plan_dir, "plan.json")))
count_path = os.path.join(plan_dir, "starts")
attempt = int(open(count_path).read().strip()) if os.path.exists(count_path) else 0
open(count_path, "w").write(str(attempt + 1))

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

send({"type": "hello", "version": 1})
while True:
    raw = sys.stdin.readline()
    if not raw:
        sys.exit(0)
    frame = json.loads(raw)
    if frame.get("type") == "open":
        open(os.path.join(plan_dir, f"open-{attempt}.json"), "w").write(json.dumps(frame))
        break

while True:
    raw = sys.stdin.readline()
    if not raw:
        sys.exit(0)
    frame = json.loads(raw)
    if frame.get("type") == "say":
        notes = frame.get("notes")
        body = f"{notes}\n\n{frame['text']}" if notes else frame["text"]
        send({"type": "line", "line": json.dumps({
            "type": "message",
            "id": f"u-{attempt}",
            "message": {"role": "user", "content": [{"type": "text", "text": body}]}
        })})
        break
    if frame.get("type") == "retry":
        break

text = plan[min(attempt, len(plan) - 1)]
send({"type": "line", "line": json.dumps({
    "type": "message",
    "id": f"a-{attempt}",
    "message": {"role": "assistant", "timestamp": 1700000000000 + attempt, "content": [{"type": "text", "text": text}]}
})})
send({"type": "settled", "says": 1, "outcome": "completed"})
"#,
        )
        .unwrap();
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).unwrap();
        Self { dir, script }
    }

    fn open_prompt(&self, attempt: usize) -> String {
        let raw = fs::read_to_string(self.dir.join(format!("open-{attempt}.json"))).unwrap();
        let frame: Value = serde_json::from_str(&raw).unwrap();
        frame["system_prompt"].as_str().unwrap().to_owned()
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

async fn seed_turn(own: &Client) -> (Turn, Uuid, Uuid) {
    own.execute(
        "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
         VALUES ($1, 'Alpha', 'General', 'Alpha speaks plainly.', 'test-model', 'medium', 'UTC', 4000)
         ON CONFLICT (agent_id) DO NOTHING",
        &[&AGENT],
    )
    .await
    .unwrap();
    let conversation = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
         VALUES ($1, $2, 'app', 'You are Alpha.', '[]'::jsonb)",
        &[&conversation, &AGENT],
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
    let content = "[LINA app] 2026-12-21 00:00 UTC\n\nhello";
    let native = json!({"input": {"client": "web", "parts": [{"type": "text", "text": "hello"}]}});
    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
             role, speaker, scope, content, content_sha256, ts, native)
         VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'agent', $5,
             encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(), $6)",
        &[
            &message,
            &AGENT,
            &conversation.to_string(),
            &turn_id,
            &content,
            &native,
        ],
    )
    .await
    .unwrap();
    (
        Turn::test_new(
            AgentId::new(AGENT),
            conversation,
            turn_id,
            message,
            content.to_owned(),
            false,
        ),
        conversation,
        turn_id,
    )
}

#[tokio::test]
async fn insult_is_never_stored_and_retry_omits_mood_from_open_prompt() {
    let db = support::database("bond_guard_retry");
    let own = owner(&db).await;
    db.world_on();
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let (turn, _conv, turn_id) = seed_turn(&own).await;
    let alpha = AgentId::new(AGENT);
    let at = ts("2026-12-21T00:00:00Z");

    set_judge_model(&own).await;
    hurt(&store, &alpha, at).await;

    let (gateway, seen) =
        spawn_mock_judge(vec![("cruel", "insult"), ("ok", "plain calm reply")]).await;
    let script_engine = ScriptedEngine::new(
        "insult-retry",
        &[
            "Only a fool would ask that again.",
            "Here is the answer you asked for.",
        ],
    );
    run_live(store, gateway, &script_engine, &turn, at).await;

    // Attempt 0 received the held mood; attempt 1 omitted it completely.
    let prompt0 = script_engine.open_prompt(0);
    let prompt1 = script_engine.open_prompt(1);
    assert!(
        prompt0.contains("Current feeling is strongly hurt."),
        "{prompt0}"
    );
    assert!(
        prompt0.contains("sharp dismissal during check-in"),
        "{prompt0}"
    );
    assert!(!prompt1.contains("Current feeling is"), "{prompt1}");
    assert!(
        !prompt1.contains("sharp dismissal during check-in"),
        "{prompt1}"
    );

    // Insult is NEVER stored; only the clean retry reply lands in talk.messages.
    let stored = stored_replies(&own, turn_id).await;
    assert_eq!(stored, vec!["Here is the answer you asked for.".to_owned()]);

    // Judge received mood on attempt 0 and null mood on attempt 1.
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0]["facts"]["mood"]["name"], "hurt");
    assert!(seen[1]["facts"]["mood"].is_null());
}

/// The inner layer shapes the reply it was rendered into, and only a stored reply leaves its receipt.
#[tokio::test]
async fn an_inner_note_leaves_one_receipt_with_the_reply_it_shaped_and_none_otherwise() {
    let at = ts("2026-12-21T00:00:00Z");
    for (name, verdicts, replies, receipts) in [
        ("bond_guard_inner_sent", vec!["ok"], 1, 1),
        ("bond_guard_inner_retry", vec!["cruel", "ok"], 1, 0),
        ("bond_guard_inner_held", vec!["cruel", "cruel"], 0, 0),
    ] {
        let db = support::database(name);
        let own = owner(&db).await;
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let (turn, _conv, turn_id) = seed_turn(&own).await;
        let alpha = AgentId::new(AGENT);
        db.world_on();
        set_judge_model(&own).await;
        let source = own
            .query_one(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
                 VALUES ('earlier', 'agent', $1, 's', 'user', 'owner', 'owner', 'agent', 'Not now.', 'x', now())
                 RETURNING message_id, message_id::text || ':' || xmin::text",
                &[&AGENT],
            )
            .await
            .unwrap();
        let message_id: i64 = source.get(0);
        let note = NewInnerNote {
            person_id: "owner".to_owned(),
            source: InnerSource::Message {
                message_id,
                revision: source.get(1),
            },
            felt: "brushed aside".to_owned(),
            plain_unsaid: "I wanted a minute with you".to_owned(),
            held: "the walk we never planned".to_owned(),
            written_at: Some(at),
        };
        store
            .scoped(&alpha, async |tx| {
                Ok(inner::record(tx, &note).await.unwrap())
            })
            .await
            .unwrap();

        let (gateway, seen) =
            spawn_mock_judge(verdicts.iter().map(|v| (*v, "scripted")).collect()).await;
        let engine = ScriptedEngine::new(name, &["Morning."]);
        run_live(store.clone(), gateway, &engine, &turn, at).await;

        let first = engine.open_prompt(0);
        assert!(
            first.contains("Latest feeling: brushed aside.")
                && first.contains("- the walk we never planned"),
            "{name}: {first}"
        );
        assert!(!first.contains("wanted a minute"), "{name}: {first}");
        if verdicts.len() == 2 {
            let second = engine.open_prompt(1);
            assert!(!second.contains("brushed aside"), "{name}: {second}");
            assert!(!second.contains("never planned"), "{name}: {second}");
        }
        {
            let seen = seen.lock().unwrap();
            assert_eq!(
                seen[0]["facts"]["inner"],
                json!(["brushed aside", "the walk we never planned"]),
                "{name}"
            );
            if verdicts.len() == 2 {
                assert_eq!(seen[1]["facts"]["inner"], json!([]), "{name}");
            }
        }
        assert_eq!(stored_replies(&own, turn_id).await.len(), replies, "{name}");
        let stored = async || -> Vec<(Uuid, Option<i64>)> {
            own.query(
                "SELECT turn_id, source_message_id FROM memory.reads WHERE via = 'inner'",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect()
        };
        assert_eq!(
            stored().await,
            vec![(turn_id, Some(message_id)); receipts],
            "{name}"
        );

        // The note outlives its message, and forgetting the message takes the receipt that rests on it.
        let world = LiveInner::new(store.clone(), fixed_clock(at));
        own.execute(
            "UPDATE talk.messages SET native = '{\"seen\": true}' WHERE message_id = $1",
            &[&message_id],
        )
        .await
        .unwrap();
        let kept = world.snapshot(&alpha).await.unwrap();
        let kept = kept.private_feeling.unwrap().inner_text;
        assert!(kept.is_some(), "{name}");
        own.execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&message_id],
        )
        .await
        .unwrap();
        let gone = world.snapshot(&alpha).await.unwrap();
        assert_eq!(gone.private_feeling.unwrap().inner_text, kept, "{name}");
        assert!(stored().await.is_empty(), "{name}");
    }
}

/// A message forgotten after the request was written leaves none of its words in a receipt. When the forget ends while the
/// reply is checked, the reply is written again without the note and leaves no receipt. When it is still open then, the
/// reply waits for it, and the receipt gets what the note has left.
#[tokio::test]
async fn a_receipt_holds_no_words_of_a_message_forgotten_while_the_reply_was_checked() {
    let at = ts("2026-12-21T00:00:00Z");
    const HELD: &str = "you ruined the whole plan by accident";
    let part = ("stung again", HELD, "stung again\nby accident");
    // What is left ends in full stops that stood inside the line that was sent.
    let dots = ("so tired... you ruined the whole plan", "", "so tired");
    // The held line is gone, and the feeling does not stand for it too.
    let gone = ("ruined", "you ruined the whole plan", "ruined");
    for (name, on_message, while_judged, (felt, held, receipt)) in [
        ("bond_guard_forgot_timer", false, true, part),
        ("bond_guard_forgot_live_source", true, true, part),
        ("bond_guard_forgot_still_open", false, false, part),
        ("bond_guard_forgot_open_live_source", true, false, part),
        ("bond_guard_forgot_full_stops", false, false, dots),
        ("bond_guard_forgot_held_line", false, false, gone),
    ] {
        let db = support::database(name);
        let own = owner(&db).await;
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let (turn, _conv, turn_id) = seed_turn(&own).await;
        db.world_on();
        set_judge_model(&own).await;
        let rows = own
            .query(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
                 VALUES ('source', 'agent', $1, 's', 'user', 'owner', 'owner', 'agent', 'Not now.', 'x', now()),
                     ('quoted', 'agent', $1, 's', 'user', 'owner', 'owner', 'agent', 'You ruined the whole plan.', 'y', now())
                 RETURNING message_id, message_id::text || ':' || xmin::text",
                &[&AGENT],
            )
            .await
            .unwrap();
        let source = if on_message {
            InnerSource::Message {
                message_id: rows[0].get(0),
                revision: rows[0].get(1),
            }
        } else {
            InnerSource::Timer("bg-night".to_owned())
        };
        let note = NewInnerNote {
            person_id: "owner".to_owned(),
            source,
            felt: felt.to_owned(),
            plain_unsaid: "I tried my best".to_owned(),
            held: held.to_owned(),
            written_at: Some(at),
        };
        store
            .scoped(&AgentId::new(AGENT), async |tx| {
                Ok(inner::record(tx, &note).await.unwrap())
            })
            .await
            .unwrap();

        let forgetter = owner(&db).await;
        let engine = ScriptedEngine::new(name, &["Morning."]);
        if while_judged {
            let (gateway, _) = spawn_judge(vec![("ok", "scripted")], Some(forgetter)).await;
            run_live(store, gateway, &engine, &turn, at).await;
        } else {
            forgetter
                .batch_execute(&format!(
                    "BEGIN; SELECT pg_advisory_xact_lock({FORGET_LOCK}); {FORGET_QUOTED};"
                ))
                .await
                .unwrap();
            let (gateway, asked) = spawn_mock_judge(vec![("ok", "scripted")]).await;
            let pid = forgetter.query_one("SELECT pg_backend_pid()", &[]).await;
            let pid: i32 = pid.unwrap().get(0);
            // The forget ends once the checked reply waits for it, or once the turn is over because nothing waited.
            let waits = format!(
                "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE {pid} = ANY(pg_blocking_pids(pid))),
                     EXISTS (SELECT FROM talk.turns WHERE state NOT IN ('queued', 'running'))"
            );
            let commit = async {
                loop {
                    let checked = !asked.lock().unwrap().is_empty();
                    let row = own.query_one(&waits, &[]).await.unwrap();
                    if row.get(1) || (checked && row.get(0)) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                forgetter.batch_execute("COMMIT").await.unwrap();
            };
            tokio::time::timeout(WAIT, async {
                tokio::join!(run_live(store, gateway, &engine, &turn, at), commit)
            })
            .await
            .unwrap();
        }

        let prompt = engine.open_prompt(0);
        assert!(
            prompt.contains(felt) && prompt.contains(held),
            "{name}: {prompt}"
        );
        assert_eq!(stored_replies(&own, turn_id).await, ["Morning."], "{name}");
        let receipts: Vec<String> = own
            .query("SELECT words FROM memory.reads WHERE via = 'inner'", &[])
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        let written_again = engine.dir.join("open-1.json").exists();
        assert_eq!(written_again, while_judged, "{name}");
        if while_judged {
            let prompt = engine.open_prompt(1);
            assert!(!prompt.contains("stung again"), "{name}: {prompt}");
            assert!(!prompt.contains("by accident"), "{name}: {prompt}");
            assert!(receipts.is_empty(), "{name}: {receipts:?}");
        } else {
            assert_eq!(receipts, [receipt], "{name}");
        }
    }
}

/// An edit holds its message row while it asks for the events lock. A reply that waits for that row to store its receipt
/// must not hold the events lock yet (`0427_world_switch.sql`), or neither would ever go on.
#[tokio::test]
async fn a_reply_waits_for_its_notes_message_before_it_takes_the_events_lock() {
    let at = ts("2026-12-21T00:00:00Z");
    let name = "bond_guard_edit_first";
    let db = support::database(name);
    let own = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let (turn, _conv, turn_id) = seed_turn(&own).await;
    db.world_on();
    set_judge_model(&own).await;
    let row = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ('source', 'agent', $1, 's', 'user', 'owner', 'owner', 'agent', 'Not now.', 'x', now())
             RETURNING message_id, message_id::text || ':' || xmin::text",
            &[&AGENT],
        )
        .await
        .unwrap();
    let note = NewInnerNote {
        person_id: "owner".to_owned(),
        source: InnerSource::Message {
            message_id: row.get(0),
            revision: row.get(1),
        },
        felt: "stung again".to_owned(),
        plain_unsaid: "I tried my best".to_owned(),
        held: String::new(),
        written_at: Some(at),
    };
    store
        .scoped(&AgentId::new(AGENT), async |tx| {
            Ok(inner::record(tx, &note).await.unwrap())
        })
        .await
        .unwrap();

    let editor = owner(&db).await;
    let pid = editor.query_one("SELECT pg_backend_pid()", &[]).await;
    let pid: i32 = pid.unwrap().get(0);
    editor
        .batch_execute("BEGIN; SELECT FROM talk.messages WHERE uid = 'source' FOR UPDATE")
        .await
        .unwrap();
    let engine = ScriptedEngine::new(name, &["Morning."]);
    let (gateway, _) = spawn_mock_judge(vec![("ok", "scripted")]).await;
    let edit = async {
        let waits =
            "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))";
        while !own
            .query_one(waits, &[&pid])
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::task::yield_now().await;
        }
        let events = "SELECT pg_try_advisory_xact_lock(hashtextextended('public.events', 0))";
        let free: bool = editor.query_one(events, &[]).await.unwrap().get(0);
        editor.batch_execute("COMMIT").await.unwrap();
        free
    };
    let ((), free) = tokio::time::timeout(WAIT, async {
        tokio::join!(run_live(store, gateway, &engine, &turn, at), edit)
    })
    .await
    .unwrap();
    assert!(free, "the reply held the events lock while it waited");
    assert_eq!(stored_replies(&own, turn_id).await, ["Morning."]);
    let receipts = "SELECT count(*) FROM memory.reads WHERE via = 'inner'";
    let receipts: i64 = own.query_one(receipts, &[]).await.unwrap().get(0);
    assert_eq!(receipts, 1);
}

/// With World off, or with no judge to check the reply, the turn streams as before and carries none of it.
#[tokio::test]
async fn feeling_reaches_a_turn_only_while_world_is_on_and_a_judge_is_set() {
    let at = ts("2026-12-21T00:00:00Z");
    for (name, world_on, judge) in [
        ("bond_guard_world_off", false, true),
        ("bond_guard_no_judge", true, false),
    ] {
        let db = support::database(name);
        let own = owner(&db).await;
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let (turn, _conv, turn_id) = seed_turn(&own).await;
        db.world_on();
        if judge {
            set_judge_model(&own).await;
        }
        hurt(&store, &AgentId::new(AGENT), at).await;
        let note = NewInnerNote {
            person_id: "owner".to_owned(),
            source: InnerSource::Timer("bg-night".to_owned()),
            felt: "brushed aside".to_owned(),
            plain_unsaid: "I wanted a minute with you".to_owned(),
            held: "the walk we never planned".to_owned(),
            written_at: Some(at),
        };
        store
            .scoped(&AgentId::new(AGENT), async |tx| {
                Ok(inner::record(tx, &note).await.unwrap())
            })
            .await
            .unwrap();
        if !world_on {
            own.execute("SELECT world.set_enabled(false, now())", &[])
                .await
                .unwrap();
        }
        let (gateway, seen) = spawn_mock_judge(Vec::new()).await;
        let engine = ScriptedEngine::new(name, &["Good morning."]);
        run_live(store, gateway, &engine, &turn, at).await;

        let prompt = engine.open_prompt(0);
        assert!(!prompt.contains("Private state"), "{name}: {prompt}");
        assert!(!prompt.contains("sharp dismissal"), "{name}: {prompt}");
        assert!(!prompt.contains("brushed aside"), "{name}: {prompt}");
        assert!(!prompt.contains("never planned"), "{name}: {prompt}");
        assert_eq!(
            stored_replies(&own, turn_id).await,
            ["Good morning."],
            "{name}"
        );
        let receipts: i64 = own
            .query_one("SELECT count(*) FROM memory.reads WHERE via = 'inner'", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(receipts, 0, "{name}");
        assert!(seen.lock().unwrap().is_empty(), "{name}");
    }
}

/// With World on, a reply that is only talk is held back when the judge faults it twice or gives no answer (lina#179).
#[tokio::test]
async fn a_social_reply_is_held_back_when_the_judge_faults_it_twice_or_does_not_answer() {
    let at = ts("2026-12-21T00:00:00Z");
    for (name, answers, attempts) in [
        ("bond_guard_faulted_twice", true, 2),
        ("bond_guard_no_answer", false, 1),
    ] {
        let db = support::database(name);
        let own = owner(&db).await;
        db.world_on();
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let (turn, _conv, turn_id) = seed_turn(&own).await;
        set_judge_model(&own).await;
        hurt(&store, &AgentId::new(AGENT), at).await;
        let (judge, seen) =
            spawn_mock_judge(vec![("cruel", "insult"), ("cruel", "insult again")]).await;
        let gateway = if answers {
            judge
        } else {
            Arc::new(Magpie::new("http://127.0.0.1:9/v1", "test-key").unwrap())
        };
        let engine = ScriptedEngine::new(name, &["You fool.", "Still a fool."]);
        run_live(store, gateway, &engine, &turn, at).await;

        assert_eq!(stored_replies(&own, turn_id).await, [""; 0], "{name}");
        assert_eq!(seen.lock().unwrap().len(), if answers { 2 } else { 0 });
        let opened = (0..3)
            .filter(|n| engine.dir.join(format!("open-{n}.json")).exists())
            .count();
        assert_eq!(opened, attempts, "{name}");
    }
}

/// A turn the core opens for what the last one left owed speaks to the person too: its reply is checked, and its request
/// still carries nothing private.
#[tokio::test]
async fn a_cruel_reply_in_an_extra_turn_is_never_stored() {
    let at = ts("2026-12-21T00:00:00Z");
    for (name, awaiting) in [
        ("bond_guard_extra_messages", json!({})),
        ("bond_guard_extra_rest", json!({"rest": true})),
    ] {
        let db = support::database(name);
        let own = owner(&db).await;
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let (turn, _conv, turn_id) = seed_turn(&own).await;
        own.execute(
            "UPDATE talk.messages SET speaker = 'gateway', native = $2 WHERE turn_id = $1",
            &[&turn_id, &json!({"awaiting": awaiting})],
        )
        .await
        .unwrap();
        db.world_on();
        set_judge_model(&own).await;
        hurt(&store, &AgentId::new(AGENT), at).await;
        friend(&own).await;
        let (gateway, seen) =
            spawn_mock_judge(vec![("cruel", "insult"), ("cruel", "insult again")]).await;
        let engine = ScriptedEngine::new(
            name,
            &["Only a fool would ask that.", "Still a foolish question."],
        );
        run_live(store, gateway, &engine, &turn, at).await;

        assert_eq!(stored_replies(&own, turn_id).await, [""; 0], "{name}");
        for attempt in 0..2 {
            let prompt = engine.open_prompt(attempt);
            for private in ["Private state", "sharp dismissal", HELD_LINE] {
                assert!(!prompt.contains(private), "{name}: {prompt}");
            }
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "{name}");
        assert_eq!(
            seen[0]["facts"]["inner"],
            json!([]),
            "{name} rendered no held line"
        );
    }
}

#[tokio::test]
async fn the_guard_is_told_the_held_lines_the_request_carried() {
    let db = support::database("bond_guard_held_lines");
    let own = owner(&db).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let (turn, _conv, turn_id) = seed_turn(&own).await;
    let at = ts("2026-12-21T00:00:00Z");
    db.world_on();
    set_judge_model(&own).await;
    friend(&own).await;
    let (gateway, seen) = spawn_mock_judge(vec![("unheld", "first"), ("ok", "second")]).await;
    let engine = ScriptedEngine::new("held-lines", &["Beta was good company.", "Good morning."]);
    run_live(store, gateway, &engine, &turn, at).await;

    assert_eq!(stored_replies(&own, turn_id).await, ["Good morning."]);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for (attempt, asked) in seen.iter().enumerate() {
        assert!(
            engine
                .open_prompt(attempt)
                .contains(&format!("Held:\n- {HELD_LINE}"))
        );
        assert_eq!(asked["facts"]["inner"], json!([HELD_LINE]));
    }
}

#[tokio::test]
async fn unheld_upset_repeated_admission_and_unavailable_judge_are_held_back() {
    let db = support::database("bond_guard_unheld");
    let own = owner(&db).await;
    db.world_on();
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let (_turn, conv, turn_id) = seed_turn(&own).await;
    let at = ts("2026-12-21T00:00:00Z");
    set_judge_model(&own).await;

    // 1. With no mood held, unheld upset triggers Retry on attempt 0 and HoldBack on attempt 1.
    let (judge, seen) = spawn_mock_judge(vec![
        ("unheld", "upset with no mood held"),
        ("unheld", "repeated admission"),
    ])
    .await;
    let boundary = BondReplyBoundary::new(
        store.clone(),
        judge,
        Arc::new(MockInner(vec!["wished you had asked first".to_owned()])),
        fixed_clock(at),
    );

    let ctx0 = TurnContext {
        agent: AgentId::new(AGENT),
        conversation: conv,
        turn_id,
        message: "msg".to_owned(),
        routine: false,
        owner_talk: true,
        checked: true,
        held_lines: Vec::new(),
        attempt: 0,
    };
    let protected_ctx = TurnContext {
        checked: false,
        ..ctx0.clone()
    };
    assert!(boundary.needs_check(&ctx0).await);
    assert!(!boundary.needs_check(&protected_ctx).await);
    let draft = DraftReply {
        messages: vec!["Fine, since what I think does not matter.".to_owned()],
    };
    assert_eq!(boundary.check(&ctx0, &draft).await, CheckOutcome::Retry);

    let ctx1 = TurnContext {
        attempt: 1,
        ..ctx0.clone()
    };
    let draft_admitted = DraftReply {
        messages: vec!["As I already said, I wished you had asked first.".to_owned()],
    };
    assert_eq!(
        boundary.check(&ctx1, &draft_admitted).await,
        CheckOutcome::SafePath(SafePath::HoldBack)
    );
    {
        let seen = seen.lock().unwrap();
        assert!(seen[0]["facts"]["mood"].is_null());
        assert_eq!(
            seen[1]["facts"]["admitted"][0],
            "wished you had asked first"
        );
    }

    // 2. An unreachable judge never streams unchecked even though the fixed default is "ok".
    let unreachable = Arc::new(Magpie::new("http://127.0.0.1:9/v1", "test-key").unwrap());
    let fail_closed = BondReplyBoundary::new(
        store,
        unreachable,
        Arc::new(MockInner(Vec::new())),
        fixed_clock(at),
    );
    assert_eq!(
        fail_closed.check(&ctx0, &draft).await,
        CheckOutcome::Unavailable
    );
    assert_eq!(fail_closed.unavailable(&ctx0), SafePath::HoldBack);
}
