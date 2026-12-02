//! The MCP client (lina#1097): a stdio MCP server (the `mcp-fixture` binary) and an HTTP one (below) as the servers
//! named in `<LINA_HOME>/mcp.json`, their tools called through the talk route.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use crate::support::Database;

use super::{alpha, client, data, events, frames, owner, read, send, turns};

/// What a core puts in place of a secret value of a server's `env` or `headers`.
pub(super) const REDACTED: &str = "«redacted-secret»";

/// Posts a message and reads the whole response body, within a minute.
pub(super) async fn post_raw(core: &Core, agent: &str, message: &str) -> String {
    tokio::time::timeout(Duration::from_secs(60), async {
        send(core, agent, message).await.text().await.unwrap()
    })
    .await
    .expect("the turn did not end within a minute")
}

/// The tool results of a request body, `(tool_call_id, content parsed)` in order.
pub(super) fn parsed(body: &Value) -> Vec<(String, Value)> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            (
                message["tool_call_id"].as_str().unwrap().to_owned(),
                serde_json::from_str(message["content"].as_str().unwrap()).unwrap(),
            )
        })
        .collect()
}

/// The names of the tools a request offers.
pub(super) fn offered(body: &Value) -> Vec<&str> {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect()
}

pub(super) fn call(id: &str, name: &str, arguments: Value) -> (String, String, Value) {
    (id.to_owned(), name.to_owned(), arguments)
}

/// Returns once no process has this pid.
async fn gone(pid: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
    {
        assert!(Instant::now() < deadline, "process {pid} still runs");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Posts to the stop path.
pub(super) async fn stop(core: &Core, agent: &str) -> reqwest::Response {
    client()
        .post(format!("{}/{agent}/talk/stop", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
}

/// A fresh LINA_HOME of this test under the target's temporary directory, holding this mcp.json.
pub(super) fn home(name: &str, servers: Value) -> PathBuf {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("mcp.json"),
        json!({"mcpServers": servers}).to_string(),
    )
    .unwrap();
    home
}

/// A core whose LINA_HOME is this directory.
pub(super) fn core(database: &Database, magpie: &Magpie, home: &Path) -> Core {
    Core::start_with(database, magpie, &[("LINA_HOME", home.to_str().unwrap())])
}

/// The log file of one stdio fixture: a fresh path under the target's temporary directory.
pub(super) fn log(name: &str) -> PathBuf {
    let log = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.mcp.log"));
    let _ = fs::remove_file(&log);
    log
}

/// A stdio server entry that runs the fixture with this log, and these other settings.
pub(super) fn stdio(log: &Path, extra: Value) -> Value {
    let mut entry = json!({"command": env!("CARGO_BIN_EXE_mcp-fixture"), "args": [log]});
    entry
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    entry
}

/// The pid a fixture wrote as the first line of its log.
async fn pid(log: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(pid) = fs::read_to_string(log)
            .ok()
            .filter(|text| text.ends_with('\n'))
            .and_then(|text| text.lines().next().map(str::to_owned))
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "no pid in {}", log.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The tools a fixture was called for so far: the `call <tool>` lines of its log.
pub(super) fn called(log: &Path) -> Vec<String> {
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.strip_prefix("call "))
        .map(str::to_owned)
        .collect()
}

/// Returns once a line of the core's stderr contains this text.
pub(super) async fn logged(core: &Core, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !core.stderr().iter().any(|line| line.contains(text)) {
        assert!(
            Instant::now() < deadline,
            "no line with {text:?} in {:?}",
            core.stderr()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

const SESSION: &str = "fixture-session";
const PING: &str = "fixture-ping";

/// A Streamable HTTP MCP server on a local port, in this process. It refuses (401) a request without the header it was
/// started with, and a request after `initialize` without the session id it handed out (400). It answers `echo` as one
/// server-sent `message` event and the other calls as JSON; `crash` closes the connection, `hang` never answers.
/// `sample` streams a sampling/createMessage request first and its result only once the client posted its answer;
/// `deaf` streams a ping and never answers the client's POST of its answer, nor the call. `chatty` streams a ping again a
/// moment after each answer and never answers the call. `pinged` pings the client inside the call's event stream and
/// answers only once the ping's reply is posted.
struct Http {
    address: SocketAddr,
    calls: Arc<Mutex<Vec<String>>>,
    refused: Arc<AtomicUsize>,
    pong: Arc<Pong>,
}

/// The response the client posted to the fixture's ping.
#[derive(Default)]
struct Pong {
    reply: Mutex<Option<Value>>,
    arrived: Condvar,
}

/// The responses the client posted to the server's own requests, from whichever connection got them to the call that
/// waits for one.
struct Answers {
    posted: mpsc::Sender<Value>,
    received: Mutex<mpsc::Receiver<Value>>,
}

impl Http {
    /// A server that wants this header, its name in lower case.
    fn start(header: (&'static str, &'static str)) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let refused = Arc::new(AtomicUsize::new(0));
        let pong = Arc::new(Pong::default());
        let (seen, turned, ponged) = (Arc::clone(&calls), Arc::clone(&refused), Arc::clone(&pong));
        let (posted, received) = mpsc::channel();
        let answers = Arc::new(Answers {
            posted,
            received: Mutex::new(received),
        });
        thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let (seen, turned, answers) =
                    (Arc::clone(&seen), Arc::clone(&turned), Arc::clone(&answers));
                let ponged = Arc::clone(&ponged);
                thread::spawn(move || {
                    connection(socket, header, &seen, &turned, &answers, &ponged);
                });
            }
        });
        Self {
            address,
            calls,
            refused,
            pong,
        }
    }

    fn url(&self) -> String {
        format!("http://{}/mcp", self.address)
    }

    /// The tools of the `tools/call` requests it answered or held so far.
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    /// How many requests it turned away.
    fn refused(&self) -> usize {
        self.refused.load(Ordering::SeqCst)
    }

    /// The reply to its ping, if one was posted.
    fn pong(&self) -> Option<Value> {
        self.pong.reply.lock().unwrap().clone()
    }
}

/// The requests of one connection, until the client closes it.
fn connection(
    socket: TcpStream,
    header: (&str, &str),
    calls: &Mutex<Vec<String>>,
    refused: &AtomicUsize,
    answers: &Answers,
    pong: &Pong,
) {
    let mut reader = BufReader::new(socket);
    while let Some((method, _, headers, body)) = read_request(&mut reader) {
        let socket = reader.get_mut();
        if headers.get(header.0).map(String::as_str) != Some(header.1) {
            refused.fetch_add(1, Ordering::SeqCst);
            respond(socket, 401, "application/json", &[], "{}");
            continue;
        }
        match method.as_str() {
            "POST" => {}
            "DELETE" => {
                respond(socket, 200, "text/plain", &[], "");
                continue;
            }
            _ => {
                respond(socket, 405, "text/plain", &[], "");
                continue;
            }
        }
        let message: Value = serde_json::from_slice(&body).unwrap_or_default();
        let rpc = message["method"].as_str().unwrap_or_default();
        if rpc != "initialize" && headers.get("mcp-session-id").map(String::as_str) != Some(SESSION)
        {
            refused.fetch_add(1, Ordering::SeqCst);
            respond(socket, 400, "application/json", &[], "{}");
            continue;
        }
        // A response to the server's own request goes to the call that waits for it; the reply to the fixture's ping is
        // kept for the test to read, and the answer to `deaf`'s ping is held unanswered until the end of the test process.
        if message.get("method").is_none() {
            if message["id"] == "deaf-1" {
                loop {
                    thread::park();
                }
            }
            if message["id"] == PING {
                *pong.reply.lock().unwrap() = Some(message);
                pong.arrived.notify_all();
            } else {
                let _ = answers.posted.send(message);
            }
            respond(socket, 202, "text/plain", &[], "");
            continue;
        }
        // A notification has no id and no answer.
        let Some(id) = message.get("id") else {
            respond(socket, 202, "text/plain", &[], "");
            continue;
        };
        let reply = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
        let json_reply = |socket: &mut TcpStream, result: Value, extra: &[(&str, &str)]| {
            respond(
                socket,
                200,
                "application/json",
                extra,
                &reply(result).to_string(),
            );
        };
        match rpc {
            "initialize" => json_reply(
                socket,
                json!({
                    "protocolVersion": message["params"]["protocolVersion"],
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "mcp-fixture-http", "version": "0"},
                }),
                &[("Mcp-Session-Id", SESSION)],
            ),
            "tools/list" => json_reply(socket, json!({"tools": tools()}), &[]),
            "tools/call" => {
                let params = &message["params"];
                let tool = params["name"].as_str().unwrap_or_default();
                calls.lock().unwrap().push(tool.to_owned());
                match tool {
                    "echo" => {
                        let text = params["arguments"]["text"].as_str().unwrap_or_default();
                        let result = reply(content(&format!("echo: {text}")));
                        respond(socket, 200, "text/event-stream", &[], &event(&result));
                    }
                    "env" => {
                        let name = params["arguments"]["name"].as_str().unwrap_or_default();
                        let value = std::env::var(name).unwrap_or_default();
                        json_reply(socket, content(&value), &[]);
                    }
                    // The stream has no length, so closing the connection ends it.
                    "sample" => {
                        let asked = json!({"jsonrpc": "2.0", "id": "asked-1",
                            "method": "sampling/createMessage", "params": {}});
                        let _ = write!(
                            socket,
                            "HTTP/1.1 200 Fixture\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                             event: message\ndata: {asked}\n\n"
                        );
                        let answer = answers.received.lock().unwrap().recv().unwrap();
                        let text = answer["error"]["message"]
                            .as_str()
                            .map_or_else(|| answer["result"].to_string(), str::to_owned);
                        let _ = write!(
                            socket,
                            "event: message\ndata: {}\n\n",
                            reply(content(&text))
                        );
                        return;
                    }
                    "deaf" => {
                        let asked = json!({"jsonrpc": "2.0", "id": "deaf-1", "method": "ping"});
                        let _ = write!(
                            socket,
                            "HTTP/1.1 200 Fixture\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                             event: message\ndata: {asked}\n\n"
                        );
                        loop {
                            thread::park();
                        }
                    }
                    // Each ping waits for the answer to the one before; a client that left ends it.
                    "chatty" => {
                        let _ = write!(
                            socket,
                            "HTTP/1.1 200 Fixture\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
                        );
                        for ping in 1_u64.. {
                            let asked = json!({"jsonrpc": "2.0", "id": format!("chatty-{ping}"), "method": "ping"});
                            let answered = write!(socket, "event: message\ndata: {asked}\n\n")
                                .is_ok()
                                && answers
                                    .received
                                    .lock()
                                    .unwrap()
                                    .recv_timeout(Duration::from_secs(5))
                                    .is_ok();
                            if !answered {
                                return;
                            }
                            thread::sleep(Duration::from_millis(300));
                        }
                    }
                    // The stream stays open until the ping is answered, and closes without a result if it is not.
                    "pinged" => {
                        let ping = json!({"jsonrpc": "2.0", "id": PING, "method": "ping"});
                        let head = "HTTP/1.1 200 Fixture\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                        let _ = socket.write_all(format!("{head}{}", event(&ping)).as_bytes());
                        let _ = socket.flush();
                        let (answer, _) = pong
                            .arrived
                            .wait_timeout_while(
                                pong.reply.lock().unwrap(),
                                Duration::from_secs(10),
                                |answer| answer.is_none(),
                            )
                            .unwrap();
                        if *answer == Some(json!({"jsonrpc": "2.0", "id": PING, "result": {}})) {
                            let result = reply(content("pong answered"));
                            let _ = socket.write_all(event(&result).as_bytes());
                        }
                        return;
                    }
                    // The connection closes with the answer unsent.
                    "crash" => return,
                    // Never answered; the thread waits for the end of the test process.
                    _ => loop {
                        thread::park();
                    },
                }
            }
            method => {
                let error = json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": format!("no method {method}")}});
                respond(socket, 200, "application/json", &[], &error.to_string());
            }
        }
    }
}

/// One request a fixture read: its method, its path, its headers (names in lower case) and its body.
pub(super) type Request = (String, String, BTreeMap<String, String>, Vec<u8>);

/// The next request, or none at the end of the connection.
pub(super) fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Request> {
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let mut headers = BTreeMap::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let length = headers
        .get("content-length")
        .and_then(|length| length.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some((method, path, headers, body))
}

pub(super) fn respond(
    socket: &mut TcpStream,
    status: u16,
    content_type: &str,
    headers: &[(&str, &str)],
    body: &str,
) {
    let mut head = format!(
        "HTTP/1.1 {status} Fixture\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let _ = socket.write_all(format!("{head}\r\n{body}").as_bytes());
}

/// One server-sent `message` event.
fn event(message: &Value) -> String {
    format!("event: message\ndata: {message}\n\n")
}

pub(super) fn content(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}]})
}

fn tools() -> Value {
    let schema = |properties: Value| json!({"type": "object", "properties": properties});
    json!([
        {"name": "echo", "description": "Says the text back.",
            "inputSchema": schema(json!({"text": {"type": "string"}}))},
        {"name": "env", "description": "The value of an environment variable of this server.",
            "inputSchema": schema(json!({"name": {"type": "string"}}))},
        {"name": "crash", "description": "Ends this server mid-call.", "inputSchema": schema(json!({}))},
        {"name": "hang", "description": "Never answers.", "inputSchema": schema(json!({}))},
        {"name": "sample", "description": "Asks the client for a sampling message.", "inputSchema": schema(json!({}))},
        {"name": "deaf", "description": "Pings the client and never takes its answer.", "inputSchema": schema(json!({}))},
        {"name": "chatty", "description": "Pings the client again and again and never answers.",
            "inputSchema": schema(json!({}))},
        {"name": "pinged", "description": "Pings the client before it answers.", "inputSchema": schema(json!({}))},
    ])
}

#[tokio::test]
async fn one_stdio_one_http_and_a_broken_server() {
    let database = support::database("mcp_one_each");
    alpha(&database);
    let files = log("mcp_one_each");
    let web = Http::start(("x-fixture-key", "key-1"));
    let home = home(
        "mcp_one_each",
        json!({
            "files": stdio(&files, json!({})),
            "web": {"url": web.url(), "headers": {"X-Fixture-Key": "key-1"}},
            "broken": {"command": "/nonexistent/lina-mcp-server"},
        }),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            call("call_files", "mcp__files__echo", json!({"text": "one"})),
            call("call_web", "mcp__web__echo", json!({"text": "two"})),
        ]),
        Reply::Stream(vec!["Both said it.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = frames(&post_raw(&core, "alpha", "Use both servers.").await);

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let tools = offered(&sent[0].body);
    for name in ["mcp__files__echo", "mcp__web__echo"] {
        assert!(tools.contains(&name), "{name} is not in {tools:?}");
    }
    assert!(
        tools.iter().all(|name| !name.starts_with("mcp__broken__")),
        "{tools:?}"
    );
    assert_eq!(called(&files), ["echo"]);
    assert_eq!(web.calls(), ["echo"]);
    assert_eq!(web.refused(), 0);
    assert_eq!(
        parsed(&sent[1].body),
        [
            ("call_files".to_owned(), json!({"result": "echo: one"})),
            ("call_web".to_owned(), json!({"result": "echo: two"})),
        ]
    );
    assert_eq!(data(&frames, "assistant.completed").len(), 1);
    assert_eq!(data(&frames, "run.completed").len(), 1);
    assert!(data(&frames, "error").is_empty());
    logged(&core, "mcp server 'broken' did not start").await;
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_crash_or_a_timeout_is_an_error_result() {
    let database = support::database("mcp_crash_timeout");
    alpha(&database);
    let home = home(
        "mcp_crash_timeout",
        json!({
            "crashy": stdio(&log("mcp_crashy"), json!({})),
            "hangy": stdio(&log("mcp_hangy"), json!({"timeout": 1})),
        }),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            call("call_crash", "mcp__crashy__crash", json!({})),
            call("call_hang", "mcp__hangy__hang", json!({})),
        ]),
        Reply::Stream(vec!["Neither answered.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = frames(&post_raw(&core, "alpha", "Call both.").await);

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results = parsed(&sent[1].body);
    let ids: Vec<&str> = results.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["call_crash", "call_hang"]);
    for ((_, result), server) in results.iter().zip(["crashy", "hangy"]) {
        let error = result["error"]
            .as_str()
            .unwrap_or_else(|| panic!("{result}"));
        assert!(error.contains(server), "{error:?} does not name {server}");
    }
    assert_eq!(data(&frames, "assistant.completed").len(), 1);
    assert_eq!(data(&frames, "run.completed").len(), 1);
    assert!(data(&frames, "error").is_empty());
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_request_of_the_server_during_a_call_is_answered() {
    let database = support::database("mcp_sample");
    alpha(&database);
    let files = log("mcp_sample");
    let web = Http::start(("x-fixture-key", "key-1"));
    // A call that never gets its answer fails within seconds. The stdio fixture reads its lines in order, so the ping
    // goes to a server of its own.
    let home = home(
        "mcp_sample",
        json!({
            "files": stdio(&files, json!({"timeout": 5})),
            "pinger": stdio(&log("mcp_sample_ping"), json!({"timeout": 5})),
            "web": {"url": web.url(), "headers": {"X-Fixture-Key": "key-1"}, "timeout": 5},
        }),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            call("call_files", "mcp__files__sample", json!({})),
            call("call_web", "mcp__web__sample", json!({})),
            call("call_ping", "mcp__pinger__ping", json!({})),
        ]),
        Reply::Stream(vec!["Neither sampled.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = frames(&post_raw(&core, "alpha", "Sample on both.").await);

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let refusal = json!({"result": "sampling/createMessage is not supported"});
    assert_eq!(
        parsed(&sent[1].body),
        [
            ("call_files".to_owned(), refusal.clone()),
            ("call_web".to_owned(), refusal),
            ("call_ping".to_owned(), json!({"result": "{}"})),
        ]
    );
    assert_eq!(data(&frames, "run.completed").len(), 1);
    assert!(data(&frames, "error").is_empty());
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_ping_inside_a_call_stream_is_answered_and_the_call_returns() {
    let database = support::database("mcp_ping");
    alpha(&database);
    let web = Http::start(("x-fixture-key", "key-1"));
    let home = home(
        "mcp_ping",
        json!({
            "web": {"url": web.url(), "headers": {"X-Fixture-Key": "key-1"}, "timeout": 3},
        }),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_ping", "mcp__web__pinged", json!({}))]),
        Reply::Stream(vec!["It answered.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = frames(&post_raw(&core, "alpha", "Call the pinging tool.").await);

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        parsed(&sent[1].body),
        [("call_ping".to_owned(), json!({"result": "pong answered"}))]
    );
    assert_eq!(web.calls(), ["pinged"]);
    assert_eq!(
        web.pong(),
        Some(json!({"jsonrpc": "2.0", "id": PING, "result": {}}))
    );
    // The fixture turns away a post without the session id, the ping's reply too.
    assert_eq!(web.refused(), 0);
    assert_eq!(data(&frames, "assistant.completed").len(), 1);
    assert!(data(&frames, "error").is_empty());
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_reply_the_server_never_takes_times_the_call_out() {
    let database = support::database("mcp_deaf");
    alpha(&database);
    let web = Http::start(("x-fixture-key", "key-1"));
    let home = home(
        "mcp_deaf",
        json!({"web": {"url": web.url(), "headers": {"X-Fixture-Key": "key-1"}, "timeout": 1}}),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_deaf", "mcp__web__deaf", json!({}))]),
        Reply::Stream(vec!["It never listened.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = frames(&post_raw(&core, "alpha", "Ping it.").await);

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        parsed(&sent[1].body),
        [(
            "call_deaf".to_owned(),
            json!({"error": "mcp server 'web': the call timed out after 1s"})
        )]
    );
    assert_eq!(data(&frames, "run.completed").len(), 1);
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_server_that_keeps_pinging_still_times_the_call_out() {
    let database = support::database("mcp_chatty");
    alpha(&database);
    let web = Http::start(("x-fixture-key", "key-1"));
    let home = home(
        "mcp_chatty",
        json!({"web": {"url": web.url(), "headers": {"X-Fixture-Key": "key-1"}, "timeout": 1}}),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_chatty", "mcp__web__chatty", json!({}))]),
        Reply::Stream(vec!["It only pinged.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = frames(&post_raw(&core, "alpha", "Call it.").await);

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        parsed(&sent[1].body),
        [(
            "call_chatty".to_owned(),
            json!({"error": "mcp server 'web': the call timed out after 1s"})
        )]
    );
    assert_eq!(data(&frames, "run.completed").len(), 1);
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_stop_during_an_mcp_call_interrupts_the_turn() {
    let database = support::database("mcp_stop");
    alpha(&database);
    let files = log("mcp_stop");
    let home = home("mcp_stop", json!({"files": stdio(&files, json!({}))}));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![call("call_hang", "mcp__files__hang", json!({}))]),
        Reply::Stream(vec!["Never said.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);
    let mut running = send(&core, "alpha", "Call the hanging tool.").await;
    let mut body = String::new();
    read(&mut running, &mut body, Some("event: tool.started")).await;
    // The server holds the call, so the stop meets a call that waits for an answer.
    let deadline = Instant::now() + Duration::from_secs(30);
    while called(&files) != ["hang"] {
        assert!(Instant::now() < deadline, "the server never got the call");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(stop(&core, "alpha").await.status(), 204);

    tokio::time::timeout(Duration::from_secs(10), read(&mut running, &mut body, None))
        .await
        .expect("the stream did not end within 10 s of the stop");
    let frames = frames(&body);
    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.cancelled", "done"]);
    assert_eq!(turns(&database).await, ["interrupted"]);
    assert_eq!(magpie.requests().len(), 1);
}

#[tokio::test]
async fn stopping_the_core_leaves_no_server() {
    let database = support::database("mcp_no_orphan");
    alpha(&database);
    let files = log("mcp_no_orphan");
    let home = home("mcp_no_orphan", json!({"files": stdio(&files, json!({}))}));
    let magpie = Magpie::start(Vec::new());
    let core = core(&database, &magpie, &home);
    let pid = pid(&files).await;

    // Drop kills the core with SIGKILL, so only the end of the server's stdin can end the server.
    drop(core);

    gone(&pid).await;
}

#[tokio::test]
async fn no_secret_in_logs_events_or_rows() {
    const ENV_SECRET: &str = "s3cr3t-value-123";
    const HEADER_SECRET: &str = "h3ader-secret-456";
    const AUTHORIZATION: &str = "Bearer h3ader-secret-456";
    let database = support::database("mcp_secrets");
    alpha(&database);
    let files = log("mcp_secrets");
    let web = Http::start(("authorization", AUTHORIZATION));
    let home = home(
        "mcp_secrets",
        json!({
            "files": stdio(&files, json!({"env": {"LINA_FIXTURE_SECRET": ENV_SECRET}})),
            "web": {"url": web.url(), "headers": {"Authorization": AUTHORIZATION}},
        }),
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            call(
                "call_env",
                "mcp__files__env",
                json!({"name": "LINA_FIXTURE_SECRET"}),
            ),
            call("call_web", "mcp__web__echo", json!({"text": "hello"})),
        ]),
        Reply::Stream(vec!["Done.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let body = post_raw(&core, "alpha", "Read the secret.").await;

    // The fixture got its env, and the web server got its header: the result carries the secret's mask, the server
    // accepted every request, and the mask is what the model, the frames and the rows have.
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        parsed(&sent[1].body),
        [
            ("call_env".to_owned(), json!({"result": REDACTED})),
            ("call_web".to_owned(), json!({"result": "echo: hello"})),
        ]
    );
    assert_eq!(web.calls(), ["echo"]);
    assert_eq!(web.refused(), 0);
    // The fixture's own stderr line carries the secret; the core forwards it masked.
    logged(&core, &format!("lina-core: mcp files: ready {REDACTED}")).await;
    let owner = owner(&database).await;
    let rows: Vec<String> = owner
        .query(
            "SELECT coalesce(content, '') || coalesce(tool_calls::text, '') FROM memory.messages",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert!(rows.iter().any(|row| row.contains(REDACTED)), "{rows:?}");
    let stderr = core.stderr().join("\n");
    let rows = rows.join("\n");
    for (name, secret) in [
        ("the env value", ENV_SECRET),
        ("the header value", HEADER_SECRET),
    ] {
        for (place, text) in [
            ("stderr", &stderr),
            ("talk response", &body),
            ("rows", &rows),
        ] {
            assert!(!text.contains(secret), "{name} is in the {place}");
        }
    }
}
