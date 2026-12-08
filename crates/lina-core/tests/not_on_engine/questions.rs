//! The tests of tests/questions.rs whose behaviour a turn on the engine does not have yet (lina#117).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support::{self, Database};
use serde_json::{Value, json};

#[derive(Debug)]
struct Frame {
    event: String,
    data: Value,
}

fn validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let contract: Value =
            serde_norway::from_str(include_str!("../../../../docs/api/talk-client.yaml")).unwrap();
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

/// Decides an approval as the app was shown it: its request id and content version.
async fn decide(api: &str, approval: &Value, decision: &str) -> (u16, Value) {
    let id = approval["request_id"].as_str().unwrap();
    let body = json!({"decision": decision, "content_version": approval["content_version"]});
    exchange(client().post(format!("{api}/approvals/{id}")).json(&body)).await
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

/// lina#TBD: on the engine the card of a command that asks is stored before the message that makes the call, so the
/// history lists it above the person's own message, and the card does not show the command.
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
