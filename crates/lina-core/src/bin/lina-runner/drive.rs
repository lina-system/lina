//! Drives one run: prepares its task folder, starts the tool there in its own process group, pushes the task's branch
//! while the tool runs, and says how it ended. The wall time is the only bound. The tool's last line goes with the end,
//! and the end of a failed run's output is read for a usage limit, which the run waits out (crate::limit). Nothing of a
//! run with secrets leaves the machine before it was searched for their values (crate::secrets).

use std::fs::{self, File};
use std::future;
use std::io::{self, PipeReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use rustix::process::{self, Pid, Signal};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{self, Instant, MissedTickBehavior};

use lina_core::redact::Exact;
use lina_core::run_result::RunResult;

use crate::PAUSE;
use crate::folder::{Checkout, Folder, SetUp, note};
use crate::hold;
use crate::large::{self, Large, LargeError};
use crate::limit;
use crate::notes;
use crate::protocol::{CallError, Cause, Core, Given, Handed, Held, Leak, Report};
use crate::secrets::{self, Search};
use lina_core::runner_tools::{Brief, Mode, Tool};

/// How long a tool has between TERM and KILL, and what it wrote has to reach log.txt once its group is gone.
const GRACE: Duration = Duration::from_secs(5);

/// The most of the tool's output the copy into log.txt reads at once: what a pipe holds.
const PIPE: usize = 64 * 1024;

/// The most of RESULT.md an end report carries.
const RESULT_MAX: usize = 64 * 1024;

/// The most of what a failed run wrote to log.txt that is read for a usage limit: the end, where the tool says why.
const LOG_TAIL: u64 = 16 * 1024;

/// How long the push after the tool's end may take before the run is reported without it.
const PUSH_LIMIT: Duration = Duration::from_secs(600);

#[derive(Clone, Copy)]
pub struct Limits {
    pub push_every: Duration,
    pub wall: Duration,
    /// The disk limit of the runner's folder, in GiB.
    pub disk: u64,
}

/// A started tool. It leads its own process group, so a stop reaches whatever it started.
struct Process {
    child: Child,
    group: Option<Pid>,
    /// The length of log.txt when the tool started: what follows is this run's.
    log_from: u64,
    /// tasks/<task id>/secrets/ of a run with secrets.
    secrets: Option<PathBuf>,
    /// The copy of the tool's output into log.txt through the mask, for a run with secrets or one that takes notes.
    copy: Option<JoinHandle<()>>,
    /// The tool takes notes, so what it writes is a stream of events (crate::notes).
    events: bool,
}

impl Process {
    /// TERM to the tool's group, KILL to whatever is left of it after the grace, then reaps the tool. A tool that
    /// already exited leaves no grace to what it started. Then the run's secret files go, and the copy of its output
    /// has GRACE to finish: a process that left the group may hold the pipe open for ever.
    async fn stop(&mut self, log: &File) {
        if let Some(group) = self.group {
            let _ = process::kill_process_group(group, Signal::TERM);
        }
        let _ = time::timeout(GRACE, self.child.wait()).await;
        if let Some(group) = self.group {
            let _ = process::kill_process_group(group, Signal::KILL);
        }
        let _ = self.child.wait().await;
        if let Some(secrets) = self.secrets.take() {
            removed(&secrets, log);
        }
        if let Some(copy) = self.copy.take() {
            let _ = time::timeout(GRACE, copy).await;
        }
    }
}

/// Removes a run's secrets folder, and says so in log.txt when it could not.
fn removed(secrets: &Path, log: &File) {
    if let Err(error) = secrets::remove(secrets) {
        note(
            log,
            format_args!("could not remove the run's secrets: {error}"),
        );
    }
}

/// How the wait for a tool ended.
enum Ending {
    Exit(Option<i32>),
    Wall,
    Stop,
    /// A push found a value of the run's secrets.
    Leak(Leak),
}

/// Pushes the task's branch every `every`, until a push finds a value of the run's secrets. Until then it does not
/// return: the wait for the tool drops it, which ends a push that is under way.
async fn pushes(
    checkout: Option<&Checkout>,
    log: &File,
    every: Duration,
    secrets: &[Handed],
) -> Leak {
    match checkout {
        None => future::pending().await,
        Some(checkout) => {
            let mut pushes = time::interval_at(Instant::now() + every, every);
            pushes.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                pushes.tick().await;
                if let Some(leak) = checkout.push(log, secrets).await {
                    return leak;
                }
            }
        }
    }
}

/// The text of work/RESULT.md as the end report carries it: its first RESULT_MAX bytes, without the NUL characters the
/// store's text cannot hold, or a leak if any secret appears in the full file. A report the core cannot store would be
/// tried again for ever.
fn run_result(folder: &Folder, secrets: &[Handed]) -> Result<Option<String>, Leak> {
    let Ok(bytes) = fs::read(folder.work.join("RESULT.md")) else {
        return Ok(None);
    };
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

/// The path of a file work/RESULT.md names, when it is a file inside work/. A name that is missing, or that leaves
/// work/ by a `..` or a link, is skipped: the core rejects a run whose result names a file it never got.
fn inside(work: &Path, name: &str) -> Option<PathBuf> {
    let path = work.join(name).canonicalize().ok()?;
    (path.starts_with(work.canonicalize().ok()?) && path.is_file()).then_some(path)
}

/// Whether `path`, from [`inside`], is work/RESULT.md itself, however the run spelled its name.
fn is_result(work: &Path, path: &Path) -> bool {
    work.join("RESULT.md")
        .canonicalize()
        .is_ok_and(|result| result == path)
}

/// Whether the core is away: it cannot be reached or answers a server error, so the same call may go through later.
fn away(error: &CallError) -> bool {
    match error {
        CallError::Unreachable(_) => true,
        CallError::Status(status) => status.is_server_error(),
        CallError::Address(_) => false,
    }
}

/// The leak of this item's value in what the run names `file`.
fn leak(handed: &Handed, file: &str) -> Leak {
    Leak {
        item: handed.item.clone(),
        file: file.to_owned(),
    }
}

/// Sends the file at `path` as the run's file `name`. While the core cannot be reached or answers a server error, it is
/// tried again after PAUSE, until it is in or the run is stopped. A file that cannot be read, or that the core refuses,
/// is only logged, as the next try would end the same.
async fn send(core: &Core, held: Held, folder: &Folder, name: &str, path: &Path) {
    // A file over the pointer limit goes to the large-file store, and waits for the core as any upload does: its
    // address is the core's to sign.
    let large = loop {
        match large::upload(core, held, name, path).await {
            Err(LargeError::Core(error)) if away(&error) => {
                note(
                    &folder.log,
                    format_args!("could not upload {name}: {error}; trying again"),
                );
                time::sleep(PAUSE).await;
            }
            large => break large,
        }
    };
    match large {
        Ok(Large::Stored) => return,
        Ok(Large::ByCore) => {}
        Err(error) => {
            note(
                &folder.log,
                format_args!("could not upload {name}: {error}"),
            );
            return;
        }
    }
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) => {
            note(
                &folder.log,
                format_args!("could not upload {name}: {error}"),
            );
            return;
        }
    };
    while let Err(error) = core.upload(held, name, bytes.clone()).await {
        if !away(&error) {
            note(
                &folder.log,
                format_args!("could not upload {name}: {error}"),
            );
            break;
        }
        note(
            &folder.log,
            format_args!("could not upload {name}: {error}; trying again"),
        );
        time::sleep(PAUSE).await;
    }
}

/// Uploads each file the run's result names under `artifacts:`, so the core has them when it reads the end report. The
/// result itself is the run's report to the core, not a file for the person, so a name that is RESULT.md is skipped. A
/// file that is not sent is only logged: the end report goes on, and the core verifies the run without that file. A run
/// with secrets sends a copy of each file, taken once beside work/ and searched as it is taken, so a process the tool
/// left running cannot write to what is sent after the search. A copy that holds a value is the leak, and no file goes
/// after it.
async fn upload(
    core: &Core,
    held: Held,
    folder: &Folder,
    text: &str,
    secrets: &[Handed],
) -> Option<Leak> {
    let run_result = RunResult::parse(text)?;
    for name in &run_result.artifacts {
        let Some(path) = inside(&folder.work, name) else {
            note(
                &folder.log,
                format_args!("{name} is not a file of work/; not uploaded"),
            );
            continue;
        };
        if is_result(&folder.work, &path) {
            note(
                &folder.log,
                format_args!("{name} is the run's result, not an artifact; not uploaded"),
            );
            continue;
        }
        if secrets.is_empty() {
            send(core, held, folder, name, &path).await;
            continue;
        }
        let copy = folder.upload();
        let found = secrets::snapshot(&path, &copy, secrets).await;
        if let Ok(None) = found {
            send(core, held, folder, name, &copy).await;
        }
        let _ = fs::remove_file(&copy);
        match found {
            Ok(None) => {}
            Ok(Some(handed)) => return Some(leak(handed, name)),
            Err(error) => note(
                &folder.log,
                format_args!("could not upload {name}: {error}"),
            ),
        }
    }
    None
}

/// The tool's last non-empty line in `text`, without a NUL the store's text cannot hold.
fn last_line(text: &str) -> Option<String> {
    let line = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())?
        .trim()
        .replace('\0', "");
    if line.is_empty() { None } else { Some(line) }
}

/// The last LOG_TAIL bytes of what log.txt got from `from` on, masked across the cut boundary; of a stream of events,
/// only the plain lines in them.
fn appended(folder: &Folder, from: u64, events: bool, secrets: &[Handed]) -> io::Result<String> {
    let mut log = File::open(folder.log_path())?;
    let tail_start = from.max(log.metadata()?.len().saturating_sub(LOG_TAIL));
    // JSON escaping in secrets::mask can expand a secret up to 6x (`\u00xx`), so overlapping by that bound covers any
    // value straddling `tail_start`.
    let overlap = u64::try_from(
        secrets
            .iter()
            .map(|handed| handed.value.len().saturating_mul(6))
            .max()
            .unwrap_or(0),
    )
    .unwrap_or(u64::MAX);
    let read_start = from.max(tail_start.saturating_sub(overlap));
    log.seek(SeekFrom::Start(read_start))?;
    let mut bytes = Vec::new();
    log.read_to_end(&mut bytes)?;
    let masked = if secrets.is_empty() {
        bytes
    } else {
        let prefix_len = usize::try_from(tail_start - read_start)
            .unwrap_or(bytes.len())
            .min(bytes.len());
        let mut mask = secrets::mask(secrets);
        let _ = mask.push(&bytes[..prefix_len]);
        let mut out = mask.push(&bytes[prefix_len..]);
        out.extend(mask.end());
        out
    };
    let text = String::from_utf8_lossy(&masked);
    Ok(if events {
        notes::plain(&text, tail_start > from)
    } else {
        text.into_owned()
    })
}

/// A set-up that did not finish ends the run with no exit code.
fn failed(cause: Cause) -> Report {
    Report {
        cause,
        exit_code: None,
        result: None,
        head: None,
        limit_until: None,
        leak: None,
        line: None,
    }
}

/// Copies the tool's output into log.txt through the mask, until every process that holds the pipe has closed it.
fn copy(mut output: PipeReader, mut log: File, mut mask: Exact) {
    let mut chunk = vec![0; PIPE];
    loop {
        let read = match output.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let _ = log.write_all(&mask.push(&chunk[..read]));
    }
    let _ = log.write_all(&mask.end());
}

/// Starts the tool with its output through one pipe, which a thread of its own copies into log.txt through the mask of
/// the run's secrets, so no value is written there. The secrets' variables and files are set first. With `result`, the
/// tool writes a stream of events, and the copy signals the first result in it.
fn spawn_piped(
    mut command: Command,
    secrets_dir: &Path,
    secrets: &[Handed],
    log: &File,
    result: Option<oneshot::Sender<()>>,
) -> io::Result<(Child, JoinHandle<()>)> {
    secrets::hand(secrets_dir, secrets, &mut command)?;
    let (output, input) = io::pipe()?;
    let log = log.try_clone()?;
    command.stdout(input.try_clone()?).stderr(input);
    let child = command.spawn()?;
    // The command holds the pipe's write ends: dropped, they are the tool's alone, and the copy ends with the last
    // process that holds one.
    drop(command);
    let mask = secrets::mask(secrets);
    let copy = tokio::task::spawn_blocking(move || match result {
        Some(result) => notes::copy(output, log, mask, result),
        None => copy(output, log, mask),
    });
    Ok((child, copy))
}

async fn start(
    folder: &Folder,
    given: &Given,
    tool: Option<(&'static Tool, PathBuf, Mode)>,
    disk: u64,
    led: &OnceLock<Pid>,
    noted: mpsc::UnboundedReceiver<String>,
) -> Result<(Process, Option<Checkout>), SetUp> {
    let (tool, binary, mode) =
        tool.ok_or_else(|| SetUp::Missing(given.tool.clone().unwrap_or_default()))?;
    let prepared = folder.prepare(given, tool, disk).await?;
    let log_from = folder.log.metadata()?.len();
    let events = tool.notes.is_some();
    let stdin = match tool.brief {
        _ if events => Stdio::piped(),
        Brief::Stdin => Stdio::from(File::open(folder.brief())?),
        Brief::After(_) => Stdio::null(),
    };
    let [tasks, files] = folder.shared();
    let mut command = hold::command(&binary, tool, mode, &[&folder.work, &tasks, &files])?;
    command
        .args(tool.args(mode, &prepared.brief, prepared.continued))
        .args(tool.notes.unwrap_or_default())
        .current_dir(&folder.work)
        .process_group(0)
        .stdin(stdin);
    if let Some(gpu) = given.gpu {
        // The index is nvidia-smi's, which counts by PCI bus; CUDA's own default order may differ.
        command
            .env("CUDA_DEVICE_ORDER", "PCI_BUS_ID")
            .env("CUDA_VISIBLE_DEVICES", gpu.to_string());
    }
    // Opened before the start, so a failure here leaves no tool running.
    let writer_log = folder.log.try_clone()?;
    let (result, resulted) = oneshot::channel();
    let (mut child, secrets, copy) = if given.secrets.is_empty() && !events {
        let child = command
            .stdout(folder.log.try_clone()?)
            .stderr(folder.log.try_clone()?)
            .spawn()?;
        (child, None, None)
    } else {
        let dir = folder.secrets();
        let result = events.then_some(result);
        match spawn_piped(command, &dir, &given.secrets, &folder.log, result) {
            Ok((child, copy)) => (child, Some(dir), Some(copy)),
            Err(error) => {
                removed(&dir, &folder.log);
                return Err(error.into());
            }
        }
    };
    // Only a tool that takes notes has a pipe here. Its writer is a task of its own, which lives as long as the run is
    // held, so a note that comes late is still logged.
    if let Some(input) = child.stdin.take() {
        let brief = prepared.brief;
        tokio::spawn(notes::hand(input, brief, noted, resulted, writer_log));
    }
    let group = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw);
    // No await since the spawn, so a stop cannot drop the set-up between the two.
    if let Some(group) = group {
        let _ = led.set(group);
    }
    let process = Process {
        child,
        group,
        log_from,
        secrets,
        copy,
        events,
    };
    Ok((process, prepared.checkout))
}

/// The report of how the tool ended, once its process group is gone, with no result and no head yet. None for a
/// stop.
async fn ended(
    folder: &Folder,
    mut tool: Process,
    ending: Ending,
    secrets: &[Handed],
) -> Option<Report> {
    let mut report = Report {
        cause: Cause::Exit,
        exit_code: None,
        result: None,
        head: None,
        limit_until: None,
        leak: None,
        line: None,
    };
    match ending {
        Ending::Exit(exit_code) => {
            // What the tool left running ends with it, before the last push and the task's next run.
            tool.stop(&folder.log).await;
            // Read before the last push writes there: a tool that failed may say it hit its usage limit.
            let added = appended(folder, tool.log_from, tool.events, secrets).ok();
            report.limit_until = match exit_code {
                Some(0) => None,
                _ => added
                    .as_deref()
                    .and_then(|text| limit::reset(text, SystemTime::now())),
            };
            report.line = added.as_deref().and_then(last_line);
            report.exit_code = exit_code;
        }
        Ending::Wall => {
            tool.stop(&folder.log).await;
            // Before the note below, so the line is the tool's and not the runner's.
            report.line = appended(folder, tool.log_from, tool.events, secrets)
                .ok()
                .as_deref()
                .and_then(last_line);
            note(&folder.log, "the tool reached the wall time; stopping it");
            report.cause = Cause::Timeout;
        }
        Ending::Leak(leak) => {
            tool.stop(&folder.log).await;
            report.leak = Some(leak);
        }
        Ending::Stop => {
            tool.stop(&folder.log).await;
            return None;
        }
    }
    Some(report)
}

/// Waits for the tool to exit, pushing every `push_every` beside the wait, so a push that stalls holds back neither
/// the stop nor the wall time. Then pushes once more, for at most PUSH_LIMIT and still open to the stop. A value of the
/// run's secrets that a push or RESULT.md holds ends the run with no result, and nothing more is pushed.
async fn watch(
    folder: &Folder,
    mut tool: Process,
    checkout: Option<Checkout>,
    secrets: &[Handed],
    limits: Limits,
    wall: Instant,
    stop: &mut oneshot::Receiver<()>,
) -> Option<Report> {
    // What origin had before this run: the head it reports is only a commit it pushed itself.
    let before = match &checkout {
        Some(checkout) => checkout.pushed(),
        None => None,
    };
    let ending = tokio::select! {
        status = tool.child.wait() => Ending::Exit(status.ok().and_then(|status| status.code())),
        () = time::sleep_until(wall) => Ending::Wall,
        _ = &mut *stop => Ending::Stop,
        leak = pushes(checkout.as_ref(), &folder.log, limits.push_every, secrets) => Ending::Leak(leak),
    };
    let mut report = ended(folder, tool, ending, secrets).await?;
    report.line = report.line.map(|line| secrets::masked(secrets, &line));
    if let Some(checkout) = &checkout {
        if report.leak.is_none() {
            tokio::select! {
                leak = checkout.push(&folder.log, secrets) => report.leak = leak,
                () = time::sleep(PUSH_LIMIT) => note(&folder.log, "the last push did not end; it is given up"),
                _ = &mut *stop => return None,
            }
        }
        // Read from the clone, so a push that was cut off after origin took it still counts.
        report.head = checkout
            .pushed()
            .filter(|pushed| Some(pushed) != before.as_ref());
    }
    if report.leak.is_none() {
        match run_result(folder, secrets) {
            Ok(result) => report.result = result,
            Err(found) => report.leak = Some(found),
        }
    }
    if report.leak.is_some() {
        report.result = None;
        report.limit_until = None;
    }
    Some(report)
}

/// What ties a drive to the run the runner holds: `led` gets the tool's process group once the tool starts, and `notes`
/// brings the notes the core hands out for the run.
pub struct Ties<'a> {
    pub led: &'a OnceLock<Pid>,
    pub notes: mpsc::UnboundedReceiver<String>,
}

/// Drives the run to its end report. None when the core stopped it: its claim no longer holds the run, so nothing is
/// reported. The stop and the wall time also end a set-up that is under way, such as a clone that stalls.
pub async fn drive(
    core: &Core,
    folder: &Path,
    given: Given,
    tool: Option<(&'static Tool, PathBuf, Mode)>,
    limits: Limits,
    ties: Ties<'_>,
    stop: &mut oneshot::Receiver<()>,
) -> Option<Report> {
    // Off the runtime's threads: it waits for a sweep that is under way.
    let (root, task) = (folder.to_owned(), given.task);
    let opened = tokio::task::spawn_blocking(move || Folder::open(&root, task))
        .await
        .map_err(io::Error::other)
        .and_then(|opened| opened);
    let folder = match opened {
        Ok(folder) => folder,
        Err(error) => {
            eprintln!("lina-runner: run {}: {error}", given.run);
            return Some(failed(Cause::Exit));
        }
    };
    let wall = Instant::now() + limits.wall;
    let started = tokio::select! {
        // First, so a run that was stopped while it waited for the task's last drive starts no tool.
        biased;
        _ = &mut *stop => return None,
        () = time::sleep_until(wall) => {
            note(&folder.log, "the set-up reached the wall time");
            return Some(failed(Cause::Timeout));
        }
        started = start(&folder, &given, tool, limits.disk, ties.led, ties.notes) => started,
    };
    match started {
        Ok((tool, checkout)) => {
            let mut report =
                watch(&folder, tool, checkout, &given.secrets, limits, wall, stop).await?;
            if report.limit_until.is_none()
                && let Some(text) = &report.result
            {
                let held = Held {
                    run: given.run,
                    claim: given.claim,
                };
                let leak = tokio::select! {
                    leak = upload(core, held, &folder, text, &given.secrets) => leak,
                    _ = &mut *stop => return None,
                };
                if leak.is_some() {
                    report.result = None;
                    report.leak = leak;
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
            Some(report)
        }
        Err(error) => {
            note(&folder.log, format_args!("the set-up failed: {error}"));
            Some(failed(Cause::Exit))
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    struct TempFolder {
        root: PathBuf,
        folder: Folder,
    }

    impl TempFolder {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "lina-runner-drive-{name}-{}-{}",
                std::process::id(),
                Uuid::new_v4()
            ));
            let _ = fs::remove_dir_all(&root);
            let folder = Folder::open(&root, Uuid::new_v4()).unwrap();
            fs::create_dir_all(&folder.work).unwrap();
            Self { root, folder }
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn handed(env: &str, value: &[u8]) -> Handed {
        Handed {
            item: "api".to_owned(),
            env: env.to_owned(),
            file: false,
            value: value.to_vec(),
        }
    }

    #[test]
    fn a_secret_straddling_result_max_is_caught_as_a_leak() {
        let temp = TempFolder::new("result-straddle");
        let secret = b"sk-test-secret-straddle-value";
        let secrets = [handed("API_KEY", secret)];

        let mut content = vec![b'a'; RESULT_MAX - 5];
        content.extend_from_slice(secret);
        fs::write(temp.folder.work.join("RESULT.md"), content).unwrap();

        let err = run_result(&temp.folder, &secrets).unwrap_err();
        assert_eq!(err.item, "api");
        assert_eq!(err.file, "RESULT.md");

        // A secret split by NUL or placed entirely past RESULT_MAX is also caught before truncation.
        let mut nul_split = vec![b'a'; RESULT_MAX - 5];
        nul_split.extend_from_slice(&secret[..5]);
        nul_split.push(0);
        nul_split.extend_from_slice(&secret[5..]);
        fs::write(temp.folder.work.join("RESULT.md"), nul_split).unwrap();
        assert!(run_result(&temp.folder, &secrets).is_err());

        let mut after_limit = vec![b'a'; RESULT_MAX + 64];
        after_limit.extend_from_slice(secret);
        fs::write(temp.folder.work.join("RESULT.md"), after_limit).unwrap();
        assert!(run_result(&temp.folder, &secrets).is_err());

        // A clean RESULT.md longer than RESULT_MAX still truncates cleanly without error.
        fs::write(
            temp.folder.work.join("RESULT.md"),
            vec![b'a'; RESULT_MAX + 64],
        )
        .unwrap();
        let Ok(Some(clean)) = run_result(&temp.folder, &secrets) else {
            panic!("expected clean result");
        };
        assert_eq!(clean.len(), RESULT_MAX);
    }

    #[test]
    fn a_secret_straddling_log_tail_is_masked() {
        let temp = TempFolder::new("log-tail-straddle");
        let secret = b"sk-test-secret-straddle-value";
        let secrets = [handed("API_KEY", secret)];

        // Put `secret` across the `LOG_TAIL` cut boundary on the last line of log.txt.
        let mut content = vec![b'x'; 200];
        content.extend_from_slice(secret);
        content.extend_from_slice(&vec![b'y'; LOG_TAIL as usize - (secret.len() - 5)]);
        fs::write(temp.folder.log_path(), content).unwrap();

        let added = appended(&temp.folder, 0, false, &secrets).unwrap();
        let line = last_line(&added)
            .map(|line| secrets::masked(&secrets, &line))
            .unwrap();
        assert!(
            !line.contains("secret-straddle-value"),
            "partial secret leaked in line: {line}"
        );
        assert!(
            line.contains("[secret API_KEY]"),
            "expected masked marker in line: {line}"
        );

        // With `events == true`, a secret straddling `LOG_TAIL` is also masked before plain lines are extracted.
        let mut events = vec![b'x'; 200];
        events.extend_from_slice(secret);
        events.extend_from_slice(&vec![b'y'; LOG_TAIL as usize - (secret.len() - 5)]);
        events.extend_from_slice(b"\n{\"type\":\"assistant\",\"text\":\"ok\"}\nfinal line\n");
        fs::write(temp.folder.log_path(), events).unwrap();
        let added = appended(&temp.folder, 0, true, &secrets).unwrap();
        assert!(!added.contains("secret-straddle-value"));
        assert_eq!(added, "final line");
    }
}
