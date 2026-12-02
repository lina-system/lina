//! Drives one run: prepares its task folder, starts the tool there in its own process group, pushes the task's branch
//! while the tool runs, and says how it ended. No rule looks at the tool's output; the wall time is the only bound.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use rustix::process::{self, Pid, Signal};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::time::{self, Instant, MissedTickBehavior};

use crate::folder::{Checkout, Folder, SetUp, note};
use crate::protocol::{Cause, Given, Report};
use crate::tools::{Brief, Tool};

/// How long a tool has between TERM and KILL.
const GRACE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub struct Limits {
    pub push_every: Duration,
    pub wall: Duration,
}

/// A started tool, and the clone it works in when the task has one.
struct Running {
    child: Child,
    /// The tool leads its own process group, so a stop reaches whatever it started.
    group: Option<Pid>,
    checkout: Option<Checkout>,
}

impl Running {
    /// TERM to the tool's group, KILL to whatever is left of it after the grace, then reaps the tool.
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

    async fn push(&self, log: &File, head: &mut Option<String>) {
        if let Some(checkout) = &self.checkout
            && let Some(pushed) = checkout.push(log).await
        {
            *head = Some(pushed);
        }
    }
}

/// A set-up that failed ends the run as an exit with no exit code.
fn failed() -> Report {
    Report {
        cause: Cause::Exit,
        exit_code: None,
        memo: None,
        head: None,
    }
}

async fn start(
    folder: &Folder,
    given: &Given,
    tool: Option<(&'static Tool, PathBuf)>,
) -> Result<Running, SetUp> {
    let (tool, binary) =
        tool.ok_or_else(|| SetUp::Missing(given.tool.clone().unwrap_or_default()))?;
    let prepared = folder.prepare(given).await?;
    let stdin = match tool.brief {
        Brief::Stdin => Stdio::from(File::open(folder.brief())?),
        Brief::After(_) => Stdio::null(),
    };
    let child = Command::new(binary)
        .args(tool.args(&given.brief, prepared.continued))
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
    Ok(Running {
        child,
        group,
        checkout: prepared.checkout,
    })
}

/// Waits for the tool to exit, pushing every `push_every` and stopping it at the wall time, then pushes once more.
async fn watch(
    folder: &Folder,
    mut running: Running,
    limits: Limits,
    mut stop: oneshot::Receiver<()>,
) -> Option<Report> {
    let wall = time::sleep(limits.wall);
    tokio::pin!(wall);
    let mut pushes = time::interval_at(Instant::now() + limits.push_every, limits.push_every);
    pushes.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut head = None;
    let (cause, exit_code) = loop {
        tokio::select! {
            status = running.child.wait() => break (Cause::Exit, status.ok().and_then(|status| status.code())),
            () = &mut wall => {
                note(&folder.log, "the tool reached the wall time; stopping it");
                running.stop().await;
                break (Cause::Timeout, None);
            }
            _ = &mut stop => {
                running.stop().await;
                return None;
            }
            _ = pushes.tick() => running.push(&folder.log, &mut head).await,
        }
    };
    running.push(&folder.log, &mut head).await;
    Some(Report {
        cause,
        exit_code,
        memo: fs::read_to_string(folder.work.join("RESULT.md")).ok(),
        head,
    })
}

/// Drives the run to its end report. None when the core stopped it: its claim no longer holds the run, so nothing is
/// reported.
pub async fn drive(
    folder: &Path,
    given: Given,
    tool: Option<(&'static Tool, PathBuf)>,
    limits: Limits,
    stop: oneshot::Receiver<()>,
) -> Option<Report> {
    let folder = match Folder::open(folder, given.task) {
        Ok(folder) => folder,
        Err(error) => {
            eprintln!("lina-runner: run {}: {error}", given.run);
            return Some(failed());
        }
    };
    match start(&folder, &given, tool).await {
        Ok(running) => watch(&folder, running, limits, stop).await,
        Err(error) => {
            note(&folder.log, format_args!("the set-up failed: {error}"));
            Some(failed())
        }
    }
}
