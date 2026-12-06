//! The stdio transport: a child process that speaks newline-delimited JSON-RPC on its stdin and stdout. One task reads
//! its stdout and hands each response to the call that waits for it, and each request of the server to the latest call
//! that can answer it, and notes a change of its tool list; when the child's stdout ends, every waiting call fails and
//! later calls fail at once. The child's stdin is the MCP pipe, so it reads EOF and exits when the core dies.

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::process::Stdio as Pipe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, oneshot};

use super::{Asked, LIST_CHANGED, hand, is_response, outcome, reply_to};
use crate::redact;

const CLOSED: &str = "the server closed the connection";
/// The only variables a server inherits: the core's own hold store DSNs and API keys.
const INHERITED: [&str; 7] = ["PATH", "HOME", "USER", "LANG", "LC_ALL", "TMPDIR", "SHELL"];

type Answer = Result<Value, String>;

/// A call that waits: where its response goes, and where a request of the server goes while it waits.
type Call = (oneshot::Sender<Answer>, Option<Asked>);

#[derive(Default)]
struct Pending {
    calls: HashMap<u64, Call>,
    closed: bool,
}

fn locked(pending: &StdMutex<Pending>) -> MutexGuard<'_, Pending> {
    pending.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Takes its call out of the pending table when the call ends or its future is dropped.
struct Waiting<'a> {
    pending: &'a StdMutex<Pending>,
    id: u64,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        locked(self.pending).calls.remove(&self.id);
    }
}

pub struct Stdio {
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<StdMutex<Pending>>,
    next: AtomicU64,
    /// Killed when the client is dropped, as the end of a failed start.
    _child: Child,
}

impl Stdio {
    pub fn spawn(
        name: &str,
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        secrets: &[String],
        changed: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let mut child = Command::new(command)
            .args(args)
            .env_clear()
            .envs(
                INHERITED
                    .iter()
                    .filter_map(|key| Some((key, env::var_os(key)?))),
            )
            .envs(env)
            .stdin(Pipe::piped())
            .stdout(Pipe::piped())
            .stderr(Pipe::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| format!("could not run {command}: {error}"))?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err("the pipes of the process are missing".to_owned());
        };
        let stdin = Arc::new(Mutex::new(stdin));
        let pending = Arc::new(StdMutex::new(Pending::default()));
        tokio::spawn(read(
            stdout,
            Arc::clone(&stdin),
            Arc::clone(&pending),
            changed,
        ));
        tokio::spawn(forward(stderr, name.to_owned(), secrets.to_vec()));
        Ok(Self {
            stdin,
            pending,
            next: AtomicU64::new(1),
            _child: child,
        })
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        asked: Option<&Asked>,
    ) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = locked(&self.pending);
            if pending.closed {
                return Err(CLOSED.to_owned());
            }
            pending.calls.insert(id, (sender, asked.cloned()));
        }
        let _waiting = Waiting {
            pending: &self.pending,
            id,
        };
        send(
            &self.stdin,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )
        .await?;
        receiver.await.unwrap_or_else(|_| Err(CLOSED.to_owned()))
    }

    pub async fn notify(&self, method: &str) -> Result<(), String> {
        send(&self.stdin, &json!({"jsonrpc": "2.0", "method": method})).await
    }

    pub async fn respond(&self, response: &Value) -> Result<(), String> {
        send(&self.stdin, response).await
    }
}

/// Writes one line on its own task, so a call dropped by a stop or a timeout never leaves half a frame in the pipe for
/// the next call to append to.
async fn send(stdin: &Arc<Mutex<ChildStdin>>, message: &Value) -> Result<(), String> {
    let mut line = message.to_string();
    line.push('\n');
    let stdin = Arc::clone(stdin);
    let written = tokio::spawn(async move {
        let mut stdin = stdin.lock().await;
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await
    });
    match written.await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("could not write to the server: {error}")),
        Err(_) => Err("could not write to the server".to_owned()),
    }
}

/// A line without its newline; None at the end of the stream. Bytes that are not UTF-8 are replaced, so a stray byte
/// never stops the reader and fills the pipe.
async fn next_line(reader: &mut BufReader<impl AsyncRead + Unpin>) -> Option<String> {
    let mut bytes = Vec::new();
    match reader.read_until(b'\n', &mut bytes).await {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(String::from_utf8_lossy(&bytes).trim_end().to_owned()),
    }
}

/// Routes each response to its call, and each request of the server to the waiting call with the greatest id that can
/// answer it; when no call takes it, the request gets [`reply_to`]'s answer. A tool list change sets `changed`; other
/// notifications are dropped. At the end of the stream every call that waits fails.
async fn read(
    stdout: ChildStdout,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<StdMutex<Pending>>,
    changed: Arc<AtomicBool>,
) {
    let mut reader = BufReader::new(stdout);
    while let Some(line) = next_line(&mut reader).await {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message.get("method").is_some() {
            if let Some(reply) = reply_to(&message) {
                let asked = locked(&pending)
                    .calls
                    .iter()
                    .filter_map(|(id, (_, asked))| Some((*id, asked.as_ref()?)))
                    .max_by_key(|(id, _)| *id)
                    .map(|(_, asked)| asked.clone());
                if hand(asked.as_ref(), message).is_some() {
                    let _ = send(&stdin, &reply).await;
                }
            } else if message["method"] == LIST_CHANGED {
                changed.store(true, Ordering::Relaxed);
            }
        } else if is_response(&message) {
            let call = message["id"]
                .as_u64()
                .and_then(|id| locked(&pending).calls.remove(&id));
            if let Some((sender, _)) = call {
                let _ = sender.send(outcome(&message));
            }
        }
    }
    let mut pending = locked(&pending);
    pending.closed = true;
    for (_, (sender, _)) in pending.calls.drain() {
        let _ = sender.send(Err(CLOSED.to_owned()));
    }
}

/// The server's stderr line by line to the core's, masked.
async fn forward(stderr: impl AsyncRead + Unpin, name: String, secrets: Vec<String>) {
    let mut reader = BufReader::new(stderr);
    while let Some(line) = next_line(&mut reader).await {
        eprintln!("lina-core: mcp {name}: {}", redact::exact(&secrets, &line));
    }
}
