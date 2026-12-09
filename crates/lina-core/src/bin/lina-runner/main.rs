//! `lina-runner`, the work machine's half of the runner protocol (build 3 design on lina#1306): it polls the core for
//! runs, drives each in its task's folder with a coding tool, holds their leases with its polls and reports each end.
//! It reads only its folder: state.json, which the join writes, tasks/, files/, which holds what `lina-runner fetch`
//! got, and the proof-<tool>/ of a proof that failed.

mod beneath;
mod disk;
mod drive;
mod facts;
mod fetch;
mod folder;
mod gpus;
mod hold;
mod large;
mod limit;
mod notes;
mod permissions;
mod protocol;
mod seal;
mod secrets;
mod skills;
mod slots;
mod upkeep;

use std::collections::HashMap;
use std::env;
use std::fs::{self, File, OpenOptions, Permissions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use lina_core::runner_tools;
use lina_core::work::Facts;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use uuid::Uuid;

use disk::Full;
use drive::Limits;
use fetch::FetchError;
use protocol::{CallError, Core, Failing, Given, Held, Report};
use slots::Batch;
use upkeep::{Every, Kept, Note};

const USAGE: &str = "usage: lina-runner --version
       lina-runner join <core url> <code> [--room <n>] [--gpu <indexes>|none] [--gpu-slots <n>]
                        [--unsteady] [--slow-link] [--unconfined] [--folder <path>]
       lina-runner run <folder> [--push-every <seconds>] [--wall <seconds>] [--update-every <seconds>]
                        [--retry-every <seconds>] [--disk <GiB>]
       lina-runner fetch [--disk <GiB>] <pointer path | sha256>";

const DEFAULT_LIMITS: Limits = Limits {
    push_every: Duration::from_secs(600),
    wall: Duration::from_secs(12 * 60 * 60),
    disk: 50,
};

const DEFAULT_EVERY: Every = Every {
    update: Duration::from_secs(24 * 60 * 60),
    retry: Duration::from_secs(60 * 60),
};

/// The runs a joined machine drives at once, unless the join says otherwise.
const DEFAULT_ROOM: u32 = 2;

/// The wait before the next round after a call to the core failed.
pub(crate) const PAUSE: Duration = Duration::from_secs(5);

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
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("could not remove the secrets an earlier run left: {0}")]
    Secrets(io::Error),
}

/// state.json of the runner's folder.
#[derive(Deserialize, Serialize)]
struct State {
    core: String,
    token: String,
    /// The runs it drives at once.
    room: u32,
    /// A state.json written before the two marks reads as steady with a fast link.
    #[serde(default = "yes")]
    steady: bool,
    #[serde(default = "yes")]
    fast_link: bool,
    /// A tool whose sandbox the machine cannot start runs without it. Absent reads as false.
    #[serde(default)]
    unconfined: bool,
    #[serde(flatten)]
    offer: Offer,
}

fn yes() -> bool {
    true
}

/// What the join says of the machine's GPUs. A state.json without them offers every GPU, and a batch run holds 1 slot.
#[derive(Deserialize, Serialize)]
struct Offer {
    /// The indexes offered, None for all.
    #[serde(default)]
    gpus: Option<Vec<u32>>,
    /// The slots a batch GPU run holds.
    #[serde(default = "one")]
    gpu_slots: u32,
}

fn one() -> u32 {
    1
}

/// A run the machine holds, from its claim until its end report is in. The run's own task drives it and then
/// delivers the report, so the main loop only polls: a report the core is slow to take holds back no lease renewal.
struct Holding {
    /// Goes with every poll, so the lease holds until the end report is in.
    claim: Uuid,
    /// Sending ends what the run's task is doing, the drive or the delivery.
    stop: oneshot::Sender<()>,
    /// The tool the core named, which an update leaves alone while the run holds it.
    tool: Option<String>,
    /// The GPU of a batch run.
    gpu: Option<u32>,
    /// The notes for the run, on their way to its tool.
    notes: mpsc::UnboundedSender<String>,
}

struct Runner {
    folder: PathBuf,
    core: Arc<Core>,
    /// Sent whole with every poll. `gpus` and `permissions` are read again before each, the rest once at start.
    facts: Facts,
    /// The GPU indexes offered, None for all.
    offered: Option<Vec<u32>>,
    limits: Limits,
    every: Every,
    /// From state.json: a tool whose sandbox the machine cannot start is proved and run without it.
    unconfined: bool,
    tools: Vec<Kept>,
    held: HashMap<Uuid, Holding>,
    /// The batch drives whose GPU may still be in use, held or not.
    batches: Vec<Batch>,
    /// The folder was over the disk limit at the last measure.
    full: bool,
    /// The last drive of each task. The task's next run starts when it is over, so a tool that is still being stopped
    /// never shares the folder with the tool that follows it.
    drives: HashMap<Uuid, JoinHandle<()>>,
    /// Each run whose end report is in.
    reported: mpsc::UnboundedSender<Uuid>,
    /// What each tool's check says, with the tool's place in `tools`.
    notes: mpsc::UnboundedSender<(usize, Note)>,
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
    /// The tools that take runs, and the ones that fail their proof. The poll sends both, and a change in either ends
    /// the wait for the next round.
    fn standing(&self) -> (Vec<&'static str>, Vec<Failing>) {
        let takes = self.tools.iter().filter(|kept| kept.mode().is_some());
        (
            takes.map(|kept| kept.tool.name).collect(),
            self.tools.iter().filter_map(Kept::failing).collect(),
        )
    }

    /// The offered GPUs that no held run, proof or batch drive is on.
    fn free_gpus(&mut self) -> Vec<u32> {
        let held = self.held.values().filter_map(|holding| holding.gpu);
        let proofs = self.tools.iter().filter_map(Kept::gpu);
        slots::free_gpus(&self.facts.gpus, held.chain(proofs), &mut self.batches)
    }

    /// Measures the folder and drops what it may, before a poll that could bring a run. False while what is left is
    /// over the disk limit, which is said each time the folder becomes so.
    async fn fits(&mut self) -> bool {
        let (folder, gib) = (self.folder.clone(), self.limits.disk);
        // Whoever holds the gate is waited for by no poll, which keeps the last answer. While a fetch downloads, its
        // partial file is counted and kept.
        let swept = tokio::task::spawn_blocking(move || {
            let gate = disk::gate(&folder)?;
            match gate.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(error)) => return Err(error),
            }
            // Only tried, so taking it after the gate cannot deadlock with a fetch, which takes it before.
            let downloads = disk::downloads(&folder)?;
            let partials = match downloads.try_lock() {
                Ok(()) => true,
                Err(TryLockError::WouldBlock) => false,
                Err(TryLockError::Error(error)) => return Err(error),
            };
            disk::sweep(&folder, disk::bytes(gib), 0, partials).map(Some)
        })
        .await;
        let fits = match swept.map_err(io::Error::other).and_then(|swept| swept) {
            Ok(Some(fits)) => fits,
            Ok(None) => !self.full,
            Err(error) => {
                eprintln!("lina-runner: could not measure the disk: {error}");
                true
            }
        };
        if !fits && !self.full {
            eprintln!("lina-runner: {}", Full(gib));
        }
        self.full = !fits;
        fits
    }

    /// One poll: stops what the core no longer gives this machine, starts the run it gives, and returns the pause
    /// before the next.
    async fn poll(&mut self) -> Duration {
        self.facts.permissions = permissions::read().await;
        self.facts.unconfined = self
            .tools
            .iter()
            .filter(|kept| kept.unconfined())
            .map(|kept| kept.tool.name.to_owned())
            .collect();
        self.facts.user_setup = self
            .tools
            .iter()
            .filter(|kept| kept.reads_user())
            .map(|kept| kept.tool.name.to_owned())
            .collect();
        let mut room = slots::room(&self.facts, self.held.values().map(|holding| holding.gpu));
        // With no room the poll still renews the leases of what is held.
        if room > 0 && !self.fits().await {
            room = 0;
        }
        let free_gpus = self.free_gpus();
        let (names, failing) = self.standing();
        let claims: Vec<Held> = self
            .held
            .iter()
            .map(|(&run, holding)| Held {
                run,
                claim: holding.claim,
            })
            .collect();
        let answer = match self
            .core
            .poll(&self.facts, room, &free_gpus, &names, &failing, &claims)
            .await
        {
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
        for noted in answer.notes {
            // A note for a run no longer held is dropped, and so is one for a tool that takes none.
            if let Some(holding) = self.held.get(&noted.run) {
                let _ = holding.notes.send(noted.words);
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
            .filter(|kept| given.tool.as_deref() == Some(kept.tool.name))
            .find_map(|kept| Some((kept.tool, kept.binary.clone(), kept.mode()?)));
        let held = Held {
            run,
            claim: given.claim,
        };
        let (stop, mut stopped) = oneshot::channel();
        let (notes, noted) = mpsc::unbounded_channel();
        self.held.insert(
            run,
            Holding {
                claim: given.claim,
                stop,
                tool: given.tool.clone(),
                gpu: given.gpu,
                notes,
            },
        );
        let (folder, limits) = (self.folder.clone(), self.limits);
        let (core, reported) = (Arc::clone(&self.core), self.reported.clone());
        let before = self.drives.remove(&task);
        self.drives.retain(|_, drive| !drive.is_finished());
        let (gpu, group) = (given.gpu, Arc::new(OnceLock::new()));
        let led = Arc::clone(&group);
        let drive = tokio::spawn(async move {
            let ties = drive::Ties {
                led: &led,
                notes: noted,
            };
            if let Some(before) = before {
                let _ = before.await;
            }
            if let Some(report) =
                drive::drive(&core, &folder, given, tool, limits, ties, &mut stopped).await
            {
                // A task of its own: the task's next run waits for this drive, not for the report.
                tokio::spawn(deliver(core, held, report, stopped, reported));
            }
        });
        if let Some(gpu) = gpu {
            self.batches.push(Batch {
                gpu,
                drive: drive.abort_handle(),
                group,
            });
        }
        self.drives.insert(task, drive);
        eprintln!("lina-runner: took run {run} of task {task}");
    }

    /// Checks the tools, polls, and sleeps until the next round. A run's end report in frees its room at once, and so
    /// does a note that changes which tools take runs or fail; a failed call is retried, never fatal.
    async fn serve(
        mut self,
        mut reported: mpsc::UnboundedReceiver<Uuid>,
        mut notes: mpsc::UnboundedReceiver<(usize, Note)>,
    ) {
        loop {
            // Read before the round, so a proof that waits for a GPU is given one before the poll can give it to a run.
            self.facts.gpus = gpus::read(self.offered.as_deref(), self.facts.memory).await;
            let free = self.free_gpus();
            let busy: Vec<&str> = self
                .held
                .values()
                .filter_map(|holding| holding.tool.as_deref())
                .collect();
            upkeep::round(
                &mut self.tools,
                &busy,
                upkeep::Gpus {
                    offered: &self.facts.gpus,
                    free,
                },
                &self.folder,
                self.every,
                self.unconfined,
                &self.notes,
            );
            let standing = self.standing();
            let sleep = tokio::time::sleep(self.poll().await);
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    () = &mut sleep => break,
                    Some(run) = reported.recv() => {
                        self.held.remove(&run);
                        break;
                    }
                    Some((index, note)) = notes.recv() => {
                        self.tools[index].apply(note);
                        if self.standing() != standing {
                            break;
                        }
                    }
                }
            }
        }
    }
}

/// A positive whole number of GiB.
fn gib(text: &str) -> Option<u64> {
    text.parse().ok().filter(|&gib| gib > 0)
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
        code: String,
        /// What the join sets, with no token yet.
        state: State,
        /// None for .lina-runner in the home directory.
        folder: Option<PathBuf>,
    },
    Run {
        folder: PathBuf,
        limits: Limits,
        every: Every,
    },
    Fetch {
        target: String,
        disk: u64,
    },
}

/// The value of `--gpu`: `none`, or indexes with commas between them.
fn indexes(text: &str) -> Option<Vec<u32>> {
    if text == "none" {
        return Some(Vec::new());
    }
    text.split(',').map(|index| index.parse().ok()).collect()
}

/// The flags after `run`, each with its value. None when the last has none.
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
            let (mut steady, mut fast_link, mut unconfined) = (true, true, false);
            let (mut gpus, mut gpu_slots) = (None, None);
            let mut flags = flags.iter();
            while let Some(flag) = flags.next() {
                match flag.as_str() {
                    "--room" => room = flags.next()?.parse().ok()?,
                    "--gpu" => gpus = Some(indexes(flags.next()?)?),
                    "--gpu-slots" => gpu_slots = Some(flags.next()?.parse().ok()?),
                    "--unsteady" => steady = false,
                    "--slow-link" => fast_link = false,
                    "--unconfined" => unconfined = true,
                    "--folder" => folder = Some(PathBuf::from(flags.next()?)),
                    _ => return None,
                }
            }
            // After the loop, since --room may follow.
            if gpu_slots.is_some_and(|slots| !(1..=room).contains(&slots)) {
                return None;
            }
            let offer = Offer {
                gpus,
                gpu_slots: gpu_slots.unwrap_or_else(one),
            };
            Some(Command::Join {
                code: code.clone(),
                state: State {
                    core: core.clone(),
                    token: String::new(),
                    room,
                    steady,
                    fast_link,
                    unconfined,
                    offer,
                },
                folder,
            })
        }
        [command, folder, flags @ ..] if command == "run" => {
            let (mut limits, mut every) = (DEFAULT_LIMITS, DEFAULT_EVERY);
            for (flag, value) in pairs(flags)? {
                if flag == "--disk" {
                    limits.disk = gib(value)?;
                    continue;
                }
                let value = seconds(value)?;
                match flag {
                    "--push-every" => limits.push_every = value,
                    "--wall" => limits.wall = value,
                    "--update-every" => every.update = value,
                    "--retry-every" => every.retry = value,
                    _ => return None,
                }
            }
            Some(Command::Run {
                folder: PathBuf::from(folder),
                limits,
                every,
            })
        }
        [command, flags @ .., target] if command == "fetch" => {
            let disk = match flags {
                [] => DEFAULT_LIMITS.disk,
                [flag, value] if flag == "--disk" => gib(value)?,
                _ => return None,
            };
            Some(Command::Fetch {
                target: target.clone(),
                disk,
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
async fn join(code: &str, mut state: State, folder: Option<PathBuf>) -> Result<(), Error> {
    let folder = match folder {
        Some(folder) => folder,
        None => env::home_dir().ok_or(Error::NoHome)?.join(".lina-runner"),
    };
    let mut file = state_file(&folder)?;
    let joined = protocol::join(&state.core, code).await?;
    state.token = joined.token;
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
    run(&folder, DEFAULT_LIMITS, DEFAULT_EVERY).await
}

async fn run(folder: &Path, limits: Limits, every: Every) -> Result<(), Error> {
    let state: State = serde_json::from_slice(&fs::read(folder.join("state.json"))?)?;
    let (reported, reports) = mpsc::unbounded_channel();
    let (notes, noted) = mpsc::unbounded_channel();
    let tools: Vec<Kept> = runner_tools::found()
        .into_iter()
        .map(|(tool, binary)| Kept::new(tool, binary))
        .collect();
    let names: Vec<&str> = tools.iter().map(|kept| kept.tool.name).collect();
    // A runner with no tool takes no run, so it says which it found.
    eprintln!("lina-runner: tools on PATH: {}", names.join(" "));
    let runner = Runner {
        folder: folder.to_owned(),
        core: Arc::new(Core::new(&state.core, state.token)?),
        facts: facts::read(
            state.room,
            state.offer.gpu_slots,
            state.steady,
            state.fast_link,
        ),
        offered: state.offer.gpus,
        limits,
        every,
        unconfined: state.unconfined,
        tools,
        held: HashMap::new(),
        batches: Vec::new(),
        full: false,
        drives: HashMap::new(),
        reported,
        notes,
    };
    secrets::clear(folder).map_err(Error::Secrets)?;
    runner.serve(reports, noted).await;
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Option<Vec<String>> = env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().ok())
        .collect();
    if args.as_deref() == Some(&["--version".to_owned()]) {
        println!("lina-runner {}", lina_core::VERSION);
        return ExitCode::SUCCESS;
    }
    let result = match args.as_deref().and_then(parse) {
        Some(Command::Join {
            code,
            state,
            folder,
        }) => join(&code, state, folder).await,
        Some(Command::Run {
            folder,
            limits,
            every,
        }) => run(&folder, limits, every).await,
        Some(Command::Fetch { target, disk }) => {
            fetch::fetch(&target, disk).await.map_err(Error::from)
        }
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
