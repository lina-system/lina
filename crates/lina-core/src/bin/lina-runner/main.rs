//! `lina-runner`, the work machine's half of the runner protocol (build 3 design on lina#1306): it polls the core for
//! runs, drives each in its task's folder with a coding tool, holds their leases with its polls and reports each end.
//! It reads only its folder: state.json, which the join writes, and tasks/.

mod drive;
mod folder;
mod protocol;
mod tools;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use std::{env, fs, io};

use serde::Deserialize;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use uuid::Uuid;

use drive::Limits;
use protocol::{Core, Given, Held, Report};
use tools::Tool;

const USAGE: &str = "usage: lina-runner run <folder> [--push-every <seconds>] [--wall <seconds>]";

const DEFAULT_LIMITS: Limits = Limits {
    push_every: Duration::from_secs(600),
    wall: Duration::from_secs(12 * 60 * 60),
};

/// The wait before the next round after a call to the core failed.
const PAUSE: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("{USAGE}")]
    Usage,
    #[error("could not read state.json: {0}")]
    Read(#[from] io::Error),
    #[error("state.json is not valid: {0}")]
    State(#[from] serde_json::Error),
    #[error(transparent)]
    Client(#[from] reqwest::Error),
}

/// state.json of the runner's folder.
#[derive(Deserialize)]
struct State {
    core: String,
    token: String,
    /// The runs it drives at once.
    room: u32,
}

/// A run the machine holds. Its claim goes with every poll in either state, so the lease holds until the end report
/// is in.
enum Holding {
    /// The tool runs; sending stops it.
    Running(oneshot::Sender<()>),
    /// The end report waits to be delivered.
    Ended(Report),
}

struct Runner {
    folder: PathBuf,
    core: Core,
    room: u32,
    limits: Limits,
    tools: Vec<(&'static Tool, PathBuf)>,
    held: HashMap<Uuid, (Uuid, Holding)>,
    /// The last drive of each task. The task's next run starts when it is over, so a tool that is still being stopped
    /// never shares the folder with the tool that follows it.
    drives: HashMap<Uuid, JoinHandle<()>>,
    ended: mpsc::UnboundedSender<(Uuid, Report)>,
}

impl Runner {
    /// Delivers each pending end report; one the core took or refused as stale is done, one that failed waits for the
    /// next round.
    async fn deliver(&mut self) {
        let mut done = Vec::new();
        for (&run, (claim, holding)) in &self.held {
            let Holding::Ended(report) = holding else {
                continue;
            };
            match self.core.end(Held { run, claim: *claim }, report).await {
                Ok(()) => done.push(run),
                Err(error) => eprintln!("lina-runner: run {run}: {error}"),
            }
        }
        for run in done {
            self.held.remove(&run);
        }
    }

    /// One poll: stops what the core no longer gives this machine, starts the run it gives, and returns the pause
    /// before the next.
    async fn poll(&mut self) -> Duration {
        let room = self
            .room
            .saturating_sub(u32::try_from(self.held.len()).unwrap_or(u32::MAX));
        let names: Vec<&str> = self.tools.iter().map(|(tool, _)| tool.name).collect();
        let claims: Vec<Held> = self
            .held
            .iter()
            .map(|(&run, &(claim, _))| Held { run, claim })
            .collect();
        let answer = match self.core.poll(room, &names, &claims).await {
            Ok(answer) => answer,
            Err(error) => {
                eprintln!("lina-runner: {error}");
                return PAUSE;
            }
        };
        for run in answer.stop {
            // Forgotten with no report: its claim no longer holds the run.
            if let Some((_, Holding::Running(stop))) = self.held.remove(&run) {
                let _ = stop.send(());
            }
        }
        if let Some(given) = answer.run {
            self.start(given);
        }
        Duration::try_from_secs_f64(answer.lease / 3.0).unwrap_or(PAUSE)
    }

    fn start(&mut self, given: Given) {
        let (run, task) = (given.run, given.task);
        let tool = self
            .tools
            .iter()
            .find(|(tool, _)| given.tool.as_deref() == Some(tool.name))
            .cloned();
        let (stop, stopped) = oneshot::channel();
        self.held.insert(run, (given.claim, Holding::Running(stop)));
        let (folder, limits, ended) = (self.folder.clone(), self.limits, self.ended.clone());
        let before = self.drives.remove(&task);
        self.drives.retain(|_, drive| !drive.is_finished());
        let drive = tokio::spawn(async move {
            if let Some(before) = before {
                let _ = before.await;
            }
            if let Some(report) = drive::drive(&folder, given, tool, limits, stopped).await {
                let _ = ended.send((run, report));
            }
        });
        self.drives.insert(task, drive);
        eprintln!("lina-runner: took run {run} of task {task}");
    }

    /// Delivers, polls and sleeps until the next round, or until a held run ends; a failed call is retried, never
    /// fatal.
    async fn serve(mut self, mut ended: mpsc::UnboundedReceiver<(Uuid, Report)>) {
        loop {
            self.deliver().await;
            let pause = self.poll().await;
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                Some((run, report)) = ended.recv() => {
                    if let Some((_, holding)) = self.held.get_mut(&run) {
                        *holding = Holding::Ended(report);
                    }
                }
            }
        }
    }
}

/// A positive number of seconds.
fn seconds(text: &str) -> Option<Duration> {
    text.parse::<f64>()
        .ok()
        .filter(|seconds| *seconds > 0.0)
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
}

fn parse(args: &[String]) -> Option<(PathBuf, Limits)> {
    let [command, folder, flags @ ..] = args else {
        return None;
    };
    if command != "run" {
        return None;
    }
    let mut limits = DEFAULT_LIMITS;
    for pair in flags.chunks(2) {
        let [flag, value] = pair else {
            return None;
        };
        let value = seconds(value)?;
        match flag.as_str() {
            "--push-every" => limits.push_every = value,
            "--wall" => limits.wall = value,
            _ => return None,
        }
    }
    Some((PathBuf::from(folder), limits))
}

async fn run(folder: &Path, limits: Limits) -> Result<(), Error> {
    let state: State = serde_json::from_slice(&fs::read(folder.join("state.json"))?)?;
    let (ended, reports) = mpsc::unbounded_channel();
    let tools = tools::found();
    let names: Vec<&str> = tools.iter().map(|(tool, _)| tool.name).collect();
    // A runner with no tool takes no run, so it says which it found.
    eprintln!("lina-runner: tools on PATH: {}", names.join(" "));
    let runner = Runner {
        folder: folder.to_owned(),
        core: Core::new(&state.core, state.token)?,
        room: state.room,
        limits,
        tools,
        held: HashMap::new(),
        drives: HashMap::new(),
        ended,
    };
    runner.serve(reports).await;
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Option<Vec<String>> = env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().ok())
        .collect();
    let result = match args.as_deref().and_then(parse) {
        Some((folder, limits)) => run(&folder, limits).await,
        None => Err(Error::Usage),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("lina-runner: {error}");
            ExitCode::FAILURE
        }
    }
}
