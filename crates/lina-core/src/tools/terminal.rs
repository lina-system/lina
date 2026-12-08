//! terminal: a command run by bash on the machine the core runs on, which is none of the work machines, in the
//! foreground, for short work. Each conversation keeps its
//! shell's folder and exported variables from one command to the next. The call's end, however it comes, ends the
//! command's whole group, a core that starts after a crash ends a group that crash left running, and the shell
//! writes only to its conversation's scratch folder.

pub(crate) mod env;
pub(crate) mod group;
mod output;
mod secrets;

pub use group::end_recorded;

use crate::wire::landlock as sandbox;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use rustix::process::Pid;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Sofar, Step, Tools};
use crate::ask::Question;
use crate::policy;
use crate::policy::command::Verdict;
use crate::redact;
use crate::sources;
use crate::store::{AgentId, Store};
use crate::work::secrets::Vault;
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

/// What the model reads when a write outside the scratch folder was refused, or is put to the person.
const HAND_OFF: &str = "This terminal writes only in its scratch folder ($TMPDIR): this needs a run, hand it to a goal.";

/// The process group of every command that runs, or whose group the call still ends. Process-wide, as the groups are
/// this process's children whichever core state started them.
static GROUPS: LazyLock<Mutex<HashSet<Pid>>> = LazyLock::new(Mutex::default);

/// Ends the group of every command that runs, each with the grace and kill of a stop, together. It blocks; the core
/// calls it as it shuts down.
pub fn end_terminals() {
    let groups: Vec<Pid> = lock(&GROUPS).iter().copied().collect();
    thread::scope(|scope| {
        for group in groups {
            scope.spawn(move || group::end_group(group));
        }
    });
}

/// Where a conversation's shell stands between two commands.
#[derive(Clone)]
struct Shell {
    cwd: PathBuf,
    env: Vec<(OsString, OsString)>,
}

/// The shell of each conversation that ran a command, and the values the person gave it for a skill's variables.
/// Process memory: a restart forgets both. The locks are never held across an await.
#[derive(Clone, Default)]
pub struct Shells {
    shells: Arc<Mutex<HashMap<Uuid, Shell>>>,
    /// What a command the engine runs for the conversation gets in its environment, and nothing else of the core's.
    given: Arc<Mutex<HashMap<Uuid, BTreeMap<String, String>>>>,
}

impl Shell {
    /// The shell of a conversation that ran no command yet.
    fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            env: env::scrubbed(std::env::vars_os()),
        }
    }
}

impl Shells {
    fn map(&self) -> MutexGuard<'_, HashMap<Uuid, Shell>> {
        self.shells.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn given_map(&self) -> MutexGuard<'_, HashMap<Uuid, BTreeMap<String, String>>> {
        self.given.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The values the person gave the conversation for a skill's variables, by name.
    pub fn given(&self, conversation: Uuid) -> BTreeMap<String, String> {
        self.given_map()
            .get(&conversation)
            .cloned()
            .unwrap_or_default()
    }

    /// Whether the conversation's next command would see `name` with a value.
    pub(super) fn has(&self, conversation: Uuid, name: &str) -> bool {
        let set = |env: &[(OsString, OsString)]| {
            env.iter()
                .any(|(key, value)| key == name && !value.is_empty())
        };
        match self.map().get(&conversation) {
            Some(shell) => set(&shell.env),
            None => set(&env::scrubbed(std::env::vars_os())),
        }
    }

    /// Exports `name` into the conversation's shell, which starts at `start` when the conversation has none yet.
    pub(super) fn export(&self, conversation: Uuid, start: PathBuf, name: &str, value: &str) {
        let mut map = self.map();
        let shell = map.entry(conversation).or_insert_with(|| Shell::new(start));
        shell.env.retain(|(key, _)| key != name);
        shell.env.push((name.into(), value.into()));
        drop(map);
        self.given_map()
            .entry(conversation)
            .or_default()
            .insert(name.to_owned(), value.to_owned());
    }

    /// Sets `name` in the conversation's shell from the person's answer to a secret question's to-do, which comes with
    /// no command and so no folder: a shell this starts has none, and its first command starts where any first one does.
    pub fn set(&self, conversation: Uuid, name: &str, value: &str) {
        self.export(conversation, PathBuf::new(), name, value);
    }
}

/// Where a conversation's shell starts: the agent's working folder, else the home folder.
pub(super) fn start(needs: &Needs) -> PathBuf {
    needs
        .workdir
        .clone()
        .or_else(std::env::home_dir)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// The conversation's scratch folder, the one folder its commands may write to, which they get as $TMPDIR.
pub(super) fn scratch(needs: &Needs) -> PathBuf {
    needs
        .services
        .home
        .join("scratch")
        .join(needs.conversation.to_string())
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let start = start(needs);
    let scratch = scratch(needs);
    tools.register(
        "terminal",
        entry(
            needs.services.shells.clone(),
            needs.services.store.clone(),
            needs.services.secrets.clone(),
            needs.agent.clone(),
            needs.conversation,
            start,
            scratch,
        ),
    );
}

/// terminal in the table: a command may touch anything, so it never runs beside another call, and a stop after it
/// started stores that its outcome is unknown.
fn entry(
    shells: Shells,
    store: Store,
    vault: Option<Arc<Vault>>,
    agent: AgentId,
    conversation: Uuid,
    start: PathBuf,
    scratch: PathBuf,
) -> Entry {
    let asked = scratch.clone();
    Entry {
        description: "Run a shell command with bash on the machine the core runs on, which is none of the work machines. The working directory and exported variables carry from one call to the next in this conversation, so cd or export once rather than before every command. Use read_file to read files. A command runs in the foreground, is ended at the time limit, and ends with everything it started, so do not start servers, watchers or other long work here. A command may write only in $TMPDIR, this conversation's scratch folder; work that changes anything else, builds or installs needs a run: hand it to a goal. Large output is cut to its head and its tail. A command that could do damage is shown to the person first and runs only once they approve it. Each entry of secrets sets a vault item's field as a variable for this one command: it does not carry to the next, and its value is masked in the output.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "The shell command to execute"},
                "secrets": {
                    "type": "array",
                    "description": "Vault items this command uses",
                    "items": {
                        "type": "object",
                        "properties": {
                            "item": {"type": "string", "description": "The item's title"},
                            "field": {"type": "string", "description": "The field's label"},
                            "env": {"type": "string", "description": "The variable the value is set as, e.g. SERVICE_TOKEN"}
                        },
                        "required": ["item", "field", "env"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["command"]
        }),
        step: Step::RunningACommand,
        preview: Box::new(|args| args["command"].as_str().map(preview).unwrap_or_default()),
        sharing: Box::new(|_| Sharing {
            paths: vec![PathBuf::from("/")],
            writes: true,
        }),
        budget: Some(100_000),
        ask: Box::new(move |args| {
            let command = args["command"].as_str()?;
            // Entries the body refuses run nothing, so nobody is asked about them.
            let declared = secrets::declared(args).ok()?;
            let names: Vec<&str> = declared.iter().map(|entry| entry.env.as_str()).collect();
            match policy::command::verdict(command, &names) {
                Verdict::Asks(hit) => Some(policy::command_card(command, hit)),
                Verdict::Runs
                    if !sandbox::available() && policy::command::leaves_scratch(command, &asked) =>
                {
                    Some(Question::Approval {
                        target: command.to_owned(),
                        summary: HAND_OFF.to_owned(),
                        code: None,
                        data: None,
                    })
                }
                Verdict::Runs | Verdict::Refused(_) => None,
            }
        }),
        body: Box::new(move |args, _, sofar, call| {
            let shells = shells.clone();
            let call = Call {
                store: store.clone(),
                vault: vault.clone(),
                agent: agent.clone(),
                conversation,
                id: call,
            };
            let start = start.clone();
            let scratch = scratch.clone();
            Box::pin(async move {
                let mut result = run(args, shells, call, start, scratch, sofar).await;
                sources::leave_result(&mut result, "terminal");
                result
            })
        }),
    }
}

/// The command's first line, secrets masked, cut to PREVIEW characters.
pub(crate) fn preview(command: &str) -> String {
    let masked = redact::file_content(command, true);
    let line = masked.lines().next().unwrap_or_default();
    match line.char_indices().nth(PREVIEW) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

const RECORD: &str = "UPDATE memory.tool_calls SET process_group = $3, group_started = $4
    WHERE conversation_id = $1 AND call_id = $2 AND state = 'staged'";

struct Call {
    store: Store,
    vault: Option<Arc<Vault>>,
    agent: AgentId,
    conversation: Uuid,
    id: String,
}

async fn run(
    args: Value,
    shells: Shells,
    call: Call,
    start: PathBuf,
    scratch: PathBuf,
    sofar: Sofar,
) -> Value {
    let Some(command) = args["command"].as_str() else {
        return json!({"error": "terminal requires a command string."});
    };
    let declared = match secrets::declared(&args) {
        Ok(declared) => declared,
        Err(error) => return json!({"error": error}),
    };
    let names: Vec<&str> = declared.iter().map(|entry| entry.env.as_str()).collect();
    if let Verdict::Refused(why) = policy::command::verdict(command, &names) {
        return json!({"error": format!(
            "Refused ({why}): the core never runs this command, with or without the person's approval."
        )});
    }
    let mut shell = shells
        .map()
        .get(&call.conversation)
        .cloned()
        .unwrap_or_else(|| Shell::new(start.clone()));
    if !shell.cwd.is_dir() {
        shell.cwd = start;
    }
    // Absolute, as the shell reads $TMPDIR from its own folder, not the core's.
    let prepared = fs::create_dir_all(&scratch)
        .and_then(|()| fs::canonicalize(&scratch))
        .and_then(|scratch| Ok((sandbox::ruleset(&scratch)?, scratch)));
    let (ruleset, scratch) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            return json!({"error": format!("terminal could not prepare its scratch folder: {error}")});
        }
    };
    let set = if declared.is_empty() {
        Vec::new()
    } else {
        match secrets::read(&call, &declared).await {
            Ok(set) => set,
            Err(error) => return json!({"error": error}),
        }
    };
    let mut bash = Command::new(&*BASH);
    bash.args(["-c", WRAPPER, "bash", command])
        .env_clear()
        .envs(shell.env.iter().map(|(name, value)| (name, value)))
        .envs(set.iter().map(|(name, value)| (name, value.open())))
        .env("TMPDIR", &scratch)
        .current_dir(&shell.cwd)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let sandboxed = ruleset.is_some();
    let core = std::process::id();
    // SAFETY: both make a few syscalls and allocate nothing, so they are safe between fork and exec.
    unsafe {
        bash.pre_exec(move || {
            group::die_with(core)?;
            ruleset
                .as_ref()
                .map_or(Ok(()), |ruleset| ruleset.restrict())
        })
    };
    let child = bash.spawn();
    let child = match child {
        Ok(child) => child,
        Err(error) => return json!({"error": format!("terminal could not start bash: {error}")}),
    };
    // A stop during this await drops the future before the group is recorded. The call then leaves the staged
    // state, so a later start would not end it.
    let mut running = Running::new(child);
    if let Err(error) = record(
        &call,
        running.shell.as_ref().expect("the shell was just spawned"),
    )
    .await
    {
        let child = running.shell.take().expect("the shell was just spawned");
        let group = running.group.take();
        let _ = tokio::task::spawn_blocking(move || {
            group::end(child);
            if let Some(group) = group {
                lock(&GROUPS).remove(&group);
            }
        })
        .await;
        return json!({"error": format!("terminal could not record its process group: {error}")});
    }
    let collector = Arc::new(Mutex::new(Collector::masking(
        set.iter().map(|(_, value)| value.open()),
    )));
    let kept = collector.clone();
    *lock(&sofar) = Some(Box::new(move || json!({"output": lock(&kept).text()})));
    // The shell's state, while it fits STATE_CAP.
    let mut state = Some(Vec::new());
    let followed = follow(
        &mut running,
        |read| lock(&collector).push(read),
        |read| {
            state = state
                .take()
                .filter(|kept| kept.len() + read.len() <= STATE_CAP)
                .map(|mut kept| {
                    kept.extend_from_slice(read);
                    kept
                });
        },
    )
    .await;
    let status = match followed {
        Ok(status) => status,
        Err(error) => return json!({"error": format!("terminal lost the shell: {error}")}),
    };
    if let Some(mut next) = state.as_deref().and_then(parsed) {
        secrets::forget(&mut next.env, &set);
        shells.map().insert(call.conversation, next);
    }
    let code = status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(-1);
    let mut result = json!({"output": lock(&collector).text(), "exit_code": code});
    if let Some(note) = output::exit_note(command, code) {
        result["exit_code_meaning"] = json!(note);
    }
    // Landlock answers a refused write with EACCES, which the shell and most tools print this way.
    if sandboxed && lock(&collector).text().contains("Permission denied") {
        result["error"] = json!(HAND_OFF);
    }
    result
}

fn running_leader(child: &Child) -> Option<(i32, String)> {
    let group = i32::try_from(child.id()?).ok()?;
    Some((group, group::started(group)?))
}

async fn record(call: &Call, child: &Child) -> Result<(), String> {
    let Some((group, started)) = running_leader(child) else {
        return Ok(());
    };
    let updated = call
        .store
        .scoped(&call.agent, async |transaction| {
            Ok(transaction
                .execute(RECORD, &[&call.conversation, &call.id, &group, &started])
                .await?)
        })
        .await
        .map_err(|error| error.to_string())?;
    if updated == 1 {
        Ok(())
    } else {
        Err("the call row was not staged".to_owned())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The shell while it has not exited, and its group until the call ended it. Dropped before, because the body's future
/// was dropped by a stop or the round's limit, it ends them on a thread of its own: a drop cannot wait, and the thread
/// needs no runtime. A hook (crate::hooks) is followed the same way.
pub(crate) struct Running {
    shell: Option<Child>,
    group: Option<Pid>,
}

impl Running {
    /// Follows `child`, the leader of its own group; from now on end_terminals ends the group too.
    pub(crate) fn new(child: Child) -> Self {
        let group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw);
        if let Some(group) = group {
            lock(&GROUPS).insert(group);
        }
        Self {
            shell: Some(child),
            group,
        }
    }

    /// Waits for the leader to exit; from then on only what it left in its group is ended.
    pub(crate) async fn exited(&mut self) -> io::Result<ExitStatus> {
        let status = self
            .shell
            .as_mut()
            .expect("waited on only while the shell runs")
            .wait()
            .await?;
        self.shell = None;
        Ok(status)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let (shell, group) = (self.shell.take(), self.group.take());
        if shell.is_none() && group.is_none() {
            return;
        }
        // Without a thread the group is left running; nothing else here could end it.
        let _ = thread::Builder::new()
            .name("terminal-end".into())
            .spawn(move || {
                match shell {
                    Some(shell) => group::end(shell),
                    None => group.into_iter().for_each(group::end_group),
                }
                if let Some(group) = group {
                    lock(&GROUPS).remove(&group);
                }
            });
    }
}

/// Hands what the leader writes to stdout to `on_out` and to stderr to `on_err` until it exited and both pipes ended,
/// or DRAIN after it exited, then ends what it left in its group: how the leader ended. The leader's exit decides, so a
/// child left in the background that holds a pipe cannot hold the call. One future, with no task of its own, so
/// dropping it leaves nothing reading. A hook (crate::hooks) is followed the same way.
pub(crate) async fn follow(
    running: &mut Running,
    mut on_out: impl FnMut(&[u8]),
    mut on_err: impl FnMut(&[u8]),
) -> io::Result<ExitStatus> {
    let mut stdout = running
        .shell
        .as_mut()
        .expect("the shell was just spawned")
        .stdout
        .take()
        .expect("stdout is piped");
    let mut stderr = running
        .shell
        .as_mut()
        .expect("the shell was just spawned")
        .stderr
        .take()
        .expect("stderr is piped");
    let (mut out, mut err) = ([0; 8192], [0; 8192]);
    let (mut out_open, mut err_open) = (true, true);
    let mut status = None;
    let mut deadline = None;
    while status.is_none() || out_open || err_open {
        tokio::select! {
            exited = running.exited(), if status.is_none() => {
                status = Some(exited?);
                deadline = Some(Instant::now() + DRAIN);
            }
            read = stdout.read(&mut out), if out_open => match read {
                Ok(read @ 1..) => on_out(&out[..read]),
                _ => out_open = false,
            },
            read = stderr.read(&mut err), if err_open => match read {
                Ok(read @ 1..) => on_err(&err[..read]),
                _ => err_open = false,
            },
            () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => break,
        }
    }
    let status = status.expect("the loop ends only after the shell exited");
    // What the command left in its group ends with the call. Awaited, so the result comes once it ended; dropped
    // meanwhile, the blocking task still runs to its end.
    if let Some(group) = running.group.take() {
        let _ = tokio::task::spawn_blocking(move || {
            group::end_group(group);
            lock(&GROUPS).remove(&group);
        })
        .await;
    }
    Ok(status)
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
