//! Keeps the coding tools healthy: reads each tool's version, runs the vendor's own updater once a day when the tool
//! has no run, and proves a tool with one short real run when it was never proven at its current version, when the
//! version changed, or once a day. A tool that fails its proof takes no runs; the poll reports it as failing. The
//! runner's own loop starts every check, so nothing here schedules itself.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use rustix::process::{self, Pid, Signal};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time;
use uuid::Uuid;

use crate::protocol::Failing;
use crate::tools::{Brief, Tool, UPDATE, VERSION};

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
    /// What failed, as the person reads it. None when the tool passed.
    failed: Option<String>,
}

/// What a check tells the main loop.
pub enum Note {
    /// A proof run starts, so the tool takes no run until the check ends.
    Proving,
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
        }
    }

    /// Only a tool whose last proof passed, and that no proof is running on.
    pub fn takes_runs(&self) -> bool {
        !self.proving
            && self
                .proof
                .as_ref()
                .is_some_and(|proof| proof.failed.is_none())
    }

    pub fn failing(&self) -> Option<Failing> {
        let why = self.proof.as_ref()?.failed.as_ref()?;
        Some(Failing {
            tool: self.tool.name,
            why: why.clone(),
            recommend: format!(
                "Run `{}` on this machine and sign in, or reinstall it; the runner proves it again by itself.",
                self.binary.display()
            ),
        })
    }

    pub fn apply(&mut self, note: Note) {
        match note {
            Note::Proving => self.proving = true,
            Note::Checked(proof) => {
                self.checking = false;
                self.proving = false;
                if proof.is_some() {
                    self.proof = proof;
                }
            }
        }
    }
}

/// Starts a check task for each tool that has none under way. A tool that no held run uses is updated when its day is
/// up, and takes no run from then on, so the updater never changes a tool under a run.
pub fn round(
    tools: &mut [Kept],
    busy: &[&str],
    folder: &Path,
    every: Every,
    notes: &UnboundedSender<(usize, Note)>,
) {
    for (index, kept) in tools.iter_mut().enumerate() {
        if kept.checking {
            continue;
        }
        let update = kept.updated.elapsed() >= every.update && !busy.contains(&kept.tool.name);
        if update {
            kept.updated = Instant::now();
            kept.proving = true;
        }
        kept.checking = true;
        let job = Job {
            tool: kept.tool,
            binary: kept.binary.clone(),
            proof: kept.proof.clone(),
            update,
            every,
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
    /// The empty folder of the proof run. A passed proof removes it; a failed one leaves it, so its output.log is there
    /// for the person the to-do asks.
    folder: PathBuf,
}

impl Job {
    /// A tool is proved when it never was, when its version changed, and when its last proof is a day old, or an
    /// hour when it failed.
    fn due(&self, version: &str) -> bool {
        self.proof.as_ref().is_none_or(|proof| {
            let age = match proof.failed {
                None => self.every.update,
                Some(_) => self.every.retry,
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
        Err(why)
            if job
                .proof
                .as_ref()
                .is_some_and(|proof| proof.failed.as_ref() == Some(&why)) =>
        {
            None
        }
        Err(why) => {
            eprintln!("lina-runner: {name} failed: {why}");
            Some(Proof {
                version: String::new(),
                at: Instant::now(),
                failed: Some(why),
            })
        }
        Ok(version) if !job.due(&version) => None,
        Ok(version) => {
            let _ = notes.send((index, Note::Proving));
            let failed = prove(&job).await.err();
            match &failed {
                None => eprintln!("lina-runner: {name} {version} proven"),
                Some(why) => eprintln!("lina-runner: {name} {version} failed: {why}"),
            }
            Some(Proof {
                version,
                at: Instant::now(),
                failed,
            })
        }
    };
    let _ = notes.send((index, Note::Checked(proof)));
}

/// Runs the binary with one argument and no stdin, for at most `limit`. A tool that outlives it is killed.
async fn run(binary: &Path, arg: &str, limit: Duration) -> Result<Output, String> {
    let output = Command::new(binary)
        .arg(arg)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    match time::timeout(limit, output).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(format!("`{arg}` could not start: {error}")),
        Err(_) => Err(format!(
            "`{arg}` did not end within {} seconds",
            limit.as_secs()
        )),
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
        Err(why) => eprintln!("lina-runner: {name} update: {why}"),
    }
}

async fn version(binary: &Path) -> Result<String, String> {
    let output = run(binary, VERSION, VERSION_LIMIT).await?;
    if !output.status.success() {
        return Err(format!(
            "`{VERSION}` ended with {}: {}",
            output.status,
            tail(combined(&output).trim())
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// One short real run: the tool is asked to write a fresh token to a file, so a pass shows that it starts, is signed
/// in, takes its brief and runs a command. The brief is valid shell on purpose, for a stand-in that runs it as one.
/// Err is what failed, in plain text.
async fn prove(job: &Job) -> Result<(), String> {
    let token = Uuid::new_v4().to_string();
    let ending = proof_run(job, &token)
        .await
        .map_err(|error| format!("the proof run could not be set up: {error}"))?;
    let written = fs::read_to_string(job.folder.join("proof.txt"));
    if written.is_ok_and(|text| text.trim() == token) {
        let _ = fs::remove_dir_all(&job.folder);
        return Ok(());
    }
    let output = fs::read(job.folder.join("output.log")).unwrap_or_default();
    Err(format!(
        "the proof run {ending} and wrote no token to proof.txt. The end of its output: {}",
        tail(String::from_utf8_lossy(&output).trim())
    ))
}

/// Starts the tool in the proof folder, in its own process group like a real run, and says how it ended.
async fn proof_run(job: &Job, token: &str) -> io::Result<String> {
    let folder = &job.folder;
    if folder.exists() {
        fs::remove_dir_all(folder)?;
    }
    fs::create_dir_all(folder)?;
    let brief = format!(
        "# LINA proves this tool works. Run the one shell command below in this folder, exactly as written, then stop.\nprintf '%s\\n' {token} > proof.txt\n"
    );
    let stdin = match job.tool.brief {
        Brief::Stdin => {
            fs::write(folder.join("brief.md"), &brief)?;
            Stdio::from(File::open(folder.join("brief.md"))?)
        }
        Brief::After(_) => Stdio::null(),
    };
    let output = File::create(folder.join("output.log"))?;
    let mut child = Command::new(&job.binary)
        .args(job.tool.args(&brief, false))
        .current_dir(folder)
        .process_group(0)
        .kill_on_drop(true)
        .stdin(stdin)
        .stdout(output.try_clone()?)
        .stderr(output)
        .spawn()?;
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
        Ok(status) => Ok(match status?.code() {
            Some(code) => format!("exited with code {code}"),
            None => "was ended by a signal".to_owned(),
        }),
        Err(_) => {
            let _ = child.wait().await;
            Ok(format!(
                "did not end within {} seconds",
                PROOF_LIMIT.as_secs()
            ))
        }
    }
}
