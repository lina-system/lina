//! A mock magpie on a local port: it plays one reply per request, the next scripted one, the first
//! unused one of the request's key, or what a function answers to it, and records every request
//! for the test to read. Each connection carries one request, so a client that restarts or goes
//! away mid-request does not disturb the next one. A request for embeddings takes no scripted reply
//! and is not recorded: [`Magpie::embeddings`] says what answers it. The first `GET /models` is the
//! core's startup read of the list, so it also takes no scripted reply and is not recorded. A later
//! `GET /models` takes the next scripted reply only when that reply is a model list, which is how the
//! app's model reads are played. Any other later read is a core that started again: it is not recorded
//! and takes no chat step. After [`Magpie::models`], every `GET /models` answers with that list the same way.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

pub enum Reply {
    /// This HTTP status with this body, sent as JSON.
    Status(u16, String),
    /// Each chunk streamed as its own chat-completions delta, then a finish, then the usage event
    /// when there is one, then `[DONE]`.
    Stream(Vec<String>, Option<Value>),
    /// HTTP 503 with `Retry-After` in seconds and a JSON error body.
    Busy(u64),
    /// HTTP 429 with `Retry-After` in seconds and a JSON error body whose message names a model and a status.
    Limited(u64),
    /// Each chunk streamed as its own delta, then the reply ends without a finish or `[DONE]`.
    Broken(Vec<String>),
    /// A stream that carries only reasoning, then ends without a finish or `[DONE]`.
    Cut,
    /// Each chunk streamed as its own delta, then the reply stays open with no end.
    Hold(Vec<String>),
    /// Each chunk streamed as its own delta, then nothing until the test sends on (or drops) the
    /// gate's sender, then the reply ends as `Stream` with no usage does. The mock answers no other
    /// request while it waits.
    Gated(Vec<String>, Receiver<()>),
    /// Each chunk streamed as its own delta with this pause after it, then the reply ends as
    /// `Stream` with no usage does. The mock answers no other request while it streams.
    Slow(Vec<String>, Duration),
    /// Each call `(id, name, arguments)` streamed as chat-completions `tool_calls` deltas: its id
    /// and name, then its arguments in two fragments; then a `tool_calls` finish and `[DONE]`.
    Calls(Vec<(String, String, Value)>),
    /// `Calls`, then this usage event.
    Asked(Vec<(String, String, Value)>, Value),
    /// Each chunk streamed as content, then each call as in `Calls`, its arguments sent as this
    /// text, which need not be JSON.
    Said(Vec<String>, Vec<(String, String, String)>),
    /// Nothing until the test sends on (or drops) the gate's sender, then the calls as `Calls`.
    GatedCalls(Vec<(String, String, Value)>, Receiver<()>),
    /// The tool-call deltas of `Calls` with no content, no finish and no `[DONE]`, so the stream ends early.
    BrokenCalls(Vec<(String, String, Value)>),
    /// This HTTP status with these headers and this body, sent as JSON.
    Headed(u16, Vec<(String, String)>, String),
    /// One message whose text and calls come in this order, each in a delta of its own; then the finish, which is
    /// `tool_calls` when the message has a call, the usage event when there is one, and `[DONE]`.
    Mixed(Vec<Part>, Option<Value>),
    /// HTTP 200 and this body as an event stream, sent as it is.
    Raw(String),
}

/// One part of a [`Reply::Mixed`] message.
pub enum Part {
    Text(String),
    /// `(id, name, arguments)`.
    Call(String, String, Value),
}

/// A reply to a model request at `path` that starts its event stream and ends with no terminal event, in the shape
/// of the API the path belongs to: chat completions, `/v1/messages` or `/responses`.
pub fn started(path: &str) -> Reply {
    let path = path.split('?').next().unwrap_or(path);
    let (name, event) = if path.ends_with("/responses") {
        (
            None,
            json!({"type": "response.created", "response": {"id": "resp_cut", "status": "in_progress"}}),
        )
    } else if path.ends_with("/v1/messages") {
        (
            Some("message_start"),
            json!({"type": "message_start",
                "message": {"id": "msg_cut", "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        )
    } else {
        (
            None,
            json!({"choices": [{"index": 0, "delta": {"content": "x"}, "finish_reason": null}]}),
        )
    };
    let name = name.map_or_else(String::new, |name| format!("event: {name}\n"));
    Reply::Raw(format!("{name}data: {event}\n\n"))
}

#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    /// Names in lower case.
    pub headers: BTreeMap<String, String>,
    pub body: Value,
}

type Listed = (String, Vec<String>);

/// What embedding one text gives.
pub enum Embed {
    /// This vector.
    Vector(Vec<f32>),
    /// The request is longer than the model takes.
    TooLong,
    /// The endpoint failed.
    Fail,
    /// The gateway refuses the model as unknown.
    Unknown,
}

/// What one text embeds as.
type Embedder = Box<dyn Fn(&str) -> Embed + Send>;

pub struct Magpie {
    address: SocketAddr,
    catalog: Arc<Mutex<Option<Vec<Listed>>>>,
    embedder: Arc<Mutex<Option<Embedder>>>,
    requests: Arc<Mutex<Vec<Request>>>,
    written: Arc<AtomicUsize>,
}

impl Magpie {
    pub fn start(replies: Vec<Reply>) -> Self {
        let script = Arc::new(Mutex::new(VecDeque::from(replies)));
        let queued = Arc::clone(&script);
        Self::serve(LaterModels::Queue(script), move |_| {
            queued.lock().unwrap().pop_front().unwrap_or_else(none_left)
        })
    }

    /// A mock whose reply to each request is what `answer` says to it.
    pub fn answering(answer: impl FnMut(&Request) -> Reply + Send + 'static) -> Self {
        // The closure answers chat. A core that starts again reads the model list, and that read is not a chat step.
        Self::serve(LaterModels::Unread, answer)
    }

    fn serve(
        script: LaterModels,
        mut answer: impl FnMut(&Request) -> Reply + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let written = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&written);
        let embedder = Arc::new(Mutex::new(None));
        let embeds = Arc::clone(&embedder);
        let catalog = Arc::new(Mutex::new(None));
        let listed = Arc::clone(&catalog);
        let probed = Arc::new(AtomicBool::new(false));
        let startup = Arc::clone(&probed);
        let later = script;
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for socket in listener.incoming() {
                // A client that went away before its request was read uses no reply.
                let Ok((socket, request)) = socket.and_then(read_request) else {
                    continue;
                };
                if request.path.ends_with("/embeddings") {
                    // A client that went away must not stop the next one.
                    let _ = write_reply(socket, embedded(&embeds, &request));
                    continue;
                }
                if let Some(reply) = models_reply(&request.path, &listed, &startup, &later) {
                    let _ = write_reply(socket, reply);
                    continue;
                }
                recorded.lock().unwrap().push(request.clone());
                let reply = answer(&request);
                // A client that went away mid-reply must not stop the next one.
                if let Ok(open) = write_reply(socket, reply) {
                    held.extend(open);
                    count.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        Self {
            address,
            catalog,
            embedder,
            requests,
            written,
        }
    }

    /// A mock for clients that ask at once: each request is answered on its own thread with the first unused reply of
    /// its key, so a reply that waits holds back only its own request.
    pub fn keyed(key: fn(&Request) -> &'static str, replies: Vec<(&'static str, Reply)>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let written = Arc::new(AtomicUsize::new(0));
        let replies = Arc::new(Mutex::new(replies));
        let held = Arc::new(Mutex::new(Vec::new()));
        let (recorded, count) = (Arc::clone(&requests), Arc::clone(&written));
        let embedder = Arc::new(Mutex::new(None));
        let embeds = Arc::clone(&embedder);
        let catalog = Arc::new(Mutex::new(None));
        let probed = Arc::new(AtomicBool::new(false));
        let (listed, startup) = (Arc::clone(&catalog), Arc::clone(&probed));
        let later = LaterModels::Unread;
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let (recorded, count) = (Arc::clone(&recorded), Arc::clone(&count));
                let (replies, held) = (Arc::clone(&replies), Arc::clone(&held));
                let embeds = Arc::clone(&embeds);
                let (listed, startup) = (Arc::clone(&listed), Arc::clone(&startup));
                let later = later.clone();
                std::thread::spawn(move || {
                    let Ok((socket, request)) = socket.and_then(read_request) else {
                        return;
                    };
                    if request.path.ends_with("/embeddings") {
                        let _ = write_reply(socket, embedded(&embeds, &request));
                        return;
                    }
                    if let Some(reply) = models_reply(&request.path, &listed, &startup, &later) {
                        let _ = write_reply(socket, reply);
                        return;
                    }
                    let reply = {
                        // Recorded under the replies' lock, so the requests are in the order their replies were taken.
                        let mut replies = replies.lock().unwrap();
                        let first = replies.iter().position(|(of, _)| *of == key(&request));
                        recorded.lock().unwrap().push(request);
                        first.map(|at| replies.remove(at).1)
                    };
                    if let Ok(open) = write_reply(socket, reply.unwrap_or_else(none_left)) {
                        held.lock().unwrap().extend(open);
                        count.fetch_add(1, Ordering::SeqCst);
                    }
                });
            }
        });
        Self {
            address,
            catalog,
            embedder,
            requests,
            written,
        }
    }

    /// `GET /models` answers with these ids and takes no scripted reply. The core reads the list once before it listens.
    pub fn models<S: AsRef<str>>(&self, ids: impl IntoIterator<Item = S>) {
        *self.catalog.lock().unwrap() = Some(
            ids.into_iter()
                .map(|id| (id.as_ref().to_owned(), Vec::new()))
                .collect(),
        );
    }

    /// `GET /models` answers with these ids, each with its `reasoning_levels`, as [`Magpie::models`] does. A model
    /// with no levels names none.
    pub fn models_with_levels(&self, models: &[(&str, &[&str])]) {
        *self.catalog.lock().unwrap() = Some(
            models
                .iter()
                .map(|(id, levels)| {
                    (
                        (*id).to_owned(),
                        levels.iter().map(|level| (*level).to_owned()).collect(),
                    )
                })
                .collect(),
        );
    }

    /// Answers each later request for embeddings with the vector `embedder` gives each of its texts, and with HTTP 500
    /// when it gives one of them none. Until then such a request gets HTTP 404.
    pub fn embeddings(&self, embedder: impl Fn(&str) -> Option<Vec<f32>> + Send + 'static) {
        self.embeddings_each(move |text| match embedder(text) {
            Some(vector) => Embed::Vector(vector),
            None => Embed::Fail,
        });
    }

    /// Answers each later request for embeddings with what `embedder` says of each text. An [`Embed::TooLong`] text
    /// refuses the whole request as longer than the model. Until then such a request gets HTTP 404.
    pub fn embeddings_each(&self, embedder: impl Fn(&str) -> Embed + Send + 'static) {
        *self.embedder.lock().unwrap() = Some(Box::new(embedder));
    }

    pub fn base_url(&self) -> String {
        format!("http://{}/v1", self.address)
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    /// The replies sent whole so far; a `Hold` counts once its last chunk is sent.
    pub fn written(&self) -> usize {
        self.written.load(Ordering::SeqCst)
    }
}

/// What a `GET /models` after the startup read does.
#[derive(Clone)]
enum LaterModels {
    /// Not recorded. A core that started again is reading the list, which is not a chat step.
    Unread,
    /// Recorded when the next scripted reply is a model list. Otherwise the same as [`Unread`](Self::Unread).
    Queue(Arc<Mutex<VecDeque<Reply>>>),
}

/// The startup `GET /models`, or every one of them once [`Magpie::models`] is set. None leaves the request to the script.
fn models_reply(
    path: &str,
    catalog: &Mutex<Option<Vec<Listed>>>,
    probed: &AtomicBool,
    later: &LaterModels,
) -> Option<Reply> {
    let path = path.split('?').next().unwrap_or(path);
    if !path.ends_with("/models") {
        return None;
    }
    if let Some(models) = catalog.lock().unwrap().clone() {
        let data: Vec<Value> = models
            .iter()
            .map(|(id, levels)| {
                if levels.is_empty() {
                    json!({"id": id})
                } else {
                    json!({"id": id, "reasoning_levels": levels})
                }
            })
            .collect();
        return Some(Reply::Status(
            200,
            json!({"object": "list", "data": data}).to_string(),
        ));
    }
    // The core reads the list before it listens, and again when it starts over. Neither read is a chat step.
    // A model list left in the script is the app's own read, so that one is played.
    if probed.swap(true, Ordering::SeqCst) {
        return match later {
            LaterModels::Unread => Some(models_unread()),
            LaterModels::Queue(script) => {
                if script.lock().unwrap().front().is_some_and(model_list) {
                    None
                } else {
                    Some(models_unread())
                }
            }
        };
    }
    Some(models_unread())
}

fn models_unread() -> Reply {
    Reply::Status(
        404,
        json!({"error": {"message": "models unread"}}).to_string(),
    )
}

/// A scripted `GET /models` body: a list whose rows name a model. A quota or usage list does not.
fn model_list(reply: &Reply) -> bool {
    let Reply::Status(200, body) = reply else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    value["data"].as_array().is_some_and(|rows| {
        rows.iter().any(|row| {
            row.get("id").and_then(Value::as_str).is_some()
                || row.get("object").and_then(Value::as_str) == Some("model")
        })
    })
}

/// The reply to a request for embeddings.
fn embedded(embedder: &Mutex<Option<Embedder>>, request: &Request) -> Reply {
    let failed = |status, message: &str| {
        Reply::Status(status, json!({"error": {"message": message}}).to_string())
    };
    let embedder = embedder.lock().unwrap();
    let Some(embedder) = embedder.as_ref() else {
        return failed(404, "no embeddings");
    };
    let mut data = Vec::new();
    for (index, text) in request.body["input"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        match embedder(text.as_str().unwrap_or_default()) {
            Embed::Vector(vector) => data.push(json!({"index": index, "embedding": vector})),
            Embed::TooLong => {
                return Reply::Status(
                    400,
                    json!({"error": {"code": "context_length_exceeded", "message": "maximum context length exceeded"}}).to_string(),
                );
            }
            Embed::Fail => return failed(500, "the embedder failed"),
            Embed::Unknown => return failed(404, "magpie knows no model"),
        }
    }
    Reply::Status(200, json!({"data": data}).to_string())
}

fn none_left() -> Reply {
    Reply::Status(
        500,
        r#"{"error":{"message":"no scripted reply left"}}"#.into(),
    )
}

fn read_request(socket: TcpStream) -> io::Result<(TcpStream, Request)> {
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(socket);
    let line = read_line(&mut reader)?;
    let mut start = line.split_whitespace();
    let method = start.next().unwrap_or_default().to_owned();
    let path = start.next().unwrap_or_default().to_owned();
    let mut headers = BTreeMap::new();
    loop {
        let line = read_line(&mut reader)?;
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
    reader.read_exact(&mut body)?;
    let request = Request {
        method,
        path,
        headers,
        body: serde_json::from_slice(&body).unwrap_or_default(),
    };
    Ok((reader.into_inner(), request))
}

fn read_line(reader: &mut BufReader<TcpStream>) -> io::Result<String> {
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(line)
}

/// The socket of a reply that stays open.
fn write_reply(mut socket: TcpStream, reply: Reply) -> io::Result<Option<TcpStream>> {
    let mut extra = String::new();
    let (status, content_type, parts) = match reply {
        Reply::Hold(chunks) => {
            // No length, so the body runs until the connection ends.
            write!(
                socket,
                "HTTP/1.1 200 Mock\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
            )?;
            for chunk in chunks {
                let event = json!({"choices": [{"index": 0, "delta": {"content": chunk}}]});
                write!(socket, "data: {event}\n\n")?;
                socket.flush()?;
            }
            return Ok(Some(socket));
        }
        Reply::Gated(chunks, gate) => {
            // No length, so the body ends when the socket is dropped after `[DONE]`.
            write!(
                socket,
                "HTTP/1.1 200 Mock\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
            )?;
            let parts = stream(text(&chunks, None));
            let (deltas, end) = parts.split_at(chunks.len());
            for part in deltas {
                socket.write_all(part.as_bytes())?;
                socket.flush()?;
            }
            // A dropped sender opens the gate too.
            let _ = gate.recv();
            for part in end {
                socket.write_all(part.as_bytes())?;
                socket.flush()?;
            }
            return Ok(None);
        }
        Reply::GatedCalls(calls, gate) => {
            // A dropped sender opens the gate too.
            let _ = gate.recv();
            return write_reply(socket, Reply::Calls(calls));
        }
        Reply::Slow(chunks, pause) => {
            // No length, so the body ends when the socket is dropped after `[DONE]`.
            write!(
                socket,
                "HTTP/1.1 200 Mock\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
            )?;
            let parts = stream(text(&chunks, None));
            let (deltas, end) = parts.split_at(chunks.len());
            for part in deltas {
                socket.write_all(part.as_bytes())?;
                socket.flush()?;
                std::thread::sleep(pause);
            }
            for part in end {
                socket.write_all(part.as_bytes())?;
                socket.flush()?;
            }
            return Ok(None);
        }
        Reply::Status(status, body) => (status, "application/json", vec![body]),
        Reply::Headed(status, headers, body) => {
            extra = headers
                .iter()
                .map(|(name, value)| format!("{name}: {value}\r\n"))
                .collect();
            (status, "application/json", vec![body])
        }
        Reply::Mixed(parts, usage) => (200, "text/event-stream", stream(mixed(parts, usage))),
        Reply::Raw(body) => (200, "text/event-stream", vec![body]),
        Reply::Busy(seconds) => {
            extra = format!("Retry-After: {seconds}\r\n");
            let body = json!({"error": {"message": "magpie is busy"}});
            (503, "application/json", vec![body.to_string()])
        }
        Reply::Limited(seconds) => {
            extra = format!("Retry-After: {seconds}\r\n");
            let body = json!({"error": {"message": "model gpt-x is out of quota (HTTP 429)"}});
            (429, "application/json", vec![body.to_string()])
        }
        Reply::Broken(chunks) => {
            // `stream` ends with `[DONE]`, and the event before it is the finish: both are left off.
            let mut parts = stream(text(&chunks, None));
            parts.truncate(chunks.len());
            (200, "text/event-stream", parts)
        }
        Reply::Cut => {
            let event =
                json!({"choices": [{"index": 0, "delta": {"reasoning_content": "thinking"}}]});
            (200, "text/event-stream", vec![format!("data: {event}\n\n")])
        }
        Reply::Stream(chunks, usage) => (200, "text/event-stream", stream(text(&chunks, usage))),
        Reply::Calls(calls) => (200, "text/event-stream", stream(asked(calls))),
        Reply::Asked(calls, usage) => {
            let mut events = asked(calls);
            events.push(json!({"choices": [], "usage": usage}));
            (200, "text/event-stream", stream(events))
        }
        Reply::Said(chunks, calls) => (200, "text/event-stream", stream(said(chunks, calls))),
        Reply::BrokenCalls(calls) => {
            let mut tool = asked(calls);
            tool.pop();
            let parts = tool
                .iter()
                .map(|event| format!("data: {event}\n\n"))
                .collect();
            (200, "text/event-stream", parts)
        }
    };
    let length: usize = parts.iter().map(String::len).sum();
    write!(
        socket,
        "HTTP/1.1 {status} Mock\r\nContent-Type: {content_type}\r\nContent-Length: {length}\r\n{extra}Connection: close\r\n\r\n"
    )?;
    for part in parts {
        socket.write_all(part.as_bytes())?;
        socket.flush()?;
    }
    Ok(None)
}

/// The events of a reply that ends with these calls and says nothing.
fn asked(calls: Vec<(String, String, Value)>) -> Vec<Value> {
    let calls = calls
        .into_iter()
        .map(|(id, name, arguments)| (id, name, arguments.to_string()))
        .collect();
    said(Vec::new(), calls)
}

/// The events of a reply that says the chunks, then ends with the calls.
fn said(chunks: Vec<String>, calls: Vec<(String, String, String)>) -> Vec<Value> {
    let mut events: Vec<Value> = chunks
        .iter()
        .map(|chunk| json!({"choices": [{"index": 0, "delta": {"content": chunk}}]}))
        .collect();
    for (index, (id, name, arguments)) in calls.into_iter().enumerate() {
        let opening = json!({"index": index, "id": id, "type": "function",
            "function": {"name": name, "arguments": ""}});
        events.push(json!({"choices": [{"index": 0, "delta": {"tool_calls": [opening]}}]}));
        // Split mid-text, so the client has to join the fragments.
        let half = arguments.chars().count() / 2;
        let at = arguments
            .char_indices()
            .nth(half)
            .map_or(arguments.len(), |(at, _)| at);
        let (first, second) = arguments.split_at(at);
        for fragment in [first, second] {
            let fragment = json!({"index": index, "function": {"arguments": fragment}});
            events.push(json!({"choices": [{"index": 0, "delta": {"tool_calls": [fragment]}}]}));
        }
    }
    events.push(json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}));
    events
}

/// The events of one message of these parts, then its finish and the usage event when there is one.
fn mixed(parts: Vec<Part>, usage: Option<Value>) -> Vec<Value> {
    let mut calls = 0;
    let mut events: Vec<Value> = parts
        .into_iter()
        .map(|part| {
            let delta = match part {
                Part::Text(text) => json!({"content": text}),
                Part::Call(id, name, arguments) => {
                    let call = json!({"index": calls, "id": id, "type": "function",
                        "function": {"name": name, "arguments": arguments.to_string()}});
                    calls += 1;
                    json!({"tool_calls": [call]})
                }
            };
            json!({"choices": [{"index": 0, "delta": delta}]})
        })
        .collect();
    let finish = if calls > 0 { "tool_calls" } else { "stop" };
    events.push(json!({"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]}));
    events.extend(usage.map(|usage| json!({"choices": [], "usage": usage})));
    events
}

/// The events of a text reply: one delta per chunk, the finish, and the usage event when there is one.
fn text(chunks: &[String], usage: Option<Value>) -> Vec<Value> {
    let mut events: Vec<Value> = chunks
        .iter()
        .map(|chunk| json!({"choices": [{"index": 0, "delta": {"content": chunk}}]}))
        .collect();
    events.push(json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}));
    events.extend(usage.map(|usage| json!({"choices": [], "usage": usage})));
    events
}

/// The events as server-sent events, then `[DONE]`.
fn stream(events: Vec<Value>) -> Vec<String> {
    let mut parts: Vec<String> = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    parts.push("data: [DONE]\n\n".into());
    parts
}
