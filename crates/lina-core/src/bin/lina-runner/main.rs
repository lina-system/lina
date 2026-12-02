//! `lina-runner`, the work machine's half of the runner protocol (build 3 design on lina#1306): it polls the core for
//! runs, drives each in its task's folder with a coding tool, holds their leases with its polls and reports each end.
//! It reads only its folder: state.json, which the join writes, and tasks/.

mod drive;
mod folder;
mod protocol;
mod tools;

use std::collections::HashMap;
use std::env;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use uuid::Uuid;

use drive::Limits;
use protocol::{CallError, Core, Given, Held, Report};
use tools::Tool;

const USAGE: &str = "usage: lina-runner join <core url> <code> [--room <n>] [--folder <path>]
       lina-runner run <folder> [--push-every <seconds>] [--wall <seconds>]";

const DEFAULT_LIMITS: Limits = Limits {
    push_every: Duration::from_secs(600),
    wall: Duration::from_secs(12 * 60 * 60),
};

/// The runs a joined machine drives at once, unless the join says otherwise.
const DEFAULT_ROOM: u32 = 2;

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
    #[error("the join failed: {0}")]
    Join(#[from] CallError),
    #[error("there is no home directory; name the folder with --folder")]
    NoHome,
    #[error("could not write state.json: {0}")]
    Write(io::Error),
}

/// state.json of the runner's folder.
#[derive(Deserialize, Serialize)]
struct State {
    core: String,
    token: String,
    /// The runs it drives at once.
    room: u32,
}

/// A run the machine holds, from its claim until its end report is in. The run's own task drives it and then
/// delivers the report, so the main loop only polls: a report the core is slow to take holds back no lease renewal.
struct Holding {
    /// Goes with every poll, so the lease holds until the end report is in.
    claim: Uuid,
    /// Sending ends what the run's task is doing, the drive or the delivery.
    stop: oneshot::Sender<()>,
}

struct Runner {
    folder: PathBuf,
    core: Arc<Core>,
    room: u32,
    limits: Limits,
    tools: Vec<(&'static Tool, PathBuf)>,
    held: HashMap<Uuid, Holding>,
    /// The last drive of each task. The task's next run starts when it is over, so a tool that is still being stopped
    /// never shares the folder with the tool that follows it.
    drives: HashMap<Uuid, JoinHandle<()>>,
    /// Each run whose end report is in.
    reported: mpsc::UnboundedSender<Uuid>,
}

/// Delivers one end report, trying again after PAUSE until the core took it or refused it, then says the run is
/// over. A stop ends it with nothing said: the main loop forgot the run already.
async fn deliver(
    core: Arc<Core>,
    held: Held,
    report: Report,
    mut stop: oneshot::Receiver<()>,
    reported: mpsc::UnboundedSender<Uuid>,
) {
    loop {
        tokio::select! {
            _ = &mut stop => return,
            delivered = core.end(held, &report) => match delivered {
                Ok(()) => break,
                Err(error) => eprintln!("lina-runner: run {}: {error}", held.run),
            },
        }
        tokio::select! {
            _ = &mut stop => return,
            () = tokio::time::sleep(PAUSE) => {}
        }
    }
    let _ = reported.send(held.run);
}

impl Runner {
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
            .map(|(&run, holding)| Held {
                run,
                claim: holding.claim,
            })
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
            if let Some(holding) = self.held.remove(&run) {
                let _ = holding.stop.send(());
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
        let held = Held {
            run,
            claim: given.claim,
        };
        let (stop, mut stopped) = oneshot::channel();
        self.held.insert(
            run,
            Holding {
                claim: given.claim,
                stop,
            },
        );
        let (folder, limits) = (self.folder.clone(), self.limits);
        let (core, reported) = (Arc::clone(&self.core), self.reported.clone());
        let before = self.drives.remove(&task);
        self.drives.retain(|_, drive| !drive.is_finished());
        let drive = tokio::spawn(async move {
            if let Some(before) = before {
                let _ = before.await;
            }
            if let Some(report) =
                drive::drive(&core, &folder, given, tool, limits, &mut stopped).await
            {
                // A task of its own: the task's next run waits for this drive, not for the report.
                tokio::spawn(deliver(core, held, report, stopped, reported));
            }
        });
        self.drives.insert(task, drive);
        eprintln!("lina-runner: took run {run} of task {task}");
    }

    /// Polls and sleeps until the next round, or until a run's end report is in, which frees its room at once; a
    /// failed call is retried, never fatal.
    async fn serve(mut self, mut reported: mpsc::UnboundedReceiver<Uuid>) {
        loop {
            let pause = self.poll().await;
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                Some(run) = reported.recv() => {
                    self.held.remove(&run);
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

enum Command {
    Join {
        core: String,
        code: String,
        room: u32,
        /// None for .lina-runner in the home directory.
        folder: Option<PathBuf>,
    },
    Run {
        folder: PathBuf,
        limits: Limits,
    },
}

/// The flags after a command, each with its value. None when the last has none.
fn pairs(flags: &[String]) -> Option<Vec<(&str, &str)>> {
    flags
        .chunks(2)
        .map(|pair| match pair {
            [flag, value] => Some((flag.as_str(), value.as_str())),
            _ => None,
        })
        .collect()
}

fn parse(args: &[String]) -> Option<Command> {
    match args {
        [command, core, code, flags @ ..] if command == "join" => {
            let (mut room, mut folder) = (DEFAULT_ROOM, None);
            for (flag, value) in pairs(flags)? {
                match flag {
                    "--room" => room = value.parse().ok()?,
                    "--folder" => folder = Some(PathBuf::from(value)),
                    _ => return None,
                }
            }
            Some(Command::Join {
                core: core.clone(),
                code: code.clone(),
                room,
                folder,
            })
        }
        [command, folder, flags @ ..] if command == "run" => {
            let mut limits = DEFAULT_LIMITS;
            for (flag, value) in pairs(flags)? {
                let value = seconds(value)?;
                match flag {
                    "--push-every" => limits.push_every = value,
                    "--wall" => limits.wall = value,
                    _ => return None,
                }
            }
            Some(Command::Run {
                folder: PathBuf::from(folder),
                limits,
            })
        }
        _ => None,
    }
}

/// Opens state.json so that only its owner reads it, since it will hold the machine token. Opened before the join uses
/// up the code, so a folder that cannot take the file fails the command while the code still works. Not truncated
/// yet: a join the core refuses leaves the state that was there.
fn state_file(folder: &Path) -> Result<File, Error> {
    let open = || {
        fs::create_dir_all(folder)?;
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(folder.join("state.json"))?;
        // The mode above counts only for a new file.
        file.set_permissions(Permissions::from_mode(0o600))?;
        Ok(file)
    };
    open().map_err(Error::Write)
}

/// Joins the core with the code, keeps what it gave in the folder, and runs there in the foreground.
async fn join(core: String, code: &str, room: u32, folder: Option<PathBuf>) -> Result<(), Error> {
    let folder = match folder {
        Some(folder) => folder,
        None => env::home_dir().ok_or(Error::NoHome)?.join(".lina-runner"),
    };
    let mut file = state_file(&folder)?;
    let joined = protocol::join(&core, code, room).await?;
    let state = State {
        core,
        token: joined.token,
        room,
    };
    let bytes = serde_json::to_vec(&state)?;
    file.set_len(0)
        .and_then(|()| file.write_all(&bytes))
        .map_err(Error::Write)?;
    drop(file);
    eprintln!(
        "lina-runner: joined as machine {}; its folder is {}",
        joined.machine,
        folder.display()
    );
    run(&folder, DEFAULT_LIMITS).await
}

async fn run(folder: &Path, limits: Limits) -> Result<(), Error> {
    let state: State = serde_json::from_slice(&fs::read(folder.join("state.json"))?)?;
    let (reported, reports) = mpsc::unbounded_channel();
    let tools = tools::found();
    let names: Vec<&str> = tools.iter().map(|(tool, _)| tool.name).collect();
    // A runner with no tool takes no run, so it says which it found.
    eprintln!("lina-runner: tools on PATH: {}", names.join(" "));
    let runner = Runner {
        folder: folder.to_owned(),
        core: Arc::new(Core::new(&state.core, state.token)?),
        room: state.room,
        limits,
        tools,
        held: HashMap::new(),
        drives: HashMap::new(),
        reported,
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
        Some(Command::Join {
            core,
            code,
            room,
            folder,
        }) => join(core, &code, room, folder).await,
        Some(Command::Run { folder, limits }) => run(&folder, limits).await,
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
