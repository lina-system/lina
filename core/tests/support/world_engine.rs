//! A scripted engine for turns with World state: it asks for the tool calls of a plan, answers with the plan's words and
//! keeps every frame the core sent it, so a test reads the actual model request. A turn the core opens again on a
//! fresh engine goes on after the calls its replayed lines already hold, as a model would.

use std::fs;
use std::future::pending;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use lina_core::store::AgentId;
use lina_core::talk::{self, TestServices, Turn};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

use crate::support::Database;

pub fn now() -> DateTime<Utc> {
    SystemTime::now().into()
}

const WAIT: Duration = Duration::from_secs(60);

const PROGRAM: &str = r##"
import json, os, select, socket, subprocess, sys

here = sys.argv[1]
plan = json.load(open(os.path.join(here, "plan.json")))
attempt = len([name for name in os.listdir(here) if name.startswith("seen-")])
seen = open(os.path.join(here, f"seen-{attempt}.jsonl"), "w")
results = open(os.path.join(here, "results.jsonl"), "a")
held = False
# A process of the engine's shell is alive, which puts a soft hold off.
lingers = False
says = 0
# The session holds a message of the assistant.
spoke = False
unread = b""

def waiting():
    return b"\n" in unread or bool(select.select([0], [], [], 0.05)[0])

# Read by hand: a buffered reader would hide a frame that `waiting` asks about.
def readline():
    global unread
    while b"\n" not in unread:
        more = os.read(0, 65536)
        if not more:
            return b""
        unread += more
    raw, unread = unread.split(b"\n", 1)
    return raw + b"\n"

def send(frame):
    sys.stdout.write(json.dumps(frame) + "\n")
    sys.stdout.flush()

def drain():
    while readline():
        pass
    leave()

# As the real engine: closing its input is a normal end, which it records in the session.
def leave():
    if spoke:
        data = {"reason": "dispose", "kind": "normal", "recordedAt": "2026-01-01T00:00:00.000Z"}
        send({"type": "line", "line": json.dumps(
            {"type": "custom", "id": f"exit-{attempt}", "customType": "session_exit", "data": data})})
    sys.exit(0)

def receive():
    global held, says
    raw = readline()
    if not raw:
        leave()
    seen.write(raw.decode())
    seen.flush()
    frame = json.loads(raw)
    if frame["type"] == "stop":
        send({"type": "settled", "says": 1, "outcome": "stopped"})
        drain()
    if frame["type"] == "hold":
        held = True
    # The core waits until each message it sent, also one into the running turn, is settled.
    if frame["type"] in ("say", "retry"):
        says += 1
    return frame

def line(name, message):
    global spoke
    spoke = spoke or message["role"] == "assistant"
    send({"type": "line", "line": json.dumps({"type": "message", "id": f"{name}-{attempt}", "message": message})})

def text(words):
    return [{"type": "text", "text": words}]

send({"type": "hello", "version": 1})
done = set()
# The replayed session ends with a whole reply, or with an engine's normal end.
replied = exited = False
while True:
    frame = receive()
    if frame["type"] == "line":
        entry = json.loads(frame["line"])
        message = entry.get("message") or {}
        exited = entry.get("customType") == "session_exit" or (exited and not message)
        spoke = spoke or message.get("role") == "assistant"
        if message:
            parts = message.get("content")
            calls = isinstance(parts, list) and any(p.get("type") == "toolCall" for p in parts)
            replied = message.get("role") == "assistant" and not calls
        if message.get("role") == "toolResult":
            done.add(message["toolCallId"].rsplit("_", 1)[0])
    if frame["type"] == "open":
        break
while True:
    frame = receive()
    if frame["type"] == "say":
        notes = frame.get("notes")
        line("user", {"role": "user", "content": text(f"{notes}\n\n{frame['text']}" if notes else frame["text"])})
    # As the real engine: there is nothing to run again after a whole reply or a normal end.
    if frame["type"] == "retry" and (replied or exited):
        while waiting():
            receive()
        send({"type": "settled", "says": says, "outcome": "failed",
              "error": {"message": "there is no failed turn to run again", "model_call": False}})
        drain()
    if frame["type"] in ("say", "retry"):
        break

# Gets `frame` answered, so what was sent before it has been read as far as whoever answers it.
def answered(frame, answer):
    send(frame)
    while True:
        reply = receive()
        if reply["type"] == answer and reply["id"] == frame["id"]:
            return

def called(n, step, frame, answer, result):
    call = frame["call"]
    line(f"asked-{n}", {"role": "assistant", "timestamp": stamp(n), "content": [
        {"type": "toolCall", "id": call, "name": step["tool"], "arguments": step["arguments"]}]})
    send(frame)
    while True:
        reply = receive()
        if reply["type"] == answer and reply["id"] == frame["id"]:
            break
    # The tool runs until the core ends the engine.
    if step.get("cut_off") and not attempt:
        with socket.create_connection(("127.0.0.1", plan["port"])):
            while True:
                receive()
    # The tool runs until the core asks for the pause, which it must wait for.
    if step.get("until_held") and not attempt:
        with socket.create_connection(("127.0.0.1", plan["port"])):
            while not held:
                receive()
    kept, words, failed = result(reply)
    results.write(json.dumps({"n": n, "tool": step["tool"], **kept}) + "\n")
    results.flush()
    if not step.get("late"):
        returned(n, step, call, words, failed)
    if held and not lingers:
        send({"type": "held"})
        drain()

def returned(n, step, call, words, failed):
    line(f"result-{n}", {"role": "toolResult", "toolCallId": call, "toolName": step["tool"],
                         "content": text(words), "isError": failed})

def stamp(n):
    return plan["stamp"] + attempt * 100 + n

for n, step in enumerate(plan["steps"]):
    name = f"step_{plan['stamp'] + n}"
    if name in done:
        continue
    call = f"{name}_{attempt}"
    # The result of a late call comes from the engine that starts over, for the call the first one made.
    if step.get("late") and attempt:
        returned(n, step, f"{name}_0", "Done.", False)
        continue
    if step["do"] == "calls":
        # Several calls of one answer, with its words, as a model makes them in one step.
        if f"{name}.0" in done:
            continue
        calls = [(f"{name}.{i}_{attempt}", made) for i, made in enumerate(step["calls"])]
        send({"type": "piece", "answer": str(stamp(n)), "text": step["words"]})
        line(f"asked-{n}", {"role": "assistant", "timestamp": stamp(n), "content": text(step["words"]) + [
            {"type": "toolCall", "id": call, "name": made["tool"], "arguments": made["arguments"]} for call, made in calls]})
        for call, made in calls:
            send({"type": "tool_call", "id": call, "call": call, "tool": made["tool"], "arguments": made["arguments"]})
        answers = {}
        while len(answers) < len(calls):
            reply = receive()
            if reply["type"] == "tool_result":
                answers[reply["id"]] = reply
        for i, (call, made) in enumerate(calls):
            returned(f"{n}-{i}", made, call, answers[call]["text"], answers[call]["is_error"])
        if held:
            send({"type": "held"})
            drain()
    elif step["do"] == "call":
        called(n, step, {"type": "tool_call", "id": f"c{n}", "call": call, "tool": step["tool"],
                         "arguments": step["arguments"]}, "tool_result",
               lambda reply: ({"text": reply["text"], "is_error": reply["is_error"]}, reply["text"], reply["is_error"]))
    elif step["do"] == "ask":
        frame = {"type": "ask", "id": f"a{n}", "call": call, "tool": step["tool"], "arguments": step["arguments"],
                 "tier": step["tier"]}
        if "targets" in step:
            frame["targets"] = step["targets"]
        called(n, step, frame, "verdict",
               lambda reply: ({"verdict": reply["verdict"], "reason": reply.get("reason")},
                              reply.get("reason") or "It ran.", reply["verdict"] == "block"))
    elif step["do"] == "leave":
        # What a command of the engine's shell leaves running, as with `setsid`.
        if not attempt:
            none = subprocess.DEVNULL
            # A command line no other process has: no other live plan has this port.
            command = ["sleep", f"120.{plan['port']}"]
            left = subprocess.Popen(command, stdin=none, stdout=none, stderr=none, start_new_session=True)
            with open(os.path.join(here, "left"), "w") as pid:
                pid.write(" ".join([str(left.pid), *command]))
    elif step["do"] == "linger":
        lingers = attempt == 0
    elif step["do"] == "read":
        line(f"asked-{n}", {"role": "assistant", "timestamp": stamp(n), "content": [
            {"type": "toolCall", "id": call, "name": "read", "arguments": {"path": step["source"]}}]})
        send({"type": "read", "tool": "read", "call": call, "kind": "web_page", "source": step["source"],
              "text": step["text"]})
        line(f"result-{n}", {"role": "toolResult", "toolCallId": call, "toolName": "read",
                             "content": text(step["text"]), "isError": False})
    elif step["do"] == "read_failed":
        line(f"asked-{n}", {"role": "assistant", "timestamp": stamp(n), "content": [
            {"type": "toolCall", "id": call, "name": "read", "arguments": {"path": step["source"]}}]})
        send({"type": "read_failed", "tool": "read", "call": call, "source": step["source"], "code": "server_error",
              "status": 503})
        line(f"result-{n}", {"role": "toolResult", "toolCallId": call, "toolName": "read",
                             "content": text("HTTP 503"), "isError": False})
    elif step["do"] == "meet":
        if step.get("once") and attempt:
            continue
        # The core counts a call after it has kept every line before it and what came with them, so a turn that is cut
        # here is cut at the same place in every run. An early meeting is sure only that the lines left the engine.
        if step.get("early"):
            answered({"type": "mask", "id": f"m{n}", "texts": []}, "masked")
        else:
            answered({"type": "unasked", "id": f"m{n}", "call": call, "tool": "meet", "arguments": {"call": call}}, "counted")
        # The test holds the other end: it knows the turn is here, and one byte lets it go on.
        with socket.create_connection(("127.0.0.1", plan["port"])) as test:
            while not select.select([test], [], [], 0)[0]:
                if waiting():
                    receive()
            if not test.recv(1):
                drain()
    elif step["do"] == "say":
        if step.get("once") and attempt:
            continue
        words = step.get("again", step["text"]) if attempt else step["text"]
        send({"type": "piece", "answer": str(stamp(n)), "text": words})
        line(f"answer-{n}", {"role": "assistant", "timestamp": stamp(n), "content": text(words)})
    elif step["do"] == "fail":
        send({"type": "settled", "says": 1, "outcome": "failed",
              "error": {"message": "the model refused the request", "status": 401, "model_call": True}})
        drain()
send({"type": "settled", "says": says, "outcome": "completed"})
drain()
"##;

/// How a played turn ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Completed,
    /// The person stops it after its steps.
    Stopped,
    /// The core goes away after its steps. The caller runs the recovery of the next start.
    Restarted,
    /// The model refuses after its steps.
    Failed,
}

pub struct Engine {
    dir: PathBuf,
}

/// What the engine saw of one turn.
pub struct Played {
    /// The core's frames, one list for each engine it opened.
    pub frames: Vec<Vec<Value>>,
    /// The answer to each tool call and ask, the last one when a call was made again.
    pub results: Vec<Value>,
}

impl Played {
    fn open(frames: &[Value]) -> &Value {
        frames.iter().find(|f| f["type"] == "open").unwrap()
    }

    pub fn last_open(&self) -> &Value {
        Self::open(self.frames.last().unwrap())
    }

    /// The system prompt of each model session the core opened for the turn, in order.
    pub fn prompts(&self) -> Vec<&str> {
        self.frames
            .iter()
            .map(|frames| Self::open(frames)["system_prompt"].as_str().unwrap())
            .collect()
    }

    /// Every byte the core sent: the prompt, the replayed lines, the person's words and the notes on them.
    pub fn everything(&self) -> String {
        serde_json::to_string(&self.frames).unwrap()
    }
}

impl Engine {
    fn folder(label: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("world-engine")
            .join(label);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// An empty engine home for one agent.
    pub fn home(label: &str) -> PathBuf {
        Self::folder(&format!("home-{label}"))
    }

    pub fn new(label: &str, steps: &[Value], port: u16) -> Self {
        let dir = Self::folder(label);
        // Calls and answers of a conversation have ids of their own in every turn.
        let stamp = now().timestamp_millis();
        let plan = json!({"steps": steps, "port": port, "stamp": stamp});
        fs::write(dir.join("plan.json"), plan.to_string()).unwrap();
        fs::write(dir.join("engine.py"), PROGRAM).unwrap();
        let start = format!(
            "#!/bin/sh\nexec python3 '{0}/engine.py' '{0}'\n",
            dir.display()
        );
        fs::write(dir.join("engine.sh"), start).unwrap();
        fs::set_permissions(dir.join("engine.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        Self { dir }
    }

    pub fn program(&self) -> PathBuf {
        self.dir.join("engine.sh")
    }

    /// The process id and the command line a `leave` step wrote.
    pub fn left(&self) -> (String, String) {
        let left = fs::read_to_string(self.dir.join("left")).unwrap();
        let (pid, command) = left.split_once(' ').unwrap();
        (pid.to_owned(), command.to_owned())
    }

    pub fn played(&self) -> Played {
        let lines = |path: PathBuf| -> Vec<Value> {
            let text = fs::read_to_string(path).unwrap_or_default();
            text.lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        };
        let frames = (0..)
            .map(|n| self.dir.join(format!("seen-{n}.jsonl")))
            .take_while(|path| path.exists())
            .map(lines)
            .filter(|frames| frames.iter().any(|f| f["type"] == "open"))
            .collect();
        let mut results: Vec<Value> = Vec::new();
        for result in lines(self.dir.join("results.jsonl")) {
            results.retain(|r| r["n"] != result["n"]);
            results.push(result);
        }
        Played { frames, results }
    }
}

/// The test's side of a plan's `meet` step.
pub struct Meeting(TcpListener);

impl Meeting {
    pub async fn open() -> (Self, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        (Self(listener), port)
    }

    /// Resolves once the engine is at the step. Dropping the result ends the engine; `go` lets it go on.
    pub async fn arrived(&self) -> Arrived {
        let accepted = tokio::time::timeout(WAIT, self.0.accept()).await;
        Arrived(accepted.expect("the engine reached its meeting").unwrap().0)
    }
}

pub struct Arrived(TcpStream);

impl Arrived {
    pub async fn go(mut self) {
        self.0.write_all(b"g").await.unwrap();
    }
}

/// Runs `turn` on an engine that takes `steps` and then ends as `end` says.
pub async fn play(
    services: &TestServices,
    label: &str,
    turn: &Turn,
    steps: &[Value],
    end: End,
) -> Played {
    let (meeting, port) = Meeting::open().await;
    let mut steps = steps.to_vec();
    match end {
        End::Completed => {}
        End::Failed => steps.push(json!({"do": "fail"})),
        End::Stopped | End::Restarted => steps.push(json!({"do": "meet"})),
    }
    let engine = Engine::new(label, &steps, port);
    let runs = talk::test_engine(engine.program(), Engine::home(&format!("engine-{label}")));
    let (frames, _kept) = mpsc::unbounded_channel();
    let whole = async {
        match end {
            End::Completed | End::Failed => {
                talk::test_run_turn(services, &runs, turn.clone(), frames, pending()).await;
            }
            End::Stopped => {
                let (stop, stopped) = oneshot::channel();
                let running = talk::test_run_turn(services, &runs, turn.clone(), frames, async {
                    let _ = stopped.await;
                });
                let person = async {
                    let here = meeting.arrived().await;
                    stop.send(()).unwrap();
                    here
                };
                let ((), _here) = tokio::join!(running, person);
            }
            End::Restarted => {
                // Dropping the turn's future is what a core that goes away leaves of it.
                tokio::select! {
                    () = talk::test_run_turn(services, &runs, turn.clone(), frames, pending()) => {
                        panic!("the turn ended before the restart")
                    }
                    _here = meeting.arrived() => {}
                }
            }
        }
    };
    tokio::time::timeout(WAIT, whole)
        .await
        .expect("the turn ends in time");
    engine.played()
}

pub async fn owner(db: &Database) -> Client {
    let (client, connection) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

pub async fn seed_agent(own: &Client, agent: &str) {
    own.execute(
        "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
         VALUES ($1, $1, 'General', 'Speaks plainly.', 'test-model', 'medium', 'UTC', 32000)",
        &[&agent],
    )
    .await
    .unwrap();
}

/// A queued turn that the person's `words` opened, in `conversation` or a new one.
pub async fn seed_turn(
    own: &Client,
    agent: &str,
    conversation: Option<Uuid>,
    words: &str,
    native: Option<Value>,
) -> Turn {
    let conversation = match conversation {
        Some(id) => id,
        None => {
            let sql = "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
                VALUES (gen_random_uuid(), $1, 'app', 'You speak for this agent.', '[]') RETURNING conversation_id";
            own.query_one(sql, &[&agent]).await.unwrap().get(0)
        }
    };
    let id = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, $2, $3, 'queued', 'test-model', 'medium')",
        &[&id, &agent, &conversation],
    )
    .await
    .unwrap();
    let uid = format!("agent:{agent}:{}", id.simple());
    let content = format!("[LINA app] 2026-12-21 00:00 UTC\n\n{words}");
    let mut sent = json!({"input": {"client": "web", "parts": [{"type": "text", "text": words}]}});
    if let Some(Value::Object(native)) = native {
        sent.as_object_mut().unwrap().extend(native);
    }
    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope,
             content, content_sha256, ts, native)
         VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'agent', $5,
             encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(), $6)",
        &[&uid, &agent, &conversation.to_string(), &id, &content, &sent],
    )
    .await
    .unwrap();
    Turn::test_new(AgentId::new(agent), conversation, id, uid, content, false)
}
