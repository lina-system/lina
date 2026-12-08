//! Questions to the person through the app (lina#1093): a probe call that asks for approval or for an answer, through
//! the real binary against a test store and a mock magpie, every streamed frame validated against `AgentTalkEvent` of
//! docs/api/talk-client.yaml; and once in process, so tokio's clock can be paused while a question waits.

use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "every core of these tests offers the probe")]
mod server;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lina_core::store::{AgentId, Store};
use magpie::{Magpie, Reply};
use serde_json::{Value, json};
use server::{Core, KEY, TOKEN};
use support::Database;
use tokio::net::TcpListener;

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

/// The core's app paths, `http://<address>/api/lina`.
fn api(core: &Core) -> String {
    core.agents.strip_suffix("/agents").unwrap().to_owned()
}

/// Posts a message to alpha and returns its accepted stream, unread.
async fn send(api: &str, message: &str) -> reqwest::Response {
    let response = client()
        .post(format!("{api}/agents/alpha/talk"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": message}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    response
}

/// Reads more of a streamed response into `body`: until it holds a whole frame of the event `until`, or to its end.
/// The frames read so far, each valid against the contract and numbered in turn.
async fn read(
    response: &mut reqwest::Response,
    body: &mut String,
    until: Option<&str>,
) -> Vec<Frame> {
    let marker = until.map(|event| format!("event: {event}\n"));
    loop {
        let whole = marker.as_deref().and_then(|marker| {
            let start = body.find(marker)?;
            body[start..].find("\n\n").map(|end| start + end + 2)
        });
        if let Some(end) = whole {
            return frames(&body[..end]);
        }
        let Some(chunk) = response.chunk().await.unwrap() else {
            assert!(until.is_none(), "the stream ended before {until:?}: {body}");
            return frames(body);
        };
        body.push_str(&String::from_utf8_lossy(&chunk));
    }
}

/// The frames of a response body, each valid against the contract and numbered in turn.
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

/// The event names, a run of deltas counted once.
fn events(frames: &[Frame]) -> Vec<&str> {
    let mut events: Vec<&str> = frames.iter().map(|frame| frame.event.as_str()).collect();
    events.dedup_by(|next, previous| *next == "assistant.delta" && next == previous);
    events
}

/// What a frame shows beside its envelope.
fn shown(frame: &Frame) -> Value {
    let mut data = frame.data.clone();
    for key in ["session_id", "run_id", "seq", "ts"] {
        data.as_object_mut().unwrap().remove(key);
    }
    data
}

/// The events after the question, of a call that ran and a turn that ended with one final answer.
const RAN: [&str; 7] = [
    "tool.started",
    "tool.completed",
    "message.started",
    "assistant.delta",
    "assistant.completed",
    "run.completed",
    "done",
];

fn alpha(database: &Database) {
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
}

/// A core that offers the probe tool beside read_file.
fn probing(database: &Database, magpie: &Magpie) -> Core {
    Core::start_with(database, magpie, &[("LINA_CORE_PROBE", "1")])
}

/// An empty probe log of this name under the target's temporary directory.
fn log(name: &str) -> PathBuf {
    let log = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.log"));
    fs::write(&log, "").unwrap();
    log
}

/// How often the probe ran with this log.
fn runs(log: &Path) -> usize {
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter(|line| *line == "run")
        .count()
}

/// The model's reply that calls the probe once, logging to `log`, with these question arguments.
fn asks(log: &Path, mut arguments: Value) -> Reply {
    arguments["log"] = json!(log);
    Reply::Calls(vec![("call_probe".into(), "probe".into(), arguments)])
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// Sends a request with the session token: the response's status and JSON body.
async fn exchange(request: reqwest::RequestBuilder) -> (u16, Value) {
    let response = request
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

/// The pending approvals as the app lists them.
async fn approvals(api: &str) -> Value {
    let (status, listed) = exchange(client().get(format!("{api}/approvals"))).await;
    assert_eq!(status, 200);
    listed
}

/// Decides an approval as the app was shown it: its request id and content version.
async fn decide(api: &str, approval: &Value, decision: &str) -> (u16, Value) {
    let id = approval["request_id"].as_str().unwrap();
    let body = json!({"decision": decision, "content_version": approval["content_version"]});
    exchange(client().post(format!("{api}/approvals/{id}")).json(&body)).await
}

async fn answer(api: &str, id: &Value, text: &str) -> (u16, Value) {
    let id = id.as_str().unwrap();
    exchange(
        client()
            .post(format!("{api}/clarify/{id}"))
            .json(&json!({"answer": text})),
    )
    .await
}

/// The result the model's second request carries for the probe call, parsed.
fn result(magpie: &Magpie) -> Value {
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let messages = sent[1].body["messages"].as_array().unwrap();
    let result = messages.last().unwrap();
    assert_eq!(result["role"], "tool");
    assert_eq!(result["tool_call_id"], "call_probe");
    serde_json::from_str(result["content"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn a_call_that_needs_approval_runs_once_the_person_approves_it() {
    let database = support::database("questions_approve");
    alpha(&database);
    let log = log("questions_approve");
    let magpie = Magpie::start(vec![
        asks(&log, json!({"approve": "Send the weekly report."})),
        Reply::Stream(vec!["Sent.".into()], None),
    ]);
    let core = probing(&database, &magpie);
    let api = api(&core);
    let before = now();
    let mut stream = send(&api, "Send the report.").await;
    let mut body = String::new();

    let asked = read(&mut stream, &mut body, Some("approval.request")).await;

    let after = now();
    assert_eq!(
        events(&asked),
        ["talk.started", "run.started", "approval.request"]
    );
    let request = &asked[2].data;
    // Asked between `before` and `after`, it waits the default limit of ten minutes.
    let expires = request["expires_at"].as_f64().unwrap();
    assert!(
        before + 599.0 < expires && expires < after + 601.0,
        "{expires}"
    );
    let pending = json!({
        "agent": "alpha",
        "request_id": request["request_id"],
        "target": "probe",
        "action_summary": "Send the weekly report.",
        "content_version": request["content_version"],
        "expires_at": request["expires_at"],
        "state": "pending",
    });
    assert_eq!(shown(&asked[2]), pending);
    let listed = approvals(&api).await;
    assert_eq!(listed, json!({"approvals": [pending], "biometric": false}));
    assert_eq!(runs(&log), 0);

    let decided = decide(&api, &listed["approvals"][0], "approve").await;

    assert_eq!(
        decided,
        (
            200,
            json!({"request_id": request["request_id"], "run_id": request["run_id"], "choice": "once", "resolved": 1})
        )
    );
    let frames = read(&mut stream, &mut body, None).await;
    assert_eq!(events(&frames)[3..], RAN);
    assert_eq!(runs(&log), 1);
    assert_eq!(
        approvals(&api).await,
        json!({"approvals": [], "biometric": false})
    );
}

#[tokio::test]
async fn a_rejected_call_never_runs_and_the_model_reads_the_refusal() {
    let database = support::database("questions_reject");
    alpha(&database);
    let log = log("questions_reject");
    let magpie = Magpie::start(vec![
        asks(&log, json!({"approve": "Delete the old drafts."})),
        Reply::Stream(vec!["I left them.".into()], None),
    ]);
    let core = probing(&database, &magpie);
    let api = api(&core);
    let mut stream = send(&api, "Clean up.").await;
    let mut body = String::new();
    let asked = read(&mut stream, &mut body, Some("approval.request")).await;
    let request = &asked[2].data;
    let id = request["request_id"].as_str().unwrap();
    let listed = approvals(&api).await;
    for unsigned in [
        client().get(format!("{api}/approvals")),
        client()
            .post(format!("{api}/approvals/{id}"))
            .json(&json!({"decision": "approve", "content_version": request["content_version"]})),
        client()
            .post(format!("{api}/clarify/{id}"))
            .json(&json!({"answer": "yes"})),
    ] {
        assert_eq!(unsigned.send().await.unwrap().status(), 401);
    }
    let mut changed = request.clone();
    changed["content_version"] = json!("0".repeat(64));

    let (status, refused) = decide(&api, &changed, "approve").await;

    assert_eq!(status, 409);
    assert_eq!(refused["error"]["code"], "approval_request_changed");
    assert_eq!(approvals(&api).await, listed);
    assert_eq!(runs(&log), 0);

    let decided = decide(&api, request, "reject").await;

    assert_eq!(
        decided,
        (
            200,
            json!({"request_id": id, "run_id": request["run_id"], "choice": "deny", "resolved": 1})
        )
    );
    let (status, refused) = decide(&api, request, "approve").await;
    assert_eq!(status, 404);
    assert_eq!(refused["error"]["code"], "approval_not_pending");
    let frames = read(&mut stream, &mut body, None).await;
    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "approval.request",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    assert_eq!(runs(&log), 0);
    assert!(result(&magpie)["error"].is_string());
}

/// The model calls the probe with these question arguments; the clarify.request offers `choices`, and the person's
/// answer reaches the call and, in its result, the model.
async fn answered(name: &str, arguments: Value, choices: Value, text: &str) {
    let database = support::database(name);
    alpha(&database);
    let log = log(name);
    let question = arguments["ask"].clone();
    let magpie = Magpie::start(vec![
        asks(&log, arguments),
        Reply::Stream(vec!["Booked.".into()], None),
    ]);
    let core = probing(&database, &magpie);
    let api = api(&core);
    let mut stream = send(&api, "Book the room.").await;
    let mut body = String::new();
    let asked = read(&mut stream, &mut body, Some("clarify.request")).await;
    assert_eq!(
        events(&asked),
        ["talk.started", "run.started", "clarify.request"]
    );
    let id = &asked[2].data["request_id"];
    assert_eq!(
        shown(&asked[2]),
        json!({"request_id": id, "question": question, "choices": choices})
    );
    assert_eq!(runs(&log), 0);

    let replied = answer(&api, id, text).await;

    assert_eq!(replied, (200, json!({"request_id": id, "resolved": 1})));
    let frames = read(&mut stream, &mut body, None).await;
    assert_eq!(events(&frames)[3..], RAN);
    assert_eq!(runs(&log), 1);
    assert_eq!(result(&magpie), json!({"ran": true, "answer": text}));
}

#[tokio::test]
async fn a_picked_choice_reaches_the_call_and_the_model() {
    answered(
        "questions_clarify_choices",
        json!({"ask": "Which day?", "choices": ["Monday", "Friday"]}),
        json!(["Monday", "Friday"]),
        "Friday",
    )
    .await;
}

#[tokio::test]
async fn a_free_form_answer_reaches_the_call_and_the_model() {
    answered(
        "questions_clarify_free",
        json!({"ask": "Anything to bring?"}),
        json!([]),
        "The slides.",
    )
    .await;
}

#[tokio::test]
async fn an_approval_waits_past_two_minutes_under_the_ten_minute_limit() {
    // SAFETY: every core of this test binary turns the probe on, so the variable changes nothing for the other tests,
    // and Rust's own readers of the environment take its lock.
    unsafe { std::env::set_var("LINA_CORE_PROBE", "1") };
    let database = support::database("questions_no_limit");
    alpha(&database);
    let log = log("questions_no_limit");
    let magpie = Magpie::start(vec![
        asks(&log, json!({"approve": "Send the weekly report."})),
        Reply::Stream(vec!["Sent.".into()], None),
    ]);
    let store = Store::connect(&database.app_dsn(), 8).await.unwrap();
    let model = lina_core::model::Magpie::new(&magpie.base_url(), KEY).unwrap();
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("questions_no_limit");
    fs::create_dir_all(&home).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/api/lina", listener.local_addr().unwrap());
    let servers = lina_core::mcp::Servers::start(&home).await;
    let hooks = lina_core::hooks::Hooks::read(&home, false);
    let core = lina_core::serve::Core {
        cors: None,
        engine: env!("CARGO_BIN_EXE_engine-stand-in").into(),
        forge: None,
        goal_driver: true,
        hold: Duration::from_secs(1800),
        home,
        hooks,
        large_files: None,
        lease: Duration::from_secs(90),
        model,
        owner: lina_core::serve::Owner {
            agents: Vec::new(),
            devices: Vec::new(),
            login: String::new(),
            tailscale: "tailscale".into(),
        },
        owner_store: lina_core::store::OwnerStore::connect(
            database.owner_dsn().parse().unwrap(),
            2,
        )
        .await
        .unwrap(),
        question_limit: Duration::from_secs(600),
        secrets: None,
        servers,
        spool: None,
        store,
        ticket_life: Duration::from_secs(30),
        tool_limit: Duration::from_secs(60),
        token: TOKEN.into(),
    };
    tokio::spawn(lina_core::serve::serve(listener, core));
    let mut stream = send(&api, "Send the report.").await;
    let mut body = String::new();
    let asked = read(&mut stream, &mut body, Some("approval.request")).await;
    let request = &asked[2].data;

    // Every timer of the core due within 121 s fires, so a limit of two minutes on the wait would have ended it; the
    // question limit of ten minutes does not.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    tokio::time::resume();

    assert_eq!(decide(&api, request, "approve").await.0, 200);
    let frames = read(&mut stream, &mut body, None).await;
    assert_eq!(events(&frames)[3..], RAN);
    assert_eq!(runs(&log), 1);
}

/// A stored message: its role, how many calls it carries, and the call whose result it is.
type Stored = (String, Option<i32>, Option<String>);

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
                    "SELECT role, jsonb_array_length(tool_calls), tool_call_id
                    FROM memory.messages JOIN memory.turns USING (turn_id) ORDER BY seq, message_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect();
            Ok((turns, messages))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_stop_while_the_person_is_asked_withdraws_the_question() {
    let database = support::database("questions_stop");
    alpha(&database);
    let log = log("questions_stop");
    let magpie = Magpie::start(vec![
        asks(&log, json!({"approve": "Archive the inbox."})),
        Reply::Stream(vec!["Left as it is.".into()], None),
    ]);
    let core = probing(&database, &magpie);
    let api = api(&core);
    let mut stream = send(&api, "Archive it.").await;
    let mut body = String::new();
    let asked = read(&mut stream, &mut body, Some("approval.request")).await;
    let request = &asked[2].data;
    assert_eq!(
        approvals(&api).await["approvals"][0]["request_id"],
        request["request_id"]
    );

    let stopped = client()
        .post(format!("{api}/agents/alpha/talk/stop"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();

    assert_eq!(stopped.status(), 204);
    let frames = read(&mut stream, &mut body, None).await;
    assert_eq!(events(&frames)[3..], ["run.cancelled", "done"]);
    assert_eq!(
        approvals(&api).await,
        json!({"approvals": [], "biometric": false})
    );
    assert_eq!(decide(&api, request, "approve").await.0, 404);
    assert_eq!(runs(&log), 0);
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["interrupted"]);
    let rows: Vec<(&str, Option<i32>, Option<&str>)> = messages
        .iter()
        .map(|(role, calls, call)| (role.as_str(), *calls, call.as_deref()))
        .collect();
    assert_eq!(
        rows,
        [
            ("user", None, None),
            ("assistant", Some(1), None),
            ("tool", None, Some("call_probe"))
        ]
    );

    read(
        &mut send(&api, "Never mind.").await,
        &mut String::new(),
        None,
    )
    .await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let messages = sent[1].body["messages"].as_array().unwrap();
    let asked = messages
        .iter()
        .position(|message| message["tool_calls"][0]["id"] == "call_probe")
        .expect("the next request carries the stopped call");
    let withdrawn = &messages[asked + 1];
    assert_eq!(withdrawn["role"], "tool");
    assert_eq!(withdrawn["tool_call_id"], "call_probe");
    let result: Value = serde_json::from_str(withdrawn["content"].as_str().unwrap()).unwrap();
    assert!(result["error"].as_str().unwrap().contains("withdrawn"));
    assert_eq!(runs(&log), 0);
}

#[tokio::test]
async fn a_secret_in_an_approval_is_masked_on_the_stream_and_in_the_list() {
    let database = support::database("questions_redact");
    alpha(&database);
    let log = log("questions_redact");
    let token = format!("ghp_{}", "a1B2c3".repeat(6));
    let bearer = "s3cr3t-bearer-0123456789";
    let summary = format!("Push with {token}, sending Authorization: Bearer {bearer}");
    let magpie = Magpie::start(vec![asks(&log, json!({"approve": summary}))]);
    let core = probing(&database, &magpie);
    let api = api(&core);
    let mut stream = send(&api, "Push it.").await;
    let mut body = String::new();

    let asked = read(&mut stream, &mut body, Some("approval.request")).await;

    let listed = client()
        .get(format!("{api}/approvals"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for secret in [token.as_str(), bearer] {
        // Fixed messages, so a failure does not print the secret it found.
        assert!(!body.contains(secret), "the stream shows a secret");
        assert!(!listed.contains(secret), "the list shows a secret");
    }
    let masked = "Push with «redacted:ghp_…», sending Authorization: Bearer «redacted-secret»";
    assert_eq!(asked[2].data["action_summary"], masked);
    let listed: Value = serde_json::from_str(&listed).unwrap();
    assert_eq!(listed["approvals"][0]["action_summary"], masked);
}

/// Alpha's history as the app reads it.
async fn history(api: &str) -> Value {
    let (status, history) = exchange(client().get(format!("{api}/agents/alpha/talk"))).await;
    assert_eq!(status, 200);
    history
}

/// The history's entries without their ids and times, the person's messages without the app's first line, and the
/// time the question's entry says it was answered.
fn entries(history: &Value) -> (Vec<Value>, Option<f64>) {
    let mut answered = None;
    let entries = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let mut entry = entry.clone();
            assert!(entry["timestamp"].is_f64(), "{entry}");
            entry.as_object_mut().unwrap().remove("timestamp");
            if let Some(question) = entry.get_mut("question") {
                answered = question["answered_at"].as_f64();
                question["answered_at"] = json!(answered.is_some());
            } else {
                entry.as_object_mut().unwrap().remove("id");
            }
            if entry["role"] == "user" {
                let words = entry["content"]
                    .as_str()
                    .unwrap()
                    .split_once("\n\n")
                    .unwrap()
                    .1;
                entry["content"] = json!(words);
            }
            entry
        })
        .collect();
    (entries, answered)
}

/// The probe asks which day, the person answers with `answer` while the question is open, and the history shows the
/// question in its place, open while it waits and answered after, with the answer, by the person, at the time it came.
async fn told(name: &str, answer_by: impl AsyncFnOnce(&str, &Value)) {
    let database = support::database(name);
    alpha(&database);
    let log = log(name);
    let magpie = Magpie::start(vec![
        asks(
            &log,
            json!({"ask": "Which day?", "choices": ["Monday", "Friday"]}),
        ),
        Reply::Stream(vec!["Booked.".into()], None),
    ]);
    let core = probing(&database, &magpie);
    let api = api(&core);
    let mut stream = send(&api, "Book the room.").await;
    let mut body = String::new();
    let asked = read(&mut stream, &mut body, Some("clarify.request")).await;
    let user = |state: &str| json!({"role": "user", "content": "Book the room.", "state": state});
    let question = |state: &str, answer: Value| {
        json!({
            "id": "call_probe",
            "role": "clarify",
            "content": "Which day?",
            "question": {
                "options": ["Monday", "Friday"],
                "recommend": null,
                "state": state,
                "answer": answer,
                "answered_by": if answer.is_null() { json!(null) } else { json!("person") },
                "answered_at": !answer.is_null(),
            },
        })
    };

    assert_eq!(
        entries(&history(&api).await),
        (vec![user("running"), question("open", json!(null))], None)
    );

    let before = now();
    answer_by(&api, &asked[2].data["request_id"]).await;
    read(&mut stream, &mut body, None).await;
    let after = now();

    let (shown, answered) = entries(&history(&api).await);
    assert_eq!(
        shown,
        [
            user("complete"),
            question("answered", json!(answer_of(name))),
            json!({"role": "assistant", "content": "Booked."}),
        ]
    );
    let answered = answered.unwrap();
    assert!(before <= answered && answered <= after, "{answered}");
}

/// The answer each history test gives.
fn answer_of(name: &str) -> &'static str {
    if name.ends_with("typed") {
        "Whichever day the room is free."
    } else {
        "Friday"
    }
}

#[tokio::test]
async fn a_question_answered_by_its_option_comes_back_in_the_history() {
    told("questions_history_option", async |api, id| {
        assert_eq!(answer(api, id, "Friday").await.0, 200);
    })
    .await;
}

#[tokio::test]
async fn a_question_answered_in_words_comes_back_with_them_in_the_history() {
    told("questions_history_typed", async |api, _| {
        let mut said = send(api, "Whichever day the room is free.").await;
        let frames = read(&mut said, &mut String::new(), None).await;
        assert_eq!(frames[0].data["delivery"], "answered");
    })
    .await;
}

#[tokio::test]
async fn an_approval_comes_back_in_the_history_with_its_decision() {
    let database = support::database("questions_history_approval");
    alpha(&database);
    let log = log("questions_history_approval");
    let magpie = Magpie::start(vec![
        asks(&log, json!({"approve": "Send the weekly report."})),
        Reply::Stream(vec!["Sent.".into()], None),
    ]);
    let core = probing(&database, &magpie);
    let api = api(&core);
    let mut stream = send(&api, "Send the report.").await;
    let mut body = String::new();
    let asked = read(&mut stream, &mut body, Some("approval.request")).await;
    let user = |state: &str| json!({"role": "user", "content": "Send the report.", "state": state});
    let approval = |state: &str, answer: Value| {
        json!({
            "id": "call_probe",
            "role": "approval",
            "content": "Send the weekly report.",
            "target": "probe",
            "question": {
                "options": ["approve", "reject"],
                "recommend": null,
                "state": state,
                "answer": answer,
                "answered_by": if answer.is_null() { json!(null) } else { json!("person") },
                "answered_at": !answer.is_null(),
            },
        })
    };
    assert_eq!(
        entries(&history(&api).await),
        (vec![user("running"), approval("open", json!(null))], None)
    );

    let before = now();
    assert_eq!(decide(&api, &asked[2].data, "approve").await.0, 200);
    read(&mut stream, &mut body, None).await;
    let after = now();

    let (shown, answered) = entries(&history(&api).await);
    assert_eq!(
        shown,
        [
            user("complete"),
            approval("answered", json!("approve")),
            json!({"role": "assistant", "content": "Sent."}),
        ]
    );
    let answered = answered.unwrap();
    assert!(before <= answered && answered <= after, "{answered}");
    assert_eq!(runs(&log), 1);
}
