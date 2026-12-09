//! Keeps the coding tools healthy: reads each tool's version, runs the vendor's own updater once a day when the tool
//! has no run, and proves a tool with one short real run when it was never proven at its current version, when the
//! version changed, or once a day. A tool that fails its proof takes no runs; the poll reports it as failing. So does a
//! tool whose sandbox this machine cannot start, unless the machine was joined with `--unconfined`: then it is proved,
//! and run, without the sandbox. The runner's own loop starts every check, so nothing here starts itself.
//!
//! A tool whose row needs a GPU is proved on one (docs/design/work-machines.md#proof-for-a-gpu-tool). Its check runs
//! without a GPU and, when a proof is due, says it waits; a later round gives the next check a free GPU that fits, which
//! that check holds until it ends. On a machine with no offered GPU that fits, the tool is neither checked nor reported.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use lina_core::work::{Failure, FailureKind, Gpu};
use rustix::process::{self, Pid, Signal};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time;
use uuid::Uuid;

use crate::hold;
use crate::protocol::Failing;
use lina_core::runner_tools::{Brief, Mode, Tool, UPDATE, VERSION};

/// How long the vendor's updater may take.
const UPDATE_LIMIT: Duration = Duration::from_secs(10 * 60);

/// How long a tool may take to say its version.
const VERSION_LIMIT: Duration = Duration::from_secs(30);

/// How long the proof run may take.
const PROOF_LIMIT: Duration = Duration::from_secs(5 * 60);

/// The most of a run's output that a failure carries, from its end.
const TAIL_MAX: usize = 2000;

#[derive(Clone, Copy)]
pub struct Every {
    /// The update and the re-proof of a tool that works.
    pub update: Duration,
    /// The re-proof of a tool that fails.
    pub retry: Duration,
}

/// The last proof of a tool.
#[derive(Clone)]
pub struct Proof {
    version: String,
    at: Instant,
    /// None when the tool passed or is gone.
    failed: Option<Failure>,
    /// The tool is not on the machine: its binary went, or what it starts is not found. It takes no run and the poll
    /// names it in neither list, as a tool that was never found.
    gone: bool,
    /// The mode it passed in; confined when it did not pass.
    mode: Mode,
}

/// What a check tells the main loop.
pub enum Note {
    /// A proof run starts, so the tool takes no run until the check ends.
    Proving,
    /// The check ended with a proof due at this version and no GPU to make it on.
    Waiting(String),
    /// The check ended. A proof only when this check made one.
    Checked(Option<Proof>),
}

/// A tool the runner found on its PATH, with what it knows of the tool's health.
pub struct Kept {
    pub tool: &'static Tool,
    pub binary: PathBuf,
    proof: Option<Proof>,
    /// When the vendor's updater last ran. The runner's start counts, so the first update comes a day after it.
    updated: Instant,
    /// A check task is under way, so no second one starts.
    checking: bool,
    proving: bool,
    /// The version whose proof is due and waits for a GPU.
    waiting: Option<String>,
    /// The GPU the check under way holds for its proof.
    gpu: Option<u32>,
    /// The row needs a GPU and no offered one is large enough.
    unfit: bool,
}

impl Kept {
    pub fn new(tool: &'static Tool, binary: PathBuf) -> Self {
        Self {
            tool,
            binary,
            proof: None,
            updated: Instant::now(),
            checking: false,
            proving: false,
            waiting: None,
            gpu: None,
            unfit: false,
        }
    }

    /// The GPU its proof holds, which no run may be given meanwhile.
    pub fn gpu(&self) -> Option<u32> {
        self.gpu
    }

    /// The mode of a tool's runs, the one its last proof passed in. None while a proof runs on it, or when its last
    /// proof failed: then it takes no runs.
    pub fn mode(&self) -> Option<Mode> {
        if self.proving {
            return None;
        }
        self.passed()
    }

    /// Its last proof passed without the sandbox.
    pub fn unconfined(&self) -> bool {
        self.passed() == Some(Mode::Unconfined)
    }

    /// Its last proof passed, and the row has no way to leave out the machine user's own files.
    pub fn reads_user(&self) -> bool {
        self.passed().is_some() && self.tool.reads_user
    }

    fn passed(&self) -> Option<Mode> {
        let proof = self.proof.as_ref()?;
        // A pass at an older version does not count while the new version's proof waits.
        let stale = self
            .waiting
            .as_ref()
            .is_some_and(|version| *version != proof.version);
        (!self.unfit && !stale && proof.failed.is_none() && !proof.gone).then_some(proof.mode)
    }

    pub fn failing(&self) -> Option<Failing> {
        if self.unfit {
            return None;
        }
        let failure = self.proof.as_ref()?.failed.clone()?;
        Some(Failing {
            tool: self.tool.name,
            failure,
        })
    }

    pub fn apply(&mut self, note: Note) {
        match note {
            Note::Proving => self.proving = true,
            Note::Waiting(version) => {
                self.ended();
                self.waiting = Some(version);
            }
            Note::Checked(proof) => {
                self.ended();
                self.waiting = None;
                if proof.is_some() {
                    self.proof = proof;
                }
            }
        }
    }

    fn ended(&mut self) {
        self.checking = false;
        self.proving = false;
        self.gpu = None;
    }
}

/// The GPUs of the machine as a round finds them.
pub struct Gpus<'a> {
    pub offered: &'a [Gpu],
    /// The indexes no run or proof is on.
    pub free: Vec<u32>,
}

impl Gpus<'_> {
    /// Takes the smallest free GPU with at least `memory` MiB.
    fn take(&mut self, memory: u64) -> Option<u32> {
        let index = self
            .offered
            .iter()
            .filter(|gpu| gpu.memory >= memory && self.free.contains(&gpu.index))
            .min_by_key(|gpu| gpu.memory)?
            .index;
        self.free.retain(|&free| free != index);
        Some(index)
    }
}

/// Starts a check task for each tool that has none under way. A tool that no held run uses is updated when its day is
/// up, and takes no run from then on, so the updater never changes a tool under a run. A check gets a GPU only when its
/// tool's proof waits for one, so a mere version check never holds a GPU from the runs.
pub fn round(
    tools: &mut [Kept],
    busy: &[&str],
    mut gpus: Gpus<'_>,
    folder: &Path,
    every: Every,
    unconfined: bool,
    notes: &UnboundedSender<(usize, Note)>,
) {
    for (index, kept) in tools.iter_mut().enumerate() {
        let need = kept.tool.needs.gpu_memory;
        kept.unfit = need.is_some_and(|need| gpus.offered.iter().all(|gpu| gpu.memory < need));
        if kept.unfit || kept.checking {
            continue;
        }
        let update = kept.updated.elapsed() >= every.update && !busy.contains(&kept.tool.name);
        if update {
            kept.updated = Instant::now();
            kept.proving = true;
        }
        // An updater needs no GPU, so a check that updates takes none; the next one does.
        kept.gpu = need
            .filter(|_| kept.waiting.is_some() && !update)
            .and_then(|need| gpus.take(need));
        kept.checking = true;
        let job = Job {
            tool: kept.tool,
            binary: kept.binary.clone(),
            proof: kept.proof.clone(),
            update,
            every,
            unconfined,
            gpu: kept.gpu,
            folder: folder.join(format!("proof-{}", kept.tool.name)),
        };
        tokio::spawn(check(index, job, notes.clone()));
    }
}

struct Job {
    tool: &'static Tool,
    binary: PathBuf,
    proof: Option<Proof>,
    update: bool,
    every: Every,
    /// The machine was joined with `--unconfined`.
    unconfined: bool,
    /// The GPU a proof of this check runs on. A tool whose row needs one is not proved without it.
    gpu: Option<u32>,
    /// The empty folder of the proof run. A passed proof removes it; a failed one leaves it, so its output.log is there
    /// for whoever looks into it on the machine.
    folder: PathBuf,
}

impl Job {
    /// A tool is proved when it never was, when its version changed, and when its last proof is a day old, or an
    /// hour when it failed.
    fn due(&self, version: &str) -> bool {
        self.proof.as_ref().is_none_or(|proof| {
            let age = if proof.failed.is_none() && !proof.gone {
                self.every.update
            } else {
                self.every.retry
            };
            proof.version != version || proof.at.elapsed() >= age
        })
    }
}

async fn check(index: usize, job: Job, notes: UnboundedSender<(usize, Note)>) {
    let name = job.tool.name;
    if job.update {
        update(name, &job.binary).await;
    }
    let proof = match version(&job.binary).await {
        // The same failure as the last check is nothing new.
        Err(failure)
            if job.proof.as_ref().is_some_and(|proof| {
                proof.failed == failure && proof.gone == failure.is_none()
            }) =>
        {
            None
        }
        Err(failure) => {
            match &failure {
                None => eprintln!("lina-runner: {name} is not on this machine"),
                Some(failure) => eprintln!("lina-runner: {name} failed: {failure:?}"),
            }
            Some(Proof {
                version: String::new(),
                at: Instant::now(),
                gone: failure.is_none(),
                failed: failure,
                mode: Mode::Confined,
            })
        }
        Ok(version) if !job.due(&version) => None,
        Ok(version) if job.tool.needs.gpu_memory.is_some() && job.gpu.is_none() => {
            let _ = notes.send((index, Note::Waiting(version)));
            return;
        }
        Ok(version) => {
            let _ = notes.send((index, Note::Proving));
            let passed = prove(&job).await;
            match &passed {
                Ok(Mode::Confined) => eprintln!("lina-runner: {name} {version} proven"),
                Ok(Mode::Unconfined) => {
                    eprintln!("lina-runner: {name} {version} proven without its sandbox");
                }
                Err(failure) => eprintln!("lina-runner: {name} {version} failed: {failure:?}"),
            }
            Some(Proof {
                version,
                at: Instant::now(),
                mode: *passed.as_ref().unwrap_or(&Mode::Confined),
                failed: passed.err(),
                gone: false,
            })
        }
    };
    let _ = notes.send((index, Note::Checked(proof)));
}

/// Runs the binary with one argument and no stdin, for at most `limit`. A tool that outlives it is killed.
async fn run(binary: &Path, arg: &str, limit: Duration) -> Result<Output, Failure> {
    let output = Command::new(binary)
        .arg(arg)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    match time::timeout(limit, output).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(no_start(&error)),
        Err(_) => Err(Failure {
            kind: FailureKind::Timeout,
            exit_code: None,
            tail: String::new(),
        }),
    }
}

fn no_start(error: &io::Error) -> Failure {
    Failure {
        kind: FailureKind::NoStart,
        exit_code: None,
        tail: error.to_string(),
    }
}

/// The end of the text, cut on a character boundary.
fn tail(text: &str) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(TAIL_MAX))..]
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The vendor's own updater. Its failure is only logged: the tool stays as it was and is proved as it is.
async fn update(name: &str, binary: &Path) {
    match run(binary, UPDATE, UPDATE_LIMIT).await {
        Ok(output) if output.status.success() => {
            eprintln!(
                "lina-runner: {name} updated: {}",
                tail(combined(&output).trim())
            );
        }
        Ok(output) => eprintln!(
            "lina-runner: {name} update ended with {}: {}",
            output.status,
            tail(combined(&output).trim())
        ),
        Err(failure) => eprintln!("lina-runner: {name} update: {failure:?}"),
    }
}

/// The tool's version. Err(None) when the tool is not on the machine: its binary is gone, or `--version` ends with one
/// of the shell's codes for a command it cannot run, which a shim left on the PATH gives once what it starts is
/// removed: 127 on Linux, and 126 from the bash of macOS, whose `exec` of a missing file says it cannot execute it.
async fn version(binary: &Path) -> Result<String, Option<Failure>> {
    if !binary.exists() {
        return Err(None);
    }
    let output = run(binary, VERSION, VERSION_LIMIT).await.map_err(Some)?;
    if matches!(output.status.code(), Some(126 | 127)) {
        return Err(None);
    }
    if !output.status.success() {
        return Err(Some(Failure {
            kind: FailureKind::Version,
            exit_code: output.status.code(),
            tail: tail(combined(&output).trim()).to_owned(),
        }));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Proves the tool with its sandbox first. When the tool says this machine cannot start its sandbox, the proof fails
/// for that reason, or, on a machine joined with `--unconfined`, is made again without the sandbox. Ok is the mode the
/// tool passed in.
async fn prove(job: &Job) -> Result<Mode, Failure> {
    let missed = match attempt(job, Mode::Confined).await {
        Ok(()) => return Ok(Mode::Confined),
        Err(missed) => missed,
    };
    let Some(refused) = job.tool.unconfined.as_ref().and_then(|unconfined| {
        missed
            .output
            .lines()
            .find(|line| line.contains(unconfined.refused))
    }) else {
        return Err(missed.failure);
    };
    if !job.unconfined {
        return Err(Failure {
            kind: FailureKind::Sandbox,
            exit_code: missed.failure.exit_code,
            tail: refused.trim().to_owned(),
        });
    }
    attempt(job, Mode::Unconfined)
        .await
        .map(|()| Mode::Unconfined)
        .map_err(|missed| missed.failure)
}

/// A proof run that did not pass: its failure, and its whole output to look for the sandbox's refusal in.
struct Missed {
    failure: Failure,
    output: String,
}

/// One short real run. A row with its own proof is given that brief, and passes when the program ends with code 0 and
/// leaves the proof's file, not empty. Any other tool is asked to write a fresh token to a file, so a pass shows that it
/// starts, is signed in, takes its brief and runs a command. That brief is valid shell on purpose, for a stand-in that
/// runs it as one.
async fn attempt(job: &Job, mode: Mode) -> Result<(), Missed> {
    let token = Uuid::new_v4().to_string();
    let brief = match &job.tool.proof {
        Some(proof) => proof.brief.to_owned(),
        None => format!(
            "# LINA proves this tool works. Run the one shell command below in this folder, exactly as written, then stop.\nprintf '%s\\n' {token} > proof.txt\n"
        ),
    };
    let ended = proof_run(job, mode, &brief).await.map_err(|error| Missed {
        failure: no_start(&error),
        output: String::new(),
    })?;
    let passed = match &job.tool.proof {
        Some(proof) => {
            ended.is_some_and(|status| status.success())
                && fs::metadata(job.folder.join(proof.file))
                    .is_ok_and(|file| file.is_file() && file.len() > 0)
        }
        None => {
            fs::read_to_string(job.folder.join("proof.txt")).is_ok_and(|text| text.trim() == token)
        }
    };
    if passed {
        let _ = fs::remove_dir_all(&job.folder);
        return Ok(());
    }
    let output = fs::read(job.folder.join("output.log")).unwrap_or_default();
    let output = String::from_utf8_lossy(&output).trim().to_owned();
    Err(Missed {
        failure: Failure {
            kind: match ended {
                Some(_) => FailureKind::NoToken,
                None => FailureKind::Timeout,
            },
            exit_code: ended.and_then(|status| status.code()),
            tail: tail(&output).to_owned(),
        },
        output,
    })
}

/// Starts the tool in the proof folder, in its own process group like a real run, and says how it ended: None when it
/// passed its time limit.
async fn proof_run(job: &Job, mode: Mode, brief: &str) -> io::Result<Option<ExitStatus>> {
    let folder = &job.folder;
    if folder.exists() {
        fs::remove_dir_all(folder)?;
    }
    fs::create_dir_all(folder)?;
    let stdin = match job.tool.brief {
        Brief::Stdin => {
            fs::write(folder.join("brief.md"), brief)?;
            Stdio::from(File::open(folder.join("brief.md"))?)
        }
        Brief::After(_) => Stdio::null(),
    };
    let output = File::create(folder.join("output.log"))?;
    let mut command = hold::command(&job.binary, job.tool, mode, &[folder])?;
    command
        .args(job.tool.args(mode, brief, false))
        .current_dir(folder)
        .process_group(0)
        .kill_on_drop(true)
        .stdin(stdin)
        .stdout(output.try_clone()?)
        .stderr(output);
    if let Some(gpu) = job.gpu {
        // As for a batch run: the index is nvidia-smi's, which counts by PCI bus.
        command
            .env("CUDA_DEVICE_ORDER", "PCI_BUS_ID")
            .env("CUDA_VISIBLE_DEVICES", gpu.to_string());
    }
    let mut child = command.spawn()?;
    let group = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw);
    let ended = time::timeout(PROOF_LIMIT, child.wait()).await;
    // What the tool left running ends with it.
    if let Some(group) = group {
        let _ = process::kill_process_group(group, Signal::KILL);
    }
    match ended {
        Ok(status) => Ok(Some(status?)),
        Err(_) => {
            let _ = child.wait().await;
            Ok(None)
        }
    }
}
