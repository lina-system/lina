//! A stand-in engine for tests/engine_wire.rs: the frames of docs/core/engine.md as literal JSON text, so the core's
//! side is checked against the doc and not against its own types. Arguments: a file that gets the whole environment, a
//! file that gets the pids of the ignore-stop turn, and how it starts: `hello`, `version2` (a hello of version 2) or
//! `silent` (no hello). What a `say` does follows its text: `stoppable` waits for a stop and settles stopped,
//! `ignore-stop` starts a child of its own and never settles, `limited` fails with a 429, `garbage` writes a line that
//! is no frame, `invented` writes a frame of an unknown type, `fail` writes an error frame, `vanish` exits, `leave-a-child` exits and leaves a child that
//! goes on writing to its output. Any other text is a normal turn: a line, one tool_call whose result comes back in the pieces, a usage and settled.

use std::fs;
use std::io::{BufRead, Write, stdin, stdout};
use std::process::{Command, Stdio, exit};

use serde_json::{Value, json};

fn send(frame: &str) {
    let mut out = stdout().lock();
    writeln!(out, "{frame}").unwrap();
    out.flush().unwrap();
}

fn next_frame(lines: &mut impl Iterator<Item = String>) -> Option<Value> {
    serde_json::from_str(&lines.next()?).ok()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let environment: String = std::env::vars()
        .map(|(name, value)| format!("{name}={value}\n"))
        .collect();
    fs::write(&args[1], environment).unwrap();
    let mut lines = stdin().lock().lines().map_while(Result::ok);
    match args[3].as_str() {
        "silent" => while lines.next().is_some() {},
        "version2" => send(r#"{"type":"hello","version":2}"#),
        _ => serve(&args[2], &mut lines),
    }
}

fn serve(pids: &str, lines: &mut impl Iterator<Item = String>) {
    send(r#"{"type":"hello","version":1}"#);
    // What the core opened the session with goes back as a line, to be read byte for byte.
    let Some(open) = lines.next() else { return };
    send(&json!({"type": "line", "line": open}).to_string());
    while let Some(frame) = next_frame(lines) {
        if frame["type"] != "say" {
            continue;
        }
        let text = frame["text"].as_str().unwrap_or_default().to_owned();
        match text.as_str() {
            "stoppable" => {
                send(r#"{"type":"piece","text":"working"}"#);
                // The says a stop drops are counted like the one that started the turn.
                let mut says = 1;
                while let Some(frame) = next_frame(lines)
                    && frame["type"] != "stop"
                {
                    says += u32::from(frame["type"] == "say");
                }
                send(&json!({"type": "settled", "says": says, "outcome": "stopped"}).to_string());
            }
            "ignore-stop" => {
                let mut child = Command::new("sleep")
                    .arg("300")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap();
                fs::write(pids, format!("{}\n{}\n", std::process::id(), child.id())).unwrap();
                send(r#"{"type":"piece","text":"started"}"#);
                while lines.next().is_some() {}
                child.kill().unwrap();
                child.wait().unwrap();
            }
            "limited" => send(
                r#"{"type":"settled","says":1,"outcome":"failed","error":{"message":"429 slow down","status":429,"retry_after_ms":120000}}"#,
            ),
            "garbage" => send("this is not json"),
            "invented" => send(r#"{"type":"pause"}"#),
            "fail" => send(r#"{"type":"error","name":"failed","message":"boom"}"#),
            "vanish" => exit(0),
            "leave-a-child" => {
                // The child keeps this process's output open after it is gone, and goes on writing frames to it.
                Command::new("sh")
                    .args([
                        "-c",
                        r#"while :; do echo '{"type":"piece","text":"x"}'; sleep 0.2; done"#,
                    ])
                    .stdin(Stdio::null())
                    .spawn()
                    .unwrap();
                exit(0);
            }
            _ => normal(&text, lines),
        }
    }
}

fn normal(text: &str, lines: &mut impl Iterator<Item = String>) {
    send(&json!({"type": "line", "line": text}).to_string());
    send(r#"{"type":"tool_call","id":"c1","tool":"search","arguments":{"query":"build status"}}"#);
    let result = loop {
        match next_frame(lines) {
            Some(frame) if frame["type"] == "tool_result" && frame["id"] == "c1" => {
                break frame["text"].as_str().unwrap_or_default().to_owned();
            }
            Some(_) => {}
            None => return,
        }
    };
    send(r#"{"type":"piece","text":"The build is "}"#);
    send(&json!({"type": "piece", "text": result}).to_string());
    send(
        r#"{"type":"usage","model":"example-large","input":12,"output":3,"cache_read":0,"cache_write":0}"#,
    );
    send(r#"{"type":"settled","says":1,"outcome":"completed"}"#);
}
