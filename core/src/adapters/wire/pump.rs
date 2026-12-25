//! Engine process I/O loop: starts the engine in its own process group, streams framed lines to/from [`Session`],
//! and kills and reaps the entire process tree when the session or core shuts down ([`end_engines`]).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::future;
use std::io::{self, Read as _};
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWriteExt as _, BufReader,
};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::signal::unix::{Signal as UnixSignal, SignalKind, signal};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{self, Instant};

use super::frame::{
    self, BackgroundItem, FRAME_LIMIT, FromEngine, Hold, Open, Verdict, When, Words,
};
use super::landlock;
use super::session::{Act, End, Event, Session, Timer};
use crate::panics;
use crate::permissions::redact;
use crate::process::kill_trees;

/// Cap drain after engine exit because orphaned descendants may keep stdout/stderr pipes open indefinitely.
const DRAIN: Duration = Duration::from_secs(1);
/// Strip store URLs, vault creds, and API keys from the engine's environment.
const INHERITED: [&str; 6] = ["PATH", "HOME", "USER", "LANG", "LC_ALL", "TMPDIR"];
/// Lets the engine write in its folders and the granted path, each only where [`Launch`] names it: a run may have left
/// a link in its place.
fn confine_engine(cmd: &mut Command, launch: &Launch, grant: Option<&Path>) -> io::Result<()> {
    let folders: Vec<&Path> = [&launch.dir, &launch.home]
        .into_iter()
        .chain(&launch.tmp)
        .map(PathBuf::as_path)
        .collect();
    #[cfg(target_os = "linux")]
    if !launch.outbound_ports.is_empty() {
        let run = launch
            .tmp
            .as_deref()
            .and_then(Path::parent)
            .ok_or_else(|| io::Error::other("missing worker temp directory"))?;
        let tasks = launch
            .dir
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| io::Error::other("missing task directory"))?
            .canonicalize()?;
        let mut read: Vec<_> = [
            "/usr",
            "/etc",
            "/bin",
            "/lib",
            "/lib64",
            "/sbin",
            "/sys",
            "/dev/urandom",
            "/dev/random",
            "/dev/zero",
            "/proc/cpuinfo",
            "/proc/meminfo",
            "/proc/stat",
        ]
        .iter()
        .map(Path::new)
        .filter(|p| p.exists())
        .collect();
        read.extend([run, launch.program.as_path()]);
        read.extend(launch.readable.iter().map(PathBuf::as_path));
        if read
            .iter()
            .any(|p| p.canonicalize().is_ok_and(|root| tasks.starts_with(root)))
        {
            return Err(io::Error::other("worker files overlap system folders"));
        }
        let private = landlock::sealed(&read, &[Path::new("/dev/null")])?
            .ok_or_else(|| io::Error::other("worker read isolation unavailable"))?;
        for target in folders.iter().copied().chain(grant) {
            private.allow_target(target)?;
        }
        // SAFETY: only allocation-free Landlock operations run after fork.
        unsafe { cmd.pre_exec(move || private.restrict_with_own_proc()) };
    }
    if !launch.outbound_ports.is_empty() && !cfg!(target_os = "macos") {
        let outer = landlock::ruleset_with_outbound(&[], &launch.outbound_ports)?;
        for target in folders.iter().copied().chain(grant) {
            outer.allow_target(target)?;
        }
        // SAFETY: restrict_with_outbound uses only allocation-free syscalls between fork and exec.
        unsafe { cmd.pre_exec(move || outer.restrict_with_outbound()) };
        return Ok(());
    }
    if let Some(outer) = landlock::ruleset(&[])? {
        for target in folders.iter().copied().chain(grant) {
            outer.allow_target(target)?;
        }
        // SAFETY: restrict uses only allocation-free syscalls between fork and exec.
        unsafe { cmd.pre_exec(move || outer.restrict()) };
    } else if !cfg!(target_os = "macos") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this machine cannot confine a worker run",
        ));
    }
    Ok(())
}

pub const HELLO_LIMIT: Duration = Duration::from_secs(60);

/// The variables naming the agent runtime's home and the folder of its native add-on. The runtime reads the first name
/// of each pair; the second is the one a runtime from before the rename to `lina-agent-runtime` reads, which a node
/// still starts while its `PATH` holds only the earlier `lina-engine`.
pub fn runtime_env<'a>(home: &'a Path, natives: &'a Path) -> [(&'static str, &'a Path); 4] {
    [
        ("LINA_AGENT_RUNTIME_HOME", home),
        ("LINA_ENGINE_HOME", home),
        ("LINA_AGENT_RUNTIME_NATIVES_DIR", natives),
        ("LINA_ENGINE_NATIVES_DIR", natives),
    ]
}

pub fn isolate(cmd: &mut Command, home: &Path) {
    let natives = home.join("natives");
    cmd.env_clear()
        .env("HOME", home)
        .envs(runtime_env(home, &natives))
        .env("PATH", WORKER_PATH);
}

pub const WORKER_PATH: &str = "/usr/bin:/bin";
const TAIL: usize = 4 << 10;

#[derive(Default)]
struct Running {
    groups: HashSet<Pid>,
    ended: bool,
}

static RUNNING: LazyLock<Mutex<Running>> = LazyLock::new(Mutex::default);

fn running() -> MutexGuard<'static, Running> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps the engine PID in `RUNNING.groups` until `reap` finishes killing its tree and reaps it.
struct Listed(Pid);

impl Drop for Listed {
    fn drop(&mut self) {
        running().groups.remove(&self.0);
    }
}

/// Kill every running engine's process tree and prevent new engines from starting (called on core shutdown).
/// Engine commands run in separate sessions outside the engine's group, so `kill_trees` walks descendants first.
pub fn end_engines() {
    let mut running = running();
    running.ended = true;
    let groups: Vec<Pid> = running.groups.iter().copied().collect();
    kill_trees(&groups);
}

pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub dir: PathBuf,
    pub home: PathBuf,
    pub tmp: Option<PathBuf>,
    pub(crate) place: Option<super::engines::Place>,
    worker: bool,
    pub expected_build: Option<String>,
    /// When true, `program` is a container runtime client attaching to a pre-created container slot
    /// that already carries the worker's isolation, environment, mounts, and resource limits.
    pub contained: bool,
    pub(super) variables: Vec<(&'static str, String)>,
    /// Confine engine commands to `tmp` and `/dev/null` via Landlock. A worker's commands are held to its work
    /// folder, and the worker engine itself to its work, home and scratch folders (see [`start`]).
    pub held: bool,
    /// When non-empty on a whole-device worker launch, OS-level confinement restricts outbound
    /// network connections to these loopback TCP ports (outbound gate + node ledger IPC), failing
    /// closed if the host lacks OS confinement.
    pub outbound_ports: Vec<u16>,
    pub(super) readable: Vec<PathBuf>,
    pub start_time: Duration,
    pub stop_time: Duration,
}

impl Launch {
    pub fn new(program: PathBuf, dir: PathBuf, home: PathBuf) -> Self {
        Self {
            program,
            args: Vec::new(),
            dir,
            home,
            tmp: None,
            place: None,
            worker: false,
            expected_build: None,
            contained: false,
            variables: Vec::new(),
            held: false,
            outbound_ports: Vec::new(),
            readable: Vec::new(),
            start_time: HELLO_LIMIT,
            stop_time: Duration::from_secs(5),
        }
    }

    pub fn worker(program: PathBuf, dir: PathBuf, home: PathBuf, tmp: PathBuf) -> Self {
        Self {
            args: vec!["lina".into()],
            tmp: Some(tmp),
            worker: true,
            held: true,
            ..Self::new(program, dir, home)
        }
    }

    pub fn contained(runtime: PathBuf, args: Vec<OsString>, dir: PathBuf, home: PathBuf) -> Self {
        Self {
            args,
            worker: true,
            contained: true,
            held: false,
            ..Self::new(runtime, dir, home)
        }
    }
}

#[derive(Debug, PartialEq)]
#[rustfmt::skip]
pub enum Report { Event(Event), End(End) }

/// Whether the session was stopped, and how the lines the engine writes after the stop are kept (`talk::kept`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Running,
    /// As the engine wrote them.
    Whole,
    /// Each answer cut to the text reported of it before [`Event::Stopped`], which is all a stream that stops there
    /// has sent (lina#286).
    ToSent,
}

#[rustfmt::skip]
enum Order {
    Note(uuid::Uuid, String),
    Say(Words, When, Option<String>), Steer(Words, uuid::Uuid, oneshot::Sender<()>), MayEndEmpty, Stop, Retry(Option<bool>), Hold(Hold), Counted(String), Continue(String),
    ToolResult(String, String, bool, Option<String>, bool), Verdict(String, Verdict, Option<String>, bool),
    DetachAccepted(String, Option<uuid::Uuid>, Option<String>), BackgroundResult(Vec<BackgroundItem>), End(End),
}

pub struct Handle {
    commands: mpsc::UnboundedSender<Order>,
    pid: Option<u32>,
    tail: Arc<Mutex<Vec<u8>>>,
    stopped: watch::Sender<Stop>,
}

#[rustfmt::skip]
impl Handle {
    pub(super) fn note(&self, id: uuid::Uuid, text: String) -> bool {
        self.commands.send(Order::Note(id, text)).is_ok()
    }
    pub fn say(&self, words: impl Into<Words>, when: When, notes: Option<String>) {
        let _ = self.commands.send(Order::Say(words.into(), when, notes));
    }
    pub fn steer(&self, words: impl Into<Words>, ack: uuid::Uuid) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        let _ = self.commands.send(Order::Steer(words.into(), ack, tx));
        rx
    }
    /// The turn the next `say` opens may end with no words.
    pub fn may_end_empty(&self) { let _ = self.commands.send(Order::MayEndEmpty); }
    pub fn retry(&self) { let _ = self.commands.send(Order::Retry(None)); }
    pub fn retry_without_images(&self) { let _ = self.commands.send(Order::Retry(Some(false))); }
    pub fn hold(&self, hold: Hold) { let _ = self.commands.send(Order::Hold(hold)); }
    /// Sent on the same queue as `hold`, so a hold for the count that ends the turn reaches the engine first.
    pub fn counted(&self, id: String) { let _ = self.commands.send(Order::Counted(id)); }
    /// Release the model gate waiting on the persisted and revalidated result of `tool_result` or `verdict` `id`.
    pub fn continue_result(&self, id: String) { let _ = self.commands.send(Order::Continue(id)); }
    pub fn stop(&self) { self.stop_with(Stop::Whole); }
    pub fn stop_to_sent(&self) { self.stop_with(Stop::ToSent); }
    fn stop_with(&self, stop: Stop) {
        self.stopped.send_if_modified(|now| { let first = *now == Stop::Running; if first { *now = stop; } first });
        let _ = self.commands.send(Order::Stop);
    }
    pub fn stopped(&self) -> watch::Receiver<Stop> { self.stopped.subscribe() }
    pub fn tool_result(&self, id: impl Into<String>, text: impl Into<String>, is_error: bool, note: Option<String>) {
        let _ = self.commands.send(Order::ToolResult(id.into(), text.into(), is_error, note, false));
    }
    pub fn tool_result_gated(&self, id: impl Into<String>, text: impl Into<String>, is_error: bool, note: Option<String>) {
        let _ = self.commands.send(Order::ToolResult(id.into(), text.into(), is_error, note, true));
    }
    pub fn verdict(&self, id: impl Into<String>, verdict: Verdict, note: Option<String>) {
        let _ = self.commands.send(Order::Verdict(id.into(), verdict, note, false));
    }
    pub fn verdict_gated(&self, id: impl Into<String>, verdict: Verdict, note: Option<String>) {
        let _ = self.commands.send(Order::Verdict(id.into(), verdict, note, true));
    }
    pub fn detach_accepted(&self, id: impl Into<String>, job_id: Option<uuid::Uuid>, error: Option<String>) {
        let _ = self.commands.send(Order::DetachAccepted(id.into(), job_id, error));
    }
    pub fn background_result(&self, items: Vec<BackgroundItem>) {
        let _ = self.commands.send(Order::BackgroundResult(items));
    }
    pub fn stderr(&self) -> String {
        redacted_tail(&self.tail.lock().unwrap_or_else(PoisonError::into_inner))
    }
    pub fn pid(&self) -> Option<u32> { self.pid }
    /// Weak handle so callers like `talk::kept` can end the session without keeping it alive.
    pub fn ender(&self) -> Ender { Ender(self.commands.downgrade()) }
}

pub struct Ender(mpsc::WeakUnboundedSender<Order>);

impl Ender {
    pub fn end(&self, end: End) {
        if let Some(commands) = self.0.upgrade() {
            let _ = commands.send(Order::End(end));
        }
    }
}

/// One direction of the engine's connection: the core's end and the engine's. Sockets, because Linux opens a pipe of another
/// process again through `/proc`, so any program the engine starts could send frames to the core.
fn connection() -> io::Result<(UnixStream, Stdio)> {
    let (core, engine) = StdUnixStream::pair()?;
    core.set_nonblocking(true)?;
    Ok((UnixStream::from_std(core)?, OwnedFd::from(engine).into()))
}

/// Start the engine and its session, sending reopened `lines` before `open`. Must run inside a tokio runtime.
pub fn start(
    open: Open,
    lines: Vec<String>,
    launch: Launch,
) -> io::Result<(Handle, mpsc::UnboundedReceiver<Report>)> {
    let grant = open
        .write
        .as_deref()
        .map(|path| granted(path, &launch))
        .transpose()?;
    let mut cmd = command(&launch, grant.as_deref())?;
    let (stdin, engine_stdin) = connection()?;
    let (stdout, engine_stdout) = connection()?;
    cmd.args(&launch.args)
        .current_dir(&launch.dir)
        .stdin(engine_stdin)
        .stdout(engine_stdout)
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    if launch.contained {
        // Container runtime client inherits host environment (e.g. DOCKER_HOST, XDG_RUNTIME_DIR);
        // the container itself carries the isolated worker environment and resource limits.
    } else if launch.worker {
        isolate(&mut cmd, &launch.home);
        cmd.envs(launch.variables.iter().map(|(key, value)| (*key, value)));
    } else {
        let natives = launch.home.join("natives");
        cmd.env_clear()
            .envs(runtime_env(&launch.home, &natives))
            .envs(
                INHERITED
                    .iter()
                    .filter_map(|k| Some((k, std::env::var_os(k)?))),
            );
    }
    if let Some(tmp) = &launch.tmp {
        cmd.env("TMPDIR", tmp);
    }
    // Keep `ruleset` alive across spawn so the engine inherits the Landlock fd.
    let ruleset = if launch.held
        && let Some(tmp) = &launch.tmp
    {
        let root = if launch.worker { &launch.dir } else { tmp };
        let rs = if launch.worker {
            let rs = landlock::ruleset(&[])?;
            rs.iter().try_for_each(|rs| rs.allow_target(root))?;
            rs
        } else {
            landlock::ruleset(&[root.as_path()])?
        };
        if rs.is_none() && launch.worker && !cfg!(target_os = "macos") {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "this machine cannot confine a worker run",
            ));
        }
        if let Some(r) = &rs {
            if let Some(target) = &grant {
                r.allow_target(target)?;
            }
            let (fd, inherit) = r.inherited();
            cmd.env("LINA_LANDLOCK_FD", fd.to_string())
                .env("LINA_WRITE_ROOT", root);
            // SAFETY: `inherit` is one fcntl, which may run between fork and exec.
            unsafe { cmd.pre_exec(inherit) };
        }
        rs
    } else {
        None
    };
    if launch.worker && !launch.contained {
        confine_engine(&mut cmd, &launch, grant.as_deref())?;
    }
    // Spawn under RUNNING lock so shutdown kills this engine or rejects the start.
    let (mut child, group) = {
        let mut r = running();
        if r.ended {
            return Err(io::Error::other("the core is shutting down"));
        }
        let child = cmd.spawn()?;
        let group = child
            .id()
            .and_then(|id| Pid::from_raw(i32::try_from(id).ok()?));
        if let Some(g) = group {
            r.groups.insert(g);
        }
        (child, group.map(Listed))
    };
    #[allow(
        clippy::drop_non_drop,
        reason = "ruleset holds an OwnedFd on Linux and must stay alive across spawn"
    )]
    drop(ruleset);
    // It holds the engine's ends, and the core sees the end of the connection only once every copy is closed.
    drop(cmd);
    let Some(stderr) = child.stderr.take() else {
        return Err(io::Error::other("the engine's stderr is missing"));
    };
    let pid = child.id();
    let tail = Arc::new(Mutex::new(Vec::new()));
    let secrets = super::servers::connector_secrets(&open.mcp_servers);
    let mask = redact::Exact::new(secrets.iter().map(String::as_str));
    let errors = panics::spawn("engine errors", keep_tail(stderr, Arc::clone(&tail), mask));
    let (writes, written) = mpsc::unbounded_channel();
    panics::spawn("engine input", write(stdin, written));
    let (commands, rx) = mpsc::unbounded_channel();
    let (reports, heard) = mpsc::unbounded_channel();
    let times = (launch.start_time, launch.stop_time);
    panics::spawn(
        "engine pump",
        run_pump(
            child,
            group,
            launch.place,
            launch.expected_build,
            stdout,
            errors,
            writes,
            rx,
            reports,
            open,
            lines,
            times,
        ),
    );
    Ok((
        Handle {
            commands,
            pid,
            tail,
            stopped: watch::Sender::new(Stop::Running),
        },
        heard,
    ))
}

/// The one path the person allowed this run to write (lina#403, `open.write`), from the core only: never from the
/// environment, and no engine frame widens it. It must be an absolute, normal path below the root, and only a worker,
/// which is held, takes one. Whether it exists as the same path is checked where it is applied: Landlock's rule, or
/// [`sandboxed`], whose profile needs the real paths.
fn granted(path: &str, launch: &Launch) -> io::Result<PathBuf> {
    // Raw segments, not `components()`: that drops an inner `.`, so "/srv/./out" would read as "/srv/out".
    let plain =
        path.len() > 1 && path.starts_with('/') && !path.split('/').any(|s| s == "." || s == "..");
    let path = PathBuf::from(path);
    if !plain || !launch.worker || (!launch.contained && (!launch.held || launch.tmp.is_none())) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a path to write is for a held worker run, and must be absolute and have no . or .. part",
        ));
    }
    Ok(path)
}

#[cfg(target_os = "macos")]
fn command(launch: &Launch, grant: Option<&Path>) -> io::Result<Command> {
    if launch.worker && !launch.contained {
        sandboxed(launch, grant)
    } else {
        Ok(Command::new(&launch.program))
    }
}

#[cfg(not(target_os = "macos"))]
fn command(launch: &Launch, _: Option<&Path>) -> io::Result<Command> {
    Ok(Command::new(&launch.program))
}

/// Where macOS has no Landlock, every worker engine runs under `sandbox-exec`, which lets it and its commands write
/// only in its home, its scratch folder, its work folder, the terminals and the one granted path, if any. It fails
/// closed: a worker that cannot be put under it does not start.
#[cfg(target_os = "macos")]
fn sandboxed(launch: &Launch, target: Option<&Path>) -> io::Result<Command> {
    let real = |path: &Path| match std::fs::canonicalize(path)? {
        real if real == path => Ok(real),
        _ => Err(io::Error::other(format!(
            "the path {} is not where it was checked",
            path.display()
        ))),
    };
    let tmp = launch
        .tmp
        .as_deref()
        .ok_or_else(|| io::Error::other("no scratch folder"))?;
    let folders = [real(&launch.home)?, real(tmp)?, real(&launch.dir)?];
    let granted = match target {
        Some(target) => Some((real(target)?, target.is_dir())),
        None => None,
    };
    let sandbox = Path::new("/usr/bin/sandbox-exec");
    if !sandbox.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this machine has no sandbox-exec to hold the run",
        ));
    }
    let mut cmd = Command::new(sandbox);
    cmd.arg("-p")
        .arg(profile(
            &folders,
            granted
                .as_ref()
                .map(|(path, is_dir)| (path.as_path(), *is_dir)),
            &launch.outbound_ports,
        ))
        .arg(&launch.program);
    Ok(cmd)
}

/// A `sandbox-exec` profile denying every write but those to `folders`, to `granted` (a path and whether it is a
/// folder, or else one file) and to the terminals, and optionally restricting outbound network
/// connections to `outbound_port` on loopback plus Unix sockets.
#[cfg(any(target_os = "macos", test))]
fn profile(folders: &[PathBuf], granted: Option<(&Path, bool)>, outbound_ports: &[u16]) -> String {
    let quoted = |p: &str| format!("\"{}\"", p.replace('\\', "\\\\").replace('"', "\\\""));
    let mut kept: Vec<String> = folders
        .iter()
        .map(|d| format!("(require-not (subpath {}))", quoted(&d.to_string_lossy())))
        .collect();
    if let Some((path, is_dir)) = granted {
        let kind = if is_dir { "subpath" } else { "literal" };
        kept.push(format!(
            "(require-not ({kind} {}))",
            quoted(&path.to_string_lossy())
        ));
    }
    for dev in ["/dev/null", "/dev/tty", "/dev/ptmx"] {
        kept.push(format!("(require-not (literal {}))", quoted(dev)));
    }
    kept.push(r##"(require-not (regex #"^/dev/ttys[0-9]+$"))"##.to_owned());
    let mut out = format!(
        "(version 1)\n(allow default)\n(deny file-write* (require-all {}))\n",
        kept.join(" ")
    );
    if !outbound_ports.is_empty() {
        out.push_str(
            r##"(deny file-read* (regex #"/tasks/[^/]+/[^/]+/session[.]jsonl$"))
"##,
        );
        out.push_str(&format!(
            r##"(deny file-read* (require-all (require-not (subpath {})) (regex #"/(home|engine)/sessions/[^/]+/local(/|$)")))
"##,
            quoted(&folders[0].to_string_lossy())
        ));
        out.push_str("(deny network-outbound)\n(allow network-outbound (remote unix-socket))\n");
        for &port in outbound_ports {
            out.push_str(&format!(
                "(allow network-outbound (remote ip \"localhost:{port}\"))\n"
            ));
        }
    }
    out
}

fn redacted_tail(tail: &[u8]) -> String {
    let text = String::from_utf8_lossy(tail);
    let text = match text.split_once('\n') {
        Some((_, rest)) if tail.len() >= TAIL => rest,
        _ => &text,
    };
    redact::file_content(&redact::cut_key_blocks(text.trim_end()), true)
}

async fn keep_tail(
    mut stderr: impl AsyncRead + Unpin,
    tail: Arc<Mutex<Vec<u8>>>,
    mut mask: redact::Exact,
) {
    let mut chunk = [0; TAIL];
    let append = |bytes: &[u8]| {
        let mut t = tail.lock().unwrap_or_else(PoisonError::into_inner);
        t.extend_from_slice(bytes);
        let over = t.len().saturating_sub(TAIL);
        t.drain(..over);
    };
    while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
        append(&mask.push(&chunk[..read]));
    }
    append(&mask.end());
}

/// Separate writer task prevents stdin backpressure from deadlocking stdout reads; drops stdin when pump drops `writes`.
async fn write(mut stdin: UnixStream, mut lines: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(line) = lines.recv().await {
        if stdin.write_all(&line).await.is_err() {
            break;
        }
    }
}

/// Line reader capped at `limit + 1` bytes (so decoder returns `Oversize`); discards trailing bytes lacking `\n`.
struct Lines<R> {
    reader: R,
    limit: usize,
    line: Vec<u8>,
    complete: bool,
}

impl<R: AsyncBufRead + Unpin> Lines<R> {
    async fn next(&mut self) -> io::Result<bool> {
        if std::mem::take(&mut self.complete) {
            self.line.clear();
        }
        loop {
            let avail = self.reader.fill_buf().await?;
            if avail.is_empty() {
                return Ok(false);
            }
            let nl = avail.iter().position(|&b| b == b'\n');
            let used = nl.map_or(avail.len(), |at| at + 1);
            let part = &avail[..nl.unwrap_or(avail.len())];
            let room = (self.limit + 1).saturating_sub(self.line.len());
            self.line.extend_from_slice(&part[..part.len().min(room)]);
            self.reader.consume(used);
            if nl.is_some() {
                self.complete = true;
                return Ok(true);
            }
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "owns the spawned child, pipe handles, channels, and session timers for the pump task"
)]
#[rustfmt::skip]
async fn run_pump(
    child: Child, listed: Option<Listed>, place: Option<super::engines::Place>, expected_build:Option<String>, stdout: UnixStream, errors: JoinHandle<()>,
    writes: mpsc::UnboundedSender<Vec<u8>>, mut commands: mpsc::UnboundedReceiver<Order>,
    reports: mpsc::UnboundedSender<Report>, open: Open, lines: Vec<String>, (start_time, stop_time): (Duration, Duration),
) {
    let (mut session, mut acts) = Session::start(open, lines);
    let group = listed.as_ref().map(|l| l.0);
    // Register SIGCHLD before polling `waitid` so an immediate exit cannot be missed.
    let mut sigchld = signal(SignalKind::child()).ok();
    let mut drained: Option<Instant> = None;
    let mut lines = Lines { reader: BufReader::new(stdout), limit: FRAME_LIMIT, line: Vec::new(), complete: false };
    let mut deadline: Option<(Timer, Instant)> = None;
    let mut awaiting_steers: HashMap<uuid::Uuid, oneshot::Sender<()>> = HashMap::new();
    let end = 'session: loop {
        for act in acts {
            match act {
                Act::Send(frame) => {
                    let mut line = serde_json::to_vec(&frame).expect("frame serializes");
                    line.push(b'\n');
                    let _ = writes.send(line);
                }
                Act::Emit(Event::Steered { ack }) => {
                    if let Some(tx) = awaiting_steers.remove(&ack) {
                        let _ = tx.send(());
                    } else {
                        let _ = reports.send(Report::Event(Event::Steered { ack }));
                    }
                }
                Act::Emit(event) => { let _ = reports.send(Report::Event(event)); }
                Act::Arm(timer) => {
                    let wait = match timer { Timer::Start => start_time, Timer::Stop => stop_time };
                    deadline = Some((timer, Instant::now() + wait));
                }
                Act::Disarm => deadline = None,
                Act::End(end) => break 'session end,
            }
        }
        acts = tokio::select! {
            read = async { match drained { Some(by) => time::timeout_at(by, lines.next()).await.unwrap_or(Ok(false)), None => lines.next().await } } => match read {
                Ok(true) => match frame::decode(&lines.line) {
                    Ok(FromEngine::Hello{..}) if expected_build.as_ref().is_some_and(|build| {
                        serde_json::from_slice::<serde_json::Value>(&lines.line).ok().and_then(|v|v["build"].as_str().map(|s|s==build))!=Some(true)
                    }) => break 'session End::Version,
                    Ok(frame) => session.frame(with_held(frame)), Err(broken) => session.broken(&broken)
                },
                Ok(false) | Err(_) => session.output_closed(),
            },
            _ = exited_unreaped(group, &mut sigchld), if drained.is_none() => { drained = Some(Instant::now() + DRAIN); Vec::new() }
            () = reports.closed() => session.hang_up(),
            cmd = commands.recv() => match cmd {
                Some(Order::Say(w, when, notes)) => session.say(w, when, notes),
                Some(Order::Steer(w, ack, tx)) => {
                    awaiting_steers.insert(ack, tx);
                    session.steer(w, ack)
                }
                Some(Order::Note(note_id, text)) => session.turn(super::frame::ToEngine::Note { note_id, text }),
                Some(Order::MayEndEmpty) => session.may_end_empty(),
                Some(Order::Stop) => session.stop(),
                Some(Order::Retry(images)) => session.retry(images),
                Some(Order::Hold(hold)) => session.hold(hold),
                Some(Order::Counted(id)) => session.counted(id),
                Some(Order::Continue(id)) => session.continue_result(id),
                Some(Order::ToolResult(id, text, err, note, gate)) => session.tool_result_gated(id, text, err, note, gate),
                Some(Order::Verdict(id, verdict, note, gate)) => session.verdict_gated(id, verdict, note, gate),
                Some(Order::DetachAccepted(id, job_id, error)) => session.detach_accepted(id, job_id, error),
                Some(Order::BackgroundResult(items)) => session.background_result(items),
                Some(Order::End(end)) => session.fail(end),
                None => session.hang_up(),
            },
            timer = async { match deadline { Some((t, at)) => { time::sleep_until(at).await; t } None => future::pending().await } } => {
                deadline = None;
                session.expired(timer)
            }
        };
    };
    drop(awaiting_steers);
    reap(child, listed, writes, &end, stop_time, sigchld).await;
    drop(place);
    if end != End::Replaced {
        drain(&mut lines, &reports).await;
    }
    let _ = time::timeout(DRAIN, errors).await;
    let _ = reports.send(Report::End(end));
}

/// Wait until `pid` exits without reaping (`WNOWAIT`), keeping its PID pinned until tree kill completes.
async fn exited_unreaped(pid: Option<Pid>, sigchld: &mut Option<UnixSignal>) {
    let (Some(pid), Some(sigchld)) = (pid, sigchld.as_mut()) else {
        return future::pending().await;
    };
    let flags = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    loop {
        match waitid(WaitId::Pid(pid), flags) {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(e) if e == rustix::io::Errno::INTR => continue,
            Err(_) => return,
        }
        if sigchld.recv().await.is_none() {
            return future::pending().await;
        }
    }
}

/// Close input (on `End::Closed` and `End::Replaced` only, so an engine exiting early can finish draining before kill), kill its
/// process group/tree (lina#358), drop `listed` before reaping so the PID cannot be reused mid-kill, then reap.
async fn reap(
    mut child: Child,
    listed: Option<Listed>,
    writes: mpsc::UnboundedSender<Vec<u8>>,
    end: &End,
    stop_time: Duration,
    mut sigchld: Option<UnixSignal>,
) {
    let group = listed.as_ref().map(|l| l.0);
    let exited = matches!(end, End::Closed | End::Replaced) && {
        drop(writes);
        time::timeout(stop_time, exited_unreaped(group, &mut sigchld))
            .await
            .is_ok()
    };
    if let Some(group) = group {
        if exited {
            let _ = kill_process_group(group, Signal::KILL);
        } else {
            let _ = tokio::task::spawn_blocking(move || kill_trees(&[group])).await;
        }
    }
    drop(listed);
    let _ = child.wait().await;
}

/// Forward buffered `line`/`rewrite` frames after session end; drop interactive frames with no caller left.
async fn drain<R: AsyncBufRead + Unpin>(
    lines: &mut Lines<R>,
    reports: &mpsc::UnboundedSender<Report>,
) {
    let _ = time::timeout(DRAIN, async {
        while let Ok(true) = lines.next().await {
            let event = match frame::decode(&lines.line) {
                Ok(FromEngine::Line { line }) => Event::Line(line),
                Ok(FromEngine::Rewrite { from, lines, size }) => {
                    Event::Rewrite { from, lines, size }
                }
                _ => continue,
            };
            let _ = reports.send(Report::Event(event));
        }
    })
    .await;
}

/// A file larger than this is not read for masking: a key file is a few KiB.
const HELD_LIMIT: u64 = 1 << 20;

/// `frame` with what the files a mask frame names hold, read by the core: the engine only names them (lina#297).
fn with_held(mut frame: FromEngine) -> FromEngine {
    if let FromEngine::Mask { files, held, .. } = &mut frame {
        for text in files
            .iter()
            .filter(|f| f.is_absolute())
            .filter_map(|f| whole_file(f))
        {
            held.join(redact::Held::of(&text));
        }
    }
    frame
}

/// The text of the regular file at `path` up to [`HELD_LIMIT`]; opening never waits on a FIFO or device.
fn whole_file(path: &Path) -> Option<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > HELD_LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(HELD_LIMIT).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use rustix::process::{kill_process, test_kill_process};

    use super::*;

    #[tokio::test]
    async fn connector_diagnostics_mask_values_split_across_reads() {
        let tail = Arc::new(Mutex::new(Vec::new()));
        let mut input = vec![b'.'; TAIL - 3];
        input.extend_from_slice(b"orchard-key visible");
        keep_tail(&input[..], Arc::clone(&tail), redact::Exact::new(["orchard-key"])).await;
        let kept = tail.lock().unwrap();
        assert!(kept.ends_with(format!("{} visible", redact::SECRET).as_bytes()));
    }

    #[test]
    fn redacted_tail_and_line_limit() {
        let k = redact::KEY_MASK;
        for (input, exp) in [
            (&b"MIIEsecretbody\nmoresecret\n-----END PRIVATE KEY-----\nerror: boom\n"[..], format!("{k}\n{k}\n{k}\nerror: boom")),
            (b"error: boom\n-----BEGIN RSA PRIVATE KEY-----\nMIIEsecretbody\nmoresecret", format!("error: boom\n{k}\n{k}\n{k}")),
            (b"before\n-----BEGIN PRIVATE KEY-----\nMIIEsecretbody\n-----END PRIVATE KEY-----\nafter", format!("before\n{k}\n{k}\n{k}\nafter")),
        ] { assert_eq!(redacted_tail(input), exp); }
    }

    #[tokio::test]
    async fn line_over_limit_is_cut_and_next_line_is_read() {
        let mut lines = Lines { reader: &b"0123456789abcdef\nok\nunfinished"[..], limit: 8, line: Vec::new(), complete: false };
        assert!(lines.next().await.unwrap() && lines.line == b"012345678");
        assert!(lines.next().await.unwrap() && lines.line == b"ok");
        assert!(!lines.next().await.unwrap());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_approved_file_can_be_read_and_edited_without_exposing_neighbors() {
        use std::fs;
        if !landlock::net_available() {
            return;
        }
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let task = root.join("tasks/task");
        for path in ["work", "current/home", "current/tmp", "previous"] {
            fs::create_dir_all(task.join(path)).unwrap();
        }
        let target = root.join("approved");
        let sibling = root.join("sibling");
        let journal = task.join("previous/session.jsonl");
        fs::write(&target, "before\n").unwrap();
        for path in [&sibling, &journal] {
            fs::write(path, "private\n").unwrap();
        }
        let mut launch = Launch::worker("/bin/sh".into(), task.join("work"), task.join("current/home"), task.join("current/tmp"));
        launch.outbound_ports.push(12345);
        let mut cmd = Command::new(&launch.program);
        cmd.args(["-c", r#"
            for file in "$2" "$3"; do
                (read -r value < "$file") && exit 2
                (: > "$file") && exit 3
            done
            read -r value < "$1" || exit 4
            printf '%s edited' "$value" > "$1"
        "#, "worker"]).args([&target, &sibling, &journal]);
        confine_engine(&mut cmd, &launch, Some(&target)).unwrap();
        let result = cmd.output().await.unwrap();
        let contents = [&target, &sibling, &journal].map(|p| fs::read_to_string(p).unwrap());
        fs::remove_dir_all(root).unwrap();
        assert!(result.status.success(), "{:?}", result.status.code());
        assert_eq!(contents, ["before edited", "private\n", "private\n"]);
    }

    #[test]
    fn a_granted_path_is_plain_and_only_a_held_worker_takes_one() {
        let worker = Launch::worker("e".into(), "/w".into(), "/h".into(), "/t".into());
        let plain = Launch::new("e".into(), "/w".into(), "/h".into());
        assert_eq!(granted("/srv/out.txt", &worker).unwrap(), Path::new("/srv/out.txt"));
        for bad in ["", "/", "out.txt", "/srv/../etc", "/srv/./out", "./out"] {
            assert!(granted(bad, &worker).is_err(), "{bad}");
        }
        assert!(granted("/srv/out.txt", &plain).is_err());
    }

    #[test]
    fn the_sandbox_profile_names_the_folders_the_grant_and_the_terminals() {
        let folders = [PathBuf::from("/h"), PathBuf::from("/t"), PathBuf::from("/w")];
        let file = profile(&folders, Some((Path::new("/srv/a\"b.txt"), false)), &[]);
        assert!(file.starts_with("(version 1)\n(allow default)\n(deny file-write* (require-all "));
        for rule in ["(subpath \"/h\")", "(subpath \"/t\")", "(subpath \"/w\")", "(literal \"/srv/a\\\"b.txt\")", "(literal \"/dev/null\")"] {
            assert!(file.contains(rule), "{rule}");
        }
        assert!(profile(&folders, Some((Path::new("/srv/d"), true)), &[]).contains("(require-not (subpath \"/srv/d\"))"));
        assert!(!profile(&folders, None, &[]).contains("/srv"));
        assert!(!file.contains("(deny network-outbound)"));
        let gated = profile(&folders, None, &[43210, 43211]);
        assert!(gated.contains(r#"/sessions/[^/]+/local(/|$)"#));
        assert!(gated.contains(r#"(require-not (subpath "/h")) (regex"#));
        assert!(gated.contains("(deny network-outbound)"));
        assert!(gated.contains("(allow network-outbound (remote unix-socket))"));
        assert!(gated.contains("(allow network-outbound (remote ip \"localhost:43210\"))"));
        assert!(gated.contains("(allow network-outbound (remote ip \"localhost:43211\"))"));
    }

    struct Cleanup { dir: PathBuf, pids: Vec<i32> }

    impl Drop for Cleanup {
        fn drop(&mut self) {
            for &pid in &self.pids {
                if !gone(pid) && let Some(pid) = Pid::from_raw(pid) { let _ = kill_process(pid, Signal::KILL); }
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn gone(pid: i32) -> bool {
        let zombie = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|s| s.rsplit(')').next().is_some_and(|r| r.trim_start().starts_with('Z')));
        zombie || test_kill_process(Pid::from_raw(pid).unwrap()).is_err()
    }

    fn waitid_nowait(pid: Pid) -> rustix::io::Result<Option<rustix::process::WaitIdStatus>> {
        waitid(WaitId::Pid(pid), WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT)
    }

    async fn until<T>(wait: Duration, mut step: impl FnMut() -> Option<T>) -> Option<T> {
        let deadline = Instant::now() + wait;
        loop {
            if let Some(v) = step() { return Some(v); }
            if Instant::now() >= deadline { return None; }
            time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn worker_engine_starts_private_in_its_dir() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("lina-core-pump-worker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (work, home, tmp) = (dir.join("work"), dir.join("home"), dir.join("tmp"));
        for d in [&work, &home, &tmp] { std::fs::create_dir_all(d).unwrap(); }
        let mut cleanup = Cleanup { dir: dir.clone(), pids: Vec::new() };
        let script = dir.join("engine.sh");
        std::fs::write(&script, concat!(
            "#!/bin/sh\n",
            "printf '{\"type\":\"hello\",\"version\":1}\\n'\n",
            "printf '{\"type\":\"line\",\"line\":\"%s|%s|%s|%s|%s|%s\"}\\n' \"$(pwd -P)\" \"$1\" \"$HOME\" \"$LINA_AGENT_RUNTIME_HOME\" \"$PATH\" \"$TMPDIR${USER-}${LANG-}\"\n",
            "IFS= read -r _\n",
        )).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let launch = Launch::worker(script, work.clone(), home.clone(), tmp.clone());
        let open = Open {
            system_prompt: String::new(), subagent_prompt: None, tools: vec![], models: vec![], model: String::new(),
            effort: frame::Effort::None, session: "worker-launch-test".into(), mcp_servers: vec![],
            tool_limit: 60, result_max: 1_000, env: frame::CommandEnv::default(), round_limit: None,
            subagents: frame::Subagents { models: Default::default(), depth: 1, at_once: 4, answers: 30, turn_requests: 120, turn_requests_used: None }, agents: vec![], edit: Default::default(), write: None, compaction: false, worker_activity: false, worker_commands: false, browser: None, request_ids: false, async_jobs: false, code_kernel: None, takes_over: false,
        };
        let (handle, mut reports) = start(open, Vec::new(), launch).unwrap();
        cleanup.pids.push(i32::try_from(handle.pid().expect("engine pid")).unwrap());
        let line = time::timeout(Duration::from_secs(5), async {
            loop { if let Report::Event(Event::Line(l)) = reports.recv().await.expect("line") { return l; } }
        }).await.expect("line timeout");
        let (work, home, tmp) = (work.canonicalize().unwrap(), home.display(), tmp.display());
        assert_eq!(line, format!("{}|lina|{home}|{home}|/usr/bin:/bin|{tmp}", work.display()));
    }

    /// A pipe could be opened again through /proc, by the engine's shell or by any program below it.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn no_program_opens_the_connection_of_an_engine_through_proc() {
        let dir = std::env::temp_dir().join(format!("lina-core-pump-connection-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home")).unwrap();
        let mut cleanup = Cleanup { dir: dir.clone(), pids: Vec::new() };
        let mut launch = Launch::new(PathBuf::from("/bin/sh"), dir.clone(), dir.join("home"));
        launch.args = vec!["-c".into(), concat!(
            "printf '{\"type\":\"hello\",\"version\":1}\\n'\n",
            "opened=\n",
            "for fd in 0 1; do\n",
            "  (: > /proc/$$/fd/$fd) 2>/dev/null && opened=\"$opened own$fd\"\n",
            "  /bin/sh -c ': > /proc/$1/fd/$2' sh $$ $fd 2>/dev/null && opened=\"$opened below$fd\"\n",
            "done\n",
            "printf '{\"type\":\"line\",\"line\":\"opened:%s\"}\\n' \"$opened\"\n",
            "IFS= read -r _\n",
        ).into()];
        let open = Open {
            system_prompt: String::new(), subagent_prompt: None, tools: vec![], models: vec![], model: String::new(),
            effort: frame::Effort::None, session: "connection-test".into(), mcp_servers: vec![],
            tool_limit: 60, result_max: 1_000, env: frame::CommandEnv::default(), round_limit: None,
            subagents: frame::Subagents { models: Default::default(), depth: 1, at_once: 4, answers: 30, turn_requests: 120, turn_requests_used: None }, agents: vec![], edit: Default::default(), write: None, compaction: false, worker_activity: false, worker_commands: false, browser: None, request_ids: false, async_jobs: false, code_kernel: None, takes_over: false,
        };
        let (handle, mut reports) = start(open, Vec::new(), launch).unwrap();
        cleanup.pids.push(i32::try_from(handle.pid().expect("engine pid")).unwrap());
        let line = time::timeout(Duration::from_secs(5), async {
            loop { if let Report::Event(Event::Line(l)) = reports.recv().await.expect("line") { return l; } }
        }).await.expect("line timeout");
        assert_eq!(line, "opened:");
    }

    #[tokio::test]
    async fn exited_engine_stays_unreaped_until_tree_cleanup_and_groups_removal() {
        let dir = std::env::temp_dir().join(format!("lina-core-pump-reap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home")).unwrap();
        let pid_file = dir.join("child.pid");
        let mut cleanup = Cleanup { dir: dir.clone(), pids: Vec::new() };
        let mut launch = Launch::new(PathBuf::from("/bin/sh"), dir.clone(), dir.join("home"));
        launch.args = vec![
            "-c".into(),
            "sleep 30 & printf '%s\\n' \"$!\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\" && printf '{\"type\":\"hello\",\"version\":1}\\n' && printf '{\"type\":\"line\",\"line\":\"ready\"}\\n' && IFS= read -r _ && IFS= read -r _ && exit 0".into(),
            "dummy-engine".into(), pid_file.clone().into_os_string(),
        ];
        let open = Open {
            system_prompt: String::new(), subagent_prompt: None, tools: vec![], models: vec![], model: String::new(),
            effort: frame::Effort::None, session: "unreaped-exit-test".into(), mcp_servers: vec![],
            tool_limit: 60, result_max: 1_000, env: frame::CommandEnv::default(), round_limit: None,
            subagents: frame::Subagents { models: Default::default(), depth: 1, at_once: 4, answers: 30, turn_requests: 120, turn_requests_used: None }, agents: vec![], edit: Default::default(), write: None, compaction: false, worker_activity: false, worker_commands: false, browser: None, request_ids: false, async_jobs: false, code_kernel: None, takes_over: false,
        };
        let (handle, mut reports) = start(open, Vec::new(), launch).unwrap();
        let engine_raw = i32::try_from(handle.pid().expect("engine pid")).unwrap();
        let engine_pid = Pid::from_raw(engine_raw).unwrap();
        cleanup.pids.push(engine_raw);

        time::timeout(Duration::from_secs(5), async {
            while !matches!(reports.recv().await.expect("ready"), Report::Event(Event::Line(ref l)) if l == "ready") {}
        }).await.expect("ready timeout");
        handle.say("mid-turn", When::Now, None);
        let child_pid: i32 = until(Duration::from_secs(5), || std::fs::read_to_string(&pid_file).ok()?.trim().parse().ok()).await.expect("child pid");
        cleanup.pids.push(child_pid);
        until(Duration::from_secs(2), || waitid_nowait(engine_pid).unwrap_or_else(|e| panic!("reaped {engine_raw}: {e}"))).await.expect("exit");

        let observe_until = Instant::now() + Duration::from_millis(250);
        while Instant::now() < observe_until {
            assert!(!matches!(reports.try_recv(), Ok(Report::End(_))) && running().groups.contains(&engine_pid) && !gone(child_pid));
            assert!(matches!(waitid_nowait(engine_pid), Ok(Some(_))));
            time::sleep(Duration::from_millis(25)).await;
        }
        let end = time::timeout(Duration::from_secs(10), async {
            loop { if let Report::End(end) = reports.recv().await.expect("end") { return end; } }
        }).await.expect("end timeout");
        assert!(end == End::Exited && !running().groups.contains(&engine_pid));
        assert!(matches!(waitid_nowait(engine_pid), Err(rustix::io::Errno::CHILD)));
        assert!(until(Duration::from_secs(2), || gone(child_pid).then_some(())).await.is_some());
    }
}
