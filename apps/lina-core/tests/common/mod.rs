// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the tests with real processes share: the programs and a Telegram played by the test.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lina_api::json::Json;

pub const OWNER: i64 = 42;
pub const BOT_TOKEN: &str = "7:test-secret";
const LIMIT: Duration = Duration::from_secs(40);

/// The other programs, with the `psyche-worker` of the locked Psyche. Their own target directory keeps Cargo from waiting for the build that runs this test.
pub fn program(name: &str) -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    let folder = BUILT.get_or_init(|| {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates");
        let target = crates.join("target/core-apps-integration");
        // Cargo builds a program of a dependency only by itself.
        let packages: [&[&str]; 2] = [&["lina-telegram", "lina-node"], &["psys-tools"]];
        for packages in packages {
            let status = Command::new(env!("CARGO"))
                .args(["build", "--frozen"])
                .args(packages.iter().flat_map(|package| ["-p", package]))
                .arg("--manifest-path")
                .arg(crates.join("Cargo.toml"))
                .arg("--target-dir")
                .arg(&target)
                .status()
                .expect("build the other programs");
            assert!(status.success());
        }
        target.join("debug")
    });
    folder.join(name)
}

pub fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[derive(Default)]
pub struct Seen {
    updates: Vec<(i64, Json)>,
    /// The last offset the bridge asked for.
    pub offset: Option<i64>,
    pub shown: Vec<Json>,
    pub notices: Vec<String>,
}

/// Telegram as the bridge and the owner see it.
pub struct Telegram {
    pub address: String,
    seen: Arc<Mutex<Seen>>,
}

impl Telegram {
    pub fn start() -> Self {
        let seen = Arc::default();
        Self {
            address: serve_bot_api(&seen),
            seen,
        }
    }

    pub fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn update(&self, id: i64, content: &str) {
        let update = Json::parse(&format!(r#"{{"update_id":{id},{content}}}"#)).unwrap();
        self.seen().updates.push((id, update));
    }

    pub fn says(&self, id: i64, text: &str) {
        self.update(
            id,
            &format!(
                r#""message":{{"message_id":{id},"from":{{"id":{OWNER}}},"chat":{{"id":{OWNER}}},"text":"{text}"}}"#
            ),
        );
    }

    pub fn presses(&self, id: i64, data: &str) {
        self.update(
            id,
            &format!(
                r#""callback_query":{{"id":"{id}","from":{{"id":{OWNER}}},"message":{{"message_id":1,"chat":{{"id":{OWNER}}}}},"data":"{data}"}}"#
            ),
        );
    }

    /// The core has the update and the bridge saved that, so Telegram may forget it.
    pub fn passes(&self, id: i64) {
        wait("the offset to move", || self.seen().offset == Some(id + 1));
    }

    /// Waits for the message with `text` and returns it with how many had that text.
    pub fn shown(&self, text: &str) -> (Json, usize) {
        let find = || {
            let telegram = self.seen();
            let mut all = telegram.shown.iter().filter(|message| {
                message
                    .text_at(&["text"])
                    .is_some_and(|shown| shown.contains(text))
            });
            let first = all.next().cloned();
            first.map(|first| (first, all.count() + 1))
        };
        wait(text, || find().is_some());
        find().unwrap()
    }
}

/// The text and the callback data of the approve and the reject button.
pub fn buttons(message: &Json) -> [(String, String); 2] {
    let rows = message.get("reply_markup").unwrap();
    let row = rows.get("inline_keyboard").unwrap().list()[0].list();
    [0, 1].map(|i| {
        let field = |name| row[i].text_at(&[name]).unwrap().to_owned();
        (field("text"), field("callback_data"))
    })
}

pub fn int(value: Option<&Json>) -> Option<i64> {
    match value {
        Some(Json::Int(value)) => Some(*value),
        _ => None,
    }
}

fn bot_api(state: &Mutex<Seen>, method: &str, body: &Json) -> Json {
    let mut held = state.lock().unwrap_or_else(PoisonError::into_inner);
    match method {
        "getUpdates" => {
            held.offset = int(body.get("offset"));
            let offset = held.offset;
            held.updates.retain(|(id, _)| Some(*id) >= offset);
            let updates: Vec<_> = held
                .updates
                .iter()
                .map(|(_, update)| update.clone())
                .collect();
            drop(held);
            if updates.is_empty() {
                thread::sleep(Duration::from_millis(30));
            }
            updates.into()
        }
        "sendMessage" => {
            assert_eq!(int(body.get("chat_id")), Some(OWNER));
            held.shown.push(body.clone());
            Json::object([("message_id", held.shown.len().into())])
        }
        "answerCallbackQuery" => {
            let text = body.text_at(&["text"]).unwrap_or_default();
            held.notices.push(text.to_owned());
            true.into()
        }
        "editMessageReplyMarkup" => true.into(),
        other => panic!("unexpected method {other}"),
    }
}

fn request(stream: &TcpStream) -> Option<(String, Json)> {
    let mut from = BufReader::new(stream);
    let mut line = String::new();
    from.read_line(&mut line).ok()?;
    let route = line.split(' ').nth(1)?.to_owned();
    let mut length = 0;
    while line.trim() != "" {
        line.clear();
        from.read_line(&mut line).ok()?;
        if let Some(value) = line.strip_prefix("Content-Length: ") {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body).ok()?;
    Some((route, Json::parse(&String::from_utf8(body).ok()?)?))
}

fn serve_bot_api(state: &Arc<Mutex<Seen>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let state = state.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let state = state.clone();
            thread::spawn(move || {
                let mut stream = stream.unwrap();
                let Some((route, body)) = request(&stream) else {
                    return;
                };
                let method = route.strip_prefix(&format!("/bot{BOT_TOKEN}/")).unwrap();
                let result = bot_api(&state, method, &body);
                let body = Json::object([("ok", true.into()), ("result", result)]).to_string();
                // A bridge that was killed no longer listens.
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    address
}

pub struct Process {
    pub child: Child,
    input: ChildStdin,
    lines: Receiver<String>,
}

impl Process {
    pub fn start(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = channel();
        thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            input: child.stdin.take().unwrap(),
            child,
            lines,
        }
    }

    pub fn enter(&mut self, line: &str) {
        writeln!(self.input, "{line}").unwrap();
    }

    /// Skips lines until one has `text`.
    pub fn read(&self, text: &str) -> String {
        let mut seen = vec![];
        loop {
            match self.lines.recv_timeout(LIMIT) {
                Ok(line) if line.contains(text) => return line,
                Ok(line) => seen.push(line),
                Err(_) => panic!("no {text:?} after {seen:#?}"),
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
