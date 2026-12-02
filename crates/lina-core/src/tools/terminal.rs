//! terminal: a command run by bash on this machine, in the foreground. Each conversation keeps its shell's folder and
//! exported variables from one command to the next; a stop, or the round's limit, ends the command's whole group.

mod danger;
mod env;
mod group;
mod output;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Sofar, Tools};
use crate::ask::Question;
use crate::redact;
use danger::Verdict;
use output::Collector;

/// The script bash runs, the command its first argument. The command's stderr joins its stdout; the shell's own stderr
/// becomes fd 3, and at exit, also after an `exit` in the command, the shell writes its folder and exported variables
/// there. One line, so bash's own messages say line 1; nothing newer than bash 3.2, for macOS.
const WRAPPER: &str = r#"exec 3>&2 2>&1; trap 'lina_status=$?; trap - EXIT; { pwd -P; compgen -e | while IFS= read -r lina_name; do printf "%s=%s\0" "$lina_name" "${!lina_name}"; done; } >&3 2>/dev/null; exit $lina_status' EXIT; eval "$1""#;

static BASH: LazyLock<PathBuf> = LazyLock::new(env::bash);

/// How long the pipes are still read once the shell exited: a child left in the background may hold one open, and
/// what it writes later is lost.
const DRAIN: Duration = Duration::from_millis(300);

/// The most of the shell's state kept; a larger one is read to its end and dropped.
const STATE_CAP: usize = 4 << 20;

/// The longest preview line, in characters.
const PREVIEW: usize = 120;

/// Where a conversation's shell stands between two commands.
#[derive(Clone)]
struct Shell {
    cwd: PathBuf,
    env: Vec<(OsString, OsString)>,
}

/// The shell of each conversation that ran a command. Process memory: a restart forgets it. The lock is never held
/// across an await.
#[derive(Clone, Default)]
pub struct Shells(Arc<Mutex<HashMap<Uuid, Shell>>>);

impl Shells {
    fn map(&self) -> MutexGuard<'_, HashMap<Uuid, Shell>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let start = needs
        .workdir
        .clone()
        .or_else(std::env::home_dir)
        .unwrap_or_else(|| PathBuf::from("/"));
    tools.register(
        "terminal",
        entry(needs.services.shells.clone(), needs.conversation, start),
    );
}

/// terminal in the table: a command may touch anything, so it never runs beside another call, and a stop after it
/// started stores that its outcome is unknown.
fn entry(shells: Shells, conversation: Uuid, start: PathBuf) -> Entry {
    Entry {
        description: "Run a shell command with bash on this machine. The working directory and exported variables carry from one call to the next in this conversation, so cd or export once rather than before every command. Use read_file to read files. A command runs in the foreground and is ended at the time limit, so do not start servers, watchers or other long work here. Large output is cut to its head and its tail. A command that could do damage is shown to the person first and runs only once they approve it.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "The shell command to execute"}
            },
            "required": ["command"]
        }),
        preview: Box::new(|args| args["command"].as_str().map(preview).unwrap_or_default()),
        sharing: Box::new(|_| Sharing {
            paths: vec![PathBuf::from("/")],
            writes: true,
        }),
        budget: Some(100_000),
        ask: Box::new(|args| {
            let command = args["command"].as_str()?;
            match danger::verdict(command) {
                Verdict::Asks(why) => Some(Question::Approval {
                    target: command.to_owned(),
                    summary: why.to_owned(),
                }),
                Verdict::Runs | Verdict::Refused(_) => None,
            }
        }),
        body: Box::new(move |args, _, sofar| {
            let (shells, start) = (shells.clone(), start.clone());
            Box::pin(async move { run(args, shells, conversation, start, sofar).await })
        }),
    }
}

/// The command's first line, secrets masked, cut to PREVIEW characters.
fn preview(command: &str) -> String {
    let masked = redact::file_content(command, true);
    let line = masked.lines().next().unwrap_or_default();
    match line.char_indices().nth(PREVIEW) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

async fn run(
    args: Value,
    shells: Shells,
    conversation: Uuid,
    start: PathBuf,
    sofar: Sofar,
) -> Value {
    let Some(command) = args["command"].as_str() else {
        return json!({"error": "terminal requires a command string."});
    };
    if let Verdict::Refused(why) = danger::verdict(command) {
        return json!({"error": format!(
            "Refused ({why}): the core never runs this command, with or without the person's approval."
        )});
    }
    let mut shell = shells
        .map()
        .get(&conversation)
        .cloned()
        .unwrap_or_else(|| Shell {
            cwd: start.clone(),
            env: env::scrubbed(std::env::vars_os()),
        });
    if !shell.cwd.is_dir() {
        shell.cwd = start;
    }
    let child = Command::new(&*BASH)
        .args(["-c", WRAPPER, "bash", command])
        .env_clear()
        .envs(shell.env.iter().map(|(name, value)| (name, value)))
        .current_dir(&shell.cwd)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let child = match child {
        Ok(child) => child,
        Err(error) => return json!({"error": format!("terminal could not start bash: {error}")}),
    };
    let collector = Arc::new(Mutex::new(Collector::default()));
    let kept = collector.clone();
    *lock(&sofar) = Some(Box::new(move || json!({"output": lock(&kept).text()})));
    let (status, state) = match follow(child, &collector).await {
        Ok(ended) => ended,
        Err(error) => return json!({"error": format!("terminal lost the shell: {error}")}),
    };
    if let Some(next) = state.as_deref().and_then(parsed) {
        shells.map().insert(conversation, next);
    }
    let code = status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(-1);
    let mut result = json!({"output": lock(&collector).text(), "exit_code": code});
    if let Some(note) = output::exit_note(command, code) {
        result["exit_code_meaning"] = json!(note);
    }
    result
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The shell while it has not exited. Dropped then, because the body's future was dropped by a stop or the round's
/// limit, it ends the shell's group on a thread of its own: a drop cannot wait, and the thread needs no runtime.
struct Running(Option<Child>);

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(child) = self.0.take() {
            // Without a thread the group is left running; nothing else here could end it.
            let _ = thread::Builder::new()
                .name("terminal-end".into())
                .spawn(move || group::end(child));
        }
    }
}

/// Reads the shell's output into `collector` and its state until it exited and both pipes ended, or DRAIN after it
/// exited: how it ended, and its state when that fit STATE_CAP. One future, with no task of its own, so dropping it
/// leaves nothing reading.
async fn follow(
    mut child: Child,
    collector: &Mutex<Collector>,
) -> io::Result<(ExitStatus, Option<Vec<u8>>)> {
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let mut running = Running(Some(child));
    let (mut out, mut err) = ([0; 8192], [0; 8192]);
    let (mut out_open, mut err_open) = (true, true);
    let mut state = Some(Vec::new());
    let mut status = None;
    let mut deadline = None;
    while status.is_none() || out_open || err_open {
        tokio::select! {
            exited = wait(&mut running), if status.is_none() => {
                status = Some(exited?);
                running.0 = None;
                deadline = Some(Instant::now() + DRAIN);
            }
            read = stdout.read(&mut out), if out_open => match read {
                Ok(read @ 1..) => lock(collector).push(&out[..read]),
                _ => out_open = false,
            },
            read = stderr.read(&mut err), if err_open => match read {
                Ok(read @ 1..) => {
                    state = state
                        .filter(|kept| kept.len() + read <= STATE_CAP)
                        .map(|mut kept| {
                            kept.extend_from_slice(&err[..read]);
                            kept
                        });
                }
                _ => err_open = false,
            },
            () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => break,
        }
    }
    let status = status.expect("the loop ends only after the shell exited");
    Ok((status, state))
}

async fn wait(running: &mut Running) -> io::Result<ExitStatus> {
    running
        .0
        .as_mut()
        .expect("waited on only while the shell runs")
        .wait()
        .await
}

/// The shell's state as the wrapper wrote it: its folder on the first line, then `NAME=value` entries, each ended by a
/// NUL. None unless the folder exists: a shell that was killed, or that `exec` replaced, wrote nothing.
fn parsed(state: &[u8]) -> Option<Shell> {
    let newline = state.iter().position(|byte| *byte == b'\n')?;
    let cwd = PathBuf::from(OsStr::from_bytes(&state[..newline]));
    if !cwd.is_absolute() || !cwd.is_dir() {
        return None;
    }
    let mut entries: Vec<&[u8]> = state[newline + 1..].split(|byte| *byte == 0).collect();
    // What follows the last NUL is empty, or an entry the shell did not finish.
    entries.pop();
    let env = entries
        .into_iter()
        .filter_map(|entry| {
            let equals = entry.iter().position(|byte| *byte == b'=')?;
            let name = OsString::from_vec(entry[..equals].to_vec());
            let value = OsString::from_vec(entry[equals + 1..].to_vec());
            // SHLVL would grow by one with each command.
            (name != "SHLVL").then_some((name, value))
        })
        .collect();
    Some(Shell { cwd, env })
}
