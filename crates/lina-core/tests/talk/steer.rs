//! A message the person sends while a turn runs (lina#1393): it steers that turn at its next step, opens the next turn
//! when no step is left, and answers the question that is open.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use super::stop::{probing, runs};
use super::terminal::core_at;
use super::{
    Frame, alpha, data, events, frames, history, log, read, results, said, send, stored, whole,
};
use super::{home, in_scratch};

/// A turn that ran one round and ended with one final answer.
const TURN: [&str; 9] = [
    "talk.started",
    "run.started",
    "tool.started",
    "tool.completed",
    "message.started",
    "assistant.delta",
    "assistant.completed",
    "run.completed",
    "done",
];

/// A file of this test under the target's temporary directory that is not there yet.
fn absent(name: &str) -> PathBuf {
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_file(&file);
    file
}

/// A terminal call that runs until the test makes `release`, so it is running when the steer arrives and then ends by
/// itself.
fn waits(id: &str, release: &Path) -> (String, String, Value) {
    let command = format!(
        "until [ -e '{}' ]; do sleep 0.05; done; echo released",
        release.display()
    );
    (id.into(), "terminal".into(), json!({"command": command}))
}

/// The messages of each request magpie got.
fn requests(magpie: &Magpie) -> Vec<Vec<Value>> {
    magpie
        .requests()
        .iter()
        .map(|request| request.body["messages"].as_array().unwrap().clone())
        .collect()
}

/// Sends a message while the first turn runs and reads its stream to its `talk.started`.
async fn steer(core: &Core, message: &str) -> (reqwest::Response, String) {
    let mut stream = send(core, "alpha", message).await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("event: talk.started")).await;
    (stream, body)
}

/// The stored content of the history's message with this id.
fn content(history: &Value, id: &Value) -> Value {
    said(history)
        .into_iter()
        .find(|(said, ..)| said == id)
        .unwrap_or_else(|| panic!("no {id} in the history"))
        .2
}

#[tokio::test]
async fn a_message_sent_during_a_tool_round_steers_that_turn_at_its_next_step() {
    let database = support::database("talk_steer_round");
    alpha(&database);
    let release = absent("talk_steer_round_release");
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![waits("call_wait", &release)]),
        Reply::Stream(vec!["Changed course.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "Start the long job.").await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some("event: tool.started")).await;

    let (mut second, mut second_body) = steer(&core, "Do the short one instead.").await;
    fs::write(&release, "").unwrap();

    read(&mut first, &mut first_body, None).await;
    read(&mut second, &mut second_body, None).await;
    let (first, second) = (frames(&first_body), frames(&second_body));
    assert_eq!(events(&first), TURN);
    assert_eq!(events(&second), ["talk.started", "done"]);
    assert_eq!(second[0].data["delivery"], "steered");
    assert_eq!(stored(&database).await.0, ["complete"]);
    let history = history(&core, "alpha").await;
    let steering = content(&history, &second[0].data["message_id"]);
    assert!(
        steering
            .as_str()
            .unwrap()
            .ends_with("\n\nDo the short one instead."),
        "{steering}"
    );
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    let roles: Vec<&str> = sent[1][1..]
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool", "user"]);
    assert_eq!(sent[1][..sent[0].len()], sent[0]);
    assert_eq!(sent[1][3]["tool_call_id"], "call_wait");
    assert_eq!(sent[1][4], json!({"role": "user", "content": steering}));
    let answer = &data(&first, "assistant.completed")[0];
    assert_eq!(answer["content"], "Changed course.");
}

#[tokio::test]
async fn a_steer_during_a_report_drops_its_card() {
    let database = support::database("talk_steer_report");
    alpha(&database);
    let (gate, held) = mpsc::channel();
    let plan = json!({"title":"Plan","summary":"Short.","body":"Hi.","line":"Read it."});
    let magpie = Magpie::start(vec![
        Reply::GatedCalls(vec![("call_report".into(), "report".into(), plan)], held),
        Reply::Stream(vec!["Changed course.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "Plan the calendar move.").await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some("event: run.started")).await;
    // `run.started` is before the model call. A steer that arrives then is taken as the prompt, and the scripted
    // report call still runs. The request being recorded means the call is in flight, so the steer waits until after it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while magpie.requests().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the model was not called"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let (mut second, mut second_body) = steer(&core, "Stop, do something else.").await;
    gate.send(()).unwrap();

    read(&mut first, &mut first_body, None).await;
    read(&mut second, &mut second_body, None).await;
    let first = frames(&first_body);
    assert!(!data(&first, "report.card").is_empty());
    let failed = data(&first, "tool.failed");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["call_id"], "call_report");
    assert!(
        data(&first, "message.started")
            .iter()
            .all(|started| started["message"].get("ref").is_none())
    );
}

#[tokio::test]
async fn a_message_sent_while_the_final_answer_streams_opens_the_next_turn_at_once() {
    let database = support::database("talk_steer_answer");
    alpha(&database);
    let (release, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![
        Reply::Gated(vec!["First ".into(), "answer.".into()], gate),
        Reply::Stream(vec!["Second answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some("event: assistant.delta")).await;

    let (mut second, mut second_body) = steer(&core, "Second.").await;
    release.send(()).unwrap();

    read(&mut first, &mut first_body, None).await;
    read(&mut second, &mut second_body, None).await;
    let (first, second) = (frames(&first_body), frames(&second_body));
    let turn = [
        "talk.started",
        "run.started",
        "message.started",
        "assistant.delta",
        "assistant.completed",
        "run.completed",
        "done",
    ];
    assert_eq!(events(&first), turn);
    assert_eq!(events(&second), turn);
    assert_eq!(
        data(&first, "assistant.completed")[0]["content"],
        "First answer."
    );
    assert_eq!(second[0].data["delivery"], "steered");
    assert_eq!(stored(&database).await.0, ["complete", "complete"]);
    let history = history(&core, "alpha").await;
    let steering = content(&history, &second[0].data["message_id"]);
    assert_eq!(second[1].data["user_message"]["content"], steering);
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    let mut appended = sent[0].clone();
    appended.push(json!({"role": "assistant", "content": "First answer."}));
    appended.push(json!({"role": "user", "content": steering}));
    assert_eq!(sent[1], appended);
}

#[tokio::test]
async fn a_steer_keeps_the_calls_not_yet_started_from_starting() {
    let database = support::database("talk_steer_calls");
    alpha(&database);
    let release = absent("talk_steer_calls_release");
    let home = home("talk_steer_calls");
    // A terminal call never runs beside another, so the second waits for the first to end. It writes in its scratch
    // folder, as without Landlock the core asks the person about a write anywhere else.
    let next = json!({"command": r#"echo ran > "$TMPDIR/marker""#});
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            waits("call_wait", &release),
            ("call_next".into(), "terminal".into(), next),
        ]),
        Reply::Stream(vec!["Reading your message.".into()], None),
    ]);
    let core = core_at(&database, &magpie, &home);
    let mut first = send(&core, "alpha", "Run both.").await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some("event: tool.started")).await;

    let (mut second, mut second_body) = steer(&core, "Skip the second.").await;
    fs::write(&release, "").unwrap();

    read(&mut first, &mut first_body, None).await;
    read(&mut second, &mut second_body, None).await;
    let (first, second) = (frames(&first_body), frames(&second_body));
    // The call that never started has no progress frame.
    assert_eq!(events(&first), TURN);
    assert_eq!(data(&first, "tool.started")[0]["call_id"], "call_wait");
    assert_eq!(events(&second), ["talk.started", "done"]);
    // The first call made the scratch folder.
    assert!(!in_scratch(&home, "marker").unwrap().exists());
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    let answered = results(&magpie.requests()[1].body);
    assert_eq!(answered[0].0, "call_wait");
    assert_eq!(
        serde_json::from_str::<Value>(&answered[0].1).unwrap(),
        json!({"output": "released", "exit_code": 0})
    );
    assert_eq!(answered[1].0, "call_next");
    let skipped: Value = serde_json::from_str(&answered[1].1).unwrap();
    let error = skipped["error"].as_str().unwrap();
    assert!(
        error.starts_with("Not run: the person sent a message"),
        "{error}"
    );
    let history = history(&core, "alpha").await;
    let steering = content(&history, &second[0].data["message_id"]);
    let roles: Vec<&str> = sent[1][1..]
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool", "tool", "user"]);
    assert_eq!(sent[1][5], json!({"role": "user", "content": steering}));
}

/// The model calls the probe with these question arguments and the person types `text` while the question is open:
/// the typed message's frames, the result the model reads, and how often the probe ran. No user row was added.
async fn typed(
    name: &str,
    arguments: Value,
    text: &str,
    asked: &str,
) -> (Vec<Frame>, Value, usize) {
    let database = support::database(name);
    alpha(&database);
    let log = log(name);
    let mut arguments = arguments;
    arguments["log"] = json!(log);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![("call_probe".into(), "probe".into(), arguments)]),
        Reply::Stream(vec!["Understood.".into()], None),
    ]);
    let core = probing(&database, &magpie);
    let mut first = send(&core, "alpha", "Book the room.").await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some(asked)).await;

    let answer = whole(send(&core, "alpha", text).await).await;

    read(&mut first, &mut first_body, None).await;
    let first = frames(&first_body);
    let ended = events(&first).join(" ");
    assert!(ended.ends_with("run.completed done"), "{ended}");
    assert_eq!(stored(&database).await.0, ["complete"]);
    let roles: Vec<String> = stored(&database)
        .await
        .1
        .into_iter()
        .map(|message| message.0)
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool", "assistant"]);
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    let result = sent[1].last().unwrap();
    assert_eq!(result["tool_call_id"], "call_probe");
    let result = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
    (frames(&answer), result, runs(&log))
}

/// The frames of a message that answered the open question.
fn answered(frames: &[Frame]) {
    assert_eq!(events(frames), ["talk.started", "done"]);
    let started = frames[0].data.as_object().unwrap();
    assert_eq!(started["delivery"], "answered");
    assert!(!started.contains_key("message_id"));
}

#[tokio::test]
async fn a_message_typed_while_a_question_is_open_is_its_answer() {
    let (frames, result, runs) = typed(
        "talk_steer_clarify",
        json!({"ask": "Anything to bring?"}),
        "The slides.",
        "event: clarify.request",
    )
    .await;

    answered(&frames);
    assert_eq!(result, json!({"ran": true, "answer": "The slides."}));
    assert_eq!(runs, 1);
}

#[tokio::test]
async fn a_message_typed_while_an_approval_is_open_keeps_the_call_from_running() {
    let text = "Send it on Friday instead.";
    let (frames, result, runs) = typed(
        "talk_steer_approval",
        json!({"approve": "Send the weekly report."}),
        text,
        "event: approval.request",
    )
    .await;

    answered(&frames);
    assert_eq!(runs, 0);
    assert_eq!(result["said"], text);
    let error = result["error"].as_str().unwrap();
    assert!(error.contains("in words"), "{error}");
}
