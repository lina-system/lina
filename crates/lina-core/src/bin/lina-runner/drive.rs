//! Drives one run: prepares its task folder, starts the tool there in its own process group, pushes the task's branch
//! while the tool runs, and says how it ended. The wall time is the only bound. The tool's last line goes with the end,
//! and the end of a failed run's output is read for a usage limit, which the run waits out (crate::limit).

use std::convert::Infallible;
use std::fs::{self, File};
use std::future;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use rustix::process::{self, Pid, Signal};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::time::{self, Instant, MissedTickBehavior};

use lina_core::run_result::RunResult;

use crate::PAUSE;
use crate::folder::{Checkout, Folder, SetUp, note};
use crate::large::{self, Large, LargeError};
use crate::limit;
use crate::protocol::{CallError, Cause, Core, Given, Held, Report};
use lina_core::runner_tools::{Brief, Mode, Tool};

/// How long a tool has between TERM and KILL.
const GRACE: Duration = Duration::from_secs(5);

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
}

impl Process {
    /// TERM to the tool's group, KILL to whatever is left of it after the grace, then reaps the tool. A tool that
    /// already exited leaves no grace to what it started.
    async fn stop(&mut self) {
        if let Some(group) = self.group {
            let _ = process::kill_process_group(group, Signal::TERM);
        }
        let _ = time::timeout(GRACE, self.child.wait()).await;
        if let Some(group) = self.group {
            let _ = process::kill_process_group(group, Signal::KILL);
        }
        let _ = self.child.wait().await;
    }
}

/// How the wait for a tool ended.
enum Ending {
    Exit(Option<i32>),
    Wall,
    Stop,
}

/// Pushes the task's branch every `every`, and never returns: the wait for the tool drops it, which ends a push that
/// is under way.
async fn pushes(checkout: Option<&Checkout>, log: &File, every: Duration) -> Infallible {
    match checkout {
        None => future::pending().await,
        Some(checkout) => {
            let mut pushes = time::interval_at(Instant::now() + every, every);
            pushes.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                pushes.tick().await;
                checkout.push(log).await;
            }
        }
    }
}

/// The text of work/RESULT.md as the end report carries it: its first RESULT_MAX bytes, without the NUL characters the
/// store's text cannot hold. A report the core cannot store would be tried again for ever.
fn run_result(folder: &Folder) -> Option<String> {
    let bytes = fs::read(folder.work.join("RESULT.md")).ok()?;
    let mut result = String::from_utf8_lossy(&bytes).replace('\0', "");
    if result.len() > RESULT_MAX {
        note(
            &folder.log,
            "RESULT.md is long; the report carries its start",
        );
        result.truncate(result.floor_char_boundary(RESULT_MAX));
    }
    Some(result)
}

/// The path of a file work/RESULT.md names, when it is a file inside work/. A name that is missing, or that leaves
/// work/ by a `..` or a link, is skipped: the core rejects a run whose result names a file it never got.
fn inside(work: &Path, name: &str) -> Option<PathBuf> {
    let path = work.join(name).canonicalize().ok()?;
    (path.starts_with(work.canonicalize().ok()?) && path.is_file()).then_some(path)
}

/// Whether the core is away: it cannot be reached or answers a server error, so the same call may go through later.
fn away(error: &CallError) -> bool {
    match error {
        CallError::Unreachable(_) => true,
        CallError::Status(status) => status.is_server_error(),
        CallError::Address(_) => false,
    }
}

/// Uploads each file the run's result names under `artifacts:`, so the core has them when it reads the end report.
/// While the core cannot be reached or answers a server error, a file is tried again after PAUSE, until it is in or the
/// run is stopped. A file that cannot be read, or that the core refuses, is only logged, as the next try would end the
/// same: the end report goes on, and the core verifies the run without that file.
async fn upload(core: &Core, held: Held, folder: &Folder, text: &str) {
    let Some(run_result) = RunResult::parse(text) else {
        return;
    };
    for name in &run_result.artifacts {
        let Some(path) = inside(&folder.work, name) else {
            note(
                &folder.log,
                format_args!("{name} is not a file of work/; not uploaded"),
            );
            continue;
        };
        // A file over the pointer limit goes to the large-file store, and waits for the core as any upload does: its
        // address is the core's to sign.
        let large = loop {
            match large::upload(core, held, name, &path).await {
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
            Ok(Large::Stored) => continue,
            Ok(Large::ByCore) => {}
            Err(error) => {
                note(
                    &folder.log,
                    format_args!("could not upload {name}: {error}"),
                );
                continue;
            }
        }
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(error) => {
                note(
                    &folder.log,
                    format_args!("could not upload {name}: {error}"),
                );
                continue;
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

/// The last LOG_TAIL bytes of what log.txt got from `from` on.
fn appended(folder: &Folder, from: u64) -> io::Result<String> {
    let mut log = File::open(folder.log_path())?;
    let start = from.max(log.metadata()?.len().saturating_sub(LOG_TAIL));
    log.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    log.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// A set-up that did not finish ends the run with no exit code.
fn failed(cause: Cause) -> Report {
    Report {
        cause,
        exit_code: None,
        result: None,
        head: None,
        limit_until: None,
        line: None,
    }
}

async fn start(
    folder: &Folder,
    given: &Given,
    tool: Option<(&'static Tool, PathBuf, Mode)>,
    disk: u64,
) -> Result<(Process, Option<Checkout>), SetUp> {
    let (tool, binary, mode) =
        tool.ok_or_else(|| SetUp::Missing(given.tool.clone().unwrap_or_default()))?;
    let prepared = folder.prepare(given, tool, disk).await?;
    let log_from = folder.log.metadata()?.len();
    let stdin = match tool.brief {
        Brief::Stdin => Stdio::from(File::open(folder.brief())?),
        Brief::After(_) => Stdio::null(),
    };
    let child = Command::new(binary)
        .args(tool.args(mode, &prepared.brief, prepared.continued))
        .current_dir(&folder.work)
        .process_group(0)
        .stdin(stdin)
        .stdout(folder.log.try_clone()?)
        .stderr(folder.log.try_clone()?)
        .spawn()?;
    let group = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw);
    let process = Process {
        child,
        group,
        log_from,
    };
    Ok((process, prepared.checkout))
}

/// Waits for the tool to exit, pushing every `push_every` beside the wait, so a push that stalls holds back neither
/// the stop nor the wall time. Then pushes once more, for at most PUSH_LIMIT and still open to the stop.
async fn watch(
    folder: &Folder,
    mut tool: Process,
    checkout: Option<Checkout>,
    limits: Limits,
    wall: Instant,
    stop: &mut oneshot::Receiver<()>,
) -> Option<Report> {
    // What origin had before this run: the head it reports is only a commit it pushed itself.
    let before = match &checkout {
        Some(checkout) => checkout.pushed().await,
        None => None,
    };
    let ending = tokio::select! {
        status = tool.child.wait() => Ending::Exit(status.ok().and_then(|status| status.code())),
        () = time::sleep_until(wall) => Ending::Wall,
        _ = &mut *stop => Ending::Stop,
        never = pushes(checkout.as_ref(), &folder.log, limits.push_every) => match never {},
    };
    let (cause, exit_code, limit_until, line) = match ending {
        Ending::Exit(exit_code) => {
            // What the tool left running ends with it, before the last push and the task's next run.
            tool.stop().await;
            // Read before the last push writes there: a tool that failed may say it hit its usage limit.
            let added = appended(folder, tool.log_from).ok();
            let limit_until = match exit_code {
                Some(0) => None,
                _ => added
                    .as_deref()
                    .and_then(|text| limit::reset(text, SystemTime::now())),
            };
            (
                Cause::Exit,
                exit_code,
                limit_until,
                added.as_deref().and_then(last_line),
            )
        }
        Ending::Wall => {
            tool.stop().await;
            // Before the note below, so the line is the tool's and not the runner's.
            let line = appended(folder, tool.log_from)
                .ok()
                .as_deref()
                .and_then(last_line);
            note(&folder.log, "the tool reached the wall time; stopping it");
            (Cause::Timeout, None, None, line)
        }
        Ending::Stop => {
            tool.stop().await;
            return None;
        }
    };
    let mut head = None;
    if let Some(checkout) = &checkout {
        tokio::select! {
            () = checkout.push(&folder.log) => {}
            () = time::sleep(PUSH_LIMIT) => note(&folder.log, "the last push did not end; it is given up"),
            _ = &mut *stop => return None,
        }
        // Read from the clone, so a push that was cut off after origin took it still counts.
        head = checkout
            .pushed()
            .await
            .filter(|pushed| Some(pushed) != before.as_ref());
    }
    Some(Report {
        cause,
        exit_code,
        result: run_result(folder),
        head,
        limit_until,
        line,
    })
}

/// Drives the run to its end report. None when the core stopped it: its claim no longer holds the run, so nothing is
/// reported. The stop and the wall time also end a set-up that is under way, such as a clone that stalls.
pub async fn drive(
    core: &Core,
    folder: &Path,
    given: Given,
    tool: Option<(&'static Tool, PathBuf, Mode)>,
    limits: Limits,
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
        started = start(&folder, &given, tool, limits.disk) => started,
    };
    match started {
        Ok((tool, checkout)) => {
            let report = watch(&folder, tool, checkout, limits, wall, stop).await?;
            if report.limit_until.is_none()
                && let Some(text) = &report.result
            {
                let held = Held {
                    run: given.run,
                    claim: given.claim,
                };
                tokio::select! {
                    () = upload(core, held, &folder, text) => {}
                    _ = &mut *stop => return None,
                }
            }
            Some(report)
        }
        Err(error) => {
            note(&folder.log, format_args!("the set-up failed: {error}"));
            Some(failed(Cause::Exit))
        }
    }
}
