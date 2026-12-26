//! Drives one run: prepares its task folder, starts the tool in its own process group (with
//! Landlock/Seatbelt confinement when unconfined), pushes the branch, tracks usage-limit resets,
//! and builds the end report. Secrets never leave the machine before being scanned or masked.

#[path = "engine.rs"]
mod engine;
#[path = "resume.rs"]
mod resume;

use std::env;
use std::fmt::Display;
use std::fs::{self, File};
use std::future;
use std::io::{self, BufRead, BufReader, PipeReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{NaiveDate, NaiveTime};
use lina_core::goals::contract::node_tools::{
    BASE_URL, Brief, ENGINE, Kind, MODEL, Mode, SHELL, Tool, VERSION,
};
use lina_core::goals::contract::recovery::{Cause as Failure, classify};
use lina_core::goals::contract::run_result::{Outcome, RunResult};
use lina_core::large_files::Threshold;
use lina_core::permissions::redact::Exact;
use lina_core::wire::worker::placed;
use regex::{Captures, Regex};
use rustix::process::{self, Pid, Signal};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{self, Instant, MissedTickBehavior};
use uuid::Uuid;

use crate::answers::{self, Answers};
use crate::browser;
use crate::build_cache::{BuildCacheConfig, PreparedBuildCache};
use crate::fetch::FetchServer;
use crate::folder::{Checkout, Dir, Folder, KEPT, SetUp, note};
use crate::mac_slot::{AccountSpec, MacAccountConfig, MacAccountSlot, append_git_safe_directories};
use crate::measure::Samples;
use crate::outbound::{self, AUDIT_LOG_FILE, OutboundGate};
use crate::owner::{Ledger, LedgerServer, Owner, RunTemp, node_id_for_folder, prepare_run_temp};
use crate::preview;
use crate::protocol::{
    CallError, Cause, Core, Given, Handed, Held, Large, LargeError, Leak, Noted, Release, Report,
    from_start,
};
use crate::reclaim::{ProcessIdentity, ResourcePhase, capture_process_identity};
use crate::secrets::{self, Search};
use crate::slot::{self, ContainerConfig, SlotContainer, SlotMount, SlotSpec};
use crate::upkeep::AssignedGpu;
use crate::{PAUSE, check, upkeep};

const GRACE: Duration = Duration::from_secs(5);
const PIPE: usize = 64 * 1024;
const RESULT_MAX: usize = 64 * 1024;
/// Most bytes the node reads of a RESULT.md.
const RESULT_READ: u64 = 8 << 20;
const LOG_TAIL: u64 = 16 * 1024;
pub const PUSH_LIMIT: Duration = Duration::from_secs(600);
const LIMIT_WAIT_SECS: i64 = 3600;

/// How long a node takes no new run after a set-up found a disk full. Provisional.
const NO_ROOM_PAUSE: Duration = Duration::from_secs(600);

#[derive(Clone, Copy)]
pub struct Limits {
    pub push_every: Duration,
    pub wall: Duration,
    pub disk: u64,
}

pub fn child_group(child: &Child) -> Option<Pid> {
    child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw)
}

pub fn kill_group(group: Option<Pid>, signal: Signal) {
    if let Some(group) = group {
        let _ = process::kill_process_group(group, signal);
    }
}

/// Process-group drop guard for async child commands so cancelled futures kill hooks/transports.
pub struct Group(Option<Pid>);

impl Group {
    pub fn of(child: &Child) -> Self {
        Self(child_group(child))
    }
    pub fn ended(&mut self) {
        self.0 = None;
    }
}
impl Drop for Group {
    fn drop(&mut self) {
        kill_group(self.0, Signal::KILL);
    }
}

/// The folders under the home that a tool whose writes the node holds keeps its state in, or `None` for a tool that runs
/// under its own sandbox.
fn held_state(tool: &Tool, mode: Mode) -> Option<&'static [&'static str]> {
    match (mode, &tool.unconfined) {
        (Mode::Unconfined, Some(u)) => Some(u.state),
        // The node holds the writes of a tool with no sandbox of its own: the shell and every external agent.
        _ if tool.name == SHELL || tool.kind == Kind::Agent => Some(&[]),
        _ => None,
    }
}

/// The real paths of the node's folders that a run on the host may write beside its own: every tool the node holds but
/// the shell gets all of `tasks` and `files`. `files` is made only for such a tool.
fn shared_writable(folder: &Folder, tool: &Tool, mode: Mode) -> io::Result<Vec<PathBuf>> {
    if tool.name == SHELL || held_state(tool, mode).is_none() {
        return Ok(Vec::new());
    }
    let [tasks, files] = folder.shared();
    fs::create_dir_all(&files)?;
    Ok(vec![fs::canonicalize(tasks)?, fs::canonicalize(files)?])
}

/// Starts `binary` so that it can write only in `folders`, the temporary folders, the tool's own state and the path the
/// person allowed. Each of `folders` is given by its real path. One that a link leads elsewhere is refused, because an
/// earlier run may have made that link.
pub fn held_command(
    binary: &Path,
    tool: &Tool,
    mode: Mode,
    folders: &[&Path],
    allowed: Option<&Path>,
    outbound_ports: &[u16],
) -> io::Result<Command> {
    let Some(state) = held_state(tool, mode) else {
        return if outbound_ports.is_empty() {
            Ok(Command::new(binary))
        } else {
            outbound_command(binary, outbound_ports)
        };
    };
    let home = if state.is_empty() {
        None
    } else {
        Some(
            env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or_else(|| io::Error::other("HOME is not set"))?,
        )
    };
    // A `$TMPDIR` below `/tmp` is on the list with it. A run may have put a link in its place, so it is not resolved.
    let shared = Path::new("/tmp");
    let (tmp, real) = (env::temp_dir(), fs::canonicalize(shared)?);
    let own = (!tmp.starts_with(shared) && !tmp.starts_with(real)).then_some(tmp);
    let mut writable = [shared.to_path_buf()]
        .into_iter()
        .chain(own)
        .chain(
            state
                .iter()
                .filter_map(|f| home.as_ref().map(|h| h.join(f))),
        )
        .map(|d| {
            // Confinement rules require existing canonical paths.
            fs::create_dir_all(&d)?;
            fs::canonicalize(d)
        })
        .collect::<io::Result<Vec<_>>>()?;
    for folder in folders {
        // Nothing is made for it here: that would be made where a link leads.
        if fs::canonicalize(folder)? != *folder {
            return Err(io::Error::other(format!(
                "{} leads elsewhere through a link; the run is not let write there",
                folder.display()
            )));
        }
        writable.push(folder.to_path_buf());
    }
    let mut allowed = allowed.map(allowed_target).transpose()?;
    let device = allowed.take_if(|path| !path.is_dir() && !path.is_file());
    writable.extend(allowed);
    confinement_command(binary, &writable, device.as_deref(), outbound_ports)
}

/// What an external agent keeps of the node's own environment: where programs are, the language and the time zone. The
/// node adds what it hands the run after this. Any other variable of the machine user may be a credential or lead to
/// one (`SSH_AUTH_SOCK`, `GH_TOKEN`), so it stays out unless it is named here (lina#2037).
const AGENT_ENV: [&str; 5] = ["PATH", "LANG", "LC_ALL", "LC_CTYPE", "TZ"];

/// Starts the environment of an external agent, run or check, from [`AGENT_ENV`] and its private `home`. It drops every
/// variable set on `command` before it.
pub fn agent_env(command: &mut Command, home: &Path) {
    command.env_clear().env("HOME", home);
    command.envs(
        AGENT_ENV
            .iter()
            .filter_map(|name| Some((name, env::var_os(name)?))),
    );
}

/// The path the person allowed (lina#403), held as it stands: the node makes nothing for it, and a path that is not
/// there or that a link leads elsewhere is not the one the card named.
fn allowed_target(path: &Path) -> io::Result<PathBuf> {
    let real = fs::canonicalize(path).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "the allowed path {} is not on this machine: {e}",
                path.display()
            ),
        )
    })?;
    if real != path {
        return Err(io::Error::other(format!(
            "the allowed path {} leads to {} through a link; the run is not let write there",
            path.display(),
            real.display()
        )));
    }
    Ok(real)
}

#[cfg(target_os = "linux")]
fn outbound_command(binary: &Path, outbound_ports: &[u16]) -> io::Result<Command> {
    let ruleset = lina_core::wire::landlock::outbound_only(outbound_ports)?;
    let mut cmd = Command::new(binary);
    // SAFETY: `restrict_with_outbound` uses only allocation-free syscalls between fork and exec.
    unsafe { cmd.pre_exec(move || ruleset.restrict_with_outbound()) };
    Ok(cmd)
}

#[cfg(target_os = "linux")]
fn confinement_command(
    binary: &Path,
    writable: &[PathBuf],
    device: Option<&Path>,
    outbound_ports: &[u16],
) -> io::Result<Command> {
    // `allow_target` checks the folder it opened, so one swapped for a link since the look at its path is refused too.
    // It takes no device; only the path the person allowed can be one.
    let device = device.as_slice();
    if !outbound_ports.is_empty() {
        let ruleset = lina_core::wire::landlock::ruleset_with_outbound(device, outbound_ports)?;
        writable
            .iter()
            .try_for_each(|path| ruleset.allow_target(path))?;
        let mut cmd = Command::new(binary);
        // SAFETY: `restrict_with_outbound` uses only allocation-free syscalls between fork and exec.
        unsafe { cmd.pre_exec(move || ruleset.restrict_with_outbound()) };
        return Ok(cmd);
    }
    let ruleset = lina_core::wire::landlock::ruleset(device)?.ok_or_else(|| {
        io::Error::other("this machine has no Landlock to hold a run without its sandbox")
    })?;
    writable
        .iter()
        .try_for_each(|path| ruleset.allow_target(path))?;
    let mut cmd = Command::new(binary);
    // SAFETY: `restrict` performs only two syscalls with no allocation between fork and exec.
    unsafe { cmd.pre_exec(move || ruleset.restrict()) };
    Ok(cmd)
}

#[cfg(target_os = "macos")]
fn outbound_command(binary: &Path, outbound_ports: &[u16]) -> io::Result<Command> {
    let sandbox = Path::new("/usr/bin/sandbox-exec");
    if !sandbox.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "whole-device outbound gate requires /usr/bin/sandbox-exec",
        ));
    }
    let mut profile = String::from(
        "(version 1)\n(allow default)\n(deny network-outbound)\n(allow network-outbound (remote unix-socket))\n",
    );
    for &port in outbound_ports {
        profile.push_str(&format!(
            "(allow network-outbound (remote ip \"localhost:{port}\"))\n"
        ));
    }
    let mut cmd = Command::new(sandbox);
    cmd.arg("-p").arg(profile).arg("--").arg(binary);
    Ok(cmd)
}

#[cfg(target_os = "macos")]
fn confinement_command(
    binary: &Path,
    writable: &[PathBuf],
    device: Option<&Path>,
    outbound_ports: &[u16],
) -> io::Result<Command> {
    let sandbox = Path::new("/usr/bin/sandbox-exec");
    if !sandbox.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "whole-device outbound gate requires /usr/bin/sandbox-exec",
        ));
    }
    let quoted = |p: &str| format!("\"{}\"", p.replace('\\', "\\\\").replace('"', "\\\""));
    let mut kept: Vec<String> = writable
        .iter()
        .map(PathBuf::as_path)
        .chain(device)
        .map(|d| format!("(require-not (subpath {}))", quoted(&d.to_string_lossy())))
        .collect();
    for dev in ["/dev/null", "/dev/tty", "/dev/ptmx"] {
        kept.push(format!("(require-not (literal {}))", quoted(dev)));
    }
    kept.push(r##"(require-not (regex #"^/dev/ttys[0-9]+$"))"##.to_owned());
    let mut profile = format!(
        "(version 1)\n(allow default)\n(deny file-write* (require-all {}))\n",
        kept.join(" ")
    );
    if !outbound_ports.is_empty() {
        profile
            .push_str("(deny network-outbound)\n(allow network-outbound (remote unix-socket))\n");
        for &port in outbound_ports {
            profile.push_str(&format!(
                "(allow network-outbound (remote ip \"localhost:{port}\"))\n"
            ));
        }
    }
    let mut cmd = Command::new(sandbox);
    cmd.arg("-p").arg(profile).arg("--").arg(binary);
    Ok(cmd)
}

static AT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)reset\w*[^0-9\n]{0,40}(\d{4})-(\d{2})-(\d{2})[T ](\d{2}):(\d{2})(?::(\d{2})(?:\.\d+)?)?(Z|([+-])(\d{2}):?(\d{2}))?").unwrap()
});
static IN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:reset\w*|try again|retry)\s+(?:in|after)\s+(\d+)\s*(seconds?|secs?|s|minutes?|mins?|m|hours?|hrs?|h)\b").unwrap()
});

fn parse_reset_at(found: &Captures) -> Option<i64> {
    let num = |g: usize| found.get(g).map_or(Some(0), |m| m.as_str().parse().ok());
    let date = NaiveDate::from_ymd_opt(i32::try_from(num(1)?).ok()?, num(2)?, num(3)?)?;
    let time = NaiveTime::from_hms_opt(num(4)?, num(5)?, num(6)?)?;
    let off = i64::from(num(9)? * 60 + num(10)?);
    let off = if found.get(8).is_some_and(|s| s.as_str() == "-") {
        -off
    } else {
        off
    };
    Some(date.and_time(time).and_utc().timestamp() - off * 60)
}

fn failure(text: &str, now: SystemTime) -> (Cause, Option<i64>) {
    match classify(None, text) {
        Failure::Limit => (Cause::Exit, Some(reset_limit(text, now))),
        failure => (reported(failure), None),
    }
}

/// The cause the end report names for a failure. A usage limit is reported as its reset time, not as a cause.
fn reported(failure: Failure) -> Cause {
    match failure {
        Failure::Authentication => Cause::Authentication,
        Failure::Permission => Cause::Permission,
        Failure::MissingBinary => Cause::MissingBinary,
        Failure::Stalled => Cause::Timeout,
        Failure::Limit | Failure::Lost | Failure::Other => Cause::Exit,
    }
}

fn reset_limit(text: &str, now: SystemTime) -> i64 {
    if let Some(at) = AT.captures(text).and_then(|c| parse_reset_at(&c)) {
        return at;
    }
    let now_s = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let wait = IN.captures(text).and_then(|c| {
        let unit = match c[2].as_bytes()[0].to_ascii_lowercase() {
            b's' => 1,
            b'm' => 60,
            _ => 3600,
        };
        c[1].parse::<i64>().ok()?.checked_mul(unit)
    });
    now_s.saturating_add(wait.unwrap_or(LIMIT_WAIT_SECS))
}

fn stream_event(line: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(line)
        .ok()
        .filter(|e| e["type"].is_string())
}

async fn say_note(inp: &mut ChildStdin, words: &str) -> io::Result<()> {
    let msg = json!({"type": "user", "message": {"role": "user", "content": words}});
    inp.write_all(format!("{msg}\n").as_bytes()).await
}

/// Writes the brief, then each note, into the tool's input until its result. The answer a note hands is in the
/// answers file before the note is written, and counts as read once the note is written, and only then: a note whose
/// answer the file could not take is not handed, and the answer stays unread.
async fn hand_notes(
    mut input: ChildStdin,
    brief: String,
    mut notes: mpsc::UnboundedReceiver<Noted>,
    mut result: oneshot::Receiver<()>,
    log: File,
    read: Arc<Mutex<Vec<Uuid>>>,
    mut answers: Answers,
) {
    if say_note(&mut input, &brief).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            // Check result first so no note is written after a result event already arrived.
            biased;
            _ = &mut result => break,
            Some(noted) = notes.recv() => {
                if let Some(answer) = noted.answered
                    && let Err(error) = answers.take(answer)
                {
                    let why = format!("the answers file did not take a note's answer: {error}");
                    note(&log, format_args!("{why}; the note was not handed"));
                    continue;
                }
                if say_note(&mut input, &noted.words).await.is_err() { return; }
                if let Some(answer) = noted.answer {
                    read.lock().unwrap_or_else(PoisonError::into_inner).push(answer);
                }
                note(&log, "a note reached the tool");
            }
        }
    }
    drop(input);
    while notes.recv().await.is_some() {
        note(
            &log,
            "a note came after the tool's input was closed; it was not handed",
        );
    }
}

fn copy_output(
    mut output: PipeReader,
    mut log: File,
    mut mask: Exact,
    result: Option<oneshot::Sender<()>>,
) {
    if let Some(sender) = result {
        let (mut reader, mut sender, mut line) = (BufReader::new(output), Some(sender), Vec::new());
        while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            let _ = log.write_all(&mask.push(&line));
            if let Some(ev) = stream_event(&line).filter(|e| e["type"] == "result") {
                if let Some(t) = ev["result"].as_str() {
                    let _ = log.write_all(&mask.push(format!("{t}\n").as_bytes()));
                }
                if let Some(tx) = sender.take() {
                    let _ = tx.send(());
                }
            }
            line.clear();
        }
    } else {
        let mut chunk = vec![0; PIPE];
        loop {
            match output.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let _ = log.write_all(&mask.push(&chunk[..n]));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }
    let _ = log.write_all(&mask.end());
}

enum Running {
    External(Box<Process>),
    Engine(Box<engine::Session>, mpsc::UnboundedReceiver<Noted>),
}

impl Running {
    fn container_info(&self) -> Option<(PathBuf, String)> {
        match self {
            Self::External(p) => p
                .slot
                .as_ref()
                .map(|s| (s.runtime().binary.clone(), s.name().to_owned())),
            Self::Engine(s, _) => s.container_info(),
        }
    }
}

struct Process {
    child: Child,
    group: Option<Pid>,
    log_from: u64,
    copy: Option<JoinHandle<()>>,
    events: bool,
    /// The receipts of the answer notes in the tool's input.
    read: Arc<Mutex<Vec<Uuid>>>,
    slot: Option<SlotContainer>,
    mac_slot: Option<MacAccountSlot>,
    build_cache: Option<PreparedBuildCache>,
}

impl Process {
    async fn stop(&mut self) {
        remove_slot(self.slot.as_ref(), self.mac_slot.as_ref()).await;
        kill_group(self.group, Signal::TERM);
        let _ = time::timeout(GRACE, self.child.wait()).await;
        kill_group(self.group, Signal::KILL);
        let _ = self.child.wait().await;
        if let Some(copy) = self.copy.take() {
            // A descendant that left the process group may keep the pipe open forever.
            let _ = time::timeout(GRACE, copy).await;
        }
        if let Some(cache) = self.build_cache.take() {
            cache.cleanup();
        }
    }
}

// The host process group can be just a launcher. Its exit cannot vouch for the
// processes inside a container or under a separate account.
async fn remove_slot(container: Option<&SlotContainer>, account: Option<&MacAccountSlot>) {
    if let Some(slot) = container {
        while !slot.remove_async().await {
            eprintln!("lina-node: container exit unconfirmed, retrying removal");
            time::sleep(PAUSE).await;
        }
    }
    if let Some(slot) = account {
        while !slot.remove_async().await {
            eprintln!("lina-node: account exit unconfirmed, retrying removal");
            time::sleep(PAUSE).await;
        }
    }
}

enum Ending {
    Exit(Option<i32>),
    Wall,
    Stop,
    Leak(Leak),
}

const ASK_AGAIN: Duration = Duration::from_secs(1);

/// Pushes only while the core answers that the run holds its branch (lina#600): not after the person took it over,
/// and not while the core cannot be asked. The core is told each commit before it is pushed, so it knows what origin
/// may hold when the person takes the branch before the node reported the push, and the commit origin is at after it.
/// The error is that of a core that was away when asked; nothing was pushed then.
async fn push(gate: Gate<'_>, checkout: &Checkout, log: &File) -> Result<Option<Leak>, CallError> {
    let before = checkout.pushed();
    let mut away = None;
    let may = async |commit: &str| match gate
        .core
        .may_push(gate.held, checkout.pushed().as_deref(), Some(commit))
        .await
    {
        Ok(true) => true,
        Ok(false) => {
            note(
                log,
                "the push was not made: the run does not hold its branch any more",
            );
            false
        }
        Err(e) => {
            note(log, format_args!("the push was not made: {e}"));
            away = Some(e).filter(CallError::away);
            false
        }
    };
    let leak = checkout.push(log, gate.secrets, may).await;
    if let Some(e) = away {
        return Err(e);
    }
    let after = checkout.pushed();
    if after != before
        && let Err(e) = gate.core.may_push(gate.held, after.as_deref(), None).await
    {
        note(
            log,
            format_args!("the core was not told the commit pushed: {e}"),
        );
    }
    Ok(leak)
}

/// The push after the tool ended, asked for again while the core is away: a report without it says that the run pushed
/// nothing, and the run is rejected. Only a try that hangs is given up, not the wait for the core.
async fn last_push(gate: Gate<'_>, checkout: &Checkout, log: &File) -> Option<Leak> {
    loop {
        // A push asks origin first, and clones it for a run with secrets. While the core is away both are in vain, and a
        // node without a network would take origin's silence for the end of the push.
        // The question names no commit: the core would keep one that an earlier run pushed as the head of this run.
        if let Err(e) = gate.core.may_push(gate.held, None, None).await
            && e.away()
        {
            note(log, format_args!("the last push waits for the core: {e}"));
            time::sleep(PAUSE).await;
            continue;
        }
        match time::timeout(PUSH_LIMIT, push(gate, checkout, log)).await {
            Ok(Ok(leak)) => return leak,
            Ok(Err(_)) => time::sleep(PAUSE).await,
            Err(_) => {
                note(log, "the last push did not end; it is given up");
                return None;
            }
        }
    }
}

/// What a run's pushes need: the core that lets each one through, the claim it asks with, and the secrets every pushed
/// commit is scanned for.
#[derive(Clone, Copy)]
struct Gate<'a> {
    core: &'a Core,
    held: Held,
    secrets: &'a [Handed],
}

async fn pushes(gate: Gate<'_>, checkout: Option<&Checkout>, log: &File, every: Duration) -> Leak {
    let Some(checkout) = checkout else {
        return future::pending().await;
    };
    let mut ticks = time::interval_at(Instant::now() + every, every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Ok(Some(leak)) = push(gate, checkout, log).await {
            return leak;
        }
    }
}

fn leak(handed: &Handed, file: &str) -> Leak {
    Leak {
        item: handed.item.clone(),
        file: file.to_owned(),
    }
}

/// The work folder of an ended run, opened. A tool can leave a link in its place, which could lead to files of another
/// task, so anything but a folder gives `None` and a line in the log.
fn own_work(folder: &Folder) -> Option<Dir> {
    match folder.task().folder("work") {
        Ok(Some(work)) => return Some(work),
        Ok(None) => note(
            &folder.log,
            "work/ is no folder any more; no result or artifact was taken from it",
        ),
        Err(error) => note(
            &folder.log,
            format_args!(
                "work/ could not be opened; no result or artifact was taken from it: {error}"
            ),
        ),
    }
    None
}

fn run_result(folder: &Folder, secrets: &[Handed]) -> Result<Option<String>, Leak> {
    let Some(work) = own_work(folder) else {
        return Ok(None);
    };
    let Ok(Some(file)) = work.written("RESULT.md") else {
        if fs::symlink_metadata(folder.work.join("RESULT.md")).is_ok() {
            note(&folder.log, "RESULT.md is no regular file; it was not read");
        }
        return Ok(None);
    };
    let mut bytes = Vec::new();
    // The report carries less than this, so a secret past it cannot leave with the report.
    if let Err(error) = file.take(RESULT_READ).read_to_end(&mut bytes) {
        note(&folder.log, format_args!("RESULT.md was not read: {error}"));
        return Ok(None);
    }
    let mut result = String::from_utf8_lossy(&bytes).replace('\0', "");
    if let Some(handed) = Search::new(secrets).feed(result.as_bytes()) {
        return Err(leak(handed, "RESULT.md"));
    }
    if result.len() > RESULT_MAX {
        note(
            &folder.log,
            "RESULT.md is long; the report carries its start",
        );
        result.truncate(result.floor_char_boundary(RESULT_MAX));
    }
    Ok(Some(result))
}

async fn retry_note<T, E: Display, Fut>(
    log: &File,
    name: &str,
    mut op: impl FnMut() -> Fut + Send,
    is_away: impl Fn(&E) -> bool + Send,
) -> Option<T>
where
    Fut: future::Future<Output = Result<T, E>> + Send,
{
    loop {
        match op().await {
            Ok(val) => return Some(val),
            Err(err) if is_away(&err) => {
                note(
                    log,
                    format_args!("could not upload {name}: {err}; trying again"),
                );
                time::sleep(PAUSE).await;
            }
            Err(err) => {
                note(log, format_args!("could not upload {name}: {err}"));
                return None;
            }
        }
    }
}

async fn hand_in(
    core: &Core,
    held: Held,
    name: &str,
    file: &tokio::fs::File,
    threshold: Threshold,
) -> Result<(), LargeError> {
    if let Large::ByCore = core.upload_large(held, name, file, threshold).await? {
        let mut bytes = Vec::new();
        from_start(file).await?.read_to_end(&mut bytes).await?;
        core.upload(held, name, bytes).await?;
    }
    Ok(())
}

async fn send(
    core: &Core,
    held: Held,
    folder: &Folder,
    name: &str,
    file: &tokio::fs::File,
) -> bool {
    retry_note(
        &folder.log,
        name,
        || async {
            let threshold = core.threshold().await?;
            let refusal = match hand_in(core, held, name, file, threshold).await {
                Err(LargeError::Core(e)) if e.refused_size() => e,
                done => return done,
            };
            // The core can have restarted with another threshold since the read.
            let now = core.threshold().await?;
            if now == threshold {
                return Err(refusal.into());
            }
            hand_in(core, held, name, file, now).await
        },
        // A 4xx that arrives is final. A store that refuses before it reads the whole body can break the connection first,
        // which loses its answer: that is reported as `Unreachable`, like a dropped transfer, and tried again.
        // A local read that fails during the send is also reported as `Unreachable`. The next try hashes the file first,
        // so a file that stays unreadable ends there as `Read`.
        |e| match e {
            LargeError::Core(error) => error.away(),
            LargeError::Unreachable(_) => true,
            LargeError::Status(status) => status.is_server_error(),
            LargeError::Read(_) => false,
        },
    )
    .await
    .is_some()
}

async fn upload_artifacts(
    core: &Core,
    held: Held,
    (folder, temp): (&Folder, &RunTemp),
    text: &str,
    secrets: &[Handed],
    uploaded: &mut Vec<String>,
) -> Option<Leak> {
    let parsed = RunResult::parse(text)?;
    let work = own_work(folder)?;
    let same = |file: &File| file.metadata().ok().map(|m| (m.dev(), m.ino()));
    let result = work.written("RESULT.md").ok().flatten();
    let result = result.as_ref().and_then(same);
    for name in &parsed.artifacts {
        let path = Path::new(name);
        let path = path.strip_prefix(&folder.work).unwrap_or(path);
        let Some(file) = work.written(path).ok().flatten() else {
            note(
                &folder.log,
                format_args!("{name} is not a file of work/; not uploaded"),
            );
            continue;
        };
        if same(&file) == result {
            note(
                &folder.log,
                format_args!("{name} is the run's result, not an artifact; not uploaded"),
            );
            continue;
        }
        let file = tokio::fs::File::from_std(file);
        if secrets.is_empty() {
            if send(core, held, folder, name, &file).await {
                uploaded.push(name.clone());
            }
            continue;
        }
        // Snapshot where no run is given to write and scan as copied so lingering processes cannot alter sent bytes.
        match secrets::snapshot(file, &temp.root, secrets).await {
            Ok(Ok(copy)) => {
                if send(core, held, folder, name, &copy).await {
                    uploaded.push(name.clone());
                }
            }
            Ok(Err(handed)) => return Some(leak(handed, name)),
            Err(e) => note(&folder.log, format_args!("could not upload {name}: {e}")),
        }
    }
    None
}

fn last_line(text: &str) -> Option<String> {
    let line = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())?
        .trim()
        .replace('\0', "");
    (!line.is_empty()).then_some(line)
}

fn appended(
    folder: &Folder,
    from: u64,
    events: bool,
    secrets: &[Handed],
) -> io::Result<(String, Option<String>)> {
    let mut log = &folder.lock;
    let tail_start = from.max(log.metadata()?.len().saturating_sub(LOG_TAIL));
    // JSON escaping in secrets::mask expands up to 6x (`\u00xx`); overlap covers boundary splits.
    let max_sec = secrets
        .iter()
        .map(|h| h.value.len().saturating_mul(6))
        .max()
        .unwrap_or(0);
    let read_start =
        from.max(tail_start.saturating_sub(u64::try_from(max_sec).unwrap_or(u64::MAX)));
    log.seek(SeekFrom::Start(read_start))?;
    let mut bytes = Vec::new();
    log.read_to_end(&mut bytes)?;
    let masked = if secrets.is_empty() {
        bytes
    } else {
        let pfx = usize::try_from(tail_start - read_start)
            .unwrap_or(bytes.len())
            .min(bytes.len());
        let mut mask = secrets::mask(secrets);
        let _ = mask.push(&bytes[..pfx]);
        let mut out = mask.push(&bytes[pfx..]);
        out.extend(mask.end());
        out
    };
    let text = String::from_utf8_lossy(&masked);
    if !events {
        let line = last_line(&text);
        return Ok((text.into_owned(), line));
    }
    let mut visible = Vec::new();
    let mut diagnostic = String::new();
    for line in text.lines().skip(usize::from(tail_start > from)) {
        let Some(event) = stream_event(line.as_bytes()) else {
            visible.push(line);
            continue;
        };
        if event["type"] != "error" && event["is_error"] != true && event["error"].is_null() {
            continue;
        }
        for value in ["error", "errors", "message", "result"]
            .into_iter()
            .filter_map(|field| event.get(field))
        {
            match value {
                Value::String(message) => diagnostic.push_str(message),
                other => diagnostic.push_str(&other.to_string()),
            }
            diagnostic.push('\n');
        }
    }
    let text = visible.join("\n");
    diagnostic.push_str(&text);
    Ok((diagnostic, last_line(&text)))
}

pub(super) fn failed(cause: Cause) -> Report {
    Report {
        resources: None,
        resume_error: None,
        checkpoint: None,
        cause,
        exit_code: None,
        result: None,
        head: None,
        incomplete_checkout: false,
        limit_until: None,
        leak: None,
        line: None,
        read: Vec::new(),
    }
}

fn spawn_piped(
    mut command: Command,
    secrets: &[Handed],
    log: &File,
    result: Option<oneshot::Sender<()>>,
) -> io::Result<(Child, JoinHandle<()>)> {
    secrets::hand(secrets, &mut command);
    let ((output, input), log) = (io::pipe()?, log.try_clone()?);
    command.stdout(input.try_clone()?).stderr(input);
    let child = command.spawn()?;
    // Drop write ends in parent so copy_output sees EOF when the tool's process tree closes them.
    drop(command);
    let mask = secrets::mask(secrets);
    Ok((
        child,
        tokio::task::spawn_blocking(move || copy_output(output, log, mask, result)),
    ))
}

/// The run of a hand-back found the person's branch on origin at the commit they handed it back at; it starts its tool
/// only once the core recorded that, which gives the branch back to runs (lina#600). An answer that does not come is
/// asked for again: asking again after the core recorded it changes nothing, and until then the branch is the person's.
async fn handed(core: &Core, held: Held, at: &str, log: &File) -> Result<(), SetUp> {
    loop {
        match core.may_push(held, Some(at), None).await {
            Ok(true) => {
                note(
                    log,
                    format_args!("the person's branch is on origin at {at}; runs hold it again"),
                );
                return Ok(());
            }
            Ok(false) => return Err(SetUp::NotGiven),
            Err(e) => {
                note(
                    log,
                    format_args!(
                        "the core did not answer that the branch was found; asked again: {e}"
                    ),
                );
                time::sleep(ASK_AGAIN).await;
            }
        }
    }
}

struct RunDirs<'a> {
    volume: Option<String>,
    samples: Option<&'a Samples>,
    wall: Instant,
    disk: u64,
    node_root: &'a Path,
    folder: &'a Folder,
    temp: &'a RunTemp,
    ledger: &'a LedgerServer,
    fetch: Option<&'a FetchServer>,
    outbound: &'a OutboundGate,
    owner: &'a Owner,
    container: Option<&'a ContainerConfig>,
    mac_account: Option<&'a MacAccountConfig>,
    build_cache: Option<&'a BuildCacheConfig>,
    browser: Option<&'a mut browser::Host>,
}

impl RunDirs<'_> {
    fn workdir(
        &self,
        work: PathBuf,
        mounts: &mut Vec<SlotMount>,
        env: &mut Vec<(String, String)>,
    ) -> PathBuf {
        if self.volume.is_none() {
            return work;
        }
        mounts.push(SlotMount {
            source: work,
            target: crate::warm::WORK.into(),
            readonly: false,
        });
        // Open.env values are forbidden in the worker journal. Cache and
        // answers paths must remain visible in recorded session lines.
        env.extend(crate::warm::env());
        env.push((
            crate::fetch::FETCH_ROOT_ENV.into(),
            self.node_root.to_string_lossy().into_owned(),
        ));
        crate::warm::WORK.into()
    }
}

/// A container of the run's image that starts `program` with `arg` in the run's `home`, before the run's own is made.
async fn probe_slot(
    cfg: &ContainerConfig,
    node_root: &Path,
    owner: &Owner,
    program: &Path,
    arg: &str,
    home: &Path,
    extra: Vec<(String, String)>,
) -> io::Result<SlotContainer> {
    let (binary, mount) = slot::container_binary(program);
    let home = slot::absolute_mount_path(home);
    let mut mounts = vec![SlotMount {
        source: home.clone(),
        target: home.clone(),
        readonly: false,
    }];
    mounts.extend(mount);
    let mut env = vec![("HOME".to_owned(), home.to_string_lossy().into_owned())];
    env.extend(extra);
    let spec = SlotSpec {
        reservation: None,
        name: slot::container_name(Uuid::new_v4()),
        image: cfg.image.clone(),
        memory_mib: cfg.memory_mib,
        cpus: cfg.cpus,
        workdir: home.clone(),
        mounts,
        env,
        secret_env: vec![],
        gpu: None,
        user: Some(slot::current_uid_gid()),
        command: vec![binary, arg.to_owned()],
    };
    let (root, cfg, owner) = (node_root.to_owned(), cfg.clone(), owner.clone());
    tokio::task::spawn_blocking(move || SlotContainer::create(&root, &cfg, &owner, &spec))
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)
}

async fn observe_engine(
    program: &Path,
    home: &Path,
    slot: Option<&SlotContainer>,
) -> io::Result<(String, u32)> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    let mut command = if let Some(slot) = slot {
        slot.start_command()
    } else {
        let mut command = Command::new(program);
        lina_core::wire::pump::isolate(&mut command, home);
        command.current_dir(home).arg("lina");
        command
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut line = String::new();
    let stdout = child.stdout.take().expect("piped stdout");
    time::timeout(
        Duration::from_secs(20),
        BufReader::new(stdout.take(4096)).read_line(&mut line),
    )
    .await
    .map_err(io::Error::other)??;
    child.kill().await?;
    let frame: Value = serde_json::from_str(&line)?;
    let bad = || io::Error::other("worker did not advertise its build and protocol");
    if frame["type"] != "hello" {
        return Err(bad());
    }
    Ok((
        frame["build"].as_str().ok_or_else(bad)?.to_owned(),
        frame["version"]
            .as_u64()
            .and_then(|v| v.try_into().ok())
            .ok_or_else(bad)?,
    ))
}

pub(crate) async fn pin_image(cfg: &mut ContainerConfig, pinned: Option<&str>) -> io::Result<()> {
    let image = pinned.unwrap_or(&cfg.image);
    let output = Command::new(cfg.resolve_runtime().map_err(io::Error::other)?.binary)
        .args(["image", "inspect", "--format", "{{.Id}}", image])
        .output()
        .await?;
    if !output.status.success() {
        return Err(io::Error::other("pinned image unavailable"));
    }
    cfg.image = String::from_utf8(output.stdout)
        .map_err(io::Error::other)?
        .trim()
        .to_owned();
    if pinned.is_some_and(|id| id != cfg.image) {
        return Err(io::Error::other("pinned image changed"));
    }
    Ok(())
}

/// Where a run's tool runs: on the machine itself, in a container of its own, or in a macOS account of its own.
enum Space<'a> {
    Machine,
    Container(&'a mut ContainerConfig, &'a Path, &'a Owner),
    Account(&'a MacAccountConfig, &'a Path, &'a Owner),
}

/// The version of a pinned tool as the run gets it (lina#2036): the program of the run's own space, in the environment
/// and, on the machine or in a container, the home of the run. What the check unpacks there is used again by the run.
async fn pinned_version(
    tool: &Tool,
    program: &Path,
    temp: &Path,
    space: &Space<'_>,
    run: Uuid,
) -> io::Result<String> {
    let read = match space {
        Space::Machine => upkeep::version(tool, program, Some(&agent_home(temp))).await,
        Space::Container(cfg, root, owner) => {
            let home = slot_home(temp);
            upkeep::private_dir(&home)?;
            let slot = probe_slot(cfg, root, owner, program, VERSION, &home, Vec::new()).await?;
            let read = upkeep::read_version(slot.start_command()).await;
            remove_slot(Some(&slot), None).await;
            read
        }
        Space::Account(cfg, root, owner) => {
            let workdir = slot::absolute_mount_path(temp);
            let (root, cfg, owner) = (root.to_path_buf(), (*cfg).clone(), (*owner).clone());
            let granted = workdir.clone();
            let slot = tokio::task::spawn_blocking(move || {
                let slot = MacAccountSlot::create(&root, &cfg, &owner)?;
                slot.grant_dirs(&[&granted])?;
                Ok::<_, crate::mac_slot::MacSlotError>(slot)
            })
            .await
            .map_err(io::Error::other)?
            .map_err(io::Error::other)?;
            let program = slot::absolute_mount_path(program);
            let mut command = slot.start_command(&AccountSpec {
                env: mac_account_env(slot.home(), &workdir, None, None, run, &[]),
                secret_env: Vec::new(),
                command: vec![program.to_string_lossy().into_owned(), VERSION.to_owned()],
                outbound_port: None,
                workdir,
            });
            agent_env(&mut command, slot.home());
            let read = upkeep::read_version(command).await;
            remove_slot(None, Some(&slot)).await;
            read
        }
    };
    read.map_err(|failure| match failure {
        Some(f) => io::Error::other(format!("{f:?}")),
        None => io::Error::other("the program is not there"),
    })
}

async fn observed(
    given: &Given,
    folder: &Folder,
    tool: &Tool,
    program: &Path,
    temp: &Path,
    mut space: Space<'_>,
) -> Result<lina_core::goals::contract::runtime::Runtime, SetUp> {
    use lina_core::goals::contract::runtime::{Runtime, setup};
    let mut probe = None;
    let image = if let Space::Container(cfg, root, owner) = &mut space {
        pin_image(cfg, given.pinned.as_ref().and_then(|p| p.image.as_deref())).await?;
        if tool.name == ENGINE {
            let home = slot::absolute_mount_path(temp);
            let env = lina_core::wire::pump::runtime_env(&home, &home.join("natives"))
                .map(|(k, v)| (k.to_owned(), v.to_string_lossy().into_owned()));
            let env = env.into_iter().collect();
            probe = Some(probe_slot(cfg, root, owner, program, "lina", temp, env).await?);
        }
        Some(cfg.image.clone())
    } else {
        None
    };
    let (engine, protocol) = if tool.name == ENGINE {
        let hello = observe_engine(program, temp, probe.as_ref()).await;
        if let Some(slot) = probe {
            remove_slot(Some(&slot), None).await;
        }
        let (build, protocol) = hello?;
        (Some(build), Some(protocol))
    } else {
        (None, None)
    };
    let tool_version = if tool.pin.is_some() {
        // Read at every start, a resume included. The core refuses one that is unknown or not the pin (lina#2036).
        match pinned_version(tool, program, temp, &space, given.run).await {
            Ok(version) => Some(version),
            Err(e) => {
                note(
                    &folder.log,
                    format_args!("the version of {} could not be read: {e}", tool.name),
                );
                None
            }
        }
    } else {
        // The tool in a container is the host's binary mounted in, unless it is one of the image's own; that one's
        // version is the image's, which the node does not read, so the run records none (lina#1827).
        let mounted = image.is_none() || slot::container_binary(program).1.is_some();
        match given.pinned.as_ref() {
            // A resumed run reports what its first start recorded, an unknown one included, so the core's exact
            // comparison with that record holds (lina#1827).
            Some(first) => first.tool_version.clone(),
            None if tool.name != ENGINE && mounted => {
                upkeep::version(tool, program, None).await.ok()
            }
            None => None,
        }
    };
    let checkout = if given.repo.is_some() {
        Some(
            match given.pinned.as_ref().and_then(|pin| pin.checkout.as_ref()) {
                Some(start) => start.clone(),
                None => folder.revision()?,
            },
        )
    } else {
        None
    };
    let setup = setup(
        Some(tool.name),
        given.repo.as_deref(),
        given.base.as_deref(),
        given.branch.as_deref(),
        given.kit.as_deref(),
    );
    if given.setup.as_ref() != Some(&setup) {
        return Err(io::Error::other("runtime setup mismatch").into());
    }
    Ok(Runtime {
        node: crate::protocol::build(),
        engine,
        protocol,
        kit: given.kit.clone(),
        checkout,
        setup,
        image,
        tool_version,
    })
}

/// A tool that routes its models (lina#1825) reaches them only through the run's relay, so every call is in the run's
/// ledger: the route and the model as plain variables, and the claim as the run's key, a secret the node masks and
/// scans for like any other.
fn route_models(core: &Core, given: &mut Given, tool: &Tool) -> io::Result<Option<Routed>> {
    if !tool.models {
        return Ok(None);
    }
    let model = given
        .engine
        .as_ref()
        .ok_or_else(|| io::Error::other("missing worker models"))?
        .model
        .clone();
    given.secrets.push(Handed {
        item: "model route key".to_owned(),
        env: "OPENAI_API_KEY".to_owned(),
        file: false,
        value: given.claim.to_string().into_bytes(),
    });
    let base = core.model_url(given.run);
    Ok(Some(Routed {
        env: vec![
            ("OPENAI_BASE_URL".to_owned(), base.clone()),
            ("LINA_MODEL".to_owned(), model.clone()),
        ],
        model,
        base,
    }))
}

/// What the node hands a tool that routes its models: its variables, and the run's model and relay for its arguments
/// and home files.
struct Routed {
    env: Vec<(String, String)>,
    model: String,
    base: String,
}

impl Routed {
    fn env(routed: Option<&Self>) -> impl Iterator<Item = (String, String)> + '_ {
        routed.into_iter().flat_map(|r| r.env.iter().cloned())
    }

    /// The tool's arguments with the run's model in place of [`MODEL`].
    fn args(routed: Option<&Self>, args: Vec<String>) -> Vec<String> {
        match routed {
            Some(r) => args
                .into_iter()
                .map(|a| if a == MODEL { r.model.clone() } else { a })
                .collect(),
            None => args,
        }
    }
}

/// The private home of an external agent on the machine itself, in the run's own temp folder.
fn agent_home(run_tmp: &Path) -> PathBuf {
    run_tmp.join("home")
}

/// The home of a run in a container slot, beside its temp folder.
fn slot_home(run_tmp: &Path) -> PathBuf {
    run_tmp.with_file_name("home")
}

/// Writes the tool's home files into its private `home` (lina#1826), with the run's relay and model put in, so it reads
/// nothing of the machine user's home and writes nothing there.
fn seed_home(home: &Path, tool: &Tool, routed: Option<&Routed>) -> io::Result<()> {
    for (path, text) in tool.home_files {
        let text = match routed {
            Some(r) => text.replace(BASE_URL, &r.base).replace(MODEL, &r.model),
            None => (*text).to_owned(),
        };
        let file = home.join(path);
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(file, text)?;
    }
    Ok(())
}

async fn start(
    core: &Core,
    workspace: (bool, Option<Checkout>),
    dirs: RunDirs<'_>,
    given: &mut Given,
    tool: Option<(&'static Tool, PathBuf, Mode)>,
    ties: Ties<'_>,
    port: Option<&preview::Port>,
) -> Result<(Running, Option<Checkout>), SetUp> {
    let (folder, run_temp) = (dirs.folder, dirs.temp);
    let (tool, binary, mode) =
        tool.ok_or_else(|| SetUp::Missing(given.tool.clone().unwrap_or_default()))?;
    let workspace = if tool.name == ENGINE {
        resume::take_over(core, folder, given, workspace, resume::CLONE_LIMIT).await?
    } else {
        workspace
    };
    let answer_file = Answers::write(&run_temp.root, std::mem::take(&mut given.answers))?;
    let mut prepared = folder
        .prepare(
            given,
            workspace,
            tool,
            dirs.disk,
            if dirs.volume.is_some() {
                crate::folder::Location::Warm
            } else if dirs.container.is_some() {
                crate::folder::Location::Container
            } else {
                crate::folder::Location::Host
            },
            &answer_file,
        )
        .await?;
    if let Some(at) = given.branch_at.as_deref() {
        let held = Held {
            run: given.run,
            claim: given.claim,
        };
        handed(core, held, at, &folder.log).await?;
    }
    if tool.name == ENGINE {
        let mut before = std::collections::BTreeSet::new();
        let account_tmp = dirs
            .mac_account
            .filter(|_| dirs.container.is_none())
            .map(|_| dirs.temp.tmp.as_path());
        let baseline = resume::prepare(
            core,
            folder,
            given,
            prepared.continued,
            account_tmp,
            dirs.disk,
            &mut before,
        )
        .await;
        if given.engine.as_ref().is_some_and(|e| e.resume)
            && let Err(reason) = baseline
        {
            return Err(SetUp::Restore(reason));
        }
        if given.engine.as_ref().is_some_and(|e| e.resume) {
            prepared.continued = true;
        }
        let mut session =
            engine::Session::start(core, dirs, given, ties.gpu, &binary, &prepared, port).await?;
        session.updates.before = baseline.ok().map(|()| before);
        if let Some(group) = session.group() {
            let _ = ties.led.set(group);
        }
        return Ok((
            Running::Engine(Box::new(session), ties.notes),
            prepared.checkout,
        ));
    }
    let (log_from, events) = (folder.log.metadata()?.len(), tool.notes.is_some());
    let stdin = match tool.brief {
        _ if events => Stdio::piped(),
        Brief::Stdin => {
            // Not brief.md: a tool that can write to the task folder can change that file.
            let mut input = Dir::open(&run_temp.root, "")?.unnamed("stdin")?;
            input.write_all(prepared.brief.as_bytes())?;
            input.rewind()?;
            Stdio::from(input)
        }
        Brief::After(_) => Stdio::null(),
    };
    let build_cache = if dirs.volume.is_none()
        && tool.name == SHELL
        && let Some(cfg) = dirs.build_cache
    {
        Some(PreparedBuildCache::prepare(cfg, &run_temp.tmp)?)
    } else {
        None
    };
    let routed = route_models(core, given, tool)?;
    let allowed = given.write.as_deref().map(Path::new);
    if let Some(path) = allowed
        && mode == Mode::Confined
        && tool.name != SHELL
        && dirs.container.is_none()
    {
        note(
            &folder.log,
            format_args!(
                "{} is allowed to this run; the tool's own sandbox decides whether it can write there",
                path.display()
            ),
        );
    }
    let (mut command, slot, mac_slot) = if let Some(container_cfg) = dirs.container {
        let task_root = slot::absolute_mount_path(&folder.root);
        let task_work = slot::absolute_mount_path(&folder.work);
        let run_tmp = slot::absolute_mount_path(&run_temp.tmp);
        let allowed_real = allowed.map(allowed_target).transpose()?;
        let run_home = slot_home(&run_tmp);
        fs::create_dir_all(&run_home)?;
        seed_home(&run_home, tool, routed.as_ref())?;
        let (cmd_bin, bin_mount) = slot::container_binary(&binary);
        // The tool gets the task's folder, but not the old files in it. The folder for them is made and covered in every
        // run, so that no tool makes it.
        folder.kept()?;
        let nothing = run_temp.root.join("nothing");
        fs::create_dir_all(&nothing)?;
        let mut mounts = vec![
            SlotMount {
                source: task_root.clone(),
                target: task_root.clone(),
                readonly: false,
            },
            SlotMount {
                source: slot::absolute_mount_path(&nothing),
                target: task_root.join(KEPT),
                readonly: true,
            },
            SlotMount {
                source: run_tmp.clone(),
                target: run_tmp.clone(),
                readonly: false,
            },
            SlotMount {
                source: run_home.clone(),
                target: run_home.clone(),
                readonly: false,
            },
        ];
        let [_, files] = folder.shared();
        fs::create_dir_all(&files)?;
        let files = slot::absolute_mount_path(&files);
        mounts.push(SlotMount {
            source: files.clone(),
            target: files,
            readonly: true,
        });
        if let Some(fetch_server) = dirs.fetch {
            mounts.push(fetch_server.container_mount());
        }
        if let Some(sock_mount) = dirs.outbound.container_socket_mount() {
            mounts.push(sock_mount);
        }
        mounts.push(dirs.outbound.container_ca_mount());
        if let Some(allowed_real) = allowed_real {
            let allowed_real = slot::absolute_mount_path(&allowed_real);
            mounts.push(SlotMount {
                source: allowed_real.clone(),
                target: allowed_real,
                readonly: false,
            });
        }
        if let Some(m) = bin_mount {
            mounts.push(m);
        }
        if let Some(m) = slot::node_binary_mount() {
            mounts.push(m);
        }
        mounts.push(answers::mount(&run_temp.root));
        if let Some(cache) = &build_cache {
            mounts.push(cache.container_mount());
        }
        let mut container_env = vec![
            ("HOME".to_owned(), run_home.to_string_lossy().into_owned()),
            ("TMPDIR".to_owned(), run_tmp.to_string_lossy().into_owned()),
            ("TEMP".to_owned(), run_tmp.to_string_lossy().into_owned()),
            ("TMP".to_owned(), run_tmp.to_string_lossy().into_owned()),
        ];
        if let Some(cache) = &build_cache {
            container_env.extend(cache.env_vars());
            if let Some(path) = cache.container_path() {
                container_env.push(("PATH".to_owned(), path));
            }
        }
        let container_gpu = ties.gpu.and_then(AssignedGpu::container_slot_gpu);
        container_env.extend(slot::container_gpu_env(container_gpu.as_ref()));
        for (k, v) in preview::variables(port, given.run) {
            container_env.push((k.to_owned(), v));
        }
        container_env.extend(Routed::env(routed.as_ref()));
        for (k, v) in dirs.outbound.container_env() {
            container_env.push((k.to_owned(), v));
        }
        if let Some(fetch_server) = dirs.fetch {
            container_env.push(fetch_server.container_socket_env());
        }
        let mut secret_env: Vec<(String, String)> = given
            .secrets
            .iter()
            .map(|s| {
                (
                    s.env.clone(),
                    String::from_utf8_lossy(&s.value).into_owned(),
                )
            })
            .collect();
        if let Some(fetch_server) = dirs.fetch {
            secret_env.push(fetch_server.container_token_env());
        }
        let mut argv = vec![cmd_bin];
        argv.extend(Routed::args(
            routed.as_ref(),
            tool.args(mode, &prepared.brief, prepared.continued),
        ));
        argv.extend(
            tool.notes
                .unwrap_or_default()
                .iter()
                .map(|s| (*s).to_owned()),
        );
        let command = outbound::bridge_command(crate::measure::wrap(dirs.samples, argv));
        let task_work = dirs.workdir(task_work, &mut mounts, &mut container_env);
        let spec = SlotSpec {
            reservation: given.reservation,
            name: slot::container_name_for_gen(given.run, given.claim_generation),
            image: container_cfg.image.clone(),
            memory_mib: container_cfg.memory_mib,
            cpus: container_cfg.cpus,
            workdir: task_work,
            mounts,
            env: container_env,
            secret_env,
            gpu: container_gpu,
            user: Some(slot::current_uid_gid()),
            command,
        };
        let node_root = dirs.node_root.to_path_buf();
        let cfg = container_cfg.clone();
        let owner = dirs.owner.clone();
        let volume = dirs.volume;
        let slot = tokio::task::spawn_blocking(move || {
            SlotContainer::create_with_cache(&node_root, &cfg, &owner, &spec, volume.as_deref())
        })
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?;
        let mut command = slot.start_command();
        command.process_group(0).stdin(stdin);
        (command, Some(slot), None)
    } else if let Some(mac_cfg) = dirs.mac_account {
        let node_root = dirs.node_root.to_path_buf();
        let cfg = mac_cfg.clone();
        let owner = dirs.owner.clone();
        let task_work = slot::absolute_mount_path(&folder.work);
        let run_tmp = slot::absolute_mount_path(&run_temp.tmp);
        let allowed_real = allowed
            .map(allowed_target)
            .transpose()?
            .map(|p| slot::absolute_mount_path(&p));
        let work_for_grant = task_work.clone();
        let tmp_for_grant = run_tmp.clone();
        let allowed_for_grant = allowed_real.clone();
        let answers_for_grant = answers::dir(&run_temp.root);
        let ca_for_grant = dirs.outbound.ca_path().to_path_buf();
        let build_cache_for_grant = build_cache
            .as_ref()
            .map(|cache| cache.shared_root().to_path_buf());
        let mac_slot = tokio::task::spawn_blocking(move || -> Result<MacAccountSlot, io::Error> {
            let slot =
                MacAccountSlot::create(&node_root, &cfg, &owner).map_err(io::Error::other)?;
            let mut grant_paths: Vec<&Path> =
                vec![work_for_grant.as_path(), tmp_for_grant.as_path()];
            if let Some(ref extra) = allowed_for_grant {
                grant_paths.push(extra.as_path());
            }
            slot.grant_dirs(&grant_paths).map_err(io::Error::other)?;
            slot.grant_read(&answers_for_grant)
                .map_err(io::Error::other)?;
            slot.grant_read(&ca_for_grant).map_err(io::Error::other)?;
            if let Some(ref cache_root) = build_cache_for_grant {
                slot.grant_read_persistent(cache_root)
                    .map_err(io::Error::other)?;
            }
            Ok(slot)
        })
        .await
        .map_err(io::Error::other)??;
        if !tool.home_files.is_empty() {
            // An agent's home files go in a home the node writes; an account slot's home belongs to its account.
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("{} runs on container slots and whole-device nodes, not in a macOS account slot", tool.name),
            )
            .into());
        }
        let run_home = mac_slot.home().to_path_buf();
        let mut safe_dirs: Vec<&Path> = vec![folder.work.as_path(), task_work.as_path()];
        if let Some(ref extra) = allowed_real {
            safe_dirs.push(extra.as_path());
        }
        let mut account_env =
            mac_account_env(&run_home, &run_tmp, given.gpu, port, given.run, &safe_dirs);
        if let Some(cache) = &build_cache {
            account_env.extend(cache.env_vars());
            if let Some(path) = cache.merged_path(env::var_os("PATH").as_deref(), false) {
                account_env.push(("PATH".to_owned(), path.to_string_lossy().into_owned()));
            }
        }
        for (k, v) in dirs.outbound.host_env() {
            account_env.push((k.to_owned(), v));
        }
        account_env.extend(Routed::env(routed.as_ref()));
        let secret_env: Vec<(String, String)> = given
            .secrets
            .iter()
            .map(|s| {
                (
                    s.env.clone(),
                    String::from_utf8_lossy(&s.value).into_owned(),
                )
            })
            .collect();
        let mut argv = vec![
            slot::absolute_mount_path(&binary)
                .to_string_lossy()
                .into_owned(),
        ];
        argv.extend(Routed::args(
            routed.as_ref(),
            tool.args(mode, &prepared.brief, prepared.continued),
        ));
        argv.extend(
            tool.notes
                .unwrap_or_default()
                .iter()
                .map(|s| (*s).to_owned()),
        );
        let outbound_port = dirs.outbound.proxy_port().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "macOS account slot outbound gate has no loopback port",
            )
        })?;
        if matches!(
            mac_slot.backend(),
            crate::mac_slot::AccountBackend::NativeMacos
        ) && !Path::new("/usr/bin/sandbox-exec").is_file()
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "macOS account slot outbound gate requires /usr/bin/sandbox-exec",
            )
            .into());
        }
        let spec = AccountSpec {
            workdir: task_work,
            env: account_env,
            secret_env,
            command: argv,
            outbound_port: Some(outbound_port),
        };
        let mut command = mac_slot.start_command(&spec);
        if tool.kind == Kind::Agent {
            // The launcher may hand its own environment on: `sudo` keeps SSH_AUTH_SOCK.
            // The run's secrets are handed as it is spawned.
            agent_env(&mut command, &run_home);
        }
        command.process_group(0).stdin(stdin);
        (command, None, Some(mac_slot))
    } else {
        let outbound_port = dirs.outbound.proxy_port().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "whole-device outbound gate has no loopback port",
            )
        })?;
        let work = placed(&folder.root)?.join("work");
        let shared = shared_writable(folder, tool, mode)?;
        let mut writable_folders: Vec<&Path> = vec![&work, &run_temp.tmp];
        writable_folders.extend(shared.iter().map(PathBuf::as_path));
        let mut command = held_command(
            &binary,
            tool,
            mode,
            &writable_folders,
            allowed,
            &[outbound_port, dirs.ledger.port()],
        )?;
        if tool.kind == Kind::Agent {
            let home = agent_home(&run_temp.tmp);
            fs::create_dir_all(&home)?;
            seed_home(&home, tool, routed.as_ref())?;
            agent_env(&mut command, &home);
        }
        let oci_shims = run_temp.install_oci_shims(&dirs.ledger.endpoint(), dirs.ledger.token())?;
        let base_path = if oci_shims {
            let mut paths = vec![run_temp.bin.clone()];
            paths.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
            env::join_paths(paths).ok()
        } else {
            None
        };
        if let Some(cache) = &build_cache {
            let effective_base = base_path.or_else(|| env::var_os("PATH"));
            if let Some(joined) = cache.merged_path(effective_base.as_deref(), true) {
                command.env("PATH", joined);
            }
            command.envs(cache.env_vars());
        } else if let Some(joined) = base_path {
            command.env("PATH", joined);
        }
        command
            .args(Routed::args(
                routed.as_ref(),
                tool.args(mode, &prepared.brief, prepared.continued),
            ))
            .args(tool.notes.unwrap_or_default())
            .current_dir(&folder.work)
            .env("TMPDIR", &run_temp.tmp)
            .env("TEMP", &run_temp.tmp)
            .env("TMP", &run_temp.tmp)
            .process_group(0)
            .stdin(stdin);
        if let Some(gpu) = ties.gpu {
            command.envs(gpu.env_vars());
        }
        command.envs(preview::variables(port, given.run));
        command.envs(dirs.outbound.host_env());
        command.envs(Routed::env(routed.as_ref()));
        (command, None, None)
    };
    let writer_log = folder.log.try_clone()?;
    let (result, resulted) = oneshot::channel();
    let (mut child, copy) = if given.secrets.is_empty() && !events {
        let out = folder.log.try_clone()?;
        (
            command
                .stdout(out)
                .stderr(folder.log.try_clone()?)
                .spawn()?,
            None,
        )
    } else {
        let (child, copy) = spawn_piped(
            command,
            &given.secrets,
            &folder.log,
            events.then_some(result),
        )?;
        (child, Some(copy))
    };
    let read = Arc::default();
    if let Some(input) = child.stdin.take() {
        tokio::spawn(hand_notes(
            input,
            prepared.brief,
            ties.notes,
            resulted,
            writer_log,
            Arc::clone(&read),
            answer_file,
        ));
    }
    let group = child_group(&child);
    // No await since spawn, so a stop cannot interrupt between spawn and recording the group.
    if let Some(g) = group {
        let _ = ties.led.set(g);
    }
    // For a native host child, attach (boot_id, pid, start_ticks, executable) to the ledger while
    // the parent owns the handle; if recording fails, end the child through the owned handle.
    if slot.is_none()
        && mac_slot.is_none()
        && let Some(pid) = child.id().and_then(|id| i32::try_from(id).ok())
    {
        let ledger = Ledger::in_folder(dirs.node_root);
        let owner = dirs.owner.clone();
        let proc_id = format!("pid:{pid}");
        let identity = identity_or_end(&mut child, capture_process_identity(pid)).await?;
        if let Some(identity) = identity
            && let Err(err) = ledger.record_process(proc_id, &owner, identity)
        {
            kill_group(group, Signal::KILL);
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(io::Error::other(err).into());
        }
    }
    Ok((
        Running::External(Box::new(Process {
            child,
            group,
            log_from,
            copy,
            events,
            read,
            slot,
            mac_slot,
            build_cache,
        })),
        prepared.checkout,
    ))
}

/// The identity to record of a child just started, or none when it has ended by itself. One that still runs and cannot
/// be identified is stopped.
async fn identity_or_end(
    child: &mut Child,
    read: io::Result<ProcessIdentity>,
) -> io::Result<Option<ProcessIdentity>> {
    let unread = match read {
        Ok(identity) => return Ok(Some(identity)),
        Err(unread) => unread,
    };
    let mut group = Group::of(child);
    // A child on its way out has no identity any more a moment before it can be reaped, so it is waited for (lina#2904).
    let ended = if unread.raw_os_error() == Some(libc::ESRCH) {
        matches!(time::timeout(GRACE, child.wait()).await, Ok(Ok(_)))
    } else {
        matches!(child.try_wait(), Ok(Some(_)))
    };
    if ended {
        group.ended();
        return Ok(None);
    }
    drop(group);
    let _ = child.kill().await;
    let _ = child.wait().await;
    Err(unread)
}

async fn ended(
    folder: &Folder,
    mut tool: Process,
    ending: Ending,
    secrets: &[Handed],
) -> Option<Report> {
    tool.stop().await;
    let mut report = failed(Cause::Exit);
    report.read = std::mem::take(&mut *tool.read.lock().unwrap_or_else(PoisonError::into_inner));
    let output = || appended(folder, tool.log_from, tool.events, secrets).unwrap_or_default();
    match ending {
        Ending::Stop => return None,
        Ending::Leak(leak) => report.leak = Some(leak),
        Ending::Exit(code) => {
            let (text, line) = output();
            report.line = line;
            if code != Some(0) {
                (report.cause, report.limit_until) = failure(&text, SystemTime::now());
                if report.cause != Cause::Exit {
                    report.line = None;
                }
            }
            report.exit_code = code;
        }
        Ending::Wall => {
            // Read before the note below so `line` belongs to the tool rather than the node.
            (_, report.line) = output();
            note(&folder.log, "the tool reached the wall time; stopping it");
            report.cause = Cause::Timeout;
        }
    }
    Some(report)
}

/// Saves the run, which goes by what the worker left and so could take any time: a stop (none) and the wall time end it.
async fn in_time<T>(
    stop: &mut oneshot::Receiver<()>,
    wall: Instant,
    save: impl Future<Output = Result<T, lina_core::goals::contract::resume::Failure>>,
) -> Option<Result<T, lina_core::goals::contract::resume::Failure>> {
    tokio::select! {
        biased;
        _ = stop => None,
        saved = save => Some(saved),
        () = time::sleep_until(wall) => {
            Some(Err(lina_core::goals::contract::resume::Failure::Snapshot))
        }
    }
}

async fn watch(
    gate: Gate<'_>,
    folder: &Folder,
    (tool, samples): (Running, Option<Samples>),
    checkout: Option<Checkout>,
    limits: Limits,
    wall: Instant,
    stop: &mut oneshot::Receiver<()>,
) -> Option<(Report, Option<engine::Updates>)> {
    let started = Instant::now();
    let resources = || samples.and_then(|s| s.finish(started.elapsed()));
    let (before, secrets) = (checkout.as_ref().and_then(Checkout::pushed), gate.secrets);
    let interrupt = async {
        tokio::select! {
            biased;
            _ = &mut *stop => Ending::Stop,
            () = time::sleep_until(wall) => Ending::Wall,
            leak = pushes(gate, checkout.as_ref(), &folder.log, limits.push_every) => Ending::Leak(leak),
        }
    };
    let (mut report, updates) = match tool {
        Running::External(mut process) => {
            let ending = tokio::select! {
                ending = interrupt => ending,
                status = process.child.wait() => Ending::Exit(status.ok().and_then(|s| s.code())),
            };
            let usage = resources();
            let mut report = ended(folder, *process, ending, secrets).await?;
            report.resources = usage;
            (report, None)
        }
        Running::Engine(mut session, notes) => {
            let mut result = tokio::select! {
                biased;
                ending = interrupt => {
                    session.stop().await;
                    match ending {
                        Ending::Wall => failed(Cause::Timeout),
                        Ending::Leak(leak) => Report { leak: Some(leak), ..failed(Cause::Exit) },
                        Ending::Stop => return None,
                        Ending::Exit(_) => unreachable!(),
                    }
                }
                outcome = session.run(gate, notes) => match outcome {
                    Ok(report) => {
                        if report.leak.is_some() { session.stop().await; }
                        report
                    }
                    Err(error) => {
                        session.stop().await;
                        note(&folder.log, format_args!("the worker ended: {error}"));
                        if matches!(error, engine::Failure::Stale) { return None; }
                        let usage = resources();
                        if let Err(error) = session.flush(gate).await { note(&folder.log, format_args!("the worker's usage was not recorded: {error}")); }
                        return Some((Report { resources: usage, ..failed(Cause::Exit) }, None));
                    }
                },
            };
            result.resources = resources();
            // The usage of a request the stop broke off is recorded before the run ends.
            if let Err(error) = session.flush(gate).await {
                note(
                    &folder.log,
                    format_args!("the worker's usage was not recorded: {error}"),
                );
                if matches!(error, engine::Failure::Stale) {
                    session.remove_slot().await;
                    return None;
                }
            }
            session.remove_slot().await;
            (result, Some(session.updates))
        }
    };
    // A stale result or branch in the work folder cannot complete a stopped read cycle.
    if updates.is_some()
        && report.cause == Cause::Stopped
        && report.line.as_deref() == Some(lina_core::goals::contract::recovery::REPEATED_READ)
    {
        return Some((report, updates));
    }
    report.line = report.line.map(|l| secrets::masked(secrets, &l));
    if let Some(checkout) = &checkout {
        if report.leak.is_none() {
            tokio::select! {
                leak = last_push(gate, checkout, &folder.log) => report.leak = leak,
                _ = &mut *stop => return None,
            }
        }
        report.head = checkout.pushed().filter(|p| Some(p) != before.as_ref());
    }
    if report.leak.is_none() {
        match run_result(folder, secrets) {
            Ok(result) => report.result = result,
            Err(found) => report.leak = Some(found),
        }
    }
    if report.leak.is_some() {
        (report.result, report.limit_until) = (None, None);
    } else if checkout.is_some()
        && let Some(requested) = updates.as_ref().and_then(|u| u.step_skills.as_deref())
        && report.exit_code == Some(0)
        && let Some(memo) = report.result.as_deref().and_then(RunResult::parse)
        && memo.result == Outcome::Done
        && let Err(error) = folder
            .journals()
            .path()
            .and_then(|at| lina_core::wire::worker::Journal::completed_lines(&at, gate.held.run))
            .map_err(|_| {
                lina_core::goals::contract::kit::steps::StepError::reason(
                    lina_core::goals::contract::kit::steps::MISSING_JOURNAL,
                )
            })
            .and_then(|lines| {
                lina_core::goals::contract::kit::steps::verify(&memo.body, &lines, requested)
            })
    {
        let reason = error.to_string();
        note(&folder.log, &reason);
        report.line = Some(reason);
        report.cause = Cause::Stopped;
    } else if let Some(checkout) = checkout
        && report.cause == Cause::Exit
        && report.exit_code == Some(0)
        && report.limit_until.is_none()
        && (before.is_some()
            || report.head.is_some()
            || report
                .result
                .as_deref()
                .and_then(RunResult::parse)
                .is_some_and(|r| r.result == Outcome::Blocked))
    {
        let clean = tokio::select! {
            _ = &mut *stop => return None,
            result = time::timeout(PUSH_LIMIT, checkout.clean_at_push(&folder.log)) => result,
        };
        if !matches!(clean, Ok(Ok(true))) {
            report.cause = Cause::Stopped;
            report.incomplete_checkout = true;
        }
        // The look may have learned of a push whose answer was lost.
        report.head = checkout.pushed().filter(|p| Some(p) != before.as_ref());
    }
    Some((report, updates))
}

/// How the core gets back a run whose set-up failed, with `None` for one that took too long. When a disk was full, the
/// node also takes no run for a while: the core may give the run out again at once, and this node would only clone it
/// again.
fn given_back(
    error: Option<&SetUp>,
    given: &Given,
    missing_commit: Option<String>,
    no_room: &Mutex<Option<std::time::Instant>>,
) -> Release {
    let full = matches!(error, Some(SetUp::Io(e)) if e.kind() == io::ErrorKind::StorageFull);
    if full {
        let until = std::time::Instant::now() + NO_ROOM_PAUSE;
        *no_room.lock().unwrap_or_else(PoisonError::into_inner) = Some(until);
    }
    match error {
        Some(SetUp::NotHanded { .. }) => Release::NotHanded,
        Some(SetUp::SignIn) => Release::CheckoutFailed,
        Some(SetUp::Git(_) | SetUp::NotPushed(_)) if given.pinned.is_none() => {
            Release::CheckoutFailed
        }
        // The core takes this answer only for a run it reserved room for.
        _ if full && given.reservation.is_some() => Release::Disk,
        Some(SetUp::Git(_)) if given.pinned.is_some() => {
            missing_commit.map_or(Release::Unavailable, Release::MissingCommit)
        }
        _ => Release::Unavailable,
    }
}

pub struct Ties<'a> {
    /// Until when the node takes no run, because a disk was full.
    pub no_room: &'a Mutex<Option<std::time::Instant>>,
    pub warm: Option<&'a crate::warm::Store>,
    pub accepted: &'a OnceLock<()>,
    pub led: &'a OnceLock<Pid>,
    pub notes: mpsc::UnboundedReceiver<Noted>,
    pub gpu: Option<AssignedGpu>,
    pub container: Option<&'a ContainerConfig>,
    pub mac_account: Option<&'a MacAccountConfig>,
    pub build_cache: Option<&'a BuildCacheConfig>,
    pub browser_host: Option<&'a Path>,
}

pub async fn drive(
    core: &Core,
    folder: &Path,
    given: Given,
    tool: Option<(&'static Tool, PathBuf, Mode)>,
    limits: Limits,
    ties: Ties<'_>,
    stop: &mut oneshot::Receiver<()>,
) -> Option<crate::outbox::Pending> {
    drive_with(core, folder, given, tool, limits, ties, stop, time::sleep).await
}

#[allow(
    clippy::too_many_arguments,
    reason = "adds the injectable retry wait to drive"
)]
async fn drive_with<F, Fut>(
    core: &Core,
    folder: &Path,
    mut given: Given,
    tool: Option<(&'static Tool, PathBuf, Mode)>,
    limits: Limits,
    ties: Ties<'_>,
    stop: &mut oneshot::Receiver<()>,
    wait: F,
) -> Option<crate::outbox::Pending>
where
    F: FnMut(Duration) -> Fut,
    Fut: future::Future<Output = ()>,
{
    let mut pinned_container = ties.container.cloned();
    let mac_account = ties.mac_account;
    let build_cache = ties.build_cache;
    let node_root = folder.to_owned();
    let (root, task) = (folder.to_owned(), given.task);
    let opened = tokio::task::spawn_blocking(move || Folder::open(&root, task))
        .await
        .map_err(io::Error::other)
        .and_then(|r| r);
    let held = Held {
        run: given.run,
        claim: given.claim,
    };
    let folder = match opened {
        Ok(folder) => folder,
        Err(error) => {
            eprintln!("lina-node: run {}: {error}", given.run);
            if let Err(e) = core.release(held, Release::Unavailable).await {
                eprintln!("lina-node: {e}");
            }
            return None;
        }
    };
    // Cover preparation, start, watch, final push, and post-run checking so the node's own
    // sweep does not kill a live short-wall run or reclaim its warm volume/temp dir early. The final push counts with one
    // `PUSH_LIMIT`: a core that is away for longer can outlast this time.
    let owner_ttl = limits
        .wall
        .saturating_mul(3)
        .saturating_add(PUSH_LIMIT)
        .saturating_add(Duration::from_secs(check::CHECK_OWNER_MIN_TTL_SECS as u64));
    let owner = match Owner::for_run(given.run, given.goal, owner_ttl).map(|o| {
        o.with_node(node_id_for_folder(&node_root))
            .with_claim_generation(given.claim_generation)
    }) {
        Ok(owner) => owner,
        Err(error) => {
            let line = error.to_string();
            note(&folder.log, &line);
            if let Err(e) = core.release(held, Release::Unavailable).await {
                eprintln!("lina-node: {e}");
            }
            return None;
        }
    };
    let node_root_for_temp = node_root.clone();
    let owner_for_temp = owner.clone();
    let run_temp = match tokio::task::spawn_blocking(move || {
        prepare_run_temp(&node_root_for_temp, &owner_for_temp)
    })
    .await
    {
        Ok(Ok(temp)) => temp,
        Ok(Err(error)) => {
            let line = error.to_string();
            note(&folder.log, &line);
            if let Err(e) = core.release(held, Release::Unavailable).await {
                eprintln!("lina-node: {e}");
            }
            return None;
        }
        Err(error) => {
            let line = format!("could not prepare run temp folder: {error}");
            note(&folder.log, &line);
            if let Err(e) = core.release(held, Release::Unavailable).await {
                eprintln!("lina-node: {e}");
            }
            return None;
        }
    };
    let preparation = async {
        let (kind, binary, _) = tool
            .as_ref()
            .ok_or_else(|| SetUp::Missing(given.tool.clone().unwrap_or_default()))?;
        let workspace = folder
            .checkout_with_wait(&given, core.repository(&given), crate::disk::free, wait)
            .await?;
        let runtime = observed(
            &given,
            &folder,
            kind,
            binary,
            &run_temp.tmp,
            match (pinned_container.as_mut(), mac_account) {
                (Some(cfg), _) => Space::Container(cfg, &node_root, &owner),
                (None, Some(cfg)) => Space::Account(cfg, &node_root, &owner),
                (None, None) => Space::Machine,
            },
        )
        .await?;
        loop {
            match core.accept(held, &runtime).await {
                Ok(Some(mut delivery))
                    if delivery.run == held.run
                        && delivery.claim == held.claim
                        && delivery.task == given.task =>
                {
                    let kit = delivery
                        .worker
                        .as_ref()
                        .map(|w| &w.kit)
                        .or(delivery.skills.as_ref())
                        .map(|s| &s.version);
                    if kit != runtime.kit.as_ref() {
                        return Err(SetUp::NotGiven);
                    }
                    // The delivery does not say so again, and a restored run is cloned after it.
                    delivery.repo_from_core = given.repo_from_core;
                    delivery.reservation = given.reservation;
                    delivery.samples = given.samples.clone();
                    delivery.pinned = Some(runtime);
                    return Ok((workspace, delivery));
                }
                Err(e) if e.away() => time::sleep(ASK_AGAIN).await,
                _ => return Err(SetUp::NotGiven),
            }
        }
    };
    let mark_phase = |phase: ResourcePhase| {
        let ledger = Ledger::in_folder(&node_root);
        if let Err(err) = ledger.set_phase(owner.run, owner.claim_generation, phase) {
            note(
                &folder.log,
                format_args!("could not update resource phase: {err}"),
            );
        }
    };
    let (workspace, delivery) = tokio::select! {
        biased;
        _=&mut *stop=>{
            mark_phase(ResourcePhase::Reclaiming);
            return None;
        }
        result=time::timeout(limits.wall,preparation)=>match result {
            Ok(Ok(prepared))=>prepared,
            failure => {
                let error = failure.as_ref().ok().and_then(|made| made.as_ref().err());
                let reason = given_back(error, &given, folder.missing_commit(), ties.no_room);
                match failure {
                    Ok(Err(e)) => note(&folder.log, format_args!("the set-up failed: {e}")),
                    _ => note(&folder.log, "runtime preparation timed out"),
                }
                mark_phase(ResourcePhase::Reclaiming);
                if let Err(e) = core.release(held, reason).await { note(&folder.log, e); }
                return None;
            }
        }
    };
    // Publish before spawn, so a stop racing process-group registration keeps the slot.
    ties.accepted.get_or_init(|| ());
    mark_phase(ResourcePhase::Active);
    given = delivery;
    let durable = given.supports_end_report;
    let prepare = async |stop: &mut oneshot::Receiver<()>, checks, report: Report| {
        tokio::select! {
            biased;
            _ = stop => None,
            saved = crate::outbox::Pending::prepare(&node_root, task, held, &report, checks, durable) => Some(saved),
        }
    };
    let container = pinned_container.as_ref();
    let ledger_server = match LedgerServer::start(node_root.clone(), owner.clone()).await {
        Ok(server) => server,
        Err(error) => {
            let line = format!("could not start run ledger server: {error}");
            note(&folder.log, &line);
            mark_phase(ResourcePhase::Reclaiming);
            return prepare(
                stop,
                false,
                Report {
                    line: Some(line),
                    ..failed(Cause::Exit)
                },
            )
            .await;
        }
    };
    let fetch_server = if container.is_some() {
        match FetchServer::start(node_root.clone(), limits.disk).await {
            Ok(server) => Some(server),
            Err(error) => {
                let line = format!("could not start run fetch server: {error}");
                note(&folder.log, &line);
                mark_phase(ResourcePhase::Reclaiming);
                return prepare(
                    stop,
                    false,
                    Report {
                        line: Some(line),
                        ..failed(Cause::Exit)
                    },
                )
                .await;
            }
        }
    } else {
        None
    };
    let sends = match lina_core::nodes::outbound::Sends::new(core.base_url(), &given.outbound) {
        Ok(sends) => sends,
        Err(error) => {
            let line = format!("invalid outbound destination list: {error}");
            note(&folder.log, &line);
            mark_phase(ResourcePhase::Reclaiming);
            return prepare(
                stop,
                false,
                Report {
                    line: Some(line),
                    ..failed(Cause::Exit)
                },
            )
            .await;
        }
    };
    let outbound_gate = match OutboundGate::start(
        Held {
            run: given.run,
            claim: given.claim,
        },
        sends,
        core.clone(),
        run_temp.root.join("outbound-ca.pem"),
        node_root.join(AUDIT_LOG_FILE),
        container.is_some(),
    )
    .await
    {
        Ok(gate) => gate,
        Err(error) => {
            let line = format!("could not start run outbound gate: {error}");
            note(&folder.log, &line);
            mark_phase(ResourcePhase::Reclaiming);
            return prepare(
                stop,
                false,
                Report {
                    line: Some(line),
                    ..failed(Cause::Exit)
                },
            )
            .await;
        }
    };
    // A core from before this node may still ask for a file; the value is dropped unwritten and no tool starts.
    if let Some(asked) = given.secrets.iter().find(|h| h.file) {
        let line = lina_core::permissions::secrets::in_a_file(&asked.item, &asked.env);
        note(&folder.log, &line);
        mark_phase(ResourcePhase::Reclaiming);
        return prepare(
            stop,
            false,
            Report {
                line: Some(line),
                ..failed(Cause::Exit)
            },
        )
        .await;
    }
    let mut browser = None;
    if let Some(lease) = &given.browser {
        let starting = async {
            let program = ties
                .browser_host
                .ok_or_else(|| io::Error::other("this node has no browser host"))?;
            let files = run_temp.tmp.join("browser");
            browser::Host::start(program, &node_root, lease, &files, outbound_gate.host_env()).await
        };
        let started = tokio::select! {
            biased;
            _ = &mut *stop => {
                mark_phase(ResourcePhase::Reclaiming);
                return None;
            }
            started = starting => started,
        };
        match started {
            Ok(host) => browser = Some(host),
            Err(error) => {
                let line = format!("could not start the run's browser: {error}");
                note(&folder.log, &line);
                mark_phase(ResourcePhase::Reclaiming);
                return prepare(
                    stop,
                    false,
                    Report {
                        line: Some(line),
                        ..failed(Cause::Exit)
                    },
                )
                .await;
            }
        }
    }
    // The port is given back when this drive returns, after the tool's group is gone and the report is made.
    let brief = given
        .worker
        .as_mut()
        .map_or(&mut given.brief, |worker| &mut worker.brief);
    let allow_preview = given.preview && given.tool.as_deref() != Some(SHELL);
    let port = preview::grant(allow_preview, brief, || {
        if container.is_some() {
            Ok(preview::Port::container())
        } else {
            preview::Port::reserve()
                .inspect_err(|e| note(&folder.log, format_args!("no port for a preview: {e}")))
        }
    });
    let volume = if let (Some(store), Some(cfg), Some(repo), Some(checkout)) = (
        ties.warm,
        container,
        given.repo.as_deref(),
        workspace.1.as_ref(),
    ) {
        let base = (repo, given.base.as_deref().unwrap_or("HEAD"));
        if !workspace.0
            && let Err(err) = store.enqueue(&folder.work, base, owner.goal).await
        {
            eprintln!("lina-node: cannot queue prebuild: {err}");
        }
        let checkout = (workspace.0, checkout);
        store.attach(&owner, cfg, base, checkout, &folder).await
    } else {
        None
    };
    let check_volume = volume.clone();
    let led = ties.led;
    let samples = container.and_then(|_| Samples::for_run(&run_temp.tmp, &given));
    let wall = Instant::now() + limits.wall;
    let started = tokio::select! {
        // Check stop first so a run cancelled while waiting on the previous drive starts no tool.
        biased;
        _ = &mut *stop => {
            mark_phase(ResourcePhase::Reclaiming);
            return None;
        }
        () = time::sleep_until(wall) => {
            note(&folder.log, "the set-up reached the wall time");
            mark_phase(ResourcePhase::Reclaiming);
            return prepare(stop, false, failed(Cause::Timeout)).await;
        }
        res = start(
            core,
            workspace,
            RunDirs {
                volume,
                samples: samples.as_ref(),
                wall,
                disk: limits.disk,
                node_root: &node_root,
                folder: &folder,
                temp: &run_temp,
                ledger: &ledger_server,
                fetch: fetch_server.as_ref(),
                outbound: &outbound_gate,
                owner: &owner,
                container,
                mac_account,
                build_cache,
                browser: browser.as_mut(),
            },
            &mut given,
            tool,
            ties,
            port.as_ref(),
        ) => match res {
            Ok(pair) => pair,
            Err(e) => {
                note(&folder.log, format_args!("the set-up failed: {e}"));
                mark_phase(ResourcePhase::Reclaiming);
                if let SetUp::Restore(error)=e {return prepare(stop,false,Report{resume_error:Some(error),..failed(Cause::Exit)}).await}
                return prepare(stop, false, failed(Cause::Exit)).await;
            }
        },
    };
    let held = Held {
        run: given.run,
        claim: given.claim,
    };
    let gate = Gate {
        core,
        held,
        secrets: &given.secrets,
    };
    let preview_target = port.as_ref().map(|port| {
        if let Some((runtime, name)) = started.0.container_info() {
            preview::Target::Container {
                port: port.number(),
                runtime,
                container: name,
            }
        } else {
            preview::Target::Host {
                port: port.number(),
            }
        }
    });
    // The preview is carried only while the tool is watched: it ends with the tool's group.
    let watched = {
        let watching = watch(
            gate,
            &folder,
            (started.0, samples),
            started.1,
            limits,
            wall,
            stop,
        );
        tokio::pin!(watching);
        match preview_target {
            Some(target) => tokio::select! {
                report = &mut watching => report,
                () = preview::carry(core, held, target, led, &given.secrets) => watching.await,
            },
            None => watching.await,
        }
    };
    if let Some(host) = browser {
        host.close(browser::SAVE_LIMIT).await;
    }
    mark_phase(ResourcePhase::Reclaiming);
    let (mut report, updates) = watched?;
    let mut files = Vec::new();
    if report.limit_until.is_none()
        && let Some(text) = &report.result
    {
        let leak = tokio::select! {
            leak = upload_artifacts(core, held, (&folder, &run_temp), text, &given.secrets, &mut files) => leak,
            _ = &mut *stop => return None,
        };
        if leak.is_some() {
            (report.result, report.leak) = (None, leak);
        }
    }
    if let Some(mut updates) = updates
        && report.leak.is_none()
    {
        if report.limit_until.is_some() {
            let account_tmp = mac_account
                .filter(|_| container.is_none())
                .map(|_| run_temp.tmp.as_path());
            let save = async {
                match &updates.before {
                    Some(before) => resume::snapshot(&folder, &given, account_tmp, before).await,
                    None => Err(lina_core::goals::contract::resume::Failure::Snapshot),
                }
            };
            match in_time(stop, wall, save).await? {
                Ok(save) => report.checkpoint = Some(save),
                Err(error) => {
                    use lina_core::goals::contract::resume::Failure;
                    report.resume_error = Some(match error {
                        Failure::LargeFileMismatch => error,
                        _ => Failure::Snapshot,
                    });
                }
            }
        }
        let result = tokio::select! {
            _ = &mut *stop => return None,
            sent = updates.finish(gate, given.branch, &report, files) => sent,
        };
        if let Err(error) = result {
            note(
                &folder.log,
                format_args!("the run's activity could not be recorded: {error}"),
            );
            return match error {
                engine::Failure::Stale => None,
                _ => {
                    let mut failure = failed(Cause::Exit);
                    failure.resources = report.resources;
                    prepare(stop, false, failure).await
                }
            };
        }
    }
    if let Some(leak) = &report.leak {
        note(
            &folder.log,
            format_args!(
                "the value of \"{}\" was in {}; nothing more of the run leaves the machine",
                leak.item, leak.file
            ),
        );
    }
    if report.cause != Cause::Exit
        || report.exit_code != Some(0)
        || report.limit_until.is_some()
        || report.result.is_none()
        || report.leak.is_some()
    {
        return prepare(stop, false, report).await;
    }
    let pending = prepare(stop, true, report).await?;
    let check_target = match pinned_container.as_ref() {
        Some(config) => check::Target::Container(Box::new(check::ContainerTarget {
            node_root: node_root.clone(),
            config: config.clone(),
            owner: owner.clone(),
            volume: check_volume.clone(),
            reservation: given.reservation,
        })),
        None => check::Target::Host,
    };
    let mut last_attempt = false;
    loop {
        match pending.deliver(core).await {
            Ok(request) => {
                // Poll drops the old claim on entry to checking. Only the check deadline applies now.
                if let Some(request) = request
                    && let Err(e) = check::finish(
                        core,
                        held.run,
                        &folder,
                        request,
                        pending.file.as_deref(),
                        &check_target,
                    )
                    .await
                {
                    note(&folder.log, e);
                }
                return None;
            }
            Err(error) => note(&folder.log, error),
        }
        if last_attempt {
            if let Some(file) = pending.file {
                // Returning drops ActiveRunGuard and lets run_sweep reclaim the run's container resources.
                let target = match check_target {
                    check::Target::Container(_) => check::Target::ContainerUnavailable,
                    other => other,
                };
                crate::outbox::retry(&node_root, core, file, target);
            }
            return None;
        }
        // A lost end response can race a stop for the released claim. Ask once for the pending request.
        tokio::select! {
            _ = &mut *stop => last_attempt = true,
            () = time::sleep(PAUSE) => {}
        }
    }
}

fn mac_account_env(
    run_home: &Path,
    run_tmp: &Path,
    gpu: Option<u32>,
    port: Option<&preview::Port>,
    run: Uuid,
    safe_dirs: &[&Path],
) -> Vec<(String, String)> {
    let mut account_env = vec![
        ("HOME".to_owned(), run_home.to_string_lossy().into_owned()),
        ("TMPDIR".to_owned(), run_tmp.to_string_lossy().into_owned()),
        ("TEMP".to_owned(), run_tmp.to_string_lossy().into_owned()),
        ("TMP".to_owned(), run_tmp.to_string_lossy().into_owned()),
    ];
    if let Some(gpu) = gpu {
        account_env.push(("CUDA_DEVICE_ORDER".to_owned(), "PCI_BUS_ID".to_owned()));
        account_env.push(("CUDA_VISIBLE_DEVICES".to_owned(), gpu.to_string()));
    }
    for (k, v) in preview::variables(port, run) {
        account_env.push((k.to_owned(), v));
    }
    append_git_safe_directories(&mut account_env, safe_dirs);
    account_env
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{Method, StatusCode, Uri};
    use axum::response::{IntoResponse as _, Response};
    use axum::{Json, Router};
    use uuid::Uuid;

    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    use crate::folder::LOG;
    use crate::test_support::{TempDir, handed, script};

    // lina#2904: the read finds no such process a moment before the child can be reaped.
    #[tokio::test]
    async fn a_tool_that_ends_while_its_identity_is_read_keeps_its_exit_code() {
        let mut child = Command::new("sh").args(["-c", "read line; exit 3"]).stdin(Stdio::piped())
            .process_group(0).spawn().unwrap();
        let input = child.stdin.take();
        let gone = Err(io::Error::from_raw_os_error(libc::ESRCH));
        // The child still runs at the first look; only then does it get the end of its input.
        let (identity, ()) = tokio::join!(biased; identity_or_end(&mut child, gone), async { drop(input) });
        assert_eq!(identity.unwrap(), None);
        assert_eq!(child.wait().await.unwrap().code(), Some(3));
    }

    #[tokio::test(start_paused = true)]
    async fn a_tool_that_runs_on_without_an_identity_is_stopped() {
        for unread in [libc::ESRCH, libc::EIO] {
            let mut child = Command::new("sleep").arg("600").process_group(0).spawn().unwrap();
            let read = Err(io::Error::from_raw_os_error(unread));
            let refused = identity_or_end(&mut child, read).await.unwrap_err();
            assert_eq!(refused.raw_os_error(), Some(unread));
            let ended = child.try_wait().unwrap().expect("it was stopped and reaped");
            assert_eq!(std::os::unix::process::ExitStatusExt::signal(&ended), Some(libc::SIGKILL));
        }
    }

    #[tokio::test]
    async fn runtime652_observes_the_engine_in_the_pinned_image() {
        let temp = TempDir::new("runtime652_probe");
        let root = temp.path();
        let runtime = root.join("oci");
        script(root, "oci", r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "$*" in
  *--help*) echo '  --label list   Set metadata labels';;
  'image inspect '*stable) echo sha256:retained;;
  'image inspect '*sha256:retained) echo sha256:retained;;
  'create '*"sha256:retained lina-agent-runtime-test-652 lina") touch created; echo slot;;
  'start -a -i '*) test -f created; echo '{"type":"hello","build":"image-engine","version":1}'; read -r line;;
  'rm '*) rm -f created;;
  *) exit 1;;
esac
"#);
        let mut cfg = ContainerConfig {
            image: "stable".into(),
            runtime: Some(runtime),
            memory_mib: 1024,
            cpus: 1.0,
        };
        let tool = lina_core::goals::contract::node_tools::TOOLS
            .iter()
            .find(|t| t.name == ENGINE)
            .unwrap();
        let task = Uuid::new_v4();
        let mut given: Given =
            serde_json::from_value(json!({"run":Uuid::new_v4(),"claim":Uuid::new_v4(),"task":task,"goal":Uuid::new_v4()}))
                .unwrap();
        given.setup = Some(lina_core::goals::contract::runtime::setup(
            Some(ENGINE),
            None,
            None,
            None,
            None,
        ));
        let folder = Folder::open(root, task).unwrap();
        let binary = Path::new("/usr/local/bin/lina-agent-runtime-test-652");
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        let owner = Owner::for_run(given.run, given.goal, Duration::from_secs(90)).unwrap();
        let seen = observed(
            &given,
            &folder,
            tool,
            binary,
            &home,
            Space::Container(&mut cfg, root, &owner),
        )
        .await
        .unwrap();
        assert_eq!(seen.engine.as_deref(), Some("image-engine"));
        assert_eq!(seen.protocol, Some(1));
        assert_eq!(seen.image.as_deref(), Some("sha256:retained"));
        assert!(!root.join("created").exists());
        given.pinned = Some(seen.clone());
        cfg.image = "new-tag".into();
        let resumed = observed(
            &given,
            &folder,
            tool,
            binary,
            &home,
            Space::Container(&mut cfg, root, &owner),
        )
        .await
        .unwrap();
        assert_eq!(resumed, seen);
        assert!(!root.join("created").exists());
    }

    const MIB: u64 = 1024 * 1024;
    const READ: &str = "GET large-files";
    const WHOLE: &str = "PUT artifacts";
    const STORED: &str = "POST large-artifacts";

    fn threshold(bytes: u64) -> Response {
        Json(json!({"pointer_threshold": bytes})).into_response()
    }

    /// Hands in a file of `size` bytes to a core that gives `answers` in order: whether it was taken, and what the
    /// core was asked.
    async fn handed_in(size: u64, answers: Vec<Response>) -> (bool, Vec<String>) {
        type Script = Arc<Mutex<(Vec<Response>, Vec<String>)>>;
        let temp = TempDir::new("threshold");
        let folder = Folder::open(temp.path(), Uuid::new_v4()).unwrap();
        let held = Held {
            run: Uuid::new_v4(),
            claim: Uuid::new_v4(),
        };
        let path = temp.path().join("film.bin");
        File::create(&path).unwrap().set_len(size).unwrap();
        let script = Script::new(Mutex::new((answers, Vec::new())));
        let router = Router::new()
            .fallback(async |State(script): State<Script>, method: Method, uri: Uri, body: Body| {
                // Read to its end, so the sender never sees a reset instead of the answer.
                axum::body::to_bytes(body, usize::MAX).await.unwrap();
                let mut script = script.lock().unwrap();
                let kind = uri.path().split('/').find(|p| {
                    matches!(*p, "large-files" | "artifacts" | "large-artifacts")
                });
                script.1.push(format!("{method} {}", kind.unwrap()));
                script.0.remove(0)
            })
            .with_state(Arc::clone(&script));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let core = Core::new(&address, "test".into()).unwrap();
        let file = tokio::fs::File::open(&path).await.unwrap();
        let sent = send(&core, held, &folder, "film.bin", &file);
        let taken = time::timeout(Duration::from_secs(60), sent).await.unwrap();
        server.abort();
        let asked = script.lock().unwrap().1.clone();
        (taken, asked)
    }

    #[tokio::test]
    async fn each_try_to_hand_in_a_file_reads_the_cores_threshold_again() {
        for (size, answers, asked) in [
            // A core from before the setting has no such route and splits at 8 MiB.
            (
                8 * MIB,
                vec![StatusCode::NOT_FOUND.into_response(), StatusCode::NO_CONTENT.into_response()],
                vec![READ, WHOLE],
            ),
            (
                8 * MIB + 1,
                vec![StatusCode::NOT_FOUND.into_response(), StatusCode::NO_CONTENT.into_response()],
                vec![READ, STORED],
            ),
            // The core went away before it took the file, and came back with a lower setting.
            (
                2 * MIB,
                vec![
                    threshold(2 * MIB),
                    StatusCode::SERVICE_UNAVAILABLE.into_response(),
                    threshold(MIB),
                    StatusCode::NO_CONTENT.into_response(),
                ],
                vec![READ, WHOLE, READ, STORED],
            ),
        ] {
            let (taken, seen) = handed_in(size, answers).await;
            assert!(taken, "{size}");
            assert_eq!(seen, asked, "{size}");
        }
    }

    #[tokio::test]
    async fn a_file_refused_after_the_threshold_was_lowered_goes_to_the_store() {
        let answers = vec![
            threshold(2 * MIB),
            StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            threshold(MIB),
            StatusCode::NO_CONTENT.into_response(),
        ];
        let (taken, asked) = handed_in(2 * MIB, answers).await;
        assert_eq!(asked, [READ, WHOLE, READ, STORED]);
        assert!(taken);
    }

    #[tokio::test]
    async fn a_file_refused_after_the_threshold_was_raised_goes_to_the_core() {
        let answers = vec![
            threshold(MIB),
            StatusCode::UNPROCESSABLE_ENTITY.into_response(),
            threshold(2 * MIB),
            StatusCode::NO_CONTENT.into_response(),
        ];
        let (taken, asked) = handed_in(2 * MIB, answers).await;
        assert_eq!(asked, [READ, STORED, READ, WHOLE]);
        assert!(taken);
    }

    #[tokio::test]
    async fn a_file_refused_at_the_same_threshold_or_twice_stays_refused() {
        let unchanged = vec![
            threshold(2 * MIB),
            StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            threshold(2 * MIB),
        ];
        let (taken, asked) = handed_in(2 * MIB, unchanged).await;
        assert_eq!(asked, [READ, WHOLE, READ]);
        assert!(!taken);

        let twice = vec![
            threshold(2 * MIB),
            StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            threshold(MIB),
            StatusCode::UNPROCESSABLE_ENTITY.into_response(),
        ];
        let (taken, asked) = handed_in(2 * MIB, twice).await;
        assert_eq!(asked, [READ, WHOLE, READ, STORED]);
        assert!(!taken);
    }

    // lina#1827: a first start records the tool's version line; a resume of a tool with no pin reports the recorded one,
    // unknown included.
    #[tokio::test]
    async fn a_resume_reports_the_tool_version_its_first_start_recorded() {
        let temp = TempDir::new("tool_version_resume");
        let root = temp.path();
        let tool = lina_core::goals::contract::node_tools::TOOLS
            .iter()
            .find(|t| t.name == SHELL)
            .unwrap();
        let task = Uuid::new_v4();
        let mut given: Given = serde_json::from_value(
            json!({"run":Uuid::new_v4(),"claim":Uuid::new_v4(),"task":task,"goal":Uuid::new_v4()}),
        )
        .unwrap();
        given.setup = Some(lina_core::goals::contract::runtime::setup(Some(SHELL), None, None, None, None));
        let folder = Folder::open(root, task).unwrap();
        let program = Path::new("/bin/sh");
        let first = observed(&given, &folder, tool, program, root, Space::Machine).await.unwrap();
        assert_eq!(first.tool_version.as_deref(), Some("posix-sh"));
        given.pinned = Some(lina_core::goals::contract::runtime::Runtime {
            tool_version: None,
            ..first
        });
        let resumed = observed(&given, &folder, tool, program, root, Space::Machine).await.unwrap();
        assert_eq!(resumed.tool_version, None);
    }

    // lina#2037: an agent unpacks itself into its home, so its version check uses the home its run gets.
    #[tokio::test]
    async fn an_agents_version_check_uses_the_home_of_its_run() {
        let temp = TempDir::new("agent_check_home");
        let root = &fs::canonicalize(temp.path()).unwrap();
        script(root, "oci", r#"#!/bin/sh
cd "$(dirname "$0")"
case "$*" in
  *--help*) echo '  --label list   Set metadata labels';;
  'image inspect '*) echo sha256:retained;;
  'create '*) for a; do case "$a" in HOME=*) echo "${a#HOME=}" > home;; esac; done; echo slot;;
  'start '*) cat home;;
esac
"#);
        script(root, "agent", "#!/bin/sh\necho \"$HOME\"\n");
        let mut cfg = ContainerConfig {
            image: "stable".into(),
            runtime: Some(root.join("oci")),
            memory_mib: 1024,
            cpus: 1.0,
        };
        let tool = lina_core::goals::contract::node_tools::TOOLS
            .iter()
            .find(|t| t.kind == Kind::Agent)
            .unwrap();
        let task = Uuid::new_v4();
        let mut given: Given = serde_json::from_value(
            json!({"run":Uuid::new_v4(),"claim":Uuid::new_v4(),"task":task,"goal":Uuid::new_v4()}),
        )
        .unwrap();
        given.setup = Some(lina_core::goals::contract::runtime::setup(Some(tool.name), None, None, None, None));
        let folder = Folder::open(root, task).unwrap();
        let owner = Owner::for_run(given.run, given.goal, Duration::from_secs(90)).unwrap();
        let (run, program) = (root.join("run"), root.join("agent"));
        let tmp = run.join("tmp");
        for (space, home) in [
            (Space::Machine, tmp.join("home")),
            (Space::Container(&mut cfg, root, &owner), run.join("home")),
        ] {
            let seen = observed(&given, &folder, tool, &program, &tmp, space).await.unwrap();
            assert_eq!(seen.tool_version.as_deref(), home.to_str());
            let mode = std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&home).unwrap().permissions());
            assert_eq!(mode & 0o777, 0o700, "{home:?}");
        }
    }

    // lina#2036: a pinned tool is read where it runs, an image's own program in the image, at the start and again on a
    // resume; one that cannot be read is unknown, never what an earlier start recorded.
    #[tokio::test]
    async fn a_pinned_tool_is_read_where_it_runs_at_every_start() {
        let temp = TempDir::new("pinned_reads");
        let root = temp.path();
        script(root, "oci", r#"#!/bin/sh
cd "$(dirname "$0")"
case "$*" in
  *--help*) echo '  --label list   Set metadata labels';;
  'image inspect '*) echo sha256:retained;;
  'create '*'sha256:retained lina-image-agent --version') touch created; echo slot;;
  'start -a -i '*) test -f created && cat version;;
  'rm '*) rm -f created;;
  *) exit 1;;
esac
"#);
        script(root, "agent", "#!/bin/sh\ncat \"$(dirname \"$0\")/version\"\n");
        let mut cfg = ContainerConfig {
            image: "stable".into(),
            runtime: Some(root.join("oci")),
            memory_mib: 1024,
            cpus: 1.0,
        };
        let tool = lina_core::goals::contract::node_tools::TOOLS
            .iter()
            .find(|t| t.kind == Kind::Agent)
            .unwrap();
        let task = Uuid::new_v4();
        let mut given: Given = serde_json::from_value(
            json!({"run":Uuid::new_v4(),"claim":Uuid::new_v4(),"task":task,"goal":Uuid::new_v4()}),
        )
        .unwrap();
        given.setup = Some(lina_core::goals::contract::runtime::setup(Some(tool.name), None, None, None, None));
        let folder = Folder::open(root, task).unwrap();
        let owner = Owner::for_run(given.run, given.goal, Duration::from_secs(90)).unwrap();
        let tmp = root.join("run").join("tmp");
        for in_image in [false, true] {
            given.pinned = None;
            for printed in [Some("agent 1"), Some("agent 2"), None] {
                match printed {
                    Some(line) => fs::write(root.join("version"), line).unwrap(),
                    None => fs::remove_file(root.join("version")).unwrap(),
                }
                let (program, space) = if in_image {
                    (PathBuf::from("/usr/local/bin/lina-image-agent"), Space::Container(&mut cfg, root, &owner))
                } else {
                    (root.join("agent"), Space::Machine)
                };
                let seen = observed(&given, &folder, tool, &program, &tmp, space).await.unwrap();
                assert_eq!(seen.tool_version.as_deref(), printed, "in the image: {in_image}");
                assert!(!root.join("created").exists());
                given.pinned = Some(seen);
            }
        }
    }

    #[tokio::test]
    async fn runtime652_tag_and_branch_move_but_a_fresh_workspace_sees_the_pins() {
        let temp = TempDir::new("runtime652");
        let root = temp.path();
        let runtime = root.join("oci");
        let a = format!("sha256:{}", "a".repeat(64));
        let b = format!("sha256:{}", "b".repeat(64));
        script(
            root,
            "oci",
            r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "$1" in
image) test "$2" = inspect; if test "$5" = stable; then cat tag; else test -f "$5"; echo "$5"; fi;;
run) cat "$2";;
esac
"#,
        );
        let config = || ContainerConfig {
            image: "stable".into(),
            runtime: Some(runtime.clone()),
            memory_mib: 1024,
            cpus: 1.0,
        };
        let mut cfg = config();
        let repo = root.join("origin");
        fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(&repo)
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{:?}", out.stderr);
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-b", "main"]);
        let update = |id: &str, data: &str| {
            fs::write(root.join("tag"), id).unwrap();
            fs::write(root.join(id), data).unwrap();
            fs::write(repo.join("input"), data).unwrap();
            git(&["add", "input"]);
            git(&["commit", "-m", data]);
        };
        update(&a, "before");
        pin_image(&mut cfg, None).await.unwrap();
        assert_eq!(cfg.image, a);
        let task = Uuid::new_v4();
        let mut given: Given = serde_json::from_value(
            json!({"run":Uuid::new_v4(),"claim":Uuid::new_v4(),"task":task,"repo":repo,"base":"main"}),
        )
        .unwrap();
        let first = Folder::open(root, task).unwrap();
        first.checkout(&given, None).await.unwrap();
        let commit = first.revision().unwrap();
        assert_eq!(commit, git(&["rev-parse", "HEAD"]));
        given.pinned = Some(lina_core::goals::contract::runtime::Runtime {
            node: lina_core::VERSION.into(),
            engine: None,
            kit: None,
            protocol: None,
            setup: "s".into(),
            checkout: Some(commit.clone()),
            image: Some(cfg.image.clone()),
            tool_version: None,
        });
        update(&b, "after");
        let empty = TempDir::new("runtime652_empty");
        let resumed = Folder::open(empty.path(), task).unwrap();
        resumed.checkout(&given, None).await.unwrap();
        assert_eq!(resumed.revision().unwrap(), commit);
        assert_eq!(
            fs::read_to_string(resumed.work.join("input")).unwrap(),
            "before"
        );
        given.workspace_head = Some(git(&["rev-parse", "HEAD"]));
        assert!(resumed.checkout(&given, None).await.is_err());
        // Only a folder where this very run opened its session may be past the recorded head.
        let opened = |run| fs::write(resumed.root.join(crate::folder::holder(run)), "1").unwrap();
        opened(Uuid::new_v4());
        assert!(resumed.checkout(&given, None).await.is_err());
        opened(given.run);
        resumed.checkout(&given, None).await.unwrap();
        let mut next = config();
        pin_image(&mut next, None).await.unwrap();
        assert_eq!(next.image, b);
        let mut old = config();
        pin_image(&mut old, Some(&cfg.image)).await.unwrap();
        assert_eq!(
            Command::new(&runtime)
                .args(["run", &old.image])
                .output()
                .await
                .unwrap()
                .stdout,
            b"before"
        );
        fs::remove_file(root.join(&a)).unwrap();
        assert!(pin_image(&mut config(), Some(&a)).await.is_err());
        eprintln!("TAG652 moved=true old_bytes=true original_commit=true missing_refused=true");
    }

    #[tokio::test]
    async fn a_save_without_an_end_is_ended_by_a_stop_and_by_the_wall_time() {
        use lina_core::goals::contract::resume::Failure as Restore;
        let endless = future::pending::<Result<(), Restore>>;
        let within = async |stop: &mut oneshot::Receiver<()>, wall, save| {
            let save = in_time(stop, wall, save);
            let ended = time::timeout(Duration::from_secs(60), save).await;
            ended.expect("the save holds the run")
        };
        let (send, mut stop) = oneshot::channel();
        let ended = within(&mut stop, Instant::now(), endless()).await;
        assert!(matches!(ended, Some(Err(Restore::Snapshot))));
        send.send(()).unwrap();
        let far = Instant::now() + Duration::from_secs(3600);
        assert!(within(&mut stop, far, endless()).await.is_none());
    }

    #[test]
    fn the_end_of_a_run_reads_its_own_task_folder_when_a_link_stands_in_its_place() {
        let temp = TempDir::new("result-swapped-task");
        let folder = Folder::open(temp.path(), Uuid::new_v4()).unwrap();
        let other = Folder::open(temp.path(), Uuid::new_v4()).unwrap();
        for (work, whose) in [(&folder.work, "own"), (&other.work, "another task's")] {
            fs::create_dir_all(work).unwrap();
            fs::write(work.join("RESULT.md"), whose).unwrap();
        }
        fs::rename(&folder.root, temp.path().join("aside")).unwrap();
        std::os::unix::fs::symlink(&other.root, &folder.root).unwrap();
        let read = run_result(&folder, &[]).ok().flatten();
        assert_eq!(read.as_deref(), Some("own"), "the node read the result where the link leads");
    }

    #[test]
    fn a_result_that_links_out_of_the_work_folder_is_not_read() {
        let temp = TempDir::new("result-link");
        let folder = Folder::open(temp.path(), Uuid::new_v4()).unwrap();
        fs::create_dir_all(&folder.work).unwrap();
        let outside = temp.path().join("session");
        fs::write(&outside, "signed in").unwrap();
        let result = folder.work.join("RESULT.md");
        std::os::unix::fs::symlink(&outside, &result).unwrap();
        assert_eq!(run_result(&folder, &[]).ok(), Some(None));
        fs::remove_file(&result).unwrap();
        fs::write(&result, "done").unwrap();
        assert_eq!(run_result(&folder, &[]).ok(), Some(Some("done".to_owned())));
    }

    #[tokio::test]
    async fn an_artifact_swapped_for_a_link_during_its_upload_is_sent_as_it_was() {
        use axum::extract::DefaultBodyLimit;
        use axum::http::StatusCode;
        use axum::routing::{post, put};

        // This core has no route for the threshold, so the default holds.
        let size = Threshold::DEFAULT.bytes() as usize + 1;
        let temp = TempDir::new("upload-swap");
        let folder = Folder::open(temp.path(), Uuid::new_v4()).unwrap();
        fs::create_dir_all(&folder.work).unwrap();
        let (own, outside) = (folder.work.join("own.bin"), temp.path().join("outside"));
        fs::write(&own, vec![b'w'; size]).unwrap();
        fs::write(&outside, vec![b'p'; size]).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (store, swapped) = (format!("{base}/store"), own.clone());
        let (send, mut stored) = mpsc::unbounded_channel();
        // The core answers the first question only after the worker has swapped the file, and the second with "stored".
        let router = axum::Router::new()
            .route(
                "/api/lina/node/runs/{run}/large-artifacts/{name}",
                post(async move || {
                    if swapped.is_symlink() {
                        return (StatusCode::NO_CONTENT, axum::Json(Value::Null));
                    }
                    fs::remove_file(&swapped).unwrap();
                    std::os::unix::fs::symlink(&outside, &swapped).unwrap();
                    (StatusCode::ACCEPTED, axum::Json(json!({"url": store, "headers": {}})))
                }),
            )
            .route(
                "/store",
                put(async move |body: axum::body::Bytes| {
                    send.send(body).unwrap();
                }),
            )
            .layer(DefaultBodyLimit::disable());
        let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let core = Core::new(&base, "fixture".into()).unwrap();
        let held = Held { run: Uuid::new_v4(), claim: Uuid::new_v4() };
        let mut uploaded = Vec::new();
        let owner = Owner::for_run(held.run, Some(held.run), Duration::from_secs(90)).unwrap();
        let run_temp = prepare_run_temp(temp.path(), &owner).unwrap();
        let text = "result: done\nstands: ok\nnext: none\nartifacts: own.bin\n";
        let leak = upload_artifacts(&core, held, (&folder, &run_temp), text, &[], &mut uploaded).await;
        assert!(leak.is_none());
        let body = stored.try_recv().unwrap();
        assert!(body.iter().all(|b| *b == b'w'), "the file outside was sent");
        assert_eq!((body.len(), uploaded), (size, vec!["own.bin".to_owned()]));
        serving.abort();
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Linked {
        Never,
        ByTheTool,
        AfterTheResult,
    }

    /// The end of a run whose tool may have left its work folder as a link to the work folder of another task, in the
    /// order of [`drive`]: the last push, the result, the look at the checkout, then the artifacts. Gives the result, the
    /// names handed on, the bytes the core got and the number of the node's notes in the log.
    ///
    /// The swap by the tool changes only its own task folder, as one in a container can. The swap after the result
    /// stands for another process on the host.
    async fn end_of_run(repository: bool, linked: Linked) -> (Option<String>, Vec<String>, Vec<String>, usize) {
        use crate::test_support::{git, git_init};
        let temp = TempDir::new("end-link");
        let (node, origin) = (temp.path().join("node"), temp.path().join("origin"));
        let mut given: Given = serde_json::from_value(json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "goal": Uuid::new_v4(),
        }))
        .unwrap();
        if repository {
            git_init(&origin);
            git(&origin, &["commit", "-q", "--allow-empty", "-m", "one"]);
            given.repo = Some(origin.to_str().unwrap().to_owned());
        }
        let other = Folder::open(&node, Uuid::new_v4()).unwrap();
        let folder = Folder::open(&node, given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1;
        assert_eq!(checkout.is_some(), repository);
        fs::create_dir_all(&other.work).unwrap();
        for (work, whose) in [(&other.work, "another task's"), (&folder.work, "own")] {
            let result = format!("result: done\nstands: {whose}\nnext: none\nartifacts: notes.md\n");
            fs::write(work.join("RESULT.md"), result).unwrap();
            fs::write(work.join("notes.md"), whose).unwrap();
        }
        // This core has no route for the threshold, so the default holds.
        let (send, mut got) = mpsc::unbounded_channel();
        let router = Router::new().route(
            "/api/lina/node/runs/{run}/artifacts/{name}",
            axum::routing::put(async move |body: String| send.send(body).unwrap()),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let core = Core::new(&format!("http://{}", listener.local_addr().unwrap()), "fixture".into()).unwrap();
        let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let held = Held { run: given.run, claim: given.claim };

        let swap = "mv work aside && ln -s \"$1\" work";
        let tool = if linked == Linked::ByTheTool { swap } else { ":" };
        let process = Process {
            child: Command::new("/bin/sh").args(["-c", tool, "sh"]).arg(&other.work).current_dir(&folder.root).spawn().unwrap(),
            group: None,
            log_from: 0,
            copy: None,
            events: false,
            read: Arc::default(),
            slot: None,
            mac_slot: None,
            build_cache: None,
        };
        let (_keep, mut stop) = oneshot::channel();
        let hour = Duration::from_secs(3600);
        let limits = Limits { push_every: hour, wall: hour, disk: 1 << 30 };
        let gate = Gate { core: &core, held, secrets: &[] };
        let running = (Running::External(Box::new(process)), None);
        let (report, _) =
            watch(gate, &folder, running, checkout, limits, Instant::now() + hour, &mut stop).await.unwrap();
        assert_eq!(report.exit_code, Some(0), "set-up: the tool failed");
        if linked == Linked::AfterTheResult {
            let args = ["-c", swap, "sh", other.work.to_str().unwrap()];
            let swapped = Command::new("/bin/sh").args(args).current_dir(&folder.root).status().await.unwrap();
            assert!(swapped.success(), "set-up: the swap");
        }
        assert_eq!(folder.work.is_symlink(), linked != Linked::Never, "set-up: the work folder");
        let mut names = Vec::new();
        let owner = Owner::for_run(held.run, given.goal, Duration::from_secs(90)).unwrap();
        let run_temp = prepare_run_temp(&node, &owner).unwrap();
        if let Some(text) = &report.result {
            assert!(upload_artifacts(&core, held, (&folder, &run_temp), text, &[], &mut names).await.is_none());
        }
        serving.abort();
        let notes = fs::read_to_string(folder.root.join(LOG)).unwrap().matches("lina-node: ").count();
        (report.result, names, std::iter::from_fn(|| got.try_recv().ok()).collect(), notes)
    }

    async fn hands_on_its_own_files_only(repository: bool) {
        let (result, names, got, notes) = end_of_run(repository, Linked::Never).await;
        assert!(result.is_some_and(|text| text.contains("stands: own")), "set-up: the run's own result is not read");
        assert_eq!((names, got, notes), (vec!["notes.md".to_owned()], vec!["own".to_owned()], 0), "set-up");
        let (result, names, got, linked) = end_of_run(repository, Linked::ByTheTool).await;
        assert_eq!((result, names, got), (None, vec![], vec![]), "the node handed on another task's files");
        assert!(linked > 0, "the log does not say why nothing was handed on");
    }

    #[tokio::test]
    async fn a_run_that_left_its_work_folder_as_a_link_hands_on_nothing_from_where_it_leads() {
        hands_on_its_own_files_only(false).await;
    }

    #[tokio::test]
    async fn a_code_run_that_left_its_checkout_as_a_link_hands_on_nothing_from_where_it_leads() {
        hands_on_its_own_files_only(true).await;
    }

    #[tokio::test]
    async fn a_work_folder_that_became_a_link_after_the_result_was_read_hands_on_no_artifact() {
        let (result, names, got, notes) = end_of_run(false, Linked::AfterTheResult).await;
        assert!(result.is_some_and(|text| text.contains("stands: own")), "set-up: the run's own result is not read");
        assert_eq!((names, got), (vec![], vec![]), "the node handed on another task's file");
        assert!(notes > 0, "the log does not say why nothing was handed on");
    }

    #[tokio::test]
    async fn what_lies_in_place_of_the_scanned_copy_neither_changes_nor_stops_an_upload() {
        let temp = TempDir::new("upload-link");
        let folder = Folder::open(temp.path(), Uuid::new_v4()).unwrap();
        fs::create_dir_all(&folder.work).unwrap();
        fs::write(folder.work.join("notes.md"), "signed in\n").unwrap();
        let (outside, copy) = (temp.path().join("outside"), folder.root.join("upload"));
        fs::write(&outside, "keep\n").unwrap();
        // This core has no route for the threshold, so the default holds.
        let (send, mut stored) = mpsc::unbounded_channel();
        let router = Router::new().route(
            "/api/lina/node/runs/{run}/artifacts/{name}",
            axum::routing::put(async move |body: axum::body::Bytes| send.send(body).unwrap()),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let core = Core::new(&format!("http://{}", listener.local_addr().unwrap()), "fixture".into()).unwrap();
        let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let held = Held { run: Uuid::new_v4(), claim: Uuid::new_v4() };
        let text = "result: done\nstands: ok\nnext: none\nartifacts: notes.md\n";
        let secrets = [handed("API_KEY", b"sk-test-upload-value")];
        let owner = Owner::for_run(held.run, Some(held.run), Duration::from_secs(90)).unwrap();
        let run_temp = prepare_run_temp(temp.path(), &owner).unwrap();
        for left_by in ["a crash", "a tool"] {
            if left_by == "a crash" {
                fs::write(&copy, "the longer copy an earlier run left\n").unwrap();
            } else {
                std::os::unix::fs::symlink(&outside, &copy).unwrap();
            }
            let mut uploaded = Vec::new();
            // The copy is made where no tool can write, so a task folder that takes no new file does not matter.
            fs::set_permissions(&folder.root, fs::Permissions::from_mode(0o500)).unwrap();
            let leak = upload_artifacts(&core, held, (&folder, &run_temp), text, &secrets, &mut uploaded).await;
            fs::set_permissions(&folder.root, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(fs::read(&outside).unwrap(), b"keep\n", "the node wrote the copy through a link");
            assert!(leak.is_none(), "left by {left_by}");
            assert_eq!(uploaded, ["notes.md"], "the copy is made in the task folder, left by {left_by}");
            assert_eq!(stored.try_recv().unwrap(), "signed in\n", "left by {left_by}");
            fs::remove_file(&copy).unwrap();
        }
        serving.abort();
    }

    #[test]
    fn a_log_a_tool_swapped_for_a_link_gives_the_report_no_line_from_outside() {
        let temp = TempDir::new("log-swap");
        let folder = Folder::open(temp.path(), Uuid::new_v4()).unwrap();
        let (outside, log) = (temp.path().join("outside"), folder.root.join(LOG));
        fs::write(&outside, "private\n").unwrap();
        note(&folder.log, "own line");
        fs::remove_file(&log).unwrap();
        std::os::unix::fs::symlink(&outside, &log).unwrap();
        let (_, line) = appended(&folder, 0, false, &[]).unwrap();
        assert_eq!(line.as_deref(), Some("lina-node: own line"));
    }

    #[tokio::test]
    async fn a_tool_reads_the_brief_the_node_wrote_whatever_lies_in_its_place() {
        let temp = TempDir::new("brief-swap");
        let root = temp.path();
        let task = Uuid::new_v4();
        let mut given: Given = serde_json::from_value(json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": task, "goal": Uuid::new_v4(),
            "brief": "the node's brief", "branch_at": "a",
        }))
        .unwrap();
        let folder = Folder::open(root, task).unwrap();
        let (outside, brief, shut) = (root.join("outside"), folder.root.join("brief.md"), folder.root.clone());
        // A text that no path holds: every temporary folder on macOS lies below `/private`.
        fs::write(&outside, "words of another file\n").unwrap();
        // The node asks the core this question after it wrote the brief and before it starts the tool.
        let router = Router::new().fallback(async move || {
            fs::remove_file(&brief).unwrap();
            std::os::unix::fs::symlink(&outside, &brief).unwrap();
            // The tool's input is made where no tool can write, so it needs no new file here.
            fs::set_permissions(&shut, fs::Permissions::from_mode(0o500)).unwrap();
            StatusCode::NO_CONTENT
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let core = Core::new(&format!("http://{}", listener.local_addr().unwrap()), "fixture".into()).unwrap();
        let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        script(root, "codex", "#!/bin/sh\nexec cat\n");
        let tool = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == "codex").unwrap();
        let owner = Owner::for_run(given.run, given.goal, Duration::from_secs(90)).unwrap();
        let run_temp = prepare_run_temp(root, &owner).unwrap();
        let ledger = LedgerServer::start(root.to_owned(), owner.clone()).await.unwrap();
        let outbound = OutboundGate::start(
            Held { run: given.run, claim: given.claim },
            lina_core::nodes::outbound::Sends::new(core.base_url(), &given.outbound).unwrap(),
            core.clone(),
            run_temp.root.join("outbound-ca.pem"),
            root.join(AUDIT_LOG_FILE),
            false,
        )
        .await
        .unwrap();
        let workspace = folder.checkout(&given, None).await.unwrap();
        let dirs = RunDirs {
            volume: None, samples: None, wall: Instant::now() + Duration::from_secs(90), disk: 1 << 30, node_root: root,
            folder: &folder, temp: &run_temp, ledger: &ledger, fetch: None, outbound: &outbound, owner: &owner,
            container: None, mac_account: None, build_cache: None, browser: None,
        };
        let (accepted, led, (_notes, noted)) = (OnceLock::new(), OnceLock::new(), mpsc::unbounded_channel());
        let no_room = Mutex::new(None);
        let ties = Ties {
            no_room: &no_room, warm: None, accepted: &accepted, led: &led, notes: noted, gpu: None, container: None,
            mac_account: None, build_cache: None, browser_host: None,
        };
        let chosen = Some((tool, root.join("codex"), Mode::Confined));
        let started = start(&core, workspace, dirs, &mut given, chosen, ties, None).await;
        fs::set_permissions(&folder.root, fs::Permissions::from_mode(0o700)).unwrap();
        let Ok((Running::External(mut process), _)) = started else {
            panic!("the tool's input is made in the task folder: {}", fs::read_to_string(folder.root.join(LOG)).unwrap());
        };
        assert!(process.child.wait().await.unwrap().success());
        assert!(folder.root.join("brief.md").is_symlink(), "set-up: nothing swapped the brief");
        let read = fs::read_to_string(folder.root.join(LOG)).unwrap();
        assert!(!read.contains("words of another file"), "the tool read a file outside: {read}");
        assert!(read.contains("the node's brief"), "{read}");
        serving.abort();
    }

    #[test]
    fn run_result_straddle_and_tail_masking() {
        let temp = TempDir::new("drive");
        let folder = Folder::open(temp.path(), Uuid::new_v4()).unwrap();
        fs::create_dir_all(&folder.work).unwrap();
        let secret = b"sk-test-secret-straddle-value";
        let secrets = [handed("API_KEY", secret)];

        for (i, mut payload) in [
            vec![b'a'; RESULT_MAX - 5],
            vec![b'a'; RESULT_MAX - 5],
            vec![b'a'; RESULT_MAX + 64],
        ].into_iter().enumerate() {
            if i == 1 { payload.extend_from_slice(&secret[..5]); payload.push(0); payload.extend_from_slice(&secret[5..]); }
            else { payload.extend_from_slice(secret); }
            fs::write(folder.work.join("RESULT.md"), payload).unwrap();
            let err = run_result(&folder, &secrets).unwrap_err();
            if i == 0 { assert_eq!((err.item.as_str(), err.file.as_str()), ("api", "RESULT.md")); }
        }
        fs::write(folder.work.join("RESULT.md"), vec![b'a'; RESULT_MAX + 64]).unwrap();
        assert_eq!(run_result(&folder, &secrets).ok().flatten().map(|s| s.len()), Some(RESULT_MAX));

        let mut base = vec![b'x'; 200];
        base.extend_from_slice(secret);
        base.extend_from_slice(&vec![b'y'; LOG_TAIL as usize - (secret.len() - 5)]);
        fs::write(folder.root.join(LOG), &base).unwrap();
        let line = appended(&folder, 0, false, &secrets).unwrap().1.map(|l| secrets::masked(&secrets, &l)).unwrap();
        assert!(!line.contains("secret-straddle-value") && line.contains("[secret API_KEY]"));
        base.extend_from_slice(b"\n{\"type\":\"assistant\",\"text\":\"ok\"}\nfinal line\n");
        fs::write(folder.root.join(LOG), base).unwrap();
        let (added, line) = appended(&folder, 0, true, &secrets).unwrap();
        assert!(!added.contains("secret-straddle-value") && added == "final line");
        assert_eq!(line.as_deref(), Some("final line"));
    }

    #[tokio::test]
    async fn event_errors_take_precedence_over_quota_without_becoming_display_lines() {
        let temp = TempDir::new("event_errors");
        let folder = Folder::open(temp.path(), Uuid::new_v4()).unwrap();
        let refusal = r#"{"type":"result","is_error":true,"result":"authentication failed"}"#;
        let nested = r#"{"type":"error","error":{"message":"authentication failed"}}"#;
        let assistant = r#"{"type":"assistant","text":"authentication failed 429"}"#;
        let unknown = r#"{"type":"error","error":"unclassified"}"#;
        for (event, plain, cause, line) in [
            (refusal, "", Cause::Authentication, None),
            (refusal, "429 Too Many Requests", Cause::Authentication, None),
            (nested, "429 Too Many Requests", Cause::Authentication, None),
            (assistant, "last visible line", Cause::Exit, Some("last visible line")),
            (unknown, "last visible line", Cause::Exit, Some("last visible line")),
        ] {
            fs::write(folder.root.join(LOG), format!("{plain}\n{event}\n")).unwrap();
            let tool = Process {
                child: Command::new("false").spawn().unwrap(),
                group: None,
                log_from: 0,
                copy: None,
                events: true,
                read: Arc::default(),
                slot: None,
                mac_slot: None,
                build_cache: None,
            };
            let report = ended(&folder, tool, Ending::Exit(Some(1)), &[]).await.unwrap();
            assert_eq!(
                (report.cause, report.limit_until, report.line.as_deref()),
                (cause, None, line),
                "{event} {plain}"
            );
        }
    }

    #[test]
    fn reset_limit_parses_timestamps_waits_and_fallbacks() {
        let now = UNIX_EPOCH + Duration::from_secs(1_796_256_000);
        for (text, expected) in [
            ("usage limit; resets at 2026-12-03T09:30:00+09:00.", Some(1_796_257_800)),
            ("429 Too Many Requests; quota will reset 2026-12-03 01:00Z", Some(1_796_259_600)),
            ("rate limit: resets 2026-12-03T02:00", Some(1_796_263_200)),
            ("Rate limit exceeded. Please try again in 20 minutes.", Some(1_796_257_200)),
            ("You have hit your usage limit; it resets in 2h", Some(1_796_263_200)),
            ("HTTP 429: retry after 30 seconds", Some(1_796_256_030)),
            ("You have exceeded your current quota.", Some(1_796_259_600)),
            ("usage limit; resets at 2026-13-03T05:30:00Z", Some(1_796_259_600)),
            ("error: the build failed", None),
            ("commit a429b1c", None),
            ("retry in 5 minutes", None),
        ] {
            assert_eq!(failure(text, now).1, expected, "{text}");
        }
    }

    #[test]
    fn mac_account_env_configures_scoped_git_safe_directories() {
        let temp = TempDir::new("drive_mac_git_safe");
        let run_home = temp.path().join("home");
        let run_tmp = temp.path().join("tmp");
        let work = temp.path().join("work");
        let allowed = temp.path().join("allowed");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&allowed).unwrap();
        let abs_work = slot::absolute_mount_path(&work);
        let abs_allowed = slot::absolute_mount_path(&allowed);
        let abs_tmp = slot::absolute_mount_path(&run_tmp);

        let env = mac_account_env(
            &run_home,
            &abs_tmp,
            None,
            None,
            Uuid::new_v4(),
            &[work.as_path(), abs_work.as_path(), abs_allowed.as_path()],
        );
        let count: usize = env
            .iter()
            .find(|(k, _)| k == "GIT_CONFIG_COUNT")
            .expect("GIT_CONFIG_COUNT present")
            .1
            .parse()
            .unwrap();
        let mut safe_values = Vec::new();
        for idx in 0..count {
            let key = env
                .iter()
                .find(|(k, _)| k == &format!("GIT_CONFIG_KEY_{idx}"))
                .map(|(_, v)| v.as_str())
                .unwrap();
            let val = env
                .iter()
                .find(|(k, _)| k == &format!("GIT_CONFIG_VALUE_{idx}"))
                .map(|(_, v)| v.as_str())
                .unwrap();
            assert_eq!(key, "safe.directory");
            assert_ne!(val, "*", "wildcard safe.directory is forbidden");
            safe_values.push(val.to_owned());
        }
        assert!(safe_values.contains(&abs_work.to_string_lossy().into_owned()));
        assert!(safe_values.contains(&abs_allowed.to_string_lossy().into_owned()));
        assert!(!safe_values.contains(&abs_tmp.to_string_lossy().into_owned()));
    }

    #[tokio::test]
    async fn a_link_in_the_place_of_a_work_folder_lets_a_held_run_write_nowhere_else() {
        if cfg!(target_os = "linux") && !lina_core::wire::landlock::available() {
            return;
        }
        let shell = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == SHELL).unwrap();
        for linked in ["nothing", "work", "task"] {
            let node = TempDir::outside_tmp("linked");
            let (task, other) = (node.path().join("tasks/one"), node.path().join("seals/other"));
            let work = task.join("work");
            fs::create_dir_all(other.join("work")).unwrap();
            fs::create_dir_all(node.path().join("tasks")).unwrap();
            match linked {
                "work" => {
                    fs::create_dir(&task).unwrap();
                    std::os::unix::fs::symlink(other.join("work"), &work).unwrap();
                }
                "task" => std::os::unix::fs::symlink(&other, &task).unwrap(),
                _ => fs::create_dir_all(&work).unwrap(),
            }
            let (own, reached) = (work.join("own"), other.join("work/reached"));
            if let Ok(mut held) = held_command(Path::new("/bin/sh"), shell, Mode::Confined, &[&work], None, &[]) {
                // A refused `: >` ends the shell, so the write that must work comes first.
                held.args(["-c", ": > \"$1\"; : > \"$2\"", "sh"]).args([&own, &reached]).stderr(Stdio::null());
                held.status().await.unwrap();
            }
            if linked == "nothing" {
                assert!(own.exists(), "set-up: a run cannot write its own work folder");
            }
            if linked == "task" {
                fs::remove_dir_all(other.join("work")).unwrap();
                assert!(held_command(Path::new("/bin/sh"), shell, Mode::Confined, &[&work], None, &[]).is_err());
                assert!(!other.join("work").exists(), "the node made a folder where the link leads");
                continue;
            }
            assert!(!reached.exists(), "a run wrote outside its task, with a link in the place of: {linked}");
        }
    }

    #[tokio::test]
    async fn a_link_in_the_place_of_the_nodes_temporary_folder_lets_a_held_run_write_nowhere_else() {
        const CHILD: &str = "LINA_TEST_HELD_TMPDIR";
        if cfg!(target_os = "linux") && !lina_core::wire::landlock::available() {
            return;
        }
        // The node reads `TMPDIR` from its own environment, so its part runs in a child.
        if let Some(root) = env::var_os(CHILD).map(PathBuf::from) {
            let shell = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == SHELL).unwrap();
            let work = root.join("work");
            let mut held = held_command(Path::new("/bin/sh"), shell, Mode::Confined, &[&work], None, &[]).unwrap();
            held.args(["-c", ": > \"$1\"; : > \"$2\"", "sh"]).args([work.join("own"), root.join("other/reached")]);
            held.status().await.unwrap();
            return;
        }
        let root = TempDir::outside_tmp("tmpdir");
        let tmp = Path::new("/tmp").join(format!("lina-node-tmpdir-{}", Uuid::new_v4()));
        for dir in ["work", "other"] {
            fs::create_dir(root.path().join(dir)).unwrap();
        }
        std::os::unix::fs::symlink(root.path().join("other"), &tmp).unwrap();
        let name = "drive::tests::a_link_in_the_place_of_the_nodes_temporary_folder_lets_a_held_run_write_nowhere_else";
        let child = std::process::Command::new(env::current_exe().unwrap())
            .args(["--exact", name])
            .env(CHILD, root.path())
            .env("TMPDIR", &tmp)
            .output();
        fs::remove_file(&tmp).unwrap();
        let child = child.unwrap();
        assert!(child.status.success(), "set-up: {}", String::from_utf8_lossy(&child.stdout));
        assert!(root.path().join("work/own").exists(), "set-up: the run cannot write its own folder");
        assert!(!root.path().join("other/reached").exists(), "a run wrote where the link leads");
    }

    #[test]
    fn a_refused_address_ends_the_run_also_when_it_started_before() {
        let mut given: Given = serde_json::from_value(json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(),
        }))
        .unwrap();
        let no_room = Mutex::new(None);
        assert!(matches!(given_back(Some(&SetUp::SignIn), &given, None, &no_room), Release::CheckoutFailed));
        given.pinned = Some(lina_core::goals::contract::runtime::Runtime {
            node: lina_core::VERSION.into(), engine: None, kit: None, protocol: None, setup: "s".into(),
            checkout: None, image: None, tool_version: None,
        });
        assert!(matches!(given_back(Some(&SetUp::SignIn), &given, None, &no_room), Release::CheckoutFailed), "the run is offered again");
    }

    #[test]
    fn a_run_whose_disk_was_full_goes_back_in_a_way_the_core_takes_and_the_node_waits() {
        let mut given: Given = serde_json::from_value(json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(),
        }))
        .unwrap();
        let no_room = Mutex::new(None);
        let other = SetUp::Io(io::ErrorKind::PermissionDenied.into());
        assert!(matches!(given_back(Some(&other), &given, None, &no_room), Release::Unavailable));
        assert!(no_room.lock().unwrap().is_none(), "the node waits though no disk was full");
        let full = SetUp::Io(io::ErrorKind::StorageFull.into());
        assert!(matches!(given_back(Some(&full), &given, None, &no_room), Release::Unavailable), "the core ignores this answer");
        assert!(no_room.lock().unwrap().take().is_some_and(|until| until > std::time::Instant::now()), "the node takes the run again at once");
        given.reservation = Some(serde_json::from_value(json!({"memory_mib": 1, "parallelism": 1.0, "limit_mib": 1, "disk_mib": 1})).unwrap());
        assert!(matches!(given_back(Some(&full), &given, None, &no_room), Release::Disk));
        assert!(no_room.lock().unwrap().is_some());
    }

    #[test]
    fn a_missing_pinned_commit_is_returned_only_for_a_pinned_git_failure() {
        let mut given: Given = serde_json::from_value(json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(),
        }))
        .unwrap();
        let no_room = Mutex::new(None);
        let sha = "a".repeat(40);
        let git_err = SetUp::Git("checkout".into());
        let full = SetUp::Io(io::ErrorKind::StorageFull.into());
        // Unpinned run still ends as CheckoutFailed.
        assert!(matches!(
            given_back(Some(&git_err), &given, Some(sha.clone()), &no_room),
            Release::CheckoutFailed
        ));
        given.pinned = Some(lina_core::goals::contract::runtime::Runtime {
            node: lina_core::VERSION.into(),
            engine: None,
            kit: None,
            protocol: None,
            setup: "s".into(),
            checkout: Some(sha.clone()),
            image: None,
            tool_version: None,
        });
        assert!(matches!(
            given_back(Some(&git_err), &given, Some(sha.clone()), &no_room),
            Release::MissingCommit(ref c) if c == &sha
        ));
        assert!(matches!(
            given_back(Some(&git_err), &given, None, &no_room),
            Release::Unavailable
        ));
        // Full disk never sends MissingCommit.
        assert!(matches!(
            given_back(Some(&full), &given, Some(sha.clone()), &no_room),
            Release::Unavailable
        ));
        given.reservation = Some(
            serde_json::from_value(
                json!({"memory_mib": 1, "parallelism": 1.0, "limit_mib": 1, "disk_mib": 1}),
            )
            .unwrap(),
        );
        assert!(matches!(
            given_back(Some(&full), &given, Some(sha), &no_room),
            Release::Disk
        ));
    }

    #[tokio::test]
    async fn a_device_the_person_allowed_can_be_written() {
        if cfg!(target_os = "linux") && !lina_core::wire::landlock::available() {
            return;
        }
        let shell = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == SHELL).unwrap();
        let device = Path::new("/dev/zero");
        let mut held = held_command(Path::new("/bin/sh"), shell, Mode::Confined, &[], Some(device), &[])
            .expect("the device is refused");
        held.args(["-c", "echo x > /dev/zero"]);
        assert!(held.status().await.unwrap().success());
    }

    #[test]
    fn the_folder_of_large_files_is_made_only_for_a_tool_that_may_write_it() {
        let tool = |name| lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == name).unwrap();
        for (name, mode, written) in [
            (SHELL, Mode::Confined, false),
            ("claude", Mode::Confined, false),
            ("cursor", Mode::Confined, false),
            ("cursor", Mode::Unconfined, true),
            ("omo", Mode::Confined, true),
        ] {
            let temp = TempDir::new("shared-writable");
            let folder = Folder::open(temp.path(), Uuid::new_v4()).unwrap();
            let node = temp.path().canonicalize().unwrap();
            let expected = if written { vec![node.join("tasks"), node.join("files")] } else { Vec::new() };
            assert_eq!(shared_writable(&folder, tool(name), mode).unwrap(), expected, "{name}");
            assert_eq!(node.join("files").exists(), written, "{name}");
        }
    }

    #[tokio::test]
    async fn an_external_tool_on_the_host_changes_nothing_in_the_journal_of_another_run() {
        if cfg!(target_os = "linux") && !lina_core::wire::landlock::net_available() {
            return;
        }
        let omo = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == "omo").unwrap();
        let node = TempDir::outside_tmp("other-journal");
        // An engine run of another task that ended before the core had its last usage.
        let held = Held { run: Uuid::new_v4(), claim: Uuid::new_v4() };
        let other = Folder::open(node.path(), Uuid::new_v4()).unwrap();
        let journal = node.path().join(format!("journals/{}/{}.jsonl", other.root.file_name().unwrap().display(), held.run));
        let old = other.root.join(held.run.to_string()).join("session.jsonl");
        let step = |whose: &str| json!({"step": whose}).to_string();
        let line = |whose: &str| json!({"line": step(whose)}).to_string();
        let usage = |id: Uuid| {
            json!({"usage": {"request_id": id, "model": "m", "measured": true, "provided": ["input", "output"],
                "prompt_tokens": 1, "input": 1, "output": 1, "cache_read": 0, "cache_write": 0, "started_at": 1,
                "duration_ms": 1, "failed": false}})
            .to_string()
        };
        let (own, added) = (Uuid::new_v4(), Uuid::new_v4());
        crate::test_support::write(&journal, format!("{}\n{}\n\"completed\"\n", line("own"), usage(own)));
        fs::create_dir(old.parent().unwrap()).unwrap();

        // The tool is held as `start` holds it on a node without container slots.
        let folder = Folder::open(node.path(), Uuid::new_v4()).unwrap();
        fs::create_dir(&folder.work).unwrap();
        let work = placed(&folder.root).unwrap().join("work");
        let shared = shared_writable(&folder, omo, Mode::Confined).unwrap();
        let writable: Vec<&Path> = std::iter::once(work.as_path()).chain(shared.iter().map(PathBuf::as_path)).collect();
        let mut tool = held_command(Path::new("/bin/sh"), omo, Mode::Confined, &writable, None, &[9]).unwrap();
        tool.args(["-c", "echo > own; echo > \"$2\"; printf '%s\\n' \"$3\" \"$4\" | tee -a \"$1\" >> \"$5\"", "sh"])
            .args([&journal, &node.path().join("reached")])
            .args([line("added"), usage(added)])
            .arg(&old)
            .current_dir(&folder.work)
            .stderr(Stdio::null());
        tool.status().await.unwrap();
        assert!(work.join("own").exists(), "set-up: the tool did not run");
        assert!(!node.path().join("reached").exists(), "set-up: the tool is not held");
        assert!(old.exists(), "set-up: the tool wrote no lines");

        let (send, mut sent) = mpsc::unbounded_channel();
        let router = Router::new().fallback(async move |Json(usage): Json<Value>| {
            send.send(usage["request_id"].clone()).unwrap();
            StatusCode::NO_CONTENT
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let core = Core::new(&format!("http://{}", listener.local_addr().unwrap()), "test".into()).unwrap();
        let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        engine::recover_usage(&core, &other, held).await.unwrap();
        serving.abort();
        let reported: Vec<_> = std::iter::from_fn(|| sent.try_recv().ok()).collect();
        let steps = lina_core::wire::worker::Journal::completed_lines(&other.journals().path().unwrap(), held.run).unwrap();
        assert_eq!(
            (reported, steps),
            (vec![json!(own)], vec![step("own")]),
            "the node took usage or steps that a tool of another run wrote"
        );
    }

    #[tokio::test]
    async fn a_held_run_works_in_a_node_folder_and_on_a_volume_the_operator_linked() {
        if cfg!(target_os = "linux") && !lina_core::wire::landlock::available() {
            return;
        }
        let shell = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == SHELL).unwrap();
        let temp = TempDir::outside_tmp("operator-links");
        let (disk, volume, node) = (temp.path().join("disk"), temp.path().join("volume"), temp.path().join("node"));
        fs::create_dir(&disk).unwrap();
        fs::create_dir(&volume).unwrap();
        std::os::unix::fs::symlink(&disk, &node).unwrap();
        std::os::unix::fs::symlink(&volume, disk.join("tasks")).unwrap();
        let given: Given = serde_json::from_value(json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(),
        }))
        .unwrap();
        let folder = Folder::open(&node, given.task).unwrap();
        folder.checkout(&given, None).await.unwrap();
        let work = placed(&folder.root).unwrap().join("work");
        assert!(work.starts_with(&volume));
        let mut held = held_command(Path::new("/bin/sh"), shell, Mode::Confined, &[&work], None, &[]).unwrap();
        held.args(["-c", ": > own"]).current_dir(&folder.work);
        assert!(held.status().await.unwrap().success());
        assert!(folder.work.join("own").exists());
    }

    #[tokio::test]
    async fn shell_runs_capture_exit_codes_output_and_isolate_concurrent_workspaces() {
        if cfg!(target_os = "linux") && !lina_core::wire::landlock::available() {
            return;
        }
        let shell_tool = lina_core::goals::contract::node_tools::TOOLS
            .iter()
            .find(|t| t.name == SHELL)
            .expect("shell tool registered");
        let temp = TempDir::new("drive_shell");

        let run_shell = |script: &str| {
            let node_root = temp.path().to_path_buf();
            let script = script.to_owned();
            async move {
                let folder = Folder::open(&node_root, Uuid::new_v4()).unwrap();
                fs::create_dir_all(&folder.work).unwrap();
                let run_tmp = node_root.join(format!("tmp-{}", Uuid::new_v4()));
                fs::create_dir_all(&run_tmp).unwrap();
                let brief_path = folder.root.join("brief.md");
                fs::write(&brief_path, &script).unwrap();
                let log_from = folder.log.metadata().unwrap().len();
                let mut cmd = held_command(
                    Path::new("/bin/sh"),
                    shell_tool,
                    Mode::Confined,
                    &[&placed(&folder.root).unwrap().join("work"), &fs::canonicalize(&run_tmp).unwrap()],
                    None,
                    &[],
                )
                .unwrap();
                cmd.args(shell_tool.args(Mode::Confined, &script, false))
                    .current_dir(&folder.work)
                    .env("TMPDIR", &run_tmp)
                    .env("TEMP", &run_tmp)
                    .env("TMP", &run_tmp)
                    .process_group(0)
                    .stdin(Stdio::from(File::open(&brief_path).unwrap()));
                let (mut child, copy) = spawn_piped(cmd, &[], &folder.log, None).unwrap();
                let group = child_group(&child);
                let code = child.wait().await.ok().and_then(|s| s.code());
                let process = Process {
                    child,
                    group,
                    log_from,
                    copy: Some(copy),
                    events: false,
                    read: Arc::default(),
                    slot: None,
                    mac_slot: None,
                    build_cache: None,
                };
                let mut report = ended(&folder, process, Ending::Exit(code), &[])
                    .await
                    .unwrap();
                report.result = match run_result(&folder, &[]) {
                    Ok(result) => result,
                    Err(leak) => panic!("unexpected leak: {} in {}", leak.item, leak.file),
                };
                (folder, report)
            }
        };

        let (ok_folder, ok_report) =
            run_shell("printf 'out-line\\n'; printf 'err-line\\n' >&2; printf 'done\\n' > RESULT.md\n").await;
        assert_eq!(ok_report.cause, Cause::Exit);
        assert_eq!(ok_report.exit_code, Some(0));
        assert_eq!(ok_report.result.as_deref(), Some("done\n"));
        let ok_log = fs::read_to_string(ok_folder.root.join(LOG)).unwrap();
        assert!(ok_log.contains("out-line"), "{ok_log}");
        assert!(ok_log.contains("err-line"), "{ok_log}");

        let (fail_folder, fail_report) = run_shell("printf 'shell boom\\n' >&2; exit 7\n").await;
        assert_eq!(fail_report.cause, Cause::Exit);
        assert_eq!(fail_report.exit_code, Some(7));
        assert_eq!(fail_report.line.as_deref(), Some("shell boom"));
        let fail_log = fs::read_to_string(fail_folder.root.join(LOG)).unwrap();
        assert!(fail_log.contains("shell boom"), "{fail_log}");

        let ((folder_a, report_a), (folder_b, report_b)) = tokio::join!(
            run_shell("printf 'slot-a\\n' > marker.txt; sleep 0.05; cat marker.txt > RESULT.md\n"),
            run_shell("printf 'slot-b\\n' > marker.txt; sleep 0.05; cat marker.txt > RESULT.md\n"),
        );
        assert_ne!(folder_a.work, folder_b.work);
        assert_eq!(report_a.exit_code, Some(0));
        assert_eq!(report_b.exit_code, Some(0));
        assert_eq!(report_a.result.as_deref(), Some("slot-a\n"));
        assert_eq!(report_b.result.as_deref(), Some("slot-b\n"));
        assert_eq!(fs::read_to_string(folder_a.work.join("marker.txt")).unwrap(), "slot-a\n");
        assert_eq!(fs::read_to_string(folder_b.work.join("marker.txt")).unwrap(), "slot-b\n");
    }

    #[tokio::test]
    async fn shell_build_cache_enforces_readonly_shared_cache_and_cleans_up() {
        if cfg!(target_os = "linux") && !lina_core::wire::landlock::available() {
            return;
        }
        if cfg!(target_os = "macos") && !Path::new("/usr/bin/sandbox-exec").is_file() {
            return;
        }
        struct PathGuard(PathBuf);
        impl Drop for PathGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let base = PathBuf::from(format!("/var/tmp/lina-node-cache-test-{}-{}", std::process::id(), Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();
        let _guard = PathGuard(base.clone());

        let shared = base.join("shared-cache");
        crate::test_support::write(&shared.join("cargo/registry/cache/index.crates.io-1/demo-0.1.0.crate"), b"crate-data");
        crate::test_support::write(&shared.join("cargo/registry/src/index.crates.io-1/demo-0.1.0/src/lib.rs"), b"pub fn demo() {}");
        let shared_index_file = shared.join("cargo/registry/index/index.crates.io-1/.cache/de/mo/demo");
        crate::test_support::write(&shared_index_file, b"old-index");
        crate::test_support::write(&shared.join("cargo/git/db/repo-1/HEAD"), b"ref: refs/heads/main");
        crate::test_support::write(&shared.join("cargo/git/db/repo-1/objects/info/packs"), b"");
        crate::test_support::write(&shared.join("cargo/git/checkouts/repo-1/rev-1/Cargo.toml"), b"[package]\n");
        crate::test_support::write(&shared.join("bun/install/cache/pkg@1.0.0@@@1/package.json"), b"{\"name\":\"pkg\"}");
        crate::test_support::write(&shared.join("rustup/settings.toml"), b"version = \"12\"\n");
        let fake_cargo = shared.join("cargo/bin/fake-cargo");
        let fake_bun = shared.join("bun/bin/fake-bun");
        crate::test_support::write(&fake_cargo, b"#!/bin/sh\necho fake-cargo-ok\n");
        crate::test_support::write(&fake_bun, b"#!/bin/sh\necho fake-bun-ok\n");
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&shared_index_file, fs::Permissions::from_mode(0o444)).unwrap();
            fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&fake_bun, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let node_root = base.join("node");
        let folder = Folder::open(&node_root, Uuid::new_v4()).unwrap();
        fs::create_dir_all(&folder.work).unwrap();
        let owner = Owner::for_run(Uuid::new_v4(), Some(Uuid::new_v4()), Duration::from_secs(600)).unwrap();
        let run_temp = prepare_run_temp(&node_root, &owner).unwrap();
        let cache_cfg = BuildCacheConfig::new(shared.clone());
        let prepared_cache = PreparedBuildCache::prepare(&cache_cfg, &run_temp.tmp).unwrap();
        let cache_run_root = prepared_cache.run_root().to_path_buf();
        let shared_canonical = prepared_cache.shared_root().to_path_buf();

        let shell_tool = lina_core::goals::contract::node_tools::TOOLS
            .iter()
            .find(|t| t.name == SHELL)
            .expect("shell tool registered");
        let script = format!(
            "set -eu\n\
             [ -n \"$CARGO_HOME\" ] && [ -n \"$CARGO_TARGET_DIR\" ] && [ -n \"$BUN_INSTALL_CACHE_DIR\" ] && [ -n \"$RUSTUP_HOME\" ]\n\
             [ \"$(fake-cargo)\" = \"fake-cargo-ok\" ]\n\
             [ \"$(fake-bun)\" = \"fake-bun-ok\" ]\n\
             grep -q 'pub fn demo' \"$CARGO_HOME/registry/src/index.crates.io-1/demo-0.1.0/src/lib.rs\"\n\
             grep -q 'pkg' \"$BUN_INSTALL_CACHE_DIR/pkg@1.0.0@@@1/package.json\"\n\
             printf 'lock' > \"$CARGO_HOME/.package-cache\"\n\
             printf 'obj' > \"$CARGO_TARGET_DIR/out.o\"\n\
             printf 'new' > \"$BUN_INSTALL_CACHE_DIR/new-pkg\"\n\
             grep -q 'refs/heads/main' \"$CARGO_HOME/git/db/repo-1/HEAD\"\n\
             grep -q 'old-index' \"$CARGO_HOME/registry/index/index.crates.io-1/.cache/de/mo/demo\"\n\
             printf 'updated-index' > \"$CARGO_HOME/registry/index/index.crates.io-1/.cache/de/mo/demo\"\n\
             mkdir -p \"$CARGO_HOME/registry/index/index.crates.io-1/.cache/ne/w_\"\n\
             printf 'new-index' > \"$CARGO_HOME/registry/index/index.crates.io-1/.cache/ne/w_/new_crate\"\n\
             mkdir -p \"$CARGO_HOME/git/db/repo-1/objects/pack\" \"$CARGO_HOME/git/db/repo-1/refs/heads\"\n\
             printf 'pack-bytes' > \"$CARGO_HOME/git/db/repo-1/objects/pack/pack-new.pack\"\n\
             printf '0123456789abcdef\\n' > \"$CARGO_HOME/git/db/repo-1/refs/heads/fetched\"\n\
             printf 'ref: refs/heads/fetched' > \"$CARGO_HOME/git/db/repo-1/HEAD\"\n\
             mkdir -p \"$CARGO_HOME/git/checkouts/repo-1/rev-2\"\n\
             printf '[package]\\n' > \"$CARGO_HOME/git/checkouts/repo-1/rev-2/Cargo.toml\"\n\
             if printf 'bad' > '{shared}/cargo/poison' 2>/dev/null; then exit 21; fi\n\
             if printf 'bad' > '{shared}/cargo/git/db/repo-1/poison' 2>/dev/null; then exit 23; fi\n\
             if printf 'bad' > '{shared}/cargo/registry/index/index.crates.io-1/poison' 2>/dev/null; then exit 24; fi\n\
             if printf 'bad' >> \"$CARGO_HOME/registry/src/index.crates.io-1/demo-0.1.0/src/lib.rs\" 2>/dev/null; then exit 22; fi\n\
             printf 'ok\\n' > RESULT.md\n",
            shared = shared_canonical.display(),
        );
        let brief_path = folder.root.join("brief.md");
        fs::write(&brief_path, &script).unwrap();
        let log_from = folder.log.metadata().unwrap().len();

        let mut cmd = held_command(
            Path::new("/bin/sh"),
            shell_tool,
            Mode::Confined,
            &[&placed(&folder.root).unwrap().join("work"), &run_temp.tmp],
            None,
            &[],
        )
        .unwrap();
        if let Some(joined) = prepared_cache.merged_path(env::var_os("PATH").as_deref(), false) {
            cmd.env("PATH", joined);
        }
        cmd.envs(prepared_cache.env_vars())
            .args(shell_tool.args(Mode::Confined, &script, false))
            .current_dir(&folder.work)
            .env("TMPDIR", &run_temp.tmp)
            .env("TEMP", &run_temp.tmp)
            .env("TMP", &run_temp.tmp)
            .process_group(0)
            .stdin(Stdio::from(File::open(&brief_path).unwrap()));

        let (mut child, copy) = spawn_piped(cmd, &[], &folder.log, None).unwrap();
        let group = child_group(&child);
        let code = child.wait().await.ok().and_then(|s| s.code());
        let process = Process {
            child,
            group,
            log_from,
            copy: Some(copy),
            events: false,
            read: Arc::default(),
            slot: None,
            mac_slot: None,
            build_cache: Some(prepared_cache),
        };
        let mut report = ended(&folder, process, Ending::Exit(code), &[]).await.unwrap();
        report.result = match run_result(&folder, &[]) {
            Ok(result) => result,
            Err(leak) => panic!("unexpected leak: {} in {}", leak.item, leak.file),
        };

        let log = fs::read_to_string(folder.root.join(LOG)).unwrap();
        assert_eq!(report.exit_code, Some(0), "log: {log}");
        assert_eq!(report.result.as_deref(), Some("ok\n"));
        assert!(!cache_run_root.exists(), "per-run cache directory must be removed on exit");
        assert!(!shared_canonical.join("cargo/poison").exists());
        assert_eq!(
            fs::read_to_string(shared_canonical.join("cargo/registry/src/index.crates.io-1/demo-0.1.0/src/lib.rs")).unwrap(),
            "pub fn demo() {}"
        );
        assert_eq!(
            fs::read_to_string(shared_canonical.join("cargo/registry/index/index.crates.io-1/.cache/de/mo/demo")).unwrap(),
            "old-index"
        );
        assert!(!shared_canonical.join("cargo/registry/index/index.crates.io-1/.cache/ne/w_/new_crate").exists());
        assert!(!shared_canonical.join("cargo/registry/index/index.crates.io-1/poison").exists());
        assert_eq!(
            fs::read_to_string(shared_canonical.join("cargo/git/db/repo-1/HEAD")).unwrap(),
            "ref: refs/heads/main"
        );
        assert!(!shared_canonical.join("cargo/git/db/repo-1/refs/heads/fetched").exists());
        assert!(!shared_canonical.join("cargo/git/db/repo-1/poison").exists());
        assert!(!shared_canonical.join("cargo/git/checkouts/repo-1/rev-2").exists());

        let sweep = slot::sweep_once_with_active(&node_root, None, &|_| false, slot::unix_now());
        assert!(sweep.errors.is_empty(), "{:?}", sweep.errors);
        assert!(!run_temp.root.exists(), "whole-device sweep must remove runs/<run_id>");
    }

    fn cache_test_supported(required: bool, missing_sandbox: Option<&str>) -> bool {
        if let Some(missing) = missing_sandbox {
            assert!(!required, "LINA_REQUIRE_BUN requires {missing} for confined cache tests");
            writeln!(io::stderr(), "Cache test skipped: {missing} unavailable").unwrap();
            return false;
        }
        true
    }

    #[test]
    #[should_panic(expected = "LINA_REQUIRE_BUN requires Landlock")]
    fn required_cache_test_rejects_missing_sandbox() {
        cache_test_supported(true, Some("Landlock"));
    }

    #[tokio::test]
    async fn shell_build_cache_reuses_real_cargo_and_bun_offline_and_concurrently() {
        use std::collections::BTreeMap;
        use axum::Router;
        use axum::http::{StatusCode, Uri, header};
        use axum::response::IntoResponse;
        use base64::Engine as _;
        use sha2::{Digest as _, Sha256, Sha512};

        let required = env::var_os("LINA_REQUIRE_BUN").is_some();
        let missing_sandbox = match env::consts::OS {
            "linux" if !lina_core::wire::landlock::available() => Some("Landlock"),
            "macos" if !Path::new("/usr/bin/sandbox-exec").is_file() => Some("sandbox-exec"),
            "linux" | "macos" => None,
            _ => Some("a supported platform"),
        };
        if !cache_test_supported(required, missing_sandbox) {
            return;
        }

        struct PathGuard(PathBuf);
        impl Drop for PathGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        #[derive(Debug, PartialEq, Eq)]
        enum CacheEntry {
            Dir,
            File(Vec<u8>),
            Symlink(PathBuf),
        }

        fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, CacheEntry> {
            fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, CacheEntry>) {
                let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
                entries.sort_by_key(|e| e.file_name());
                for entry in entries {
                    let path = entry.path();
                    let rel = path.strip_prefix(base).unwrap().to_path_buf();
                    let meta = fs::symlink_metadata(&path).unwrap();
                    if meta.file_type().is_symlink() {
                        out.insert(rel, CacheEntry::Symlink(fs::read_link(&path).unwrap()));
                    } else if meta.is_dir() {
                        out.insert(rel, CacheEntry::Dir);
                        walk(base, &path, out);
                    } else {
                        out.insert(rel, CacheEntry::File(fs::read(&path).unwrap()));
                    }
                }
            }
            let mut out = BTreeMap::new();
            walk(root, root, &mut out);
            out
        }

        fn sha1_hex(data: &[u8]) -> String {
            let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
            let bit_len = (data.len() as u64) * 8;
            let mut msg = data.to_vec();
            msg.push(0x80);
            while msg.len() % 64 != 56 {
                msg.push(0);
            }
            msg.extend_from_slice(&bit_len.to_be_bytes());
            for chunk in msg.as_chunks::<64>().0 {
                let mut w = [0u32; 80];
                for i in 0..16 {
                    w[i] = u32::from_be_bytes(chunk[i * 4..(i + 1) * 4].try_into().unwrap());
                }
                for i in 16..80 {
                    w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
                }
                let [mut a, mut b, mut c, mut d, mut e] = h;
                for (i, &wi) in w.iter().enumerate() {
                    let (f, k) = match i {
                        0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                        20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                        40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                        _ => (b ^ c ^ d, 0xCA62C1D6u32),
                    };
                    let temp = a
                        .rotate_left(5)
                        .wrapping_add(f)
                        .wrapping_add(e)
                        .wrapping_add(k)
                        .wrapping_add(wi);
                    e = d;
                    d = c;
                    c = b.rotate_left(30);
                    b = a;
                    a = temp;
                }
                h[0] = h[0].wrapping_add(a);
                h[1] = h[1].wrapping_add(b);
                h[2] = h[2].wrapping_add(c);
                h[3] = h[3].wrapping_add(d);
                h[4] = h[4].wrapping_add(e);
            }
            let mut digest = [0u8; 20];
            for (i, word) in h.iter().enumerate() {
                digest[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
            }
            base16ct::lower::encode_string(&digest)
        }

        fn tar_gz(parent: &Path, entry: &str, dest: &Path) -> Vec<u8> {
            let status = std::process::Command::new("tar")
                .env("COPYFILE_DISABLE", "1")
                .args(["-czf"])
                .arg(dest)
                .arg("-C")
                .arg(parent)
                .arg(entry)
                .status()
                .expect("run tar");
            assert!(status.success(), "tar failed with {status}");
            fs::read(dest).unwrap()
        }

        fn copy_template(src: &Path, dst: &Path) {
            for entry in fs::read_dir(src).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name();
                if name == "target" || name == "node_modules" {
                    continue;
                }
                let src_path = entry.path();
                let dst_path = dst.join(name);
                if src_path.is_dir() {
                    fs::create_dir_all(&dst_path).unwrap();
                    copy_template(&src_path, &dst_path);
                } else {
                    fs::copy(&src_path, &dst_path).unwrap();
                }
            }
        }

        fn resolve_bun_binary() -> Option<PathBuf> {
            if let Ok(out) = std::process::Command::new("bun").arg("--version").output()
                && out.status.success()
            {
                return Some(PathBuf::from("bun"));
            }
            if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
                let candidate = home.join(".bun/bin/bun");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            None
        }

        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");

        let cargo_bin = env::var_os("CARGO")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("cargo"));
        let cargo_ver = std::process::Command::new(&cargo_bin)
            .arg("--version")
            .output()
            .expect("run cargo --version");
        assert!(cargo_ver.status.success(), "cargo --version failed");
        let bun_bin = resolve_bun_binary();
        if required {
            assert!(bun_bin.is_some(), "LINA_REQUIRE_BUN set but `bun` was not found");
        }
        if let Some(ref bun) = bun_bin {
            let bun_ver = std::process::Command::new(bun)
                .arg("--version")
                .output()
                .expect("run bun --version");
            assert!(bun_ver.status.success(), "bun --version failed");
        }

        let base = PathBuf::from(format!(
            "/var/tmp/lina-node-real-cache-{}-{}",
            std::process::id(),
            Uuid::new_v4()
        ));
        fs::create_dir_all(&base).unwrap();
        let guard = PathGuard(base.clone());

        // Build pinned Cargo crate archive.
        let stage = base.join("stage");
        let crate_dir = stage.join("cargo/tiny-dep-0.1.0");
        crate::test_support::write(
            &crate_dir.join("Cargo.toml"),
            b"[package]\nname = \"tiny-dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        crate::test_support::write(
            &crate_dir.join("src/lib.rs"),
            b"pub fn answer() -> u32 {\n    42\n}\n",
        );
        let crate_bytes = tar_gz(
            &stage.join("cargo"),
            "tiny-dep-0.1.0",
            &stage.join("tiny-dep-0.1.0.crate"),
        );
        let crate_sha256 = base16ct::lower::encode_string(&Sha256::digest(&crate_bytes));

        // Build pinned unscoped and scoped Bun package tarballs.
        let unscoped_dir = stage.join("bun-unscoped/package");
        crate::test_support::write(
            &unscoped_dir.join("package.json"),
            b"{\"name\":\"tiny-bun-pkg\",\"version\":\"1.0.0\",\"main\":\"index.js\"}\n",
        );
        crate::test_support::write(
            &unscoped_dir.join("index.js"),
            b"module.exports = { value: 42 };\n",
        );
        let unscoped_tgz = tar_gz(
            &stage.join("bun-unscoped"),
            "package",
            &stage.join("tiny-bun-pkg-1.0.0.tgz"),
        );
        let unscoped_sha1 = sha1_hex(&unscoped_tgz);
        let unscoped_sri = format!(
            "sha512-{}",
            base64::engine::general_purpose::STANDARD.encode(Sha512::digest(&unscoped_tgz))
        );

        let scoped_dir = stage.join("bun-scoped/package");
        crate::test_support::write(
            &scoped_dir.join("package.json"),
            b"{\"name\":\"@tiny/scoped-pkg\",\"version\":\"1.0.0\",\"main\":\"index.js\"}\n",
        );
        crate::test_support::write(
            &scoped_dir.join("index.js"),
            b"module.exports = { label: \"scoped\" };\n",
        );
        let scoped_tgz = tar_gz(
            &stage.join("bun-scoped"),
            "package",
            &stage.join("scoped-pkg-1.0.0.tgz"),
        );
        let scoped_sha1 = sha1_hex(&scoped_tgz);
        let scoped_sri = format!(
            "sha512-{}",
            base64::engine::general_purpose::STANDARD.encode(Sha512::digest(&scoped_tgz))
        );

        // Start ephemeral local HTTP registries used ONLY during seeding.
        let cargo_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cargo_port = cargo_listener.local_addr().unwrap().port();
        let (cargo_shutdown_tx, cargo_shutdown_rx) = oneshot::channel::<()>();
        let cargo_config_json = format!(
            "{{\"dl\":\"http://127.0.0.1:{cargo_port}/crates/{{crate}}/{{version}}/download\"}}"
        );
        let cargo_index_line = format!(
            "{{\"name\":\"tiny-dep\",\"vers\":\"0.1.0\",\"deps\":[],\"cksum\":\"{crate_sha256}\",\"features\":{{}},\"yanked\":false}}\n"
        );
        let cargo_app = Router::new().fallback({
            let crate_bytes = Arc::new(crate_bytes);
            move |uri: Uri| {
                let cargo_config_json = cargo_config_json.clone();
                let cargo_index_line = cargo_index_line.clone();
                let crate_bytes = Arc::clone(&crate_bytes);
                async move {
                    match uri.path() {
                        "/config.json" => (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            cargo_config_json.into_bytes(),
                        )
                            .into_response(),
                        "/ti/ny/tiny-dep" => (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "text/plain")],
                            cargo_index_line.into_bytes(),
                        )
                            .into_response(),
                        "/crates/tiny-dep/0.1.0/download" => (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/octet-stream")],
                            (*crate_bytes).clone(),
                        )
                            .into_response(),
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }
        });
        let cargo_server = tokio::spawn(async move {
            let _ = axum::serve(cargo_listener, cargo_app)
                .with_graceful_shutdown(async {
                    let _ = cargo_shutdown_rx.await;
                })
                .await;
        });

        let bun_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bun_port = bun_listener.local_addr().unwrap().port();
        let (bun_shutdown_tx, bun_shutdown_rx) = oneshot::channel::<()>();
        let unscoped_meta = json!({
            "name": "tiny-bun-pkg",
            "dist-tags": { "latest": "1.0.0" },
            "versions": {
                "1.0.0": {
                    "name": "tiny-bun-pkg",
                    "version": "1.0.0",
                    "main": "index.js",
                    "dist": {
                        "tarball": format!("http://127.0.0.1:{bun_port}/tiny-bun-pkg/-/tiny-bun-pkg-1.0.0.tgz"),
                        "shasum": unscoped_sha1,
                        "integrity": unscoped_sri,
                    }
                }
            }
        })
        .to_string();
        let scoped_meta = json!({
            "name": "@tiny/scoped-pkg",
            "dist-tags": { "latest": "1.0.0" },
            "versions": {
                "1.0.0": {
                    "name": "@tiny/scoped-pkg",
                    "version": "1.0.0",
                    "main": "index.js",
                    "dist": {
                        "tarball": format!("http://127.0.0.1:{bun_port}/@tiny/scoped-pkg/-/scoped-pkg-1.0.0.tgz"),
                        "shasum": scoped_sha1,
                        "integrity": scoped_sri,
                    }
                }
            }
        })
        .to_string();
        let bun_app = Router::new().fallback({
            let unscoped_tgz = Arc::new(unscoped_tgz);
            let scoped_tgz = Arc::new(scoped_tgz);
            move |uri: Uri| {
                let unscoped_meta = unscoped_meta.clone();
                let scoped_meta = scoped_meta.clone();
                let unscoped_tgz = Arc::clone(&unscoped_tgz);
                let scoped_tgz = Arc::clone(&scoped_tgz);
                async move {
                    match uri.path() {
                        "/tiny-bun-pkg" => (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            unscoped_meta.into_bytes(),
                        )
                            .into_response(),
                        "/tiny-bun-pkg/-/tiny-bun-pkg-1.0.0.tgz" => (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/octet-stream")],
                            (*unscoped_tgz).clone(),
                        )
                            .into_response(),
                        "/@tiny%2fscoped-pkg" | "/@tiny%2Fscoped-pkg" | "/@tiny/scoped-pkg" => (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            scoped_meta.into_bytes(),
                        )
                            .into_response(),
                        "/@tiny/scoped-pkg/-/scoped-pkg-1.0.0.tgz" => (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/octet-stream")],
                            (*scoped_tgz).clone(),
                        )
                            .into_response(),
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }
        });
        let bun_server = tokio::spawn(async move {
            let _ = axum::serve(bun_listener, bun_app)
                .with_graceful_shutdown(async {
                    let _ = bun_shutdown_rx.await;
                })
                .await;
        });

        // Seed shared build cache using real Cargo and Bun against the local registries.
        let shared = base.join("shared-cache");
        let shared_cargo = shared.join("cargo");
        let shared_bun = shared.join("bun/install/cache");
        fs::create_dir_all(&shared_cargo).unwrap();
        fs::create_dir_all(&shared_bun).unwrap();

        let seed_work = base.join("seed-work");
        crate::test_support::write(
            &seed_work.join("Cargo.toml"),
            b"[package]\nname = \"cache-probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ntiny-dep = { version = \"=0.1.0\", registry = \"local-seed\" }\n",
        );
        crate::test_support::write(
            &seed_work.join(".cargo/config.toml"),
            format!("[registries.local-seed]\nindex = \"sparse+http://127.0.0.1:{cargo_port}/\"\n")
                .as_bytes(),
        );
        crate::test_support::write(
            &seed_work.join("src/lib.rs"),
            b"pub fn probe() -> u32 {\n    tiny_dep::answer()\n}\n",
        );
        crate::test_support::write(
            &seed_work.join("package.json"),
            b"{\"name\":\"cache-probe-js\",\"version\":\"1.0.0\",\"private\":true,\"dependencies\":{\"tiny-bun-pkg\":\"1.0.0\",\"@tiny/scoped-pkg\":\"1.0.0\"}}\n",
        );
        crate::test_support::write(
            &seed_work.join("bunfig.toml"),
            format!("[install]\nregistry = \"http://127.0.0.1:{bun_port}\"\n").as_bytes(),
        );
        crate::test_support::write(
            &seed_work.join("check.js"),
            b"const u = require(\"tiny-bun-pkg\");\nconst s = require(\"@tiny/scoped-pkg\");\nif (u.value !== 42 || s.label !== \"scoped\") { process.exit(1); }\nconsole.log(\"bun-probe-ok\");\n",
        );

        let seed_target = base.join("seed-target");
        let seed_cargo_out = Command::new(&cargo_bin)
            .arg("check")
            .current_dir(&seed_work)
            .env("CARGO_HOME", &shared_cargo)
            .env("CARGO_TARGET_DIR", &seed_target)
            .output()
            .await
            .expect("seed cargo check");
        assert!(
            seed_cargo_out.status.success(),
            "seed cargo check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&seed_cargo_out.stdout),
            String::from_utf8_lossy(&seed_cargo_out.stderr),
        );
        assert!(seed_work.join("Cargo.lock").is_file());

        let seed_home = base.join("seed-home");
        fs::create_dir_all(&seed_home).unwrap();
        if let Some(ref bun) = bun_bin {
            let seed_bun_out = Command::new(bun)
                .arg("install")
                .current_dir(&seed_work)
                .env("BUN_INSTALL_CACHE_DIR", &shared_bun)
                .env("HOME", &seed_home)
                .output()
                .await
                .expect("seed bun install");
            assert!(
                seed_bun_out.status.success(),
                "seed bun install failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&seed_bun_out.stdout),
                String::from_utf8_lossy(&seed_bun_out.stderr),
            );
            assert!(
                seed_work.join("bun.lock").is_file() || seed_work.join("bun.lockb").is_file(),
                "bun install did not create a lockfile"
            );
        }

        // Shut down both local registries so any download attempt fails deterministically.
        let _ = cargo_shutdown_tx.send(());
        let _ = bun_shutdown_tx.send(());
        cargo_server.await.unwrap();
        bun_server.await.unwrap();

        let shared_canonical = fs::canonicalize(&shared).unwrap();
        let before_snapshot = snapshot_tree(&shared_canonical);
        assert!(
            before_snapshot.len() > 4,
            "seeded shared cache must contain package entries"
        );

        let node_root = base.join("node");
        let shell_tool = lina_core::goals::contract::node_tools::TOOLS
            .iter()
            .find(|t| t.name == SHELL)
            .expect("shell tool registered");

        let fresh = || Folder::open(&node_root, Uuid::new_v4()).unwrap();
        let run_confined_shell = |folder: Folder, cache_cfg: BuildCacheConfig, script: String| {
            let node_root = node_root.clone();
            let template = seed_work.clone();
            async move {
                fs::create_dir_all(&folder.work).unwrap();
                copy_template(&template, &folder.work);
                let owner =
                    Owner::for_run(Uuid::new_v4(), Some(Uuid::new_v4()), Duration::from_secs(600))
                        .unwrap();
                let run_temp = prepare_run_temp(&node_root, &owner).unwrap();
                let prepared_cache = PreparedBuildCache::prepare(&cache_cfg, &run_temp.tmp).unwrap();
                let cache_run_root = prepared_cache.run_root().to_path_buf();
                let brief_path = folder.root.join("brief.md");
                fs::write(&brief_path, &script).unwrap();
                let log_from = folder.log.metadata().unwrap().len();

                let mut cmd = held_command(
                    Path::new("/bin/sh"),
                    shell_tool,
                    Mode::Confined,
                    &[&placed(&folder.root).unwrap().join("work"), &run_temp.tmp],
                    None,
                    &[],
                )
                .unwrap();
                if let Some(joined) = prepared_cache.merged_path(env::var_os("PATH").as_deref(), true)
                {
                    cmd.env("PATH", joined);
                }
                cmd.envs(prepared_cache.env_vars())
                    .args(shell_tool.args(Mode::Confined, &script, false))
                    .current_dir(&folder.work)
                    .env("TMPDIR", &run_temp.tmp)
                    .env("TEMP", &run_temp.tmp)
                    .env("TMP", &run_temp.tmp)
                    .process_group(0)
                    .stdin(Stdio::from(File::open(&brief_path).unwrap()));

                let (mut child, copy) = spawn_piped(cmd, &[], &folder.log, None).unwrap();
                let group = child_group(&child);
                let code = child.wait().await.ok().and_then(|s| s.code());
                let process = Process {
                    child,
                    group,
                    log_from,
                    copy: Some(copy),
                    events: false,
                    read: Arc::default(),
                    slot: None,
                    mac_slot: None,
                    build_cache: Some(prepared_cache),
                };
                let mut report = ended(&folder, process, Ending::Exit(code), &[])
                    .await
                    .unwrap();
                report.result = match run_result(&folder, &[]) {
                    Ok(result) => result,
                    Err(leak) => panic!("unexpected leak: {} in {}", leak.item, leak.file),
                };
                let log = fs::read_to_string(folder.root.join(LOG)).unwrap();
                assert!(
                    !cache_run_root.exists(),
                    "per-run cache directory {} must be removed on exit",
                    cache_run_root.display()
                );
                (folder.work, run_temp.root, report, log)
            }
        };

        // 1. Empty-cache control: both Cargo and Bun must fail offline without seeded entries.
        let empty_cache = base.join("empty-cache");
        fs::create_dir_all(empty_cache.join("cargo")).unwrap();
        fs::create_dir_all(empty_cache.join("bun/install/cache")).unwrap();
        let empty_cfg = BuildCacheConfig::new(empty_cache);

        let (_, empty_cargo_run, empty_cargo_report, empty_cargo_log) = run_confined_shell(
            fresh(), empty_cfg.clone(),
            "set -eu\ncargo check --offline --locked\n".to_owned(),
        )
        .await;
        assert_eq!(
            empty_cargo_report.exit_code,
            Some(101),
            "empty cache must fail offline cargo check; log:\n{empty_cargo_log}"
        );

        let has_bun = bun_bin.is_some();
        let empty_bun_run = if has_bun {
            let (_, run_dir, empty_bun_report, empty_bun_log) = run_confined_shell(
                fresh(), empty_cfg,
                "set -eu\nbun install --offline --frozen-lockfile\n".to_owned(),
            )
            .await;
            assert_eq!(
                empty_bun_report.exit_code,
                Some(1),
                "empty cache must fail offline bun install; log:\n{empty_bun_log}"
            );
            Some(run_dir)
        } else {
            None
        };

        let sweep_empty =
            slot::sweep_once_with_active(&node_root, None, &|_| false, slot::unix_now());
        assert!(sweep_empty.errors.is_empty(), "{:?}", sweep_empty.errors);
        assert!(!empty_cargo_run.exists());
        if let Some(run_dir) = empty_bun_run {
            assert!(!run_dir.exists());
        }

        // 2. Warm cache: 2 fresh working directories succeed offline with real Cargo (and Bun when installed).
        let warm_cfg = BuildCacheConfig::new(shared.clone());
        let warm_script = |tag: &str, peer: Option<&Folder>| {
            let rendezvous = |tool: &str| peer.map_or_else(String::new, |other| {
                format!(
                    ": > {tool}.ready\n\
                     tries=300\n\
                     while [ ! -f '{}/{tool}.ready' ]; do\n\
                         tries=$((tries - 1))\n\
                         [ $tries -gt 0 ] || exit 124\n\
                         sleep 0.05\n\
                     done\n",
                    other.work.display()
                )
            });
            let cargo = rendezvous("cargo");
            if has_bun {
                let bun = rendezvous("bun");
                format!(
                    "set -eu\n\
                     {cargo}cargo check --offline --locked\n\
                     {bun}bun install --offline --frozen-lockfile\n\
                     bun check.js\n\
                     printf '{tag}\\n' > RESULT.md\n"
                )
            } else {
                format!(
                    "set -eu\n\
                     {cargo}cargo check --offline --locked\n\
                     printf '{tag}\\n' > RESULT.md\n"
                )
            }
        };

        let (work_1, run_1, report_1, log_1) =
            run_confined_shell(fresh(), warm_cfg.clone(), warm_script("warm-1", None)).await;
        assert_eq!(report_1.exit_code, Some(0), "warm run 1 failed:\n{log_1}");
        assert_eq!(report_1.result.as_deref(), Some("warm-1\n"));
        if has_bun {
            assert!(log_1.contains("bun-probe-ok"), "warm run 1 log:\n{log_1}");
        }

        let (work_2, run_2, report_2, log_2) =
            run_confined_shell(fresh(), warm_cfg.clone(), warm_script("warm-2", None)).await;
        assert_ne!(work_1, work_2);
        assert_eq!(report_2.exit_code, Some(0), "warm run 2 failed:\n{log_2}");
        assert_eq!(report_2.result.as_deref(), Some("warm-2\n"));
        if has_bun {
            assert!(log_2.contains("bun-probe-ok"), "warm run 2 log:\n{log_2}");
        }

        let sweep_seq =
            slot::sweep_once_with_active(&node_root, None, &|_| false, slot::unix_now());
        assert!(sweep_seq.errors.is_empty(), "{:?}", sweep_seq.errors);
        assert!(!run_1.exists(), "sweep must remove warm run 1 temp tree");
        assert!(!run_2.exists(), "sweep must remove warm run 2 temp tree");

        // 3. Two concurrent overlapping real runs on the same node finish within the deadline.
        let ((work_a, run_a, report_a, log_a), (work_b, run_b, report_b, log_b)) =
            tokio::time::timeout(Duration::from_secs(90), async {
                let (a, b) = (fresh(), fresh());
                let script_a = warm_script("concurrent-a", Some(&b));
                let script_b = warm_script("concurrent-b", Some(&a));
                tokio::join!(
                    run_confined_shell(a, warm_cfg.clone(), script_a),
                    run_confined_shell(b, warm_cfg.clone(), script_b),
                )
            })
            .await
            .expect("concurrent real Cargo and Bun runs timed out");

        assert_ne!(work_a, work_b);
        assert_eq!(report_a.exit_code, Some(0), "concurrent run A failed:\n{log_a}");
        assert_eq!(report_b.exit_code, Some(0), "concurrent run B failed:\n{log_b}");
        assert_eq!(report_a.result.as_deref(), Some("concurrent-a\n"));
        assert_eq!(report_b.result.as_deref(), Some("concurrent-b\n"));
        if has_bun {
            assert!(log_a.contains("bun-probe-ok"), "concurrent run A log:\n{log_a}");
            assert!(log_b.contains("bun-probe-ok"), "concurrent run B log:\n{log_b}");
        }

        let sweep_conc =
            slot::sweep_once_with_active(&node_root, None, &|_| false, slot::unix_now());
        assert!(sweep_conc.errors.is_empty(), "{:?}", sweep_conc.errors);
        assert!(!run_a.exists(), "sweep must remove concurrent run A temp tree");
        assert!(!run_b.exists(), "sweep must remove concurrent run B temp tree");
        let runs_dir = node_root.join("runs");
        if runs_dir.exists() {
            assert_eq!(
                fs::read_dir(&runs_dir).unwrap().count(),
                0,
                "runs/ must have zero leftover directories after sweep"
            );
        }

        // 4. Shared cache tree must be byte-for-byte identical before and after all runs.
        let after_snapshot = snapshot_tree(&shared_canonical);
        assert_eq!(
            after_snapshot, before_snapshot,
            "shared build cache files must remain completely immutable"
        );
        drop(guard);
        assert!(!base.try_exists().unwrap());
        let tools = if has_bun { "Cargo + Bun" } else { "Cargo only" };
        // Keep the coverage visible even when the test harness captures successful output.
        writeln!(io::stderr(),
            "{tools}: offline empty cache failed, two fresh warm runs passed, \
             two jobs rendezvoused before each tool and passed within 90s, \
             shared cache unchanged, temporary trees removed"
        ).unwrap();
    }

    #[tokio::test]
    async fn a_first_clone_retry_respects_stop_lost_claim_and_ends_after_limit() {
        use axum::{Json, Router, extract::Path as AxumPath, http::StatusCode, routing::{get, post}};
        use std::collections::VecDeque;
        use std::sync::atomic::{AtomicUsize, Ordering};

        fn make_bare_repo(dir: &Path) -> PathBuf {
            let (seed, bare) = (dir.join("seed"), dir.join("area.git"));
            fs::create_dir_all(&seed).unwrap();
            fs::write(seed.join("a.md"), "one\n").unwrap();
            for args in [
                &["init", "-q", "-b", "main"][..],
                &["add", "."],
                &["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "one"],
            ] {
                assert!(std::process::Command::new("git").args(args).current_dir(&seed).status().unwrap().success());
            }
            assert!(
                std::process::Command::new("git")
                    .args(["clone", "-q", "--bare", "seed", "area.git"])
                    .current_dir(dir)
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(
                std::process::Command::new("git")
                    .arg("update-server-info")
                    .current_dir(&bare)
                    .status()
                    .unwrap()
                    .success()
            );
            bare
        }

        async fn run_case(
            tag: &str,
            statuses: Vec<u16>,
            accept_start: bool,
            repo_override: Option<&str>,
            stop_during_wait: bool,
        ) -> (bool, usize, Vec<String>, bool, Vec<Duration>, String) {
            let temp = TempDir::new(tag);
            let bare = make_bare_repo(temp.path());
            let node_root = temp.path().join("node");
            fs::create_dir_all(&node_root).unwrap();
            let tool = lina_core::goals::contract::node_tools::TOOLS
                .iter()
                .find(|t| t.name == SHELL)
                .unwrap();
            let (run, claim, task, goal) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            let marker = node_root.join("tasks").join(task.to_string()).join("work/ran.txt");
            let repo = repo_override.unwrap_or("area");
            let setup = lina_core::goals::contract::runtime::setup(
                Some(SHELL),
                Some(repo),
                Some("main"),
                None,
                None,
            );
            let given: Given = serde_json::from_value(json!({
                "run": run, "claim": claim, "task": task, "goal": goal,
                "tool": SHELL, "brief": "echo ok > ran.txt",
                "repo": repo,
                "repo_from_core": repo_override.is_none(),
                "base": "main",
                "setup": setup,
            }))
            .unwrap();
            let delivery = json!({
                "run": run, "claim": claim, "task": task, "goal": goal,
                "tool": SHELL, "brief": "echo ok > ran.txt",
                "repo": repo,
                "base": "main",
                "setup": setup,
            });
            let queue = Arc::new(Mutex::new(VecDeque::from(statuses)));
            let hits = Arc::new(AtomicUsize::new(0));
            let events = Arc::new(Mutex::new(Vec::<String>::new()));

            let (q_srv, h_srv, bare_srv) = (
                Arc::clone(&queue),
                Arc::clone(&hits),
                bare.clone(),
            );
            let ev_srv = Arc::clone(&events);
            let router = Router::new()
                .route(
                    "/api/lina/node/runs/{run}/repository/{*rest}",
                    get(move |AxumPath((_, rest)): AxumPath<(Uuid, String)>| {
                        let q = Arc::clone(&q_srv);
                        let h = Arc::clone(&h_srv);
                        let bare = bare_srv.clone();
                        async move {
                            if rest == "info/refs" {
                                h.fetch_add(1, Ordering::SeqCst);
                                if let Some(code) = q.lock().unwrap().pop_front() {
                                    return (
                                        StatusCode::from_u16(code).unwrap(),
                                        Vec::<u8>::new(),
                                    );
                                }
                            }
                            match fs::read(bare.join(rest)) {
                                Ok(bytes) => (StatusCode::OK, bytes),
                                Err(_) => (StatusCode::NOT_FOUND, Vec::new()),
                            }
                        }
                    }),
                )
                .route(
                    "/api/lina/node/poll",
                    post(move |Json(body): Json<Value>| {
                        let ev = Arc::clone(&ev_srv);
                        let delivery = delivery.clone();
                        async move {
                            let mut run_reply = Value::Null;
                            if body.get("checkout_failed").is_some() {
                                ev.lock().unwrap().push("checkout_failed".into());
                            } else if body.get("release").is_some() {
                                ev.lock().unwrap().push("release".into());
                            } else if body.get("start").is_some() {
                                ev.lock().unwrap().push("start".into());
                                if accept_start {
                                    run_reply = delivery;
                                }
                            }
                            Json(json!({
                                "stop": [], "notes": [], "lease": 90.0,
                                "protected": "unknown", "prepare": null, "run": run_reply,
                            }))
                        }
                    }),
                );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let core = Core::new(&format!("http://{}", listener.local_addr().unwrap()), "tok".into()).unwrap();
            let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

            let no_room = Mutex::new(None);
            let (accepted, led, (_notes, noted)) = (OnceLock::new(), OnceLock::new(), mpsc::unbounded_channel());
            let ties = Ties {
                no_room: &no_room, warm: None, accepted: &accepted, led: &led, notes: noted,
                gpu: None, container: None, mac_account: None, build_cache: None, browser_host: None,
            };
            let (stop_tx, mut stop_rx) = oneshot::channel();
            let limits = Limits { push_every: Duration::from_secs(600), wall: Duration::from_secs(90), disk: 1 << 30 };
            let chosen = Some((tool, PathBuf::from("/bin/sh"), Mode::Confined));
            let waits = Arc::new(Mutex::new(Vec::<Duration>::new()));
            let waits_log = Arc::clone(&waits);
            let (entered_tx, entered_rx) = oneshot::channel::<()>();
            let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
            let entered_wait = Arc::clone(&entered_tx);
            let wait = move |d: Duration| {
                waits_log.lock().unwrap().push(d);
                let tx = entered_wait.lock().unwrap().take();
                async move {
                    if stop_during_wait {
                        if let Some(tx) = tx {
                            let _ = tx.send(());
                        }
                        future::pending::<()>().await;
                    }
                }
            };
            let pending = if stop_during_wait {
                let mut fut = std::pin::pin!(drive_with(&core, &node_root, given, chosen, limits, ties, &mut stop_rx, wait));
                let mut entered_rx = std::pin::pin!(entered_rx);
                let first = tokio::select! {
                    res = &mut fut => Some(res),
                    _ = &mut entered_rx => None,
                };
                match first {
                    Some(res) => res,
                    None => {
                        let _ = stop_tx.send(());
                        fut.await
                    }
                }
            } else {
                drive_with(&core, &node_root, given, chosen, limits, ties, &mut stop_rx, wait).await
            };
            serving.abort();
            let log = fs::read_to_string(node_root.join("tasks").join(task.to_string()).join(LOG))
                .unwrap_or_default();
            (
                pending.is_some(),
                hits.load(Ordering::SeqCst),
                events.lock().unwrap().clone(),
                marker.exists(),
                waits.lock().unwrap().clone(),
                log,
            )
        }

        // a) Transient 503 once -> retries, accepts, starts the tool.
        // hits: 503 clone + 200 clone + 200 ls-remote (set-up) + 200 ls-remote (end-of-run push) = 4.
        let (ok, hits, ev, ran, waits, log) = run_case("retry-ok", vec![503], true, None, false).await;
        assert!(ok && ran, "hits={hits} ev={ev:?} ran={ran} log={log}");
        assert_eq!(hits, 4);
        assert_eq!(ev, vec!["start"]);
        assert_eq!(waits, vec![PAUSE]);

        // b) Permanent 503 -> 3 tries, then checkout_failed without starting tool.
        let (ok, hits, ev, ran, waits, log) = run_case("retry-perm", vec![503, 503, 503, 503], true, None, false).await;
        assert!(!ok && !ran, "hits={hits} ev={ev:?} ran={ran} log={log}");
        assert_eq!(hits, 3);
        assert_eq!(ev, vec!["checkout_failed"]);
        assert_eq!(waits, vec![PAUSE, PAUSE * 2]);

        // c) Refused address, 404, 401 -> no retry, immediate checkout_failed.
        for (tag, statuses, repo, want_hits) in [
            ("retry-signin-url", vec![], Some("https://u:p@example.invalid/repo.git"), 0),
            ("retry-404", vec![404, 404, 404], None, 1),
            ("retry-401", vec![401, 401, 401], None, 1),
        ] {
            let (ok, hits, ev, ran, waits, log) = run_case(tag, statuses, true, repo, false).await;
            assert!(!ok && !ran, "{tag}: hits={hits} ev={ev:?} log={log}");
            assert_eq!(hits, want_hits, "{tag}: log={log}");
            assert_eq!(ev, vec!["checkout_failed"], "{tag}: log={log}");
            assert!(waits.is_empty(), "{tag}: log={log}");
        }

        // d) Stop during retry wait -> no second clone, no accept, tool does not start.
        let (ok, hits, ev, ran, waits, log) = run_case("retry-stop", vec![503, 200], true, None, true).await;
        assert!(!ok && !ran, "hits={hits} ev={ev:?} ran={ran} log={log}");
        assert_eq!(hits, 1);
        assert_eq!(waits, vec![PAUSE]);
        assert!(ev.is_empty(), "stopped run must not send events: {ev:?} log={log}");

        // e) Lost claim after retry -> start rejected, tool does not start.
        // hits: 503 clone + 200 clone + 200 ls-remote = 3.
        let (ok, hits, ev, ran, waits, log) = run_case("retry-lost", vec![503], false, None, false).await;
        assert!(!ok && !ran, "hits={hits} ev={ev:?} ran={ran} log={log}");
        assert_eq!(hits, 3);
        assert_eq!(ev, vec!["start", "release"]);
        assert_eq!(waits, vec![PAUSE]);
    }
}
