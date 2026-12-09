//! The I/O around one engine process. The pump starts it in a process group of its own, reads its output a line at a time
//! within the frame limit, feeds the lines to the session machine and does what the machine says. Every session ends the
//! same way: the engine's input is closed, its whole process group is killed and the engine is reaped, so nothing the
//! engine started outlives its session. A core that shuts down does the same to every engine that still runs
//! ([`end_engines`]).

use std::collections::HashSet;
use std::ffi::OsString;
use std::future;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWriteExt as _, BufReader,
};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::signal::unix::{Signal as UnixSignal, SignalKind, signal};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{self, Instant};

use super::frame::{self, FRAME_LIMIT, FromEngine, Open, Verdict, When, Words};
use super::landlock;
use crate::process::kill_trees;
use crate::redact;

/// How long the output of an engine that exited, or was killed, is still read. What the engine started may hold the pipe open for
/// ever, so its end cannot be waited for.
const DRAIN: Duration = Duration::from_secs(1);
use super::session::{Act, End, Event, Session, Timer};

/// The only variables the engine inherits. Every other one stays out: the core's own environment holds the store's
/// address, vault credentials and API keys.
const INHERITED: [&str; 6] = ["PATH", "HOME", "USER", "LANG", "LC_ALL", "TMPDIR"];

/// The most of the engine's standard error kept: its last bytes, for the core's log when a session fails.
const TAIL: usize = 4 << 10;

/// The process groups of the engines that run, and whether the core has begun to shut down.
#[derive(Default)]
struct Running {
    groups: HashSet<Pid>,
    ended: bool,
}

static RUNNING: LazyLock<Mutex<Running>> = LazyLock::new(Mutex::default);

fn running() -> MutexGuard<'static, Running> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An engine's process group among the running ones, until the engine is reaped: its id is the engine's process id,
/// which no other process gets before then.
struct Listed(Pid);

impl Drop for Listed {
    fn drop(&mut self) {
        running().groups.remove(&self.0);
    }
}

/// Kills every engine that runs with its process group and everything it started, and lets no engine start after. It
/// blocks; `main` calls it as the core shuts down. The engines are the core's children, each in a group of its own,
/// so a signal that ends the core reaches none of them. A command an engine runs is a session of its own, outside that
/// group, and only the engine knows it: an engine that died, or read the end of its input, with the core gone leaves
/// such a command running, so each is found below its engine before the engine is killed.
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
    /// The folder the engine keeps its own state in, which it learns as `LINA_ENGINE_HOME`. Must be absolute.
    pub home: PathBuf,
    /// The folder the engine, and each command it runs, gets as `TMPDIR`; None for the core's own. Must be absolute.
    pub tmp: Option<PathBuf>,
    /// Whether the commands the engine runs may write only in `tmp` and to `/dev/null`, where the operating system can
    /// hold them to it ([`landlock`]). The engine's own writes stay free.
    pub held: bool,
    /// How long the engine has to write `hello`.
    pub start_time: Duration,
    /// How long it has to settle after `stop`, and to exit once its input is closed.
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
            held: false,
            start_time: Duration::from_secs(60),
            stop_time: Duration::from_secs(5),
        }
    }
}

/// What a session reports: the events of its turns, then its one end.
#[derive(Debug, PartialEq)]
pub enum Report {
    Event(Event),
    End(End),
}

enum Order {
    Say(Words, When, Option<String>),
    Stop,
    Retry(Option<bool>),
    Hold,
    ToolResult(String, String, bool),
    Verdict(String, Verdict),
    End(End),
}

/// The caller's side of a session. Each call only queues for the pump, and a call after the end does nothing. Dropping
/// the handle ends the session.
pub struct Handle {
    commands: mpsc::UnboundedSender<Order>,
    pid: Option<u32>,
    tail: Arc<Mutex<Vec<u8>>>,
    /// Set by the first stop, for the caller that keeps the lines (crate::wire::kept).
    stopped: watch::Sender<bool>,
}

impl Handle {
    /// `notes` go before `text` in the user message the engine makes of it.
    pub fn say(&self, words: impl Into<Words>, when: When, notes: Option<String>) {
        let _ = self.commands.send(Order::Say(words.into(), when, notes));
    }

    pub fn retry(&self) {
        let _ = self.commands.send(Order::Retry(None));
    }

    /// As [`Handle::retry`], with no image part in this or any later request of the session.
    pub fn retry_without_images(&self) {
        let _ = self.commands.send(Order::Retry(Some(false)));
    }

    pub fn hold(&self) {
        let _ = self.commands.send(Order::Hold);
    }

    pub fn stop(&self) {
        self.stopped.send_replace(true);
        let _ = self.commands.send(Order::Stop);
    }

    /// Turns true once the caller asked for a stop.
    pub fn stopped(&self) -> watch::Receiver<bool> {
        self.stopped.subscribe()
    }

    pub fn tool_result(&self, id: impl Into<String>, text: impl Into<String>, is_error: bool) {
        let _ = self
            .commands
            .send(Order::ToolResult(id.into(), text.into(), is_error));
    }

    pub fn verdict(&self, id: impl Into<String>, verdict: Verdict) {
        let _ = self.commands.send(Order::Verdict(id.into(), verdict));
    }

    /// The last lines the engine wrote to its standard error, redacted, for the core's own log and never a client: by
    /// the session's end they are all read.
    pub fn stderr(&self) -> String {
        redacted_tail(&self.tail.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The engine's process id, for a test that kills it.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// A way to end the session that does not keep it alive: dropping the handle still hangs up.
    pub fn ender(&self) -> Ender {
        Ender(self.commands.downgrade())
    }
}

/// Ends a session with an error of the caller's own, as the one that keeps the lines does. It kills the engine as every
/// end does. After the session is gone it does nothing.
pub struct Ender(mpsc::WeakUnboundedSender<Order>);

impl Ender {
    pub fn end(&self, end: End) {
        if let Some(commands) = self.0.upgrade() {
            let _ = commands.send(Order::End(end));
        }
    }
}

/// Starts the engine and its session, which sends it `lines`, the stored lines of a session it reopens, before `open`.
/// Must run inside a tokio runtime.
pub fn start(
    open: Open,
    lines: Vec<String>,
    launch: Launch,
) -> io::Result<(Handle, mpsc::UnboundedReceiver<Report>)> {
    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .current_dir(&launch.dir)
        .env_clear()
        .envs(
            INHERITED
                .iter()
                .filter_map(|key| Some((key, std::env::var_os(key)?))),
        )
        .env("LINA_ENGINE_HOME", &launch.home)
        // The engine's binary unpacks its native add-on before any of its own code runs, into the user's home
        // folder unless this names another place.
        .env("PI_NATIVES_DIR", launch.home.join("natives"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    if let Some(tmp) = &launch.tmp {
        command.env("TMPDIR", tmp);
    }
    // Kept until the engine has started: the engine inherits the descriptor and puts the rules on the threads its
    // shell runs on, which holds the shell and every program it starts.
    let ruleset = match &launch.tmp {
        Some(tmp) if launch.held => landlock::ruleset(&[tmp.as_path()])?,
        _ => None,
    };
    if let (Some(ruleset), Some(tmp)) = (&ruleset, &launch.tmp) {
        let (fd, inherit) = ruleset.inherited();
        command
            .env("LINA_LANDLOCK_FD", fd.to_string())
            .env("LINA_WRITE_ROOT", tmp);
        // SAFETY: `inherit` is one fcntl, which may run between fork and exec.
        unsafe { command.pre_exec(inherit) };
    }
    // Under the lock, so a core that shuts down kills this engine or never starts it.
    let (mut child, group) = {
        let mut running = running();
        if running.ended {
            return Err(io::Error::other("the core is shutting down"));
        }
        let child = command.spawn()?;
        let group = child
            .id()
            .and_then(|id| Pid::from_raw(i32::try_from(id).ok()?));
        if let Some(group) = group {
            running.groups.insert(group);
        }
        (child, group.map(Listed))
    };
    #[allow(clippy::drop_non_drop)]
    drop(ruleset);
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(io::Error::other("the pipes of the engine are missing"));
    };
    let pid = child.id();
    let tail = Arc::new(Mutex::new(Vec::new()));
    let errors = tokio::spawn(keep_tail(stderr, Arc::clone(&tail)));
    let (writes, written) = mpsc::unbounded_channel();
    tokio::spawn(write(stdin, written));
    let (commands, received) = mpsc::unbounded_channel();
    let (reports, heard) = mpsc::unbounded_channel();
    let pump = Pump {
        child,
        group,
        stdout,
        errors,
        writes,
        commands: received,
        reports,
        start_time: launch.start_time,
        stop_time: launch.stop_time,
    };
    tokio::spawn(pump.run(open, lines));
    Ok((
        Handle {
            commands,
            pid,
            tail,
            stopped: watch::Sender::new(false),
        },
        heard,
    ))
}

/// Reads the engine's standard error to its end, so the engine never waits on a full pipe, and keeps its last TAIL
/// bytes.
/// The kept tail of the engine's standard error as the core logs it.
fn redacted_tail(tail: &[u8]) -> String {
    let text = String::from_utf8_lossy(tail);
    // A tail cut in a line starts at the next whole one.
    let text = match text.split_once('\n') {
        Some((_, rest)) if tail.len() >= TAIL => rest,
        _ => &text,
    };
    redact::file_content(&redact::cut_key_blocks(text.trim_end()), true)
}

async fn keep_tail(mut stderr: impl AsyncRead + Unpin, tail: Arc<Mutex<Vec<u8>>>) {
    let mut chunk = [0; TAIL];
    while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
        let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
        tail.extend_from_slice(&chunk[..read]);
        let over = tail.len().saturating_sub(TAIL);
        tail.drain(..over);
    }
}

/// Writes frames to the engine on a task of its own, so a full pipe never holds the pump from reading: the engine may be
/// writing too. Ends, and so closes the engine's input, when the pump drops its sender.
async fn write(mut stdin: ChildStdin, mut lines: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(line) = lines.recv().await {
        if stdin.write_all(&line).await.is_err() {
            break;
        }
    }
}

/// Reads lines of at most `limit` bytes. A longer line is cut at one byte over, which the decoder refuses, and the rest
/// of it is skipped, so no line holds more memory than that. Bytes after the last newline are no line: an engine that
/// died while it wrote left them.
struct Lines<R> {
    reader: R,
    limit: usize,
    line: Vec<u8>,
    /// `line` holds a whole line, which the next read replaces.
    complete: bool,
}

impl<R: AsyncBufRead + Unpin> Lines<R> {
    /// False at the end of the output. Safe to drop and call again: what was read stays in `line`.
    async fn next(&mut self) -> io::Result<bool> {
        if self.complete {
            self.line.clear();
            self.complete = false;
        }
        loop {
            let available = self.reader.fill_buf().await?;
            if available.is_empty() {
                return Ok(false);
            }
            let newline = available.iter().position(|&byte| byte == b'\n');
            let used = newline.map_or(available.len(), |at| at + 1);
            let part = &available[..newline.unwrap_or(available.len())];
            let room = (self.limit + 1).saturating_sub(self.line.len());
            self.line.extend_from_slice(&part[..part.len().min(room)]);
            self.reader.consume(used);
            if newline.is_some() {
                self.complete = true;
                return Ok(true);
            }
        }
    }
}

struct Pump {
    child: Child,
    /// The engine's process group, read at the start: a child that was waited for has no id left.
    group: Option<Listed>,
    stdout: ChildStdout,
    /// The task that keeps the tail of the engine's standard error.
    errors: JoinHandle<()>,
    writes: mpsc::UnboundedSender<Vec<u8>>,
    commands: mpsc::UnboundedReceiver<Order>,
    reports: mpsc::UnboundedSender<Report>,
    start_time: Duration,
    stop_time: Duration,
}

impl Pump {
    async fn run(self, open: Open, lines: Vec<String>) {
        let Self {
            child,
            group: listed,
            stdout,
            errors,
            writes,
            mut commands,
            reports,
            start_time,
            stop_time,
        } = self;
        let (mut session, mut acts) = Session::start(open, lines);
        let group = listed.as_ref().map(|listed| listed.0);
        // Created before polling `waitid`, so an exit after the check cannot miss its signal.
        let mut sigchld = signal(SignalKind::child()).ok();
        // Set when the engine exits: its output is read until then and no longer, however often a line still comes.
        let mut drained: Option<Instant> = None;
        let mut lines = Lines {
            reader: BufReader::new(stdout),
            limit: FRAME_LIMIT,
            line: Vec::new(),
            complete: false,
        };
        let mut deadline: Option<(Timer, Instant)> = None;
        let end = 'session: loop {
            for act in acts {
                match act {
                    Act::Send(frame) => {
                        let mut line =
                            serde_json::to_vec(&frame).expect("a frame to the engine serializes");
                        line.push(b'\n');
                        let _ = writes.send(line);
                    }
                    Act::Emit(event) => {
                        let _ = reports.send(Report::Event(event));
                    }
                    Act::Arm(timer) => {
                        let wait = match timer {
                            Timer::Start => start_time,
                            Timer::Stop => stop_time,
                        };
                        deadline = Some((timer, Instant::now() + wait));
                    }
                    Act::Disarm => deadline = None,
                    Act::End(end) => break 'session end,
                }
            }
            acts = tokio::select! {
                read = async {
                    match drained {
                        Some(by) => time::timeout_at(by, lines.next()).await.unwrap_or(Ok(false)),
                        None => lines.next().await,
                    }
                } => match read {
                    Ok(true) => match frame::decode(&lines.line) {
                        Ok(frame) => session.frame(frame),
                        Err(broken) => session.broken(&broken),
                    },
                    Ok(false) | Err(_) => session.output_closed(),
                },
                _ = exited_unreaped(group, &mut sigchld), if drained.is_none() => {
                    drained = Some(Instant::now() + DRAIN);
                    Vec::new()
                }
                // Nobody reads the reports any more, so no ask or tool call would ever be answered.
                () = reports.closed() => session.hang_up(),
                command = commands.recv() => match command {
                    Some(Order::Say(words, when, notes)) => session.say(words, when, notes),
                    Some(Order::Stop) => session.stop(),
                    Some(Order::Retry(images)) => session.retry(images),
                    Some(Order::Hold) => session.hold(),
                    Some(Order::ToolResult(id, text, is_error)) => {
                        session.tool_result(id, text, is_error)
                    }
                    Some(Order::Verdict(id, verdict)) => session.verdict(id, verdict),
                    Some(Order::End(end)) => session.fail(end),
                    None => session.hang_up(),
                },
                timer = async {
                    match deadline {
                        Some((timer, at)) => {
                            time::sleep_until(at).await;
                            timer
                        }
                        None => future::pending().await,
                    }
                } => {
                    deadline = None;
                    session.expired(timer)
                }
            };
        };
        reap(child, listed, writes, &end, stop_time, sigchld).await;
        drain(&mut lines, &reports).await;
        // The tail is whole when the end is reported, unless something the engine started still holds the pipe.
        let _ = time::timeout(DRAIN, errors).await;
        let _ = reports.send(Report::End(end));
    }
}

/// Waits until `pid` has exited without reaping it (`WNOWAIT`), keeping its PID pinned until [`reap`] finishes
/// killing its process tree and removes it from [`RUNNING`].
async fn exited_unreaped(pid: Option<Pid>, sigchld: &mut Option<UnixSignal>) {
    let (Some(pid), Some(sigchld)) = (pid, sigchld.as_mut()) else {
        return future::pending().await;
    };
    loop {
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(error) if error == rustix::io::Errno::INTR => continue,
            Err(_) => return,
        }
        if sigchld.recv().await.is_none() {
            return future::pending().await;
        }
    }
}

/// Closes the engine's input and kills its whole process group, then drops `listed` and reaps it. A session that
/// ended normally lets the engine exit by itself first without reaping its PID early. The group is killed even after
/// the engine exited, since what it started may not have. An engine killed while it lives had no chance to stop the
/// commands it runs, each a session of its own outside the group, so they are killed with it (lina#358).
async fn reap(
    mut child: Child,
    listed: Option<Listed>,
    writes: mpsc::UnboundedSender<Vec<u8>>,
    end: &End,
    stop_time: Duration,
    mut sigchld: Option<UnixSignal>,
) {
    let group = listed.as_ref().map(|listed| listed.0);
    let exited = *end == End::Closed && {
        drop(writes);
        time::timeout(stop_time, exited_unreaped(group, &mut sigchld))
            .await
            .is_ok()
    };
    // Any other end kills before the input closes: an engine that read the end of its input would start to exit
    // by itself and could write a line on the way.
    if let Some(group) = group {
        if exited {
            let _ = kill_process_group(group, Signal::KILL);
        } else {
            // It reads the process table, which blocks.
            let _ = tokio::task::spawn_blocking(move || kill_trees(&[group])).await;
        }
    }
    // Remove from `RUNNING.groups` (and wait for any in-flight `end_engines`) before reaping so the OS cannot
    // reuse `child`'s PID while a tree kill still targets it.
    drop(listed);
    let _ = child.wait().await;
}

/// Reads what the engine had already written when the session ended. The core is the only store of the session's
/// lines, so a `line` or `rewrite` in the pipe is still reported; anything else is dropped, since no one is left to
/// answer it.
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

#[cfg(test)]
mod tests {
    use rustix::process::{kill_process, test_kill_process};

    use super::*;

    #[test]
    fn a_private_key_block_the_tail_cuts_at_either_end_is_masked() {
        let started =
            redacted_tail(b"MIIEsecretbody\nmoresecret\n-----END PRIVATE KEY-----\nerror: boom\n");
        assert_eq!(
            started,
            format!("{KEY}\n{KEY}\n{KEY}\nerror: boom", KEY = redact::KEY_MASK)
        );
        let ended = redacted_tail(
            b"error: boom\n-----BEGIN RSA PRIVATE KEY-----\nMIIEsecretbody\nmoresecret",
        );
        assert_eq!(
            ended,
            format!("error: boom\n{KEY}\n{KEY}\n{KEY}", KEY = redact::KEY_MASK)
        );
        let whole = redacted_tail(
            b"before\n-----BEGIN PRIVATE KEY-----\nMIIEsecretbody\n-----END PRIVATE KEY-----\nafter",
        );
        assert_eq!(
            whole,
            format!("before\n{KEY}\n{KEY}\n{KEY}\nafter", KEY = redact::KEY_MASK)
        );
    }

    #[tokio::test]
    async fn a_line_over_the_limit_is_cut_and_the_next_line_is_read_whole() {
        let mut lines = Lines {
            reader: &b"0123456789abcdef\nok\nunfinished"[..],
            limit: 8,
            line: Vec::new(),
            complete: false,
        };
        assert!(lines.next().await.unwrap());
        assert_eq!(
            lines.line, b"012345678",
            "one byte over, which a decoder refuses"
        );
        assert!(lines.next().await.unwrap());
        assert_eq!(lines.line, b"ok");
        assert!(
            !lines.next().await.unwrap(),
            "bytes with no newline are no line"
        );
    }

    struct Cleanup {
        dir: PathBuf,
        pids: Vec<i32>,
    }

    impl Drop for Cleanup {
        fn drop(&mut self) {
            for &pid in &self.pids {
                if !gone(pid)
                    && let Some(pid) = Pid::from_raw(pid)
                {
                    let _ = kill_process(pid, Signal::KILL);
                }
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn gone(pid: i32) -> bool {
        let killed = std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit(')')
                .next()
                .is_some_and(|rest| rest.trim_start().starts_with('Z'))
        });
        killed || test_kill_process(Pid::from_raw(pid).unwrap()).is_err()
    }

    fn test_open() -> Open {
        Open {
            system_prompt: String::new(),
            tools: Vec::new(),
            models: Vec::new(),
            model: String::new(),
            effort: super::super::frame::Effort::None,
            session: "unreaped-exit-test".to_owned(),
            mcp_servers: Vec::new(),
            tool_limit: 60,
            env: super::super::frame::CommandEnv::default(),
            ended_lines: 0,
        }
    }

    #[tokio::test]
    async fn exited_engine_stays_unreaped_until_tree_cleanup_and_groups_removal() {
        let dir = std::env::temp_dir().join(format!("lina-core-pump-reap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let pid_file = dir.join("child.pid");
        let mut cleanup = Cleanup {
            dir: dir.clone(),
            pids: Vec::new(),
        };

        let mut launch = Launch::new(PathBuf::from("/bin/sh"), dir, home);
        // The child inherits stdout so Pump stays in its 1s DRAIN window after the engine exits.
        // Reading two lines (`open` and `say`) ensures a turn is in flight (`End::Exited`) when `sh` exits.
        launch.args = vec![
            "-c".into(),
            concat!(
                "sleep 30 & ",
                "printf '%s\\n' \"$!\" > \"$1.tmp\" && ",
                "mv \"$1.tmp\" \"$1\" && ",
                "printf '{\"type\":\"hello\",\"version\":1}\\n' && ",
                "printf '{\"type\":\"line\",\"line\":\"ready\"}\\n' && ",
                "IFS= read -r _ && ",
                "IFS= read -r _ && ",
                "exit 0",
            )
            .into(),
            "dummy-engine".into(),
            pid_file.clone().into_os_string(),
        ];

        let (handle, mut reports) = start(test_open(), Vec::new(), launch).unwrap();
        let engine_pid_raw = i32::try_from(handle.pid().expect("engine pid")).unwrap();
        let engine_pid = Pid::from_raw(engine_pid_raw).unwrap();
        cleanup.pids.push(engine_pid_raw);

        time::timeout(Duration::from_secs(5), async {
            loop {
                match reports.recv().await.expect("engine emits ready line") {
                    Report::Event(Event::Line(line)) if line == "ready" => break,
                    Report::Event(_) => {}
                    Report::End(end) => panic!("engine ended before ready: {}", end.name()),
                }
            }
        })
        .await
        .expect("engine did not become ready in time");

        handle.say("mid-turn", super::super::frame::When::Now, None);

        let child_pid: i32 = time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(text) = std::fs::read_to_string(&pid_file)
                    && let Ok(pid) = text.trim().parse()
                {
                    return pid;
                }
                time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("child pid file did not appear in time");
        cleanup.pids.push(child_pid);

        let exit_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match waitid(
                WaitId::Pid(engine_pid),
                WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
            ) {
                Ok(Some(_)) => break,
                Ok(None) => {}
                Err(error) => {
                    panic!(
                        "exited engine {engine_pid_raw} was already reaped before observation: {error}"
                    )
                }
            }
            assert!(
                Instant::now() < exit_deadline,
                "engine did not exit in time"
            );
            time::sleep(Duration::from_millis(10)).await;
        }

        // Stay well inside the 1s DRAIN window and verify the exited engine remains unreaped
        // while still in RUNNING.groups and while its descendant is still alive.
        let observe_until = Instant::now() + Duration::from_millis(250);
        while Instant::now() < observe_until {
            assert!(
                !matches!(reports.try_recv(), Ok(Report::End(_))),
                "session reported end before drain and tree cleanup"
            );
            let in_groups = running().groups.contains(&engine_pid);
            assert!(
                in_groups,
                "engine left RUNNING.groups before tree cleanup finished"
            );
            assert!(
                !gone(child_pid),
                "child {child_pid} died before tree cleanup"
            );
            assert!(
                matches!(
                    waitid(
                        WaitId::Pid(engine_pid),
                        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
                    ),
                    Ok(Some(_))
                ),
                "exited engine {engine_pid_raw} was reaped before tree cleanup and RUNNING.groups removal"
            );
            time::sleep(Duration::from_millis(25)).await;
        }

        let end = time::timeout(Duration::from_secs(10), async {
            loop {
                match reports.recv().await.expect("session reports end") {
                    Report::Event(_) => {}
                    Report::End(end) => return end,
                }
            }
        })
        .await
        .expect("session did not end in time");
        assert_eq!(end, End::Exited);

        let still_in_groups = running().groups.contains(&engine_pid);
        assert!(
            !still_in_groups,
            "engine stayed in RUNNING.groups after session ended"
        );
        assert!(
            matches!(
                waitid(
                    WaitId::Pid(engine_pid),
                    WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
                ),
                Err(rustix::io::Errno::CHILD)
            ),
            "engine {engine_pid_raw} was not reaped after cleanup"
        );

        let reap_deadline = Instant::now() + Duration::from_secs(2);
        while !gone(child_pid) && Instant::now() < reap_deadline {
            time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            gone(child_pid),
            "child {child_pid} survived session tree cleanup"
        );
    }
}
