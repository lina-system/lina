// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A model played by the test, over the same HTTP interface as a real one. The tests of `lina-core`
//! use it too.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use lina_api::json::Json;

/// Writes a `psyche-worker` that only greets, which is all that a conversation without tools needs.
/// Linux refuses to start a program while a process that began meanwhile still has it open for
/// writing, so another one writes it.
pub fn worker(program: &Path, version: &str) {
    let script = format!("#!/bin/sh\necho 'psyche-worker/2 {version}' >&2\n");
    let mut write = Command::new("/bin/sh");
    let steps = "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"";
    write.args(["-c", steps, "sh", &script]).arg(program);
    assert!(write.status().unwrap().success());
}

pub const KEY: &str = "test-model-key-0123456789";

pub enum Answer {
    Text(String),
    /// Calls this tool with these arguments, after some text.
    Tool(String, &'static str, Json),
    /// Writes this much and then nothing until the client leaves.
    Hang(String),
    Refused(u16),
    /// Decides once it sees the request, such as for the id of a button that it was shown.
    Seen(Box<dyn FnOnce(&Call) -> Answer + Send>),
}

/// One request: the name of the JSON form it asks for, if any, and its messages without the
/// instructions.
#[derive(Clone)]
pub struct Call {
    pub form: Option<String>,
    /// It came from a worker of the conversation.
    pub worker: bool,
    pub tools: Vec<String>,
    pub messages: String,
    pub max_output: Option<i64>,
}

#[derive(Default)]
pub struct State {
    /// The next answers in the conversation. Without one the model says `Noted.`.
    pub answers: VecDeque<Answer>,
    /// The next answers of the workers. Without one a worker says `Nothing found.`.
    pub worker: VecDeque<Answer>,
    /// The next answers of one form. Without one nothing is needed and nothing is remembered.
    pub forms: Vec<(&'static str, Json)>,
    pub calls: Vec<Call>,
    /// The next question of this form gets no answer.
    pub held: Option<&'static str>,
    /// The next question of this form is refused for now, so the client asks it again.
    pub busy: Option<&'static str>,
    /// Every question of this form is refused.
    pub down: Option<&'static str>,
    /// How many clients left before their answer had ended.
    pub left: usize,
}

pub struct Model {
    pub url: String,
    state: Arc<Mutex<State>>,
}

impl Model {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let state = Arc::<Mutex<State>>::default();
        let shared = state.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = shared.clone();
                thread::spawn(move || serve(stream, &state));
            }
        });
        Self { url, state }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    pub fn answers(&self, answer: Answer) {
        self.state().answers.push_back(answer);
    }

    /// What the conversation was asked, without its workers and the questions beside it.
    pub fn talk(&self) -> Vec<String> {
        self.asked_of(false)
    }

    pub fn worker(&self) -> Vec<String> {
        self.asked_of(true)
    }

    fn asked_of(&self, worker: bool) -> Vec<String> {
        let state = self.state();
        let calls = state.calls.iter();
        let calls = calls.filter(|call| call.form.is_none() && call.worker == worker);
        calls.map(|call| call.messages.clone()).collect()
    }

    /// The conversation hands this task to a worker, which reads the pages one after another and
    /// reports. Then the conversation answers.
    pub fn researches(&self, task: &str, pages: &[&str], report: &str, answer: &str) {
        let mut state = self.state();
        state.answers.push_back(delegate(task));
        state.answers.push_back(Answer::Text(answer.into()));
        state.worker.extend(pages.iter().map(|page| fetch(page)));
        state.worker.push_back(Answer::Text(report.into()));
    }

    pub fn asked(&self, form: &str) -> usize {
        let state = self.state();
        let asked = state
            .calls
            .iter()
            .filter(|call| call.form.as_deref() == Some(form));
        asked.count()
    }

    /// The next message gets this search.
    pub fn searches(&self, words: &str) {
        self.needs(words, true, false);
    }

    pub fn needs(&self, words: &str, search: bool, mail: bool) {
        let needs = Json::object([
            ("search", search.into()),
            ("words", words.into()),
            ("room", Json::Int(0)),
            ("author", "".into()),
            ("days", Json::Int(0)),
            ("mail", mail.into()),
        ]);
        self.state().forms.push(("needs", needs));
    }
}

/// As the instructions of LINA ask for it.
pub fn delegate(task: &str) -> Answer {
    let web = ["web_search", "web_fetch"].map(Json::from).to_vec();
    let args = [
        ("name", "reader".into()),
        ("task", task.into()),
        ("mode", "read_only".into()),
        ("tools", web.into()),
    ];
    Answer::Tool("Let me look.".into(), "delegate", Json::object(args))
}

pub fn fetch(url: &str) -> Answer {
    let args = Json::object([("url", url.into())]);
    Answer::Tool(format!("I open {url}."), "web_fetch", args)
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn request(stream: &TcpStream) -> Option<(String, Json)> {
    let mut from = BufReader::new(stream);
    let (mut head, mut line, mut length) = (String::new(), String::new(), 0);
    loop {
        line.clear();
        if from.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line.trim().is_empty() {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().ok()?;
        }
        head.push_str(&line);
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body).ok()?;
    Some((head, Json::parse(&String::from_utf8(body).ok()?)?))
}

/// The person's lines that Moirai asks about, as facts.
fn drawn(call: &Call) -> Json {
    let input = call.messages.split('\n').rev().find_map(Json::parse);
    let input = input.expect("the input of Moirai is JSON");
    let lines = input.get("lines").expect("lines").list();
    let facts = lines.iter().filter_map(|line| {
        let text = line.text_at(&["text"])?;
        text.starts_with("My ").then(|| {
            let of = |name| Json::from(line.text_at(&[name]).unwrap());
            Json::object([
                ("message", of("id")),
                ("date", of("date")),
                ("quote", text.into()),
                ("text", text.into()),
                ("standing", false.into()),
                ("how", Json::Null),
                ("replaces", Json::Null),
            ])
        })
    });
    Json::object([("facts", facts.collect::<Vec<_>>().into())])
}

fn formed(state: &mut State, form: &str, call: &Call) -> Json {
    let scripted = state.forms.iter().position(|(name, _)| *name == form);
    if let Some(index) = scripted {
        return state.forms.remove(index).1;
    }
    match form {
        "moirai_draw" => drawn(call),
        "moirai_verify" => {
            let kept = usize::from(call.messages.contains("\"quote\""));
            let kept: Vec<_> = (0..kept).map(|index| Json::Int(index as i64)).collect();
            Json::object([("keep", kept.into())])
        }
        "judgment" => Json::object([("accepted", true.into())]),
        "about" => Json::object([("same", false.into())]),
        "needs" => Json::object([
            ("search", false.into()),
            ("words", "".into()),
            ("room", Json::Int(0)),
            ("author", "".into()),
            ("days", Json::Int(0)),
            ("mail", false.into()),
        ]),
        other => panic!("nobody wrote an answer for {other}"),
    }
}

fn serve(mut stream: TcpStream, state: &Mutex<State>) {
    let Some((head, body)) = request(&stream) else {
        return;
    };
    assert!(head.starts_with("POST /v1/chat/completions "), "{head}");
    assert!(head.contains(KEY), "the key is missing");
    let messages = body.get("messages").unwrap().list();
    let worker = messages[0]
        .to_string()
        .contains("You do one research part.");
    let messages = messages.iter().filter_map(|message| {
        let role = message.text_at(&["role"]).unwrap();
        // An answer that is only a tool call has none.
        let content = message.get("content").unwrap_or(&Json::Null);
        let parts = content
            .list()
            .iter()
            .filter_map(|part| part.text_at(&["text"]));
        let text = content.text().into_iter().chain(parts);
        let text = text.collect::<Vec<_>>().join("\n");
        (role != "system").then(|| format!("{role}:\n{text}"))
    });
    let form = body.get("response_format");
    let tools = body.get("tools").map(Json::list).unwrap_or_default().iter();
    let tools = tools.filter_map(|tool| tool.text_at(&["function", "name"]));
    let call = Call {
        form: form.map(|form| form.text_at(&["json_schema", "name"]).unwrap().to_owned()),
        worker,
        tools: tools.map(|tool| tool.to_owned()).collect(),
        messages: messages.collect::<Vec<_>>().join("\n"),
        max_output: ["max_completion_tokens", "max_tokens"]
            .iter()
            .find_map(|name| body.get(name)?.to_string().parse().ok()),
    };
    let mut answer = {
        let mut state = lock(state);
        state.calls.push(call.clone());
        match &call.form {
            Some(form) if state.held == Some(form.as_str()) => {
                state.held = None;
                Answer::Hang(String::new())
            }
            Some(form) if state.down == Some(form.as_str()) => Answer::Refused(401),
            Some(form) if state.busy == Some(form.as_str()) => {
                state.busy = None;
                Answer::Refused(429)
            }
            Some(form) => Answer::Text(formed(&mut state, form, &call).to_string()),
            None if call.worker => state
                .worker
                .pop_front()
                .unwrap_or_else(|| Answer::Text("Nothing found.".into())),
            None => state
                .answers
                .pop_front()
                .unwrap_or_else(|| Answer::Text("Noted.".into())),
        }
    };
    while let Answer::Seen(decide) = answer {
        answer = decide(&call);
    }
    let event = |delta: Json, reason: Json| {
        let choice = Json::object([
            ("index", Json::Int(0)),
            ("delta", delta),
            ("finish_reason", reason),
        ]);
        format!(
            "data: {}\n\n",
            Json::object([("choices", vec![choice].into())])
        )
    };
    let (Answer::Text(text) | Answer::Hang(text) | Answer::Tool(text, ..)) = &answer else {
        let Answer::Refused(status) = answer else {
            unreachable!()
        };
        let error = r#"{"error":{"message":"no"}}"#;
        let _ = write!(
            stream,
            "HTTP/1.1 {status} No\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{error}",
            error.len()
        );
        return;
    };
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
    );
    for word in text.split_inclusive(' ') {
        let delta = Json::object([("content", word.into())]);
        let _ = stream.write_all(event(delta, Json::Null).as_bytes());
        let _ = stream.flush();
    }
    if let Answer::Hang(_) = answer {
        // Only the end of the connection comes from the client now.
        let _ = stream.read(&mut [0]);
        lock(state).left += 1;
        return;
    }
    let mut why = "stop";
    if let Answer::Tool(_, tool, args) = &answer {
        why = "tool_calls";
        let id = lock(state).calls.len();
        let function = [
            ("name", (*tool).into()),
            ("arguments", args.to_string().as_str().into()),
        ];
        let call = Json::object([
            ("index", Json::Int(0)),
            ("id", format!("call_{id}").as_str().into()),
            ("type", "function".into()),
            ("function", Json::object(function)),
        ]);
        let delta = Json::object([("tool_calls", vec![call].into())]);
        let _ = stream.write_all(event(delta, Json::Null).as_bytes());
    }
    let end = event(Json::Object(vec![]), why.into());
    let usage = r#"{"choices":[],"usage":{"prompt_tokens":9,"completion_tokens":3}}"#;
    let _ = write!(stream, "{end}data: {usage}\n\ndata: [DONE]\n\n");
}
