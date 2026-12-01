use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};

#[path = "cases/bridge.rs"]
mod bridge;
#[path = "cases/bridge_interrupt.rs"]
mod bridge_interrupt;

const TIMEOUT: Duration = Duration::from_secs(10);
const KEY: &str = "synthetic-turn-host-key";
const AFFINITY: [&str; 4] = [
    "session-id",
    "x-opencode-session",
    "x-litellm-session-id",
    "x-grok-conv-id",
];

fn host_frame_schema() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let schema: Value = serde_json::from_str(include_str!(
            "../../../docs/api/compute-host-frames.schema.json"
        ))
        .unwrap();
        jsonschema::validator_for(&schema).expect("generated compute-host frame schema")
    })
}

struct Host {
    child: Child,
    input: Arc<Mutex<ChildStdin>>,
    lines: Receiver<Value>,
}

impl Host {
    fn spawn() -> Self {
        Self::spawn_with_preflight(true)
    }

    fn spawn_with_preflight(auto_allow: bool) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lina-turn-host"))
            .env_clear()
            .env("OPENAI_API_KEY", KEY)
            .env("HERMES_COMPUTE_HOST_HEARTBEAT_SECS", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start turn host");
        let input = Arc::new(Mutex::new(child.stdin.take().unwrap()));
        let callback_input = Arc::clone(&input);
        let stdout = child.stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let line = line.unwrap();
                assert!(!line.contains(KEY), "model key appeared on the JSONL pipe");
                let frame: Value = serde_json::from_str(&line).unwrap();
                if let Err(error) = host_frame_schema().validate(&frame) {
                    panic!("host frame does not match the shared schema: {error}");
                }
                if auto_allow && frame["type"] == "context.preflight" {
                    let mut input = callback_input.lock().unwrap();
                    writeln!(input, "{}", preflight_ack(&frame, "allow")).unwrap();
                    input.flush().unwrap();
                    continue;
                }
                if sender.send(frame).is_err() {
                    break;
                }
            }
        });
        let host = Self {
            child,
            input,
            lines,
        };
        let hello = host.next();
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["capabilities"], json!(["tool_bridge.v1"]));
        assert_eq!(hello["host_pid"], host.child.id());
        assert!(!hello["build_sha"].as_str().unwrap().is_empty());
        host
    }

    fn next(&self) -> Value {
        loop {
            let frame = self.next_raw();
            let kind = frame["message"]["params"]["type"].as_str();
            if !matches!(kind, Some("thinking.delta" | "tool.generating"))
                && frame["message"]["method"] != "compute_host.activity"
            {
                return frame;
            }
        }
    }

    fn next_raw(&self) -> Value {
        self.lines.recv_timeout(TIMEOUT).expect("turn host frame")
    }

    fn send(&mut self, body: &Value) {
        let mut input = self.input.lock().unwrap();
        writeln!(input, "{body}").unwrap();
        input.flush().unwrap();
    }

    fn begin(&mut self, request_id: &str, base_url: &str, stream: bool) {
        self.begin_with_limit(request_id, base_url, stream, None);
    }

    fn begin_with_limit(
        &mut self,
        request_id: &str,
        base_url: &str,
        stream: bool,
        max_iterations: Option<i32>,
    ) {
        let affinity = AFFINITY.map(|name| (name, json!("session-17")));
        self.begin_with(
            request_id,
            base_url,
            stream,
            Value::Object(
                affinity
                    .into_iter()
                    .map(|(key, value)| (key.into(), value))
                    .collect(),
            ),
            max_iterations,
        );
    }

    fn begin_with(
        &mut self,
        request_id: &str,
        base_url: &str,
        stream: bool,
        affinity: Value,
        max_iterations: Option<i32>,
    ) {
        let mut start = json!({
            "type": "turn.start", "sid": "session", "request_id": request_id,
            "turn_id": request_id, "text": "ping", "cwd": std::env::current_dir().unwrap(),
            "terminal_backend": "local", "history": [{"role": "user", "content": "before"}],
            "history_version": 20,
            "turn_plan": {"system": "system prompt", "tools": [], "model": "local",
                          "base_url": base_url, "params": {"prompt_cache_key": "cache", "timeout": 5,
                                                           "session_affinity": affinity},
                          "stream": stream}
        });
        if let Some(limit) = max_iterations {
            start["turn_plan"]["max_iterations"] = json!(limit);
        }
        self.send(&start);
        assert_eq!(self.next()["type"], "turn.started");
        assert_eq!(event(&self.next())["type"], "message.start");
    }

    fn close(&mut self) {
        self.send(&json!({"type": "shutdown", "request_id": "close"}));
        let ack = self.next();
        assert_eq!(ack["type"], "shutdown.ack");
        assert_eq!(ack["request_id"], "close");
        assert!(
            self.lines.recv_timeout(TIMEOUT).is_err(),
            "host did not close stdout"
        );
        assert!(self.child.wait().unwrap().success());
    }
}

fn preflight_ack(frame: &Value, decision: &str) -> Value {
    json!({
        "type": "context.preflight.ack", "sid": frame["sid"],
        "request_id": frame["request_id"], "turn_id": frame["turn_id"],
        "decision": decision,
    })
}

impl Drop for Host {
    fn drop(&mut self) {
        if self.child.try_wait().is_ok_and(|status| status.is_none()) {
            self.child.kill().unwrap();
            self.child.wait().unwrap();
        }
    }
}

fn event(frame: &Value) -> &Value {
    assert_eq!(frame["type"], "rpc");
    &frame["message"]["params"]
}

fn model() -> (TcpListener, String) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    (listener, endpoint)
}

fn request(listener: &TcpListener) -> (TcpStream, Value) {
    let (socket, _) = listener.accept().unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line, "POST /v1/chat/completions HTTP/1.1\r\n");
    let mut length = None;
    let mut authorization = None;
    let mut affinity = std::collections::BTreeSet::new();
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        let (header, value) = line.split_once(':').unwrap();
        if header.eq_ignore_ascii_case("content-length") {
            length = Some(value.trim().parse().unwrap());
        }
        if header.eq_ignore_ascii_case("authorization") {
            authorization = Some(value.trim().to_owned());
        }
        if let Some(name) = AFFINITY
            .into_iter()
            .find(|name| header.eq_ignore_ascii_case(name))
        {
            assert_eq!(value.trim(), "session-17");
            assert!(affinity.insert(name));
        }
    }
    assert!(authorization.is_some_and(|header| header == format!("Bearer {KEY}")));
    assert_eq!(affinity, AFFINITY.into_iter().collect());
    let mut body = vec![0; length.unwrap()];
    reader.read_exact(&mut body).unwrap();
    (reader.into_inner(), serde_json::from_slice(&body).unwrap())
}

fn reply(mut socket: TcpStream, content_type: &str, body: &str) {
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn delayed_first_byte_obeys_each_turns_read_budget_and_request_deadline() {
    let (listener, base_url) = model();
    let cases = [
        ("short-read", 0.1, 3.0, false),
        ("slow-prefill", 3.0, 3.0, true),
        ("short-request", 3.0, 0.1, false),
    ];
    let server = std::thread::spawn(move || {
        for (_, _, _, completes) in cases {
            let (mut socket, body) = request(&listener);
            assert!(body.get("stream_read_timeout").is_none());
            assert!(body.get("timeout").is_none());
            std::thread::sleep(Duration::from_millis(400));
            let data = "data: {\"choices\":[{\"delta\":{\"content\":\"ready\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
            let sent = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
                data.len()
            );
            // A timed-out client may have closed the socket during prefill.
            if completes {
                sent.unwrap();
            }
        }
    });
    let affinity: serde_json::Map<_, _> = AFFINITY
        .into_iter()
        .map(|name| (name.to_owned(), json!("session-17")))
        .collect();
    let mut host = Host::spawn();
    for (id, read, total, completes) in cases {
        host.send(&json!({
            "type": "turn.start", "sid": "session", "request_id": id, "turn_id": id,
            "text": "ping", "cwd": std::env::current_dir().unwrap(), "terminal_backend": "local",
            "turn_plan": {"system": "", "tools": [], "model": "local", "stream": true,
                          "base_url": base_url, "params": {"timeout": total,
                          "stream_read_timeout": {"steps": [[0, read]], "image_tokens": 1500},
                          "session_affinity": affinity}}
        }));
        assert_eq!(host.next()["type"], "turn.started");
        let end = loop {
            let frame = host.next();
            if frame["type"] == "turn.end" {
                break frame;
            }
        };
        if completes {
            assert_eq!(end["new_messages"][1]["content"], "ready");
        } else {
            assert_eq!(end["provider_error"]["transport"], "connection", "{id}");
        }
    }
    host.close();
    server.join().unwrap();
}

const DELAYED_READY: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ready\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

fn start_streaming_turn(host: &mut Host, id: &str, base_url: &str, read_policy: Value) -> Value {
    let affinity: serde_json::Map<_, _> = AFFINITY
        .into_iter()
        .map(|name| (name.to_owned(), json!("session-17")))
        .collect();
    host.send(&json!({
        "type": "turn.start", "sid": "session", "request_id": id, "turn_id": id,
        "text": "ping", "cwd": std::env::current_dir().unwrap(), "terminal_backend": "local",
        "turn_plan": {"system": "", "tools": [], "model": "local", "stream": true,
                      "base_url": base_url, "params": {"timeout": 5,
                      "stream_read_timeout": read_policy, "session_affinity": affinity}}
    }));
    assert_eq!(host.next()["type"], "turn.started");
    loop {
        let frame = host.next();
        if frame["type"] == "turn.end" {
            return frame;
        }
    }
}

fn delayed_first_byte(mut socket: TcpStream) {
    std::thread::sleep(Duration::from_millis(400));
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{DELAYED_READY}",
        DELAYED_READY.len()
    )
    .unwrap();
}

#[test]
fn read_limit_is_recomputed_for_each_model_request_in_one_turn() {
    let (listener, base_url) = model();
    let server = std::thread::spawn(move || {
        let (socket, first) = request(&listener);
        assert_eq!(first["messages"].as_array().unwrap().len(), 2);
        let call = json!({"index": 0, "id": "call", "type": "function", "function": {
            "name": "other", "arguments": json!({"pad": "x".repeat(8000)}).to_string()}});
        let chunk =
            json!({"choices": [{"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"}]});
        reply(
            socket,
            "text/event-stream",
            &format!("data: {chunk}\n\ndata: [DONE]\n\n"),
        );
        let (socket, second) = request(&listener);
        assert_eq!(second["messages"][3]["tool_call_id"], "call");
        delayed_first_byte(socket);
    });
    let mut host = Host::spawn();
    // The first request estimates well under 1000 tokens, the second well over.
    let policy = json!({"steps": [[0, 0.1], [1000, 3.0]], "image_tokens": 1500});
    let end = start_streaming_turn(&mut host, "grows", &base_url, policy);
    assert_eq!(
        end["new_messages"].as_array().unwrap().last().unwrap()["content"],
        "ready"
    );
    host.close();
    server.join().unwrap();
}

#[test]
fn non_positive_read_limit_falls_back_to_the_default_instead_of_failing_the_turn() {
    let (listener, base_url) = model();
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (socket, _) = request(&listener);
            delayed_first_byte(socket);
        }
    });
    let mut host = Host::spawn();
    for (id, seconds) in [("zero", 0), ("negative", -1)] {
        let policy = json!({"steps": [[0, seconds]], "image_tokens": 1500});
        let end = start_streaming_turn(&mut host, id, &base_url, policy);
        assert!(
            end.get("provider_error").is_none_or(Value::is_null),
            "{id}: {end}"
        );
        assert_eq!(end["new_messages"][1]["content"], "ready", "{id}");
    }
    host.close();
    server.join().unwrap();
}

#[test]
fn same_process_completes_nonstream_and_stream_with_cached_prompt_fields() {
    let (model, base_url) = model();
    let server = std::thread::spawn(move || {
        let (socket, body) = request(&model);
        assert_eq!(body["prompt_cache_key"], "cache");
        assert!(body.get("timeout").is_none());
        assert!(body.get("session_affinity").is_none());
        assert_eq!(
            body["messages"][0],
            json!({"role": "system", "content": "system prompt"})
        );
        assert_eq!(body["stream"], false);
        reply(
            socket,
            "application/json",
            r#"{"choices":[{"message":{"content":"first"}}]}"#,
        );

        let (socket, body) = request(&model);
        assert_eq!(body["stream"], true);
        reply(
            socket,
            "text/event-stream",
            concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"😀synthetic-turn\"}}]}\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"-host-key done\"},\"finish_reason\":\"stop\"}]}\r\n\r\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3,\"total_tokens\":10}}\r\n\r\n",
                "data: [DONE]\r\n\r\n",
            ),
        );
    });
    let mut host = Host::spawn();
    host.begin("first", &base_url, false);
    assert_eq!(event(&host.next())["payload"]["text"], "first");
    let end = host.next();
    assert_eq!(end["type"], "turn.end");
    assert_eq!(end["message_count"], 3);
    assert_eq!(end["history_version"], 21);
    assert_eq!(end["messages"][0]["content"], "before");
    assert_eq!(
        end["new_messages"],
        json!([
            {"role": "user", "content": "ping"}, {"role": "assistant", "content": "first"}
        ])
    );

    host.begin("second", &base_url, true);
    let announce = host.next_raw();
    assert_eq!(event(&announce)["type"], "thinking.delta");
    assert!(
        !event(&announce)["payload"]["text"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    let first_output = host.next_raw();
    assert_eq!(event(&first_output)["type"], "thinking.delta");
    assert_eq!(event(&first_output)["payload"]["text"], "");
    let delta = host.next();
    assert_eq!(event(&delta)["payload"]["text"], "😀");
    assert_eq!(event(&delta)["payload"]["offset"], 0);
    let delta = host.next();
    assert_eq!(event(&delta)["payload"]["text"], "[REDACTED] done");
    assert_eq!(event(&delta)["payload"]["offset"], 2);
    let settled = host.next_raw();
    assert_eq!(event(&settled)["type"], "thinking.delta");
    assert_eq!(event(&settled)["payload"]["text"], "");
    let completed = host.next();
    assert_eq!(event(&completed)["payload"]["usage"]["total"], 10);
    assert!(event(&completed)["payload"]["usage"]["avg_latency_s"].is_number());
    assert!(event(&completed)["payload"]["usage"]["avg_tps"].is_number());
    assert_eq!(event(&completed)["payload"]["text"], "😀[REDACTED] done");
    assert_eq!(host.next()["request_id"], "second");
    host.close();
    server.join().unwrap();
}

#[test]
fn interrupt_cancels_the_inflight_unknown_tool_continuation() {
    let (model, base_url) = model();
    let (sent, entered) = mpsc::channel();
    let (cancelled, released) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (socket, _) = request(&model);
        reply(
            socket,
            "application/json",
            r#"{"choices":[{"message":{"tool_calls":[{"id":"call","type":"function","function":{"name":"other","arguments":"{}"}}]}}]}"#,
        );
        let (socket, body) = request(&model);
        assert_eq!(
            body["messages"][4],
            json!({"role": "tool", "tool_call_id": "call",
                   "content": "Tool 'other' does not exist. Available tools: read_file"})
        );
        sent.send(()).unwrap();
        released.recv_timeout(TIMEOUT).unwrap();
        drop(socket);
    });
    let mut host = Host::spawn();
    host.begin("unsupported", &base_url, false);
    entered.recv_timeout(TIMEOUT).unwrap();
    host.send(&json!({"type": "interrupt", "sid": "session", "request_id": "stop"}));
    let ack = host.next();
    assert_eq!(ack["type"], "interrupt.ack");
    assert_eq!(ack["request_id"], "stop");
    assert_eq!(ack["applied"], true);
    assert_eq!(event(&host.next())["payload"]["status"], "interrupted");
    let end = host.next();
    assert_eq!(end["interrupted"], true);
    assert_eq!(end["new_messages"][2]["tool_call_id"], "call");
    assert_eq!(end["new_messages"][3]["role"], "assistant");
    host.close();
    cancelled.send(()).unwrap();
    server.join().unwrap();
}

const TOOL_COMPLETION: &str = r#"{"choices":[{"message":{"tool_calls":[{"id":"call","type":"function","function":{"name":"other","arguments":"{}"}}]}}]}"#;

#[test]
fn context_pressure_blocks_later_model_requests_and_preserves_tool_transcript() {
    for limit in [None, Some(1)] {
        let (listener, base_url) = model();
        let mut host = Host::spawn_with_preflight(false);
        host.begin_with_limit("pressure", &base_url, false, limit);
        let (socket, _) = request(&listener);
        let mut response: Value = serde_json::from_str(TOOL_COMPLETION).unwrap();
        response["usage"] = json!({"prompt_tokens": 1200, "completion_tokens": 12});
        reply(socket, "application/json", &response.to_string());

        let check = host.next();
        assert_eq!(
            check["type"], "context.preflight",
            "the model continuation or forced summary must first check context pressure"
        );
        assert_eq!(check["priced_prefix_count"], 2);
        assert_eq!(check["usage"]["prompt_tokens"], 1200);
        assert_eq!(check["usage"]["completion_tokens"], 12);
        assert_eq!(check["messages"][3]["tool_call_id"], "call");
        let mut stale = preflight_ack(&check, "allow");
        stale["turn_id"] = json!("previous-turn");
        host.send(&stale);
        host.send(&preflight_ack(&check, "pressure"));

        let completion = host.next();
        assert_eq!(event(&completion)["payload"]["status"], "error");
        assert_eq!(event(&completion)["payload"]["recoverable"], true);
        assert_eq!(event(&completion)["payload"]["usage"]["calls"], 1);
        let end = host.next();
        assert_eq!(end["type"], "turn.end");
        assert_eq!(end["context_failure"], "context_pressure");
        assert_eq!(end["messages"], check["messages"]);
        host.close();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "no second HTTP request may reach the model"
        );
    }
}

#[test]
fn exhausted_turn_retries_empty_summary_with_the_parent_body() {
    let (listener, base_url) = model();
    let prepared = json!({
        "model": "local", "messages": [{"role": "user", "content": "prepared summary"}],
        "tools": [{"type": "function", "function": {"name": "read_file"}}],
        "temperature": 0.7,
    });
    let expected = prepared.clone();
    let server = std::thread::spawn(move || {
        let (socket, _) = request(&listener);
        reply(socket, "application/json", TOOL_COMPLETION);
        for response in [
            r#"{"choices":[{"message":{"content":null,"tool_calls":[]}}]}"#,
            r#"{"choices":[{"message":{"content":"  Summary.  ","tool_calls":null}}]}"#,
        ] {
            let (socket, body) = request(&listener);
            assert_eq!(body, expected);
            reply(socket, "application/json", response);
        }
    });
    let mut host = Host::spawn();
    host.begin_with_limit("capped", &base_url, false, Some(1));
    let summary = host.next();
    assert_eq!(summary["type"], "iteration.summary");
    assert_eq!(summary["turn_id"], "capped");
    let messages = summary["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0]["content"], "before");
    assert_eq!(messages[1]["content"], "ping");
    assert_eq!(messages[2]["tool_calls"][0]["id"], "call");
    assert_eq!(messages[3]["tool_call_id"], "call");

    let mut body = prepared;
    body["timeout"] = json!(5);
    let mut ack = json!({
        "type": "iteration.summary.ack", "sid": "session", "request_id": summary["request_id"],
        "turn_id": "stale", "ok": false,
    });
    host.send(&ack);
    ack["turn_id"] = json!("capped");
    ack["ok"] = json!(true);
    ack["body"] = body;
    host.send(&ack);

    let completion = host.next();
    assert_eq!(event(&completion)["payload"]["status"], "complete");
    assert_eq!(event(&completion)["payload"]["text"], "Summary.");
    assert_eq!(event(&completion)["payload"]["usage"]["calls"], 1);
    let end = host.next();
    assert_eq!(end["max_iterations_reached"], true);
    assert_eq!(end["summary_outcome"], "success");
    assert_eq!(end["messages"], summary["messages"]);
    let sample = &end["context_response"];
    let duration = sample["api_duration_s"].as_f64().unwrap();
    assert!(duration > 0.0);
    assert_eq!(
        sample,
        &json!({"priced_prefix_count": 2, "usage": null, "api_duration_s": duration})
    );
    host.close();
    server.join().unwrap();
}

#[test]
fn interrupt_cancels_an_inflight_iteration_summary() {
    let (listener, base_url) = model();
    let (sent, entered) = mpsc::channel();
    let (cancelled, released) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (socket, _) = request(&listener);
        reply(socket, "application/json", TOOL_COMPLETION);
        let (socket, _) = request(&listener);
        sent.send(()).unwrap();
        released.recv_timeout(TIMEOUT).unwrap();
        drop(socket);
    });
    let mut host = Host::spawn();
    host.begin_with_limit("capped", &base_url, false, Some(1));
    let summary = host.next();
    assert_eq!(summary["type"], "iteration.summary");
    host.send(&json!({
        "type": "iteration.summary.ack", "sid": "session", "request_id": summary["request_id"],
        "turn_id": "capped", "ok": true,
        "body": {"model": "local", "messages": [{"role": "user", "content": "summary"}]},
    }));
    entered.recv_timeout(TIMEOUT).unwrap();
    host.send(&json!({"type": "interrupt", "sid": "session", "request_id": "stop"}));
    assert_eq!(host.next()["applied"], true);
    assert_eq!(event(&host.next())["payload"]["status"], "interrupted");
    let end = host.next();
    assert_eq!(end["interrupted"], true);
    assert!(end.get("summary_outcome").is_none());
    assert!(end.get("max_iterations_reached").is_none());
    assert_eq!(end["new_messages"][2]["tool_call_id"], "call");
    assert_eq!(
        end["new_messages"][3],
        json!({"role": "assistant", "content": ""})
    );
    host.close();
    cancelled.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn streamed_unknown_tools_continue_without_entering_the_tool_lifecycle() {
    let (model, base_url) = model();
    let server = std::thread::spawn(move || {
        let (socket, _) = request(&model);
        reply(
            socket,
            "text/event-stream",
            concat!(
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[",
                "{\"index\":0,\"id\":\"unknown\",\"type\":\"function\",\"function\":{\"name\":\"parity_unknown_tool\",\"arguments\":\"{}\"}},",
                "{\"index\":1,\"id\":\"blank\",\"type\":\"function\",\"function\":{\"name\":\"\",\"arguments\":\"{}\"}}",
                "]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: [DONE]\n\n",
            ),
        );
        let (socket, body) = request(&model);
        assert_eq!(
            body["messages"][3]["tool_calls"][0]["function"]["name"],
            "parity_unknown_tool"
        );
        assert_eq!(
            body["messages"][3]["tool_calls"][1]["function"]["name"],
            "invalid_tool_call"
        );
        assert_eq!(
            body["messages"][4],
            json!({"role": "tool", "tool_call_id": "unknown",
                   "content": "Tool 'parity_unknown_tool' does not exist. Available tools: read_file"})
        );
        assert_eq!(body["messages"][5]["tool_call_id"], "blank");
        let blank = body["messages"][5]["content"].as_str().unwrap();
        assert!(blank.starts_with("Tool call rejected: the tool name was empty."));
        assert!(!blank.contains("read_file"));
        reply(
            socket,
            "text/event-stream",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Recovered\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        );
    });
    let mut host = Host::spawn();
    host.begin("unknown", &base_url, true);
    let generating = loop {
        let frame = host.next_raw();
        if event(&frame)["type"] != "thinking.delta" {
            break frame;
        }
    };
    assert_eq!(event(&generating)["type"], "tool.generating");
    assert_eq!(event(&generating)["payload"]["name"], "parity_unknown_tool");
    let delta = host.next();
    assert_eq!(event(&delta)["type"], "message.delta");
    assert_eq!(event(&delta)["payload"]["text"], "Recovered");
    let completion = host.next();
    assert_eq!(event(&completion)["type"], "message.complete");
    assert_eq!(event(&completion)["payload"]["status"], "complete");
    assert_eq!(event(&completion)["payload"]["usage"]["calls"], 2);
    let end = host.next();
    assert_eq!(end["type"], "turn.end");
    assert_eq!(
        end["new_messages"][1]["tool_calls"][1]["function"]["name"],
        ""
    );
    assert_eq!(end["new_messages"][2]["tool_name"], "parity_unknown_tool");
    assert_eq!(end["new_messages"][3]["tool_call_id"], "blank");
    assert_eq!(end["new_messages"][4]["content"], "Recovered");
    host.close();
    server.join().unwrap();
}

#[test]
fn mixed_batch_rejects_unknown_calls_and_dispatches_only_the_read() {
    let (model, base_url) = model();
    let server = std::thread::spawn(move || {
        let (socket, _) = request(&model);
        reply(
            socket,
            "application/json",
            concat!(
                r#"{"choices":[{"finish_reason":"tool_calls","message":{"content":"Checking","tool_calls":["#,
                r#"{"id":"read","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"example.txt\"}"}},"#,
                r#"{"id":"unknown","type":"function","function":{"name":"other","arguments":"{}"}}"#,
                r#"]}}]}"#,
            ),
        );
        let (socket, body) = request(&model);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 6);
        assert_eq!(messages[3]["tool_calls"][0]["id"], "read");
        assert_eq!(messages[3]["tool_calls"][1]["id"], "unknown");
        assert_eq!(messages[4]["tool_call_id"], "unknown");
        assert_eq!(
            messages[4]["content"],
            "Tool 'other' does not exist. Available tools: read_file"
        );
        assert_eq!(messages[5]["tool_call_id"], "read");
        let result: Value = serde_json::from_str(messages[5]["content"].as_str().unwrap()).unwrap();
        assert_eq!(result["error"], "fixture denied the read");
        reply(
            socket,
            "application/json",
            r#"{"choices":[{"finish_reason":"stop","message":{"content":"Done"}}]}"#,
        );
    });
    let mut host = Host::spawn();
    host.begin("mixed", &base_url, false);
    assert_eq!(event(&host.next())["type"], "message.interim");
    let start = host.next();
    assert_eq!(event(&start)["type"], "tool.start");
    assert_eq!(event(&start)["payload"]["tool_id"], "read");
    let policy = host.next();
    assert_eq!(policy["type"], "read_file.policy");
    assert_eq!(policy["path"], "example.txt");
    host.send(&json!({
        "type": "read_file.policy.ack", "sid": "session", "request_id": policy["request_id"],
        "turn_id": "mixed", "ok": false, "error": "fixture denied the read"
    }));
    let tool = host.next();
    assert_eq!(event(&tool)["type"], "tool.complete");
    assert_eq!(event(&tool)["payload"]["tool_id"], "read");
    let completion = host.next();
    assert_eq!(event(&completion)["type"], "message.complete");
    assert_eq!(event(&completion)["payload"]["text"], "Done");
    let end = host.next();
    assert_eq!(end["new_messages"][2]["tool_name"], "other");
    assert_eq!(end["new_messages"][3]["tool_name"], "read_file");
    host.close();
    server.join().unwrap();
}

#[test]
fn third_unknown_only_round_stops_with_a_closed_transcript() {
    let (model, base_url) = model();
    let server = std::thread::spawn(move || {
        for count in 0..3 {
            let (socket, body) = request(&model);
            assert_eq!(body["messages"].as_array().unwrap().len(), 3 + 2 * count);
            reply(
                socket,
                "application/json",
                r#"{"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"reused","type":"function","function":{"name":"other","arguments":"{}"}}]}}]}"#,
            );
        }
        model
    });
    let mut host = Host::spawn();
    host.begin("exhausted", &base_url, false);
    let completion = host.next();
    assert_eq!(event(&completion)["type"], "message.complete");
    let payload = &event(&completion)["payload"];
    assert_eq!(payload["status"], "error");
    assert_eq!(payload["usage"]["calls"], 3);
    assert_eq!(payload["text"], "Model generated invalid tool call: other");
    let end = host.next();
    assert_eq!(end["type"], "turn.end");
    let tail = end["new_messages"].as_array().unwrap();
    assert_eq!(tail.len(), 6);
    assert_eq!(tail[2]["tool_call_id"], "reused");
    assert_eq!(tail[3]["tool_calls"][0]["id"], "reused_d2");
    assert_eq!(tail[4]["tool_call_id"], "reused_d2");
    assert_eq!(
        tail[5],
        json!({"role": "assistant", "content": "Model generated invalid tool call: other"})
    );
    host.close();
    let model = server.join().unwrap();
    model.set_nonblocking(true).unwrap();
    assert_eq!(
        model.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn invalid_session_affinity_is_rejected_before_http_egress() {
    let (listener, base_url) = model();
    listener.set_nonblocking(true).unwrap();
    let mut host = Host::spawn();
    for (attempt, affinity) in [
        json!({"authorization": "override"}),
        json!({"session-id": "id\r\nAuthorization: override"}),
        json!({"session-id": "é"}),
        json!({"session-id": "x".repeat(129)}),
    ]
    .into_iter()
    .enumerate()
    {
        host.begin_with(
            &format!("reject-{attempt}"),
            &base_url,
            false,
            affinity,
            None,
        );
        let completed = host.next();
        assert_eq!(event(&completed)["payload"]["status"], "error");
        assert_eq!(
            event(&completed)["payload"]["error"],
            "invalid session affinity headers"
        );
        assert_eq!(host.next()["type"], "turn.end");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    host.close();
}

#[test]
fn streaming_500_probes_nonstream_once_without_another_logical_call() {
    let (listener, base_url) = model();
    let (released, release) = mpsc::channel();
    let server = std::thread::spawn(move || {
        for (index, stream) in [Some(&Value::Bool(true)), None, Some(&Value::Bool(true))]
            .into_iter()
            .enumerate()
        {
            let (mut socket, body) = request(&listener);
            assert_eq!(body.get("stream"), stream);
            if stream.is_none() {
                assert!(body.get("stream_options").is_none());
            }
            let message = if index == 1 {
                "ignored diagnostic probe failure".to_owned()
            } else {
                format!("\u{0000}failure: {KEY}\r\n{}", "🙂".repeat(600))
            };
            let error =
                json!({"error":{"message":message,"details":"unrelated body field"}}).to_string();
            write!(socket, "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nX-Debug: unrelated header\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{error}", error.len()).unwrap();
        }
        release.recv_timeout(TIMEOUT).unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    });
    let mut host = Host::spawn();
    for rid in ["first", "within-probe-window"] {
        host.begin(rid, &base_url, true);
        let completion = host.next();
        let payload = &event(&completion)["payload"];
        assert_eq!(payload["status"], "error");
        assert_eq!(payload["usage"]["calls"], 0);
        assert!(payload.get("provider_error").is_none());
        let end = host.next();
        assert_eq!(end["type"], "turn.end");
        assert_eq!(end["provider_error"]["status_code"], 500);
        assert_eq!(end["provider_error"]["attempts"], 1);
        let summary = end["provider_error"]["message"].as_str().unwrap();
        assert_eq!(summary.chars().count(), 512);
        assert!(summary.starts_with("failure: [REDACTED]🙂"));
        assert!(!summary.chars().any(char::is_control));
    }
    host.close();
    released.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn rejected_redirect_has_no_provider_error_metadata_or_followup_request() {
    let (listener, base_url) = model();
    let served_url = base_url.clone();
    let (released, release) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = request(&listener);
        write!(socket, "HTTP/1.1 302 Found\r\nLocation: {served_url}/redirect\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        release.recv_timeout(TIMEOUT).unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    });
    let mut host = Host::spawn();
    host.begin("redirect", &base_url, false);
    assert_eq!(event(&host.next())["payload"]["status"], "error");
    let end = host.next();
    assert_eq!(end["type"], "turn.end");
    assert!(end.get("provider_error").is_none());
    host.close();
    released.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn interrupt_during_read_settles_the_accepted_tool_batch_without_replaying() {
    let (listener, base_url) = model();
    let (released, release) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (socket, _) = request(&listener);
        reply(
            socket,
            "application/json",
            r#"{"choices":[{"finish_reason":"tool_calls","message":{"content":null,"tool_calls":[{"id":"reading","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"fixture.txt\"}"}}]}}]}"#,
        );
        release.recv_timeout(TIMEOUT).unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    });
    let mut host = Host::spawn();
    host.begin("tools", &base_url, false);
    assert_eq!(event(&host.next())["type"], "tool.start");
    assert_eq!(host.next()["op"], "authorize");
    host.send(&json!({"type": "interrupt", "sid": "session", "request_id": "stop"}));
    assert_eq!(host.next()["applied"], true);
    let done = host.next();
    assert_eq!(event(&done)["type"], "tool.complete");
    assert_eq!(event(&done)["payload"]["tool_id"], "reading");
    assert_eq!(event(&host.next())["payload"]["status"], "interrupted");
    let turn_end = host.next();
    let rows = turn_end["new_messages"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[1]["content"], "");
    assert_eq!(rows[1]["tool_calls"][0]["id"], "reading");
    assert_eq!(rows[2]["tool_call_id"], "reading");
    assert_eq!(rows[2]["content"], event(&done)["payload"]["result"]);
    assert_eq!(rows[3], json!({"role":"assistant","content":""}));
    host.close();
    released.send(()).unwrap();
    server.join().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn streamed_tool_calls_wait_for_matching_read_policy_in_sequence() {
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let metadata = manifest.metadata().unwrap();
    let identity = json!({
        "dev": metadata.dev(), "ino": metadata.ino(), "size": metadata.size(),
        "mtime_ns": metadata.mtime() * 1_000_000_000 + metadata.mtime_nsec(),
        "ctime_ns": metadata.ctime() * 1_000_000_000 + metadata.ctime_nsec(),
    });
    let (model, base_url) = model();
    let server = std::thread::spawn(move || {
        let (socket, _) = request(&model);
        let arguments =
            |offset: u64| format!(r#"{{"path": "Cargo.toml", "offset": {offset}, "limit": 1}}"#);
        let chunk = |index, id, offset| {
            json!({
                "index": index,
                "id": id,
                "type": "function",
            "function": {"name": "read_file", "arguments": arguments(offset)},
            })
        };
        let body = json!({"choices":[{"delta":{
            "tool_calls":[chunk(1, "second", 2), chunk(0, "first", 1)]
        }}]});
        reply(
            socket,
            "text/event-stream",
            &format!(
                "data: {body}\n\ndata: {{\"usage\":{{\"prompt_tokens\":20,\"completion_tokens\":7,\"prompt_tokens_details\":{{\"cached_tokens\":5,\"cache_write_tokens\":2}}}}}}\n\ndata: [DONE]\n\n"
            ),
        );
        let (socket, request) = request(&model);
        let calls = &request["messages"][3]["tool_calls"];
        assert_eq!(request["messages"][3]["content"], "");
        assert_eq!(calls[0]["id"], "first");
        assert_eq!(calls[1]["id"], "second");
        assert_eq!(
            calls[0]["function"]["arguments"],
            r#"{"limit":1,"offset":1,"path":"Cargo.toml"}"#
        );
        for (index, id, content) in [(4, "first", "approved 1"), (5, "second", "approved 2")] {
            let tool = &request["messages"][index];
            assert_eq!(tool["role"], "tool");
            assert_eq!(tool["tool_call_id"], id);
            assert!(tool.get("name").is_none());
            assert!(tool.get("tool_name").is_none());
            let result: Value = serde_json::from_str(tool["content"].as_str().unwrap()).unwrap();
            assert_eq!(result["content"], content);
        }
        reply(
            socket,
            "text/event-stream",
            concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"!\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"usage\":{\"prompt_tokens\":37,\"completion_tokens\":12,\"prompt_tokens_details\":{\"cached_tokens\":8,\"cache_write_tokens\":3}}}\n\n",
                "data: [DONE]\n\n"
            ),
        );
    });

    let mut host = Host::spawn();
    host.begin("tools", &base_url, true);
    for id in ["first", "second"] {
        let started = host.next();
        assert_eq!(event(&started)["type"], "tool.start");
        assert_eq!(event(&started)["payload"]["tool_id"], id);
    }
    for (id, expected, approved) in [
        ("first", "1|[package]", "approved 1"),
        ("second", "2|name = \"lina-turn-host\"", "approved 2"),
    ] {
        let policy = host.next();
        assert_eq!(policy["type"], "read_file.policy");
        assert_eq!(policy["op"], "authorize");
        assert_eq!(policy["path"], "Cargo.toml");
        let mut ack = json!({
            "type": "read_file.policy.ack", "sid": "session", "request_id": policy["request_id"],
            "turn_id": "tools", "ok": true, "resolved": manifest, "display_path": "Cargo.toml",
            "identity": identity, "max_chars": 100_000, "max_lines": 2000, "max_line_length": 4000,
        });
        let mut stale = ack.clone();
        stale["turn_id"] = json!("previous-turn");
        stale["ok"] = json!(false);
        host.send(&stale);
        host.send(&ack);

        let redaction = host.next();
        assert_eq!(redaction["op"], "redact");
        assert_eq!(redaction["content"].as_str().unwrap().trim_end(), expected);
        ack["request_id"] = redaction["request_id"].clone();
        ack["content"] = json!(approved);
        host.send(&ack);
        let completed = host.next();
        assert_eq!(event(&completed)["type"], "tool.complete");
        assert_eq!(event(&completed)["payload"]["tool_id"], id);
        assert_eq!(event(&completed)["payload"]["result"]["content"], approved);
    }
    let first_delta = host.next();
    assert_eq!(event(&first_delta)["type"], "message.delta");
    assert_eq!(event(&first_delta)["payload"]["text"], "\n\nok");
    assert_eq!(event(&first_delta)["payload"]["offset"], 0);
    let next_delta = host.next();
    assert_eq!(event(&next_delta)["payload"]["text"], "!");
    assert_eq!(event(&next_delta)["payload"]["offset"], 4);
    let completion = host.next();
    assert_eq!(event(&completion)["type"], "message.complete");
    assert_eq!(event(&completion)["payload"]["text"], "ok!");
    let usage = &event(&completion)["payload"]["usage"];
    assert_eq!(usage["context_used"], 37);
    assert_eq!(usage["input"], 39);
    assert_eq!(usage["prompt"], 57);
    assert_eq!(usage["cache_read"], 13);
    assert_eq!(usage["cache_write"], 5);
    let end = host.next();
    assert_eq!(end["message_count"], 6);
    assert_eq!(end["messages"][5]["content"], "ok!");
    assert_eq!(end["messages"][5]["finish_reason"], "stop");
    assert_eq!(end["messages"][4]["tool_name"], "read_file");
    host.close();
    server.join().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn interrupt_allows_already_authorized_read_to_finish_without_a_model_retry() {
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let metadata = manifest.metadata().unwrap();
    let identity = json!({
        "dev": metadata.dev(), "ino": metadata.ino(), "size": metadata.size(),
        "mtime_ns": metadata.mtime() * 1_000_000_000 + metadata.mtime_nsec(),
        "ctime_ns": metadata.ctime() * 1_000_000_000 + metadata.ctime_nsec(),
    });
    let (listener, base_url) = model();
    let (released, release) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (socket, _) = request(&listener);
        reply(
            socket,
            "application/json",
            r#"{"choices":[{"finish_reason":"tool_calls","message":{"content":null,"tool_calls":[{"id":"reading","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"Cargo.toml\",\"limit\":1}"}}]}}]}"#,
        );
        release.recv_timeout(TIMEOUT).unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    });
    let mut host = Host::spawn();
    host.begin("tools", &base_url, false);
    assert_eq!(event(&host.next())["type"], "tool.start");
    let authorize = host.next();
    host.send(&json!({
        "type": "read_file.policy.ack", "sid": "session", "turn_id": "tools",
        "request_id": authorize["request_id"], "ok": true, "resolved": manifest,
        "display_path": "Cargo.toml", "identity": identity,
        "max_chars": 100_000, "max_lines": 2000, "max_line_length": 4000,
    }));
    let redact = host.next();
    assert_eq!(redact["op"], "redact");
    host.send(&json!({"type": "interrupt", "sid": "session", "request_id": "stop"}));
    assert_eq!(host.next()["applied"], true);
    host.send(&json!({
        "type": "read_file.policy.ack", "sid": "session", "turn_id": "tools",
        "request_id": redact["request_id"], "ok": true, "content": "approved",
    }));
    let complete = host.next();
    assert_eq!(event(&complete)["payload"]["result"]["content"], "approved");
    assert_eq!(event(&host.next())["payload"]["status"], "interrupted");
    let end = host.next();
    let persisted: Value =
        serde_json::from_str(end["new_messages"][2]["content"].as_str().unwrap()).unwrap();
    assert_eq!(persisted["content"], "approved");
    host.close();
    released.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn fifo_refusal_keeps_structured_event_and_ascii_escaped_model_content() {
    let (model, base_url) = model();
    let server = std::thread::spawn(move || {
        let (socket, _) = request(&model);
        let call = json!({"id":"fifo","type":"function","function":{
            "name":"read_file","arguments":json!({"path":"é😀"}).to_string()
        }});
        reply(
            socket,
            "application/json",
            &json!({"choices":[{"message":{"tool_calls":[call]}}]}).to_string(),
        );
        let (socket, request) = request(&model);
        let tool = request["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(tool["tool_call_id"], "fifo");
        reply(
            socket,
            "application/json",
            r#"{"choices":[{"message":{"content":"done"}}]}"#,
        );
        tool["content"].as_str().unwrap().to_owned()
    });
    let mut host = Host::spawn();
    host.begin("fifo", &base_url, false);
    assert_eq!(event(&host.next())["type"], "tool.start");
    let policy = host.next();
    assert_eq!(policy["op"], "authorize");
    let refusal = json!({"success":false,"note":"'é😀' is a FIFO (named pipe) — reading refused."});
    host.send(
        &json!({"type":"read_file.policy.ack","sid":"session","turn_id":"fifo",
        "request_id":policy["request_id"],"ok":false,"result":refusal}),
    );
    let complete = host.next();
    assert_eq!(event(&complete)["type"], "tool.complete");
    assert_eq!(event(&complete)["payload"]["result"], refusal);
    while host.next()["type"] != "turn.end" {}
    host.close();
    assert_eq!(
        server.join().unwrap(),
        r#"{"success": false, "note": "'\u00e9\ud83d\ude00' is a FIFO (named pipe) \u2014 reading refused."}"#
    );
}
