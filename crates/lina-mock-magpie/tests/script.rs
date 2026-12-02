//! The program on its example script: each step reaches a chat request in order, a stopped slow reply is used up, and
//! a request that is not a chat request takes no step.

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

#[test]
fn the_example_script_plays_its_steps_in_order() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/script.example.json");
    let mut mock = Mock(
        Command::new(env!("CARGO_BIN_EXE_lina-mock-magpie"))
            .arg(script)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(mock.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let base = line
        .trim()
        .strip_prefix("lina-mock-magpie: listening on http://")
        .unwrap();
    let address = base.strip_suffix("/v1").unwrap();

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
