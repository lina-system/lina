//! A stand-in engine for tests/engine_local/wire.rs: the frames of docs/core/engine.md as literal JSON text, so the core's
//! side is checked against the doc and not against its own types. Arguments: a file that gets the whole environment, a
//! file that gets the pids of the ignore-stop turn, and how it starts: `hello`, `version2` (a hello of version 2) or
//! `silent` (no hello). What a `say` does follows its text: `stoppable` waits for a stop and settles stopped, `hold` waits for the next say, settles, then runs that say,
//! `ignore-stop` starts a child of its own and never settles, `ignore-stop-apart` does so with the child in a session of its own, as a command of the real engine is, `limited` fails with a 429, `garbage` writes a line that
//! is no frame, `invented` writes a frame of an unknown type, `fail` writes an error frame, `vanish` exits, `leave-a-child` exits and leaves a child that
//! goes on writing to its output, `send:<frames>` writes the frames, a JSON list, as they are and goes on, and `send-and-die:<frames>`
//! writes them and then aborts in the middle of the turn, `complain-and-die:<text>` writes the text to its standard error
//! and aborts in the middle of the turn, `linger:<frames>` settles completed, waits for its input to close and then for a later stand-in to start on the same record, and only then writes the frames, `late:<frames>` writes a piece, waits for its input to close, and only then writes the frames, and `await:<frames>` writes the frames, waits
//! until each `tool_call` and `ask` among them has its answer, and settles completed, with the says it read meanwhile; a frame `{"type":"wait","file":<path>}` among them is not written: the stand-in waits there until the file exists, and `{"type":"wait","for":<type>}` until the core sends a frame of that type. An `ask` with `"runs":<path>`, which is not sent, is a call that does something: once allowed, its command is added to that file as a line. A say the core opens a turn with starts with its own first line, `[LINA ...]`, and a blank line; the
//! text after them is what is read. A fourth argument is a file that gets the lines the core sent before `open`, as a JSON list; with it the stand-in does not echo `open`, and every frame
//! from `open` on is added, one to a line, to the same path with `.sent` after it. A turn whose `say` a test does not write, as a goal's wake, takes its frames from that path with `.next` after it: the
//! file is removed and read as `await:<frames>`; the same path with `.every` after it is read so at every `say` and stays.
//! `script:<lists>` writes the first of a JSON list of frame lists, and each later one at the next `retry`. Any other text is a normal turn: a line, one tool_call whose result comes back in the pieces, a usage and settled.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, Write, stdin, stdout};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio, exit};
use std::thread::sleep;
use std::time::Duration;

use serde_json::{Value, json};

fn send(frame: &str) {
    let mut out = stdout().lock();
    writeln!(out, "{frame}").unwrap();
    out.flush().unwrap();
}

/// A turn that completes answers the person: the core runs a turn once more for a message no reply followed (lina#599).
fn reply() {
    let line = json!({"type": "message", "id": "r1", "message": {"role": "assistant", "content": [{"type": "text", "text": "Done."}]}});
    send(&json!({"type": "line", "line": line.to_string()}).to_string());
}

fn next_frame(lines: &mut impl Iterator<Item = String>) -> Option<Value> {
    let frame: Value = serde_json::from_str(&lines.next()?).ok()?;
    // Acknowledge steering `say` frames per docs/core/engine.md so core's pump does not block waiting on `ack`.
    if frame["type"] == "say"
        && let Some(ack) = frame["ack"].as_str()
    {
        send(&json!({"type": "steered", "ack": ack}).to_string());
    }
    Some(frame)
}

/// Takes the call that `frame` answers out of those that wait, and runs it when it was allowed and `runs` something.
fn answered(waiting: &mut Vec<Value>, frame: &Value) {
    if frame["type"] != "tool_result" && frame["type"] != "verdict" {
        return;
    }
    waiting.retain(|call| {
        if call["id"] != frame["id"] {
            return true;
        }
        if frame["verdict"] == "allow"
            && let Some(file) = call["runs"].as_str()
        {
            let mut ran = OpenOptions::new()
                .create(true)
                .append(true)
                .open(file)
                .unwrap();
            writeln!(ran, "{}", call["arguments"]["command"].as_str().unwrap()).unwrap();
        }
        false
    });
}

/// Reads the core's frames while `until` holds of the calls still unanswered, and says whether the input lasted.
fn read_until(
    lines: &mut impl Iterator<Item = String>,
    waiting: &mut Vec<Value>,
    says: &mut u32,
    until: impl Fn(&[Value]) -> bool,
) -> bool {
    while until(waiting) {
        let Some(frame) = next_frame(lines) else {
            return false;
        };
        answered(waiting, &frame);
        *says += u32::from(frame["type"] == "say");
    }
    true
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
        _ => serve(&args[2], args.get(4), &mut lines),
    }
}

fn serve(pids: &str, record: Option<&String>, lines: &mut impl Iterator<Item = String>) {
    send(r#"{"type":"hello","version":1}"#);
    let mut before = Vec::new();
    let open = loop {
        let Some(frame) = lines.next() else { return };
        match serde_json::from_str::<Value>(&frame) {
            Ok(Value::Object(object)) if object["type"] == "line" => {
                before.push(object["line"].clone());
            }
            _ => break frame,
        }
    };
    let sent = record.map(|record| format!("{record}.sent"));
    if let Some(record) = record {
        fs::write(record, Value::Array(before).to_string()).unwrap();
        // One line for each stand-in that started on this record, which `linger` counts.
        let mut starts = OpenOptions::new()
            .create(true)
            .append(true)
            .open(format!("{record}.starts"))
            .unwrap();
        writeln!(starts).unwrap();
    } else {
        // What the core opened the session with goes back as a line, to be read byte for byte.
        send(&json!({"type": "line", "line": open}).to_string());
    }
    let keep = |line: &String| {
        if let Some(sent) = &sent {
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(sent)
                .unwrap();
            let mut buf = Vec::with_capacity(line.len() + 1);
            buf.extend_from_slice(line.as_bytes());
            buf.push(b'\n');
            file.write_all(&buf).unwrap();
        }
    };
    keep(&open);
    let lines = &mut lines.inspect(keep);
    // A say `hold` read while it waited, which it runs next.
    let mut held = None;
    while let Some(frame) = held.take().or_else(|| next_frame(lines)) {
        if frame["type"] != "say" {
            continue;
        }
        let said = frame["text"].as_str().unwrap_or_default();
        let text = match said.split_once("\n\n") {
            Some((first, words)) if first.starts_with("[LINA ") => words,
            _ => said,
        }
        .to_owned();
        let is_bg = serde_json::from_str::<Value>(&open)
            .ok()
            .and_then(|v| {
                v["system_prompt"]
                    .as_str()
                    .map(|s| s.contains("You are detached and read-only:"))
            })
            .unwrap_or(false);
        let next = (!is_bg)
            .then_some(record)
            .flatten()
            .map(|record| format!("{record}.next"))
            .and_then(|next| Some((fs::read_to_string(&next).ok()?, next)));
        let every = (!is_bg)
            .then_some(record)
            .flatten()
            .and_then(|record| fs::read_to_string(format!("{record}.every")).ok());
        let text = match next {
            Some((frames, next)) => {
                fs::remove_file(next).unwrap();
                format!("await:{frames}")
            }
            None => every.map_or(text, |frames| format!("await:{frames}")),
        };
        match text.as_str() {
            "stoppable" => {
                send(r#"{"type":"piece","answer":"1","text":"working"}"#);
                // The says a stop drops are counted like the one that started the turn.
                let mut says = 1;
                while let Some(frame) = next_frame(lines)
                    && frame["type"] != "stop"
                {
                    says += u32::from(frame["type"] == "say");
                }
                send(&json!({"type": "settled", "says": says, "outcome": "stopped"}).to_string());
            }
            "ignore-stop" | "ignore-stop-apart" => {
                let mut command = Command::new("sleep");
                command
                    .arg("300")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null());
                if text == "ignore-stop-apart" {
                    // SAFETY: setsid is async-signal-safe, and nothing else runs between fork and exec.
                    unsafe {
                        command.pre_exec(|| Ok(rustix::process::setsid().map(|_| ())?));
                    }
                }
                let mut child = command.spawn().unwrap();
                fs::write(pids, format!("{}\n{}\n", std::process::id(), child.id())).unwrap();
                send(r#"{"type":"piece","answer":"1","text":"started"}"#);
                while lines.next().is_some() {}
                child.kill().unwrap();
                child.wait().unwrap();
            }
            "limited" => send(
                r#"{"type":"settled","says":1,"outcome":"failed","error":{"message":"429 slow down","status":429,"retry_after_ms":120000}}"#,
            ),
            refused if refused.starts_with("refused:") => {
                // Fails with this status and a named wait, and completes the turn once told to run it again.
                let status: u16 = refused["refused:".len()..].parse().unwrap();
                send(
                    &json!({"type": "settled", "says": 1, "outcome": "failed",
                        "error": {"message": "refused", "status": status, "retry_after_ms": 3000}})
                    .to_string(),
                );
                while let Some(frame) = next_frame(lines) {
                    if frame["type"] == "retry" {
                        reply();
                        send(r#"{"type":"settled","says":1,"outcome":"completed"}"#);
                        break;
                    }
                }
            }
            "hold" => {
                // Waits for the next say, then settles the first turn before running it, as an engine whose
                // `settled` crossed a steer in the pipes.
                held = loop {
                    match next_frame(lines) {
                        Some(frame) if frame["type"] == "say" => break Some(frame),
                        Some(_) => {}
                        None => return,
                    }
                };
                send(r#"{"type":"settled","says":1,"outcome":"completed"}"#);
            }
            script if script.starts_with("script:") => {
                // A list of frame lists: the first answers the say, each later one the next `retry`.
                let mut turns: Vec<Vec<Value>> =
                    serde_json::from_str(&script["script:".len()..]).unwrap();
                for frame in turns.remove(0) {
                    send(&frame.to_string());
                }
                for turn in turns {
                    loop {
                        let Some(frame) = next_frame(lines) else {
                            return;
                        };
                        if frame["type"] == "retry" {
                            break;
                        }
                    }
                    for frame in turn {
                        send(&frame.to_string());
                    }
                }
            }
            "garbage" => send("this is not json"),
            "invented" => send(r#"{"type":"pause"}"#),
            "fail" => send(r#"{"type":"error","name":"failed","message":"boom"}"#),
            "vanish" => exit(0),
            complaint if complaint.starts_with("complain-and-die:") => {
                eprintln!("{}", &complaint["complain-and-die:".len()..]);
                send(r#"{"type":"piece","answer":"1","text":"mid-turn"}"#);
                std::process::abort();
            }
            linger if linger.starts_with("linger:") => {
                // An engine that outlives its turn: its last frames reach the pipe once the next turn's engine runs.
                let record = record.expect("linger counts the starts on a record");
                fs::write(format!("{record}.linger"), std::process::id().to_string()).unwrap();
                reply();
                send(r#"{"type":"settled","says":1,"outcome":"completed"}"#);
                while lines.next().is_some() {}
                while fs::read_to_string(format!("{record}.starts"))
                    .unwrap()
                    .lines()
                    .count()
                    < 2
                {
                    sleep(Duration::from_millis(20));
                }
                let frames: Vec<Value> = serde_json::from_str(&linger["linger:".len()..]).unwrap();
                for frame in frames {
                    send(&frame.to_string());
                }
            }
            late if late.starts_with("late:") => {
                // Written only once the core closed the input, so they are in the pipe after it stopped reading.
                send(r#"{"type":"piece","answer":"1","text":"working"}"#);
                while lines.next().is_some() {}
                let frames: Vec<Value> = serde_json::from_str(&late["late:".len()..]).unwrap();
                for frame in frames {
                    send(&frame.to_string());
                }
            }
            awaited if awaited.starts_with("await:") => {
                // A note the core adds after the person's words (a question that went ahead) follows the frames.
                let body = &awaited["await:".len()..];
                let frames: Vec<Value> = serde_json::Deserializer::from_str(body)
                    .into_iter()
                    .next()
                    .unwrap()
                    .unwrap();
                let mut waiting: Vec<Value> = frames
                    .iter()
                    .filter(|frame| frame["type"] == "tool_call" || frame["type"] == "ask")
                    .cloned()
                    .collect();
                // A say read while a call waits is a steer of this turn, which settles it too.
                let mut says = 1;
                for (n, frame) in frames.iter().enumerate() {
                    if frame["type"] == "wait" {
                        // `{"type":"wait","for":"stop"}` reads the core's frames up to the first of that type, so each is recorded.
                        if let Some(kind) = frame["for"].as_str() {
                            loop {
                                let Some(read) = next_frame(lines) else {
                                    return;
                                };
                                answered(&mut waiting, &read);
                                // The turn that settled before a retry left its calls open for good.
                                if read["type"] == "retry" {
                                    waiting.retain(|call| frames[n..].contains(call));
                                }
                                says += u32::from(read["type"] == "say");
                                if read["type"] == kind {
                                    if kind == "background_result"
                                        && let Some(items) = read["items"].as_array()
                                    {
                                        let ids: Vec<Value> = items
                                            .iter()
                                            .filter_map(|i| i.get("id").cloned())
                                            .collect();
                                        let at = std::time::SystemTime::now()
                                            .duration_since(std::time::UNIX_EPOCH)
                                            .map_or(0, |d| d.as_millis() as u64);
                                        send(
                                            &json!({
                                                "type": "background_delivered",
                                                "ids": ids,
                                                "delivered_at": at,
                                            })
                                            .to_string(),
                                        );
                                    }
                                    break;
                                }
                            }
                            continue;
                        }
                        while !Path::new(frame["file"].as_str().unwrap()).exists() {
                            sleep(Duration::from_millis(20));
                        }
                        continue;
                    }
                    // The engine writes a call's result line only after the core has answered the call.
                    if frame["type"] == "line"
                        && let Ok(line) = serde_json::from_str::<Value>(
                            frame["line"].as_str().unwrap_or_default(),
                        )
                        && line["message"]["role"] == "toolResult"
                    {
                        let call = line["message"]["toolCallId"].clone();
                        let open = |w: &[Value]| w.iter().any(|c| c["call"] == call);
                        if !read_until(lines, &mut waiting, &mut says, open) {
                            return;
                        }
                    }
                    let mut frame = frame.clone();
                    frame.as_object_mut().unwrap().remove("runs");
                    send(&frame.to_string());
                }
                if !read_until(lines, &mut waiting, &mut says, |w| !w.is_empty()) {
                    return;
                }
                send(&json!({"type": "settled", "says": says, "outcome": "completed"}).to_string());
            }
            sent if sent.starts_with("send") => {
                let (mode, frames) = sent.split_once(':').unwrap();
                let frames: Vec<Value> = serde_json::from_str(frames).unwrap();
                for frame in frames {
                    send(&frame.to_string());
                }
                if mode == "send-and-die" {
                    send(r#"{"type":"piece","answer":"1","text":"mid-turn"}"#);
                    std::process::abort();
                }
            }
            "leave-a-child" => {
                // The child keeps this process's output open after it is gone, and goes on writing frames to it.
                Command::new("sh")
                    .args([
                        "-c",
                        r#"while :; do echo '{"type":"piece","answer":"1","text":"x"}'; sleep 0.2; done"#,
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
    send(
        r#"{"type":"tool_call","id":"c1","call":"call_1","tool":"search","arguments":{"query":"build status"}}"#,
    );
    let result = loop {
        match next_frame(lines) {
            Some(frame) if frame["type"] == "tool_result" && frame["id"] == "c1" => {
                break frame["text"].as_str().unwrap_or_default().to_owned();
            }
            Some(_) => {}
            None => return,
        }
    };
    send(r#"{"type":"piece","answer":"1","text":"The build is "}"#);
    send(&json!({"type": "piece", "answer": "1", "text": result}).to_string());
    send(
        r#"{"type":"usage","model":"example-large","input":12,"output":3,"cache_read":0,"cache_write":0,"started_at":1,"duration_ms":2,"failed":false}"#,
    );
    send(r#"{"type":"settled","says":1,"outcome":"completed"}"#);
}
