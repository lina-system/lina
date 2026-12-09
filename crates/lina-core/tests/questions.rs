//! Questions to the person on the real engine (lina#117, lina#1093): a call that needs approval or an answer does not
//! wait in its stream. The turn ends with one card, the person's to-do, and their answer on it starts the next turn.
//! Through the real binary against a test store and a mock magpie, every streamed frame validated against
//! `AgentTalkEvent` of docs/api/talk-client.yaml; and once in process, so tokio's clock can be paused while a card
//! waits. The target needs the `engine` feature and `LINA_ENGINE`.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lina_core::store::{AgentId, Store};
use magpie::{Magpie, Reply, Request};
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

/// How the result of a call that waits on the person's yes opens (docs/core/engine.md, "The card").
const CARD: &str = "This call did not run: it needs the person's yes.";

/// Why the terminal's danger rules ask about [`asking`]: the words of its card.
const WHY: &str = "find -delete";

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

/// Posts a message to alpha and reads its turn's stream to the end.
async fn post(api: &str, message: &str) -> Vec<Frame> {
    read(&mut send(api, message).await, &mut String::new(), None).await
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

/// The events of a turn that made one call and ended with one answer: no question waits in its stream.
const ASKED_ONCE: [&str; 9] = [
    "talk.started",
    "run.started",
    "tool.started",
    "tool.failed",
    "message.started",
    "assistant.delta",
    "assistant.completed",
    "run.completed",
    "done",
];

fn alpha(database: &Database) {
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
}

/// How often [`asking`] ran in the one conversation of the core at `home`: the lines of the log in its scratch folder.
fn runs(home: &Path) -> usize {
    let Some(folder) = fs::read_dir(home.join("scratch"))
        .ok()
        .and_then(|mut folders| folders.next())
    else {
        return 0;
    };
    fs::read_to_string(folder.unwrap().path().join("log"))
        .map_or(0, |log| log.lines().filter(|line| *line == "run").count())
}

/// A command the danger rules ask about that does nothing but add one line to a log when it runs. A command of a turn
/// writes only in its scratch folder (lina#295), so the log is there.
fn asking() -> String {
    r#"find . -maxdepth 1 -name no-such-file -delete; echo run >> "$TMPDIR/log""#.to_owned()
}

/// The model's reply that makes this one call.
fn calls(id: &str, tool: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![(id.to_owned(), tool.to_owned(), arguments)])
}

fn says(text: &str) -> Reply {
    Reply::Stream(vec![text.to_owned()], None)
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

/// The person's open items.
async fn on_person(api: &str) -> Vec<Value> {
    let url = format!("{api}/work/items?on_person=true");
    let (status, listed) = exchange(client().get(url)).await;
    assert_eq!(status, 200);
    listed["items"].as_array().unwrap().clone()
}

/// The one card that waits for the person.
async fn card(api: &str) -> Value {
    let open = on_person(api).await;
    assert_eq!(open.len(), 1, "{open:?}");
    open[0].clone()
}

async fn item(api: &str, id: &Value) -> Value {
    let url = format!("{api}/work/items/{}", id.as_str().unwrap());
    let (status, item) = exchange(client().get(url)).await;
    assert_eq!(status, 200);
    item
}

/// Answers a card as the app does.
async fn answer(api: &str, card: &Value, body: Value) -> u16 {
    let id = card["id"].as_str().unwrap();
    let url = format!("{api}/work/items/{id}/answer");
    exchange(client().post(url).json(&body)).await.0
}

/// The message of the turn an answer on a card queues.
fn answered_words(what: &str, said: &str) -> String {
    format!(
        "My answer to \"{what}\": {said}\n\nThe to-do is done. Say nothing about the to-do itself; act on the answer."
    )
}

fn text_of(message: &Value) -> String {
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

/// The last message of this role a request carries.
fn last<'a>(request: &'a Request, role: &str) -> &'a Value {
    request.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|message| message["role"] == role)
        .unwrap_or_else(|| panic!("no {role} message in {}", request.body))
}

/// The result the request carries last, and the call it answers.
fn result(request: &Request) -> (String, String) {
    let result = last(request, "tool");
    (
        result["tool_call_id"].as_str().unwrap().to_owned(),
        text_of(result),
    )
}

/// The request's last result is of this call, which waits on the person's yes and did not run.
fn assert_carded(request: &Request, call: &str) {
    let (answered, text) = result(request);
    assert_eq!(answered, call);
    assert!(text.contains(CARD), "{text}");
}

/// The state of each turn of alpha, in order.
async fn turns(database: &Database) -> Vec<String> {
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query("SELECT state FROM memory.turns ORDER BY seq", &[])
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect())
        })
        .await
        .unwrap()
}

/// A stored message of a turn: its role, how many calls it carries, and the call whose result it is.
type Stored = (String, Option<i32>, Option<String>);

/// Each stored message of alpha's turns in transcript order.
async fn stored(database: &Database) -> Vec<Stored> {
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT role, jsonb_array_length(tool_calls), tool_call_id
                    FROM memory.messages JOIN memory.turns USING (turn_id) ORDER BY seq, message_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect())
        })
        .await
        .unwrap()
}

/// Returns once alpha has `count` turns and all are complete: the turn an answer queues has no client to read it.
async fn completed(database: &Database, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let states = turns(database).await;
        if states.len() == count && states.iter().all(|state| state == "complete") {
            return;
        }
        assert!(Instant::now() < deadline, "{states:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_call_that_needs_approval_runs_once_the_person_approves_it() {
    let database = support::database("questions_approve");
    alpha(&database);
    let command = asking();
    let other = format!("{command}; echo other");
    let magpie = Magpie::start(vec![
        calls("call_run", "bash", json!({"command": command})),
        says("I asked."),
        // The yes is for the command the person was asked about: another one asks again.
        calls("call_other", "bash", json!({"command": other})),
        calls("call_again", "bash", json!({"command": command})),
        says("Sent."),
    ]);
    let core = Core::start(&database, &magpie);
    let api = api(&core);

    let asked = post(&api, "Send the report.").await;

    assert_eq!(events(&asked), ASKED_ONCE);
    let waiting = card(&api).await;
    assert_eq!(waiting["state"], "waiting");
    assert_eq!(waiting["agent"], "alpha");
    assert_eq!(waiting["title"], WHY);
    assert_eq!(waiting["todo"]["options"], json!(["approve", "reject"]));
    assert_carded(&magpie.requests()[1], "call_run");
    assert_eq!(runs(&core.home), 0);

    assert_eq!(
        answer(&api, &waiting, json!({"option": "approve"})).await,
        200
    );

    completed(&database, 2).await;
    let sent = magpie.requests();
    assert_eq!(sent.len(), 5);
    assert!(
        text_of(last(&sent[2], "user")).ends_with(&answered_words(WHY, "approve")),
        "{}",
        last(&sent[2], "user")
    );
    assert_carded(&sent[3], "call_other");
    assert_eq!(result(&sent[4]).0, "call_again");
    assert_eq!(runs(&core.home), 1);
    let done = item(&api, &waiting["id"]).await;
    assert_eq!(done["state"], "done");
    assert_eq!(done["todo"]["answer"], "approve");
    assert_eq!(done["todo"]["answered_by"], "person");
    let again = card(&api).await;
    assert_ne!(again["id"], waiting["id"]);
}

#[tokio::test]
async fn a_rejected_call_never_runs_and_the_model_reads_the_refusal() {
    let database = support::database("questions_reject");
    alpha(&database);
    let command = asking();
    let magpie = Magpie::start(vec![
        calls("call_run", "bash", json!({"command": command})),
        says("I asked."),
        calls("call_again", "bash", json!({"command": command})),
        says("I left them."),
    ]);
    let core = Core::start(&database, &magpie);
    let api = api(&core);
    post(&api, "Clean up.").await;
    let waiting = card(&api).await;
    let id = waiting["id"].as_str().unwrap();
    for unsigned in [
        client().get(format!("{api}/work/items?on_person=true")),
        client()
            .post(format!("{api}/work/items/{id}/answer"))
            .json(&json!({"option": "approve"})),
    ] {
        assert_eq!(unsigned.send().await.unwrap().status(), 401);
    }
    assert_eq!(card(&api).await, waiting);

    assert_eq!(
        answer(&api, &waiting, json!({"option": "reject"})).await,
        200
    );

    assert_eq!(
        answer(&api, &waiting, json!({"option": "approve"})).await,
        409
    );
    completed(&database, 2).await;
    let sent = magpie.requests();
    assert_eq!(sent.len(), 4);
    assert!(
        text_of(last(&sent[2], "user")).ends_with(&answered_words(WHY, "reject")),
        "{}",
        last(&sent[2], "user")
    );
    // A no grants nothing: the model's repeat is refused again.
    assert_carded(&sent[3], "call_again");
    assert_eq!(runs(&core.home), 0);
}

/// The model asks with these clarify arguments; the card offers `options`, and the person's answer, sent as `body`,
/// reaches the model as the message of the next turn.
async fn answered(name: &str, arguments: Value, options: Value, body: Value, said: &str) {
    let database = support::database(name);
    alpha(&database);
    let question = arguments["question"].as_str().unwrap().to_owned();
    let magpie = Magpie::start(vec![
        calls("call_clarify", "clarify", arguments),
        says("I asked."),
        says("Booked."),
    ]);
    let core = Core::start(&database, &magpie);
    let api = api(&core);

    let asked = post(&api, "Book the room.").await;

    assert!(!events(&asked).contains(&"clarify.request"));
    let waiting = card(&api).await;
    assert_eq!(waiting["title"], json!(question));
    let offered = waiting["todo"].get("options").cloned().unwrap_or(json!([]));
    assert_eq!(offered, options);
    let (call, text) = result(&magpie.requests()[1]);
    assert_eq!(call, "call_clarify");
    let text: Value = serde_json::from_str(&text).unwrap();
    assert!(text["asked"].is_string(), "{text}");

    assert_eq!(answer(&api, &waiting, body).await, 200);

    completed(&database, 2).await;
    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    assert!(
        text_of(last(&sent[2], "user")).ends_with(&answered_words(&question, said)),
        "{}",
        last(&sent[2], "user")
    );
    assert_eq!(on_person(&api).await, Vec::<Value>::new());
}

#[tokio::test]
async fn a_picked_choice_reaches_the_call_and_the_model() {
    answered(
        "questions_clarify_choices",
        json!({"question": "Which day?", "choices": ["Monday", "Friday"]}),
        json!(["Monday", "Friday"]),
        json!({"option": "Friday"}),
        "Friday",
    )
    .await;
}

#[tokio::test]
async fn a_free_form_answer_reaches_the_call_and_the_model() {
    answered(
        "questions_clarify_free",
        json!({"question": "Anything to bring?"}),
        json!([]),
        json!({"text": "The slides."}),
        "The slides.",
    )
    .await;
}

#[tokio::test]
async fn an_approvals_card_outlives_the_question_limit() {
    let database = support::database("questions_no_limit");
    alpha(&database);
    let command = asking();
    let magpie = Magpie::start(vec![
        calls("call_run", "bash", json!({"command": command})),
        says("I asked."),
        calls("call_again", "bash", json!({"command": command})),
        says("Sent."),
    ]);
    let store = Store::connect(&database.app_dsn(), 8).await.unwrap();
    let model = lina_core::model::Magpie::new(&magpie.base_url(), KEY).unwrap();
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("questions_no_limit");
    // Emptied: the log of an earlier run is in its scratch folder.
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    let scratch = home.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/api/lina", listener.local_addr().unwrap());
    let servers = lina_core::mcp::Servers::start(&home).await;
    let hooks = lina_core::hooks::Hooks::read(&home, false);
    let core = lina_core::serve::Core {
        cors: None,
        engine: Some(server::engine()),
        forge: None,
        goal_driver: false,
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
    post(&api, "Send the report.").await;
    completed(&database, 1).await;
    let waiting = card(&api).await;

    // Every timer of the core due within the question limit of ten minutes fires, so a limit on the card would have
    // ended it.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(601)).await;
    tokio::time::resume();

    assert_eq!(card(&api).await["id"], waiting["id"]);
    assert_eq!(
        answer(&api, &waiting, json!({"option": "approve"})).await,
        200
    );
    completed(&database, 2).await;
    assert_eq!(runs(&scratch), 1);
}

/// A card never waits inside a turn, so the stop comes while the turn that asked still writes. The command never runs,
/// the stop ends the card with no answer (lina#305), the next message is not its answer, and a yes after that is not
/// taken.
#[tokio::test]
async fn a_stop_leaves_the_call_unrun_and_ends_its_card() {
    let database = support::database("questions_stop");
    alpha(&database);
    let command = asking();
    let magpie = Magpie::start(vec![
        calls("call_run", "bash", json!({"command": command})),
        Reply::Hold(vec!["I asked.".into()]),
        calls("call_again", "bash", json!({"command": command})),
        says("Left as it is."),
    ]);
    let core = Core::start(&database, &magpie);
    let api = api(&core);
    let mut stream = send(&api, "Archive it.").await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("assistant.delta")).await;
    let waiting = card(&api).await;

    let stopped = client()
        .post(format!("{api}/agents/alpha/talk/stop"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();

    assert_eq!(stopped.status(), 204);
    let frames = read(&mut stream, &mut body, None).await;
    let mut ended = ASKED_ONCE[..6].to_vec();
    ended.extend(["run.cancelled", "done"]);
    assert_eq!(events(&frames), ended);
    assert_eq!(turns(&database).await, ["interrupted"]);
    assert_eq!(
        stored(&database).await,
        [
            ("user".to_owned(), None, None),
            ("assistant".to_owned(), Some(1), None),
            ("tool".to_owned(), None, Some("call_run".to_owned())),
            // What the model had written when the stop came.
            ("assistant".to_owned(), None, None),
        ]
    );
    assert_eq!(runs(&core.home), 0);

    post(&api, "Never mind.").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 4);
    let messages = sent[2].body["messages"].as_array().unwrap();
    let at = messages
        .iter()
        .position(|message| message["tool_calls"][0]["id"] == "call_run")
        .expect("the next request carries the stopped turn's call");
    assert_eq!(messages[at + 1]["role"], "tool");
    assert_eq!(messages[at + 1]["tool_call_id"], "call_run");
    assert!(
        text_of(&messages[at + 1]).contains(CARD),
        "{}",
        messages[at + 1]
    );
    assert_carded(&sent[3], "call_again");
    let done = item(&api, &waiting["id"]).await;
    assert_eq!(done["state"], "done");
    assert_eq!(done["todo"]["answered_by"], "core");
    assert!(done["todo"]["answer"].is_null(), "{done}");
    assert_eq!(
        answer(&api, &waiting, json!({"option": "approve"})).await,
        409
    );
    assert_eq!(runs(&core.home), 0);
}

#[tokio::test]
async fn a_secret_in_an_approval_is_masked_on_the_stream_and_in_the_list() {
    let database = support::database("questions_redact");
    alpha(&database);
    let workdir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("questions_redact");
    fs::create_dir_all(workdir.join(".git")).unwrap();
    database.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--workdir",
        workdir.to_str().unwrap(),
    ]);
    let token = format!("ghp_{}", "a1B2c3".repeat(6));
    let bearer = "s3cr3t-bearer-0123456789";
    // A write through `.git` asks, and its card is worded with the file's name.
    let path = format!(".git/Push with {token}, sending Authorization: Bearer {bearer}");
    let magpie = Magpie::start(vec![
        calls("call_write", "write", json!({"path": path, "content": "x"})),
        says("I asked."),
    ]);
    let core = Core::start(&database, &magpie);
    let api = api(&core);
    let mut stream = send(&api, "Push it.").await;
    let mut body = String::new();

    read(&mut stream, &mut body, None).await;

    let listed = client()
        .get(format!("{api}/work/items?on_person=true"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let history = history(&api).await.to_string();
    for secret in [token.as_str(), bearer] {
        // Fixed messages, so a failure does not print the secret it found.
        assert!(!body.contains(secret), "the stream shows a secret");
        assert!(!listed.contains(secret), "the list shows a secret");
        assert!(!history.contains(secret), "the history shows a secret");
    }
    let masked = format!(
        "write: create {}/.git/Push with «redacted:ghp_…», sending Authorization: Bearer «redacted-secret»",
        workdir.canonicalize().unwrap().display()
    );
    assert_eq!(card(&api).await["title"], json!(masked));
}

/// Alpha's history as the app reads it.
async fn history(api: &str) -> Value {
    let (status, history) = exchange(client().get(format!("{api}/agents/alpha/talk"))).await;
    assert_eq!(status, 200);
    history
}

/// The history's entries without their ids and times, the person's messages without the app's first line.
fn entries(history: &Value) -> Vec<Value> {
    history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let mut entry = entry.clone();
            assert!(entry["timestamp"].is_f64(), "{entry}");
            let fields = entry.as_object_mut().unwrap();
            fields.remove("timestamp");
            fields.remove("id");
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
        .collect()
}

/// The model asks which day, and the history shows the question's row and its card in their place: unanswered and
/// open while it waits, and after the person gave `said` with `answer_by`, answered and done by them at that time,
/// with `heard` after the card.
async fn told(name: &str, said: &str, heard: &str, answer_by: impl AsyncFnOnce(&str, &Value)) {
    let database = support::database(name);
    alpha(&database);
    let magpie = Magpie::start(vec![
        calls(
            "call_clarify",
            "clarify",
            json!({"question": "Which day?", "choices": ["Monday", "Friday"]}),
        ),
        says("I asked."),
        says("Booked."),
    ]);
    let core = Core::start(&database, &magpie);
    let api = api(&core);
    post(&api, "Book the room.").await;
    completed(&database, 1).await;
    let waiting = card(&api).await;
    assert_eq!(waiting["title"], "Which day?");
    assert_eq!(waiting["state"], "waiting");
    let user = json!({"role": "user", "content": "Book the room.", "state": "complete"});
    let question = |state: &str, answer: Value, by: Value| {
        json!({
            "role": "clarify",
            "content": "Which day?",
            "question": {
                "options": ["Monday", "Friday"],
                "recommend": null,
                "state": state,
                "answer": answer,
                "answered_by": by,
                "answered_at": null,
            },
        })
    };
    let card = [
        json!({"role": "assistant", "content": "", "ref": {"kind": "item", "id": waiting["id"]}}),
        json!({"role": "assistant", "content": "I asked."}),
    ];
    let shown = entries(&history(&api).await);
    assert_eq!(shown.len(), 4, "{shown:?}");
    assert_eq!(shown[0], user);
    assert_eq!(shown[1], question("unanswered", json!(null), json!(null)));
    assert_eq!(shown[2..], card);

    let before = now();
    answer_by(&api, &waiting).await;
    completed(&database, 2).await;
    let after = now();

    let done = item(&api, &waiting["id"]).await;
    assert_eq!(done["state"], "done");
    assert_eq!(done["todo"]["answer"], said);
    assert_eq!(done["todo"]["answered_by"], "person");
    // A done item's `since` is when it ended, in whole seconds.
    let answered = done["since"].as_f64().unwrap();
    assert!(
        before.floor() <= answered && answered <= after,
        "{answered}"
    );
    let mut shown = entries(&history(&api).await);
    assert_eq!(shown.len(), 6, "{shown:?}");
    // The question's own row holds the answer, at the time the card says.
    let at = shown[1]["question"]["answered_at"].take();
    assert_eq!(at.as_f64().map(f64::floor), Some(answered), "{at}");
    assert_eq!(shown[0], user);
    assert_eq!(shown[1], question("answered", json!(said), json!("person")));
    assert_eq!(shown[2..4], card);
    assert_eq!(shown[4]["role"], "user");
    assert_eq!(shown[4]["content"], heard);
    assert_eq!(shown[5], json!({"role": "assistant", "content": "Booked."}));
}

#[tokio::test]
async fn a_question_answered_by_its_option_comes_back_in_the_history() {
    told(
        "questions_history_option",
        "Friday",
        &answered_words("Which day?", "Friday"),
        async |api, card| {
            assert_eq!(answer(api, card, json!({"option": "Friday"})).await, 200);
        },
    )
    .await;
}

#[tokio::test]
async fn a_question_answered_in_words_comes_back_with_them_in_the_history() {
    let words = "Whichever day the room is free.";
    told("questions_history_typed", words, words, async |api, _| {
        post(api, words).await;
    })
    .await;
}
