//! The program on its example script: each step reaches a chat request in order, a stopped slow reply is used up, and
//! a request that is not a chat request takes no step. And with `--play`: each request is answered with its own step.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const CHAT: &str = "POST /v1/chat/completions";

/// Killed when the test ends, passed or not.
struct Mock(Child);

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn send(address: &str, request: &str) -> TcpStream {
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    write!(
        socket,
        "{request} HTTP/1.1\r\nHost: mock\r\nContent-Length: 2\r\n\r\n{{}}"
    )
    .unwrap();
    socket
}

/// The status and body of the whole answer.
fn answer(address: &str, request: &str) -> (u16, String) {
    let mut text = String::new();
    send(address, request).read_to_string(&mut text).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, body.to_owned())
}

fn events(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}

/// The text a chat answer says.
fn said(address: &str) -> String {
    let (status, body) = answer(address, CHAT);
    assert_eq!(status, 200, "{body}");
    events(&body)
        .iter()
        .filter_map(|event| event["choices"][0]["delta"]["content"].as_str())
        .collect()
}

/// The one call a chat answer makes: its name and its arguments, joined from their fragments.
fn called(address: &str) -> (String, Value) {
    let (status, body) = answer(address, CHAT);
    assert_eq!(status, 200, "{body}");
    let mut name = String::new();
    let mut arguments = String::new();
    for event in events(&body) {
        let call = &event["choices"][0]["delta"]["tool_calls"][0]["function"];
        name.push_str(call["name"].as_str().unwrap_or_default());
        arguments.push_str(call["arguments"].as_str().unwrap_or_default());
    }
    (name, serde_json::from_str(&arguments).unwrap())
}

/// The program started with this argument, and the `host:port` it listens on.
fn mock(argument: &str) -> (Mock, String) {
    let mut mock = Mock(
        Command::new(env!("CARGO_BIN_EXE_lina-mock-magpie"))
            .arg(argument)
            // A played mock runs until its input ends; the pipe stays open as long as the child is held.
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(mock.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address = line
        .trim()
        .strip_prefix("lina-mock-magpie: listening on http://")
        .and_then(|base| base.strip_suffix("/v1"))
        .unwrap()
        .to_owned();
    (mock, address)
}

/// A model request at `path` that carries `step`, sent.
fn send_step(address: &str, path: &str, step: &Value) -> TcpStream {
    let step = step.to_string();
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    write!(
        socket,
        "POST {path} HTTP/1.1\r\nHost: mock\r\nContent-Length: {}\r\n\r\n{step}",
        step.len()
    )
    .unwrap();
    socket
}

/// The status, the head and the body of the answer to a model request at `path` that carries `step`.
fn played(address: &str, path: &str, step: &Value) -> (u16, String, String) {
    let mut text = String::new();
    send_step(address, path, step)
        .read_to_string(&mut text)
        .unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, head.to_owned(), body.to_owned())
}

#[test]
fn with_play_each_request_is_answered_with_the_step_it_carries() {
    let (_mock, address) = mock("--play");
    let address = address.as_str();
    let chat = "/v1/chat/completions";

    // One message: text, a call, text again, each in a delta of its own, then the finish and the usage.
    let usage = json!({"prompt_tokens": 11, "completion_tokens": 3, "total_tokens": 14});
    let parts = json!({"parts": {"usage": usage, "parts": [
        {"text": "Looking."},
        {"call": {"name": "search", "arguments": {"query": "build"}}},
        {"text": "Wait."},
    ]}});
    let (status, _, body) = played(address, chat, &parts);
    assert_eq!(status, 200, "{body}");
    let events = events(&body);
    let deltas: Vec<&Value> = events
        .iter()
        .map(|event| &event["choices"][0]["delta"])
        .collect();
    assert_eq!(deltas[0]["content"], "Looking.");
    let call = &deltas[1]["tool_calls"][0];
    assert_eq!(call["function"]["name"], "search");
    assert_eq!(call["function"]["arguments"], r#"{"query":"build"}"#);
    assert_eq!(deltas[2]["content"], "Wait.");
    assert_eq!(events[3]["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(events[4]["usage"], usage);
    assert!(body.ends_with("data: [DONE]\n\n"), "{body}");

    // A refusal keeps its status, its body and its headers.
    let refuse = json!({"refuse": {"status": 429, "body": "{\"error\":{\"message\":\"slow down\"}}",
        "headers": {"retry-after": "120"}}});
    let (status, head, body) = played(address, chat, &refuse);
    assert_eq!(
        (status, body.as_str()),
        (429, r#"{"error":{"message":"slow down"}}"#)
    );
    assert!(head.contains("\r\nretry-after: 120"), "{head}");

    // A cut stream has begun in the shape of the API asked, and holds no terminal event.
    let (status, _, body) = played(address, chat, &json!("cut"));
    assert_eq!(status, 200);
    assert!(
        body.contains("\"content\":\"x\"") && !body.contains("[DONE]"),
        "{body}"
    );
    let (_, _, body) = played(address, "/v1/messages", &json!("cut"));
    assert!(
        body.starts_with("event: message_start\ndata: ") && !body.contains("message_stop"),
        "{body}"
    );
    let (_, _, body) = played(address, "/v1/responses", &json!("cut"));
    assert!(
        body.contains("response.created") && !body.contains("response.completed"),
        "{body}"
    );

    // A held reply sends its chunks and stays open.
    let mut held = BufReader::new(send_step(address, chat, &json!({"hold": ["Thinking"]})));
    let mut line = String::new();
    while !line.contains("Thinking") {
        line.clear();
        assert_ne!(held.read_line(&mut line).unwrap(), 0, "the reply ended");
    }

    // A body that is no step is refused, and says why.
    let (status, _, body) = played(address, chat, &json!({"sing": []}));
    assert_eq!(status, 400);
    assert!(body.contains("is not a step"), "{body}");
}

#[test]
fn the_example_script_plays_its_steps_in_order() {
    let (_mock, address) = mock(concat!(env!("CARGO_MANIFEST_DIR"), "/script.example.json"));
    let address = address.as_str();

    assert_eq!(said(address), "Hello. This is the mock model.");
    assert_eq!(answer(address, "GET /v1/models").0, 404);
    assert_eq!(
        said(address),
        "This answer comes in three bubbles.\n[next]\nThis is the second.\n[next]\nAnd the third."
    );
    assert_eq!(
        called(address),
        (
            "terminal".into(),
            json!({"command": "echo hello from the mock"})
        )
    );
    assert_eq!(said(address), "The command printed its line.");
    assert_eq!(
        called(address),
        (
            "clarify".into(),
            json!({"question": "Which colour?", "choices": ["Red", "Green", "Blue"]})
        )
    );
    assert_eq!(said(address), "Noted.");
    assert_eq!(
        called(address),
        (
            "terminal".into(),
            json!({"command": "mkdir -p mock-demo && rm -r mock-demo"})
        )
    );
    assert_eq!(said(address), "The approval step is done.");

    // Two chunks of the slow answer, a pause apart, then the client goes away.
    let mut slow = BufReader::new(send(address, CHAT));
    let mut arrived = Vec::new();
    while arrived.len() < 2 {
        let mut line = String::new();
        slow.read_line(&mut line).unwrap();
        if line.contains("\"content\"") {
            arrived.push(Instant::now());
        }
    }
    assert!(arrived[1] - arrived[0] >= Duration::from_millis(400));
    drop(slow);

    let (status, body) = answer(address, CHAT);
    assert_eq!(status, 400);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["message"],
        "the script says this step fails"
    );
}

#[test]
fn a_played_mock_exits_when_its_input_ends() {
    let (mut mock, _) = mock("--play");
    drop(mock.0.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(20);
    while mock.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the mock outlived its input");
        std::thread::sleep(Duration::from_millis(20));
    }
}
