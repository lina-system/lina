//! The runner protocol (docs/api/runner.yaml): a work machine joins with its join code, polls for a run, which renews
//! the leases of the runs it holds, and reports each run's end under its claim. It authenticates by its machine token,
//! not the app token. A silent machine's run is held for it, and a later poll takes it. And the lost-run rule, which
//! its own tick applies to a run with no machine whose lease ran out.

use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{DefaultBodyLimit, FromRef, FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{post, put};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use uuid::Uuid;

use super::large_files::{FileBody, pointer_as_file, stored};
use super::{App, Refusal};
use crate::artifacts::{self, KeepError};
use crate::large_files::Pointer;
use crate::run_after::{self, AfterFile};
use crate::run_result::RunResult;
use crate::run_skills::{self, Folder, Skills};
use crate::skills;
use crate::store::{self, Store, StoreError, Transaction};
use crate::work::secrets::{self, Secrets, SecretsError, Used, Vault};
use crate::work::{
    self, AfterRow, Claim, Claimed, End, MachineId, NewRun, RunId, SecretAction, SecretBy,
    SecretUse, StartedBy,
};
use crate::{guidance, subagent, verify};

#[derive(Deserialize)]
struct Join {
    code: String,
}

#[derive(Serialize)]
struct Joined {
    machine: Uuid,
    token: String,
}

#[derive(Deserialize)]
struct Poll {
    /// The runner's free slots; with none it takes no run.
    room: u32,
    /// The offered GPUs no run, proof or leftover process of the runner is on. An older runner sends none, so it gets
    /// no batch run.
    #[serde(default)]
    free_gpus: Vec<u32>,
    /// The tools that passed their proof run.
    tools: Vec<String>,
    claims: Vec<Held>,
    /// What the machine has, sent whole.
    facts: work::Facts,
    /// The tools that failed it. They take no runs, and an older runner sends none.
    #[serde(default)]
    failing: Vec<work::FailingTool>,
}

#[derive(Deserialize)]
struct Held {
    run: Uuid,
    claim: Uuid,
}

#[derive(Serialize)]
struct Answer {
    run: Option<Given>,
    /// The run of each sent claim that no longer holds it.
    stop: Vec<Uuid>,
    /// The notes left for the runs whose claims this poll renewed, each handed once.
    notes: Vec<Note>,
    /// The lease in seconds, which paces the runner's polls.
    lease: f64,
}

#[derive(Serialize)]
struct Note {
    run: Uuid,
    words: String,
}

#[derive(Serialize)]
struct Given {
    run: Uuid,
    claim: Uuid,
    task: Uuid,
    tool: Option<String>,
    /// The stored brief, then the rules of its task's kind. They are added here and not stored: the record keeps what
    /// the session and the driver wrote, and the kind's rules are the same for every run of that kind.
    brief: String,
    repo: Option<String>,
    base: Option<String>,
    /// The files of the task's skills; None for a task that names none.
    skills: Option<Skills>,
    /// The files of the tasks its task comes after, read once the claim has committed.
    after: Vec<AfterFile>,
    #[serde(skip)]
    after_rows: Vec<AfterRow>,
    /// The vault items the task names, each with its value; empty for a task that names none.
    secrets: Vec<Handed>,
    /// The GPU a batch run holds, by its index on the machine; None for any other run.
    gpu: Option<u32>,
}

/// One vault item of a run, as the runner sets it on the tool's process.
#[derive(Serialize)]
struct Handed {
    item: String,
    env: String,
    file: bool,
    /// The value in base64.
    value: String,
}

/// How long a run waits for a vault that did not answer its claim before a poll tries it again.
const SECRETS_WAIT: Duration = Duration::from_secs(5 * 60);

/// How long the claim's read of the vault may take. It is under the runner's 30 second request timeout, so the runner
/// has the poll's answer before it gives up, and never misses a run claimed for it.
const READ_LIMIT: Duration = Duration::from_secs(20);

const AGENT: &str = "SELECT goals.agent FROM work.runs AS runs
    JOIN work.tasks USING (task_id)
    JOIN work.goals AS goals USING (goal_id)
    WHERE runs.run_id = $1";

async fn agent_role(transaction: &Transaction<'_>, run: Uuid) -> Result<String, StoreError> {
    let agent: String = transaction.query_one(AGENT, &[&run]).await?.get(0);
    transaction
        .query_one("SELECT set_config('lina.agent_id', $1, true)", &[&agent])
        .await?;
    let role: String = transaction
        .query_one(
            "SELECT role FROM memory.agents WHERE agent_id = $1",
            &[&agent],
        )
        .await?
        .get(0);
    transaction
        .query_one("SELECT set_config('lina.agent_id', '', true)", &[])
        .await?;
    Ok(role)
}

/// What the poll's read of the skills folder found before the match.
enum Read {
    /// No queued run names a skill, so the folder was not read.
    Needless,
    /// The folder, read once: every queued run's task is joined at its version.
    Folder(Folder),
    /// The folder could not be read, so no task's needs could be joined; the claim leaves out runs that name skills.
    Unread,
}

impl Read {
    fn allows_take(&self) -> bool {
        !matches!(self, Self::Unread)
    }
}

fn may_take(allows_take: bool, claimed: bool, elapsed: Duration, lease: Duration) -> bool {
    allows_take && !claimed && elapsed >= lease
}

/// Joins again, before the match reads them, the needs of each queued run's task that was joined at another version of
/// the skills folder than the one read now (docs/design/work-machines.md#what-a-task-needs). A refused join, or skills
/// the run could not be given, end the run `unverified` with cause `skills: ...`. The folder it read is the one the
/// claimed run is given, so a run is given only the files its needs were joined at.
async fn rejoin(transaction: &Transaction<'_>, home: &FsPath) -> Result<Read, StoreError> {
    let waiting = work::runs_with_skills(transaction).await?;
    if waiting.is_empty() {
        return Ok(Read::Needless);
    }
    let Ok(folder) = Folder::read(&home.join("skills")) else {
        return Ok(Read::Unread);
    };
    let stale = waiting
        .into_iter()
        .filter(|run| run.needs.skills.as_deref() != Some(folder.version.as_str()));
    for run in stale {
        let role = agent_role(transaction, run.run.0).await?;
        let joined = folder
            .gather(&run.skills, |_, text| skills::role_may_start(text, &role))
            .map_err(|error| error.to_string())
            .and_then(|given| run_skills::join(&run.needs.own, run.tool.as_deref(), &given));
        match joined {
            Ok(needs) => work::task_needs_set(transaction, run.task, &needs).await?,
            Err(refusal) => {
                work::run_unjoined(transaction, run.run, &format!("skills: {refusal}")).await?;
            }
        }
    }
    Ok(Read::Folder(folder))
}

/// The claim's answer with no values yet, and the entries of the task's secrets, which [`handed`] reads after the
/// claim's commit. Its skills come from `folder` when the poll read it.
async fn give(
    transaction: &Transaction<'_>,
    home: &FsPath,
    folder: Option<&Folder>,
    mut claimed: Claimed,
) -> Result<Option<(Given, Vec<secrets::Entry>)>, StoreError> {
    let entries = std::mem::take(&mut claimed.secrets);
    let skills = if claimed.skills.is_empty() {
        None
    } else {
        let role = agent_role(transaction, claimed.run.0).await?;
        let may_start = |_: &str, text: &str| skills::role_may_start(text, &role);
        let gathered = match folder {
            Some(folder) => folder.gather(&claimed.skills, may_start),
            None => Folder::read(&home.join("skills"))
                .and_then(|folder| folder.gather(&claimed.skills, may_start)),
        };
        match gathered {
            Ok(skills) => Some(skills),
            Err(error) => {
                let cause = format!("skills: {error}");
                work::run_unstarted(transaction, claimed.run, claimed.claim, &cause).await?;
                return Ok(None);
            }
        }
    };
    let task = if claimed.repo.is_some() {
        guidance::Task::Code
    } else {
        guidance::Task::Other
    };
    let after_rows = work::artifacts_after(transaction, claimed.task).await?;
    let given = Given {
        run: claimed.run.0,
        claim: claimed.claim.0,
        task: claimed.task.0,
        tool: claimed.tool,
        brief: claimed.brief + &guidance::rules(task) + &after_note(&after_rows),
        repo: claimed.repo,
        base: claimed.base,
        skills,
        secrets: Vec::new(),
        after: Vec::new(),
        after_rows,
        gpu: claimed.gpu,
    };
    Ok(Some((given, entries)))
}

/// The committed claim's answer with the values of its task's secrets. The vault is read with no transaction open, so a
/// slow backend holds no lock, and each value is handed with its row of the record, written under the claim. None hands
/// out no run: the vault did not give the values, or the claim no longer holds the run.
async fn handed(
    app: &App,
    mut given: Given,
    entries: &[secrets::Entry],
) -> Result<Option<Given>, StoreError> {
    if entries.is_empty() {
        return Ok(Some(given));
    }
    let pairs: Vec<(&str, &str)> = entries
        .iter()
        .map(|entry| (entry.item.as_str(), entry.field.as_str()))
        .collect();
    let vault = app.services.secrets.as_deref();
    let read = read(vault, &pairs).await;
    let (run, claim) = (RunId(given.run), Claim(given.claim));
    let used = app
        .services
        .store
        .shared(async |transaction| {
            // The run may have been cancelled or lost while the vault was read. A renewed claim also has a whole lease
            // again after the time the read took. The read happened either way, so its record comes first.
            if let Some(vault) = vault {
                let titles: Vec<&str> = entries.iter().map(|entry| entry.item.as_str()).collect();
                let outcome = read.as_ref().map(|_| ());
                work::connection_read(transaction, vault.name(), &titles, outcome).await?;
            }
            if !work::run_renew(transaction, run, claim, app.lease).await? {
                return Ok(None);
            }
            let used = match read {
                Ok(used) => used,
                Err(error) => {
                    unread(transaction, run, claim, error).await?;
                    return Ok(None);
                }
            };
            let vault = vault.expect("only a vault reads a value");
            for (entry, used) in entries.iter().zip(&used) {
                let row = SecretUse {
                    action: SecretAction::Use(&entry.field),
                    title: &entry.item,
                    item: &used.item,
                    vault: vault.name(),
                    by: SecretBy::Run(run),
                };
                work::secret_use(transaction, row).await?;
            }
            Ok(Some(used))
        })
        .await?;
    let Some(used) = used else {
        return Ok(None);
    };
    given.secrets = entries
        .iter()
        .zip(used)
        .map(|(entry, used)| Handed {
            item: entry.item.clone(),
            env: entry.env.clone(),
            file: entry.file,
            value: STANDARD.encode(used.value.open()),
        })
        .collect();
    Ok(Some(given))
}

/// The vault's values of `pairs`, which pass as the backend away once they have taken [`READ_LIMIT`].
async fn read(vault: Option<&Vault>, pairs: &[(&str, &str)]) -> Result<Vec<Used>, SecretsError> {
    let vault = vault.ok_or(SecretsError::Off)?;
    let late = || {
        let seconds = READ_LIMIT.as_secs();
        SecretsError::Away(format!("the vault did not answer within {seconds} seconds"))
    };
    tokio::time::timeout(READ_LIMIT, vault.r#use(pairs))
        .await
        .unwrap_or_else(|_| Err(late()))
}

/// A run whose secrets the vault did not give. Secrets off and a backend away may pass, so the same row waits in the
/// queue, as a run at its tool's usage limit does; anything else waits for the goal's agent.
async fn unread(
    transaction: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    error: SecretsError,
) -> Result<(), StoreError> {
    let until = SystemTime::now() + SECRETS_WAIT;
    match error {
        SecretsError::Away(line) => {
            let cause = format!("secrets: {line}");
            work::run_waits(transaction, run, claim, until, &cause).await?;
        }
        error @ SecretsError::Off => {
            let cause = format!("secrets: {error}");
            work::run_waits(transaction, run, claim, until, &cause).await?;
        }
        SecretsError::Missing(title) => {
            let cause = format!("secrets: no item titled \"{title}\"");
            work::run_unstarted(transaction, run, claim, &cause).await?;
        }
        error @ (SecretsError::NoField { .. }
        | SecretsError::Doubled { .. }
        | SecretsError::Taken(_)
        | SecretsError::Unanswered(_)
        | SecretsError::TooShort(_)
        | SecretsError::NotWritten { .. }) => {
            let cause = format!("secrets: {error}");
            work::run_unstarted(transaction, run, claim, &cause).await?;
        }
    }
    Ok(())
}

/// What the brief says of the files of the tasks the run's task comes after: which file came from which task.
fn after_note(rows: &[AfterRow]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let mut note = format!(
        "\n\nThe files of the tasks this task comes after are in work/{}/, read-only. Build on them; do not redo \
         their work.\n",
        run_after::FOLDER
    );
    for row in rows {
        let large = if row.artifact.large {
            ", a large file's pointer"
        } else {
            ""
        };
        note += &format!(
            "- {}: from task {}, {}{large}\n",
            run_after::path(row.task, &row.name),
            row.task,
            row.title
        );
    }
    note
}

/// How long the core reads the files of the tasks a run comes after before it gives up on the run. lina-runner's poll
/// waits 5 minutes for its answer, so what is left of that carries the files to it.
const AFTER_READ_LIMIT: Duration = Duration::from_secs(120);

/// Reads the bytes of the given run's files of the tasks it comes after, outside the claim's transaction: a forge read
/// fetches from the network, and the work lock is not held across it. A file that cannot be read, or reads that pass
/// [`AFTER_READ_LIMIT`], end the run unverified under its claim, as a missing skill does, and the poll hands out no run.
/// A run whose claim no longer holds once the files are read, as one whose goal was stopped meanwhile, is not handed out.
async fn fill(app: &App, mut given: Given) -> Result<Option<Given>, StoreError> {
    let rows = std::mem::take(&mut given.after_rows);
    if rows.is_empty() {
        return Ok(Some(given));
    }
    let read = tokio::time::timeout(AFTER_READ_LIMIT, read_after(app, rows)).await;
    let (run, claim) = (RunId(given.run), Claim(given.claim));
    let cause = match read {
        Ok(Ok(files)) => {
            given.after = files;
            // The goal may have been stopped, or the run lost, while the files were read with no transaction open.
            let holds = app
                .services
                .store
                .shared(async |transaction| {
                    work::run_renew(transaction, run, claim, app.lease).await
                })
                .await?;
            return Ok(holds.then_some(given));
        }
        Ok(Err(Failed::Store(error))) => return Err(error),
        Ok(Err(Failed::Unread(cause))) => cause,
        Err(_) => format!(
            "after: the files were not read within {} s",
            AFTER_READ_LIMIT.as_secs()
        ),
    };
    app.services
        .store
        .shared(async |transaction| work::run_unstarted(transaction, run, claim, &cause).await)
        .await?;
    Ok(None)
}

enum Failed {
    Store(StoreError),
    /// The run's cause.
    Unread(String),
}

async fn read_after(app: &App, rows: Vec<AfterRow>) -> Result<Vec<AfterFile>, Failed> {
    let mut files = Vec::with_capacity(rows.len());
    for row in rows {
        let content = if row.artifact.large {
            Pointer {
                sha256: stored(&row.artifact.sha256),
                size: row.artifact.bytes.unsigned_abs(),
            }
            .bytes()
        } else {
            read_one(app, &row).await.map_err(|failed| match failed {
                Failed::Unread(why) => Failed::Unread(format!(
                    "after: the file {} of task {} was not read: {why}",
                    row.name, row.task
                )),
                store => store,
            })?
        };
        files.push(AfterFile {
            task: row.task,
            name: row.name,
            content,
        });
    }
    Ok(files)
}

/// The bytes of one file, as the claim read its row ([`artifacts::read_settled`]).
async fn read_one(app: &App, row: &AfterRow) -> Result<Vec<u8>, Failed> {
    let services = &app.services;
    artifacts::read_settled(
        &services.store,
        &services.home,
        services.forge.as_deref(),
        row.run,
        &row.name,
        &row.artifact,
    )
    .await
    .map_err(Failed::Store)?
    .map_err(|unread| Failed::Unread(unread.to_string()))
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Cause {
    Exit,
    Timeout,
    Stopped,
}

impl Cause {
    fn as_str(self) -> &'static str {
        match self {
            Cause::Exit => "exit",
            Cause::Timeout => "timeout",
            Cause::Stopped => "stopped",
        }
    }
}

#[derive(Deserialize)]
struct Report {
    claim: Uuid,
    cause: Cause,
    exit_code: Option<i32>,
    result: Option<String>,
    head: Option<String>,
    /// When the tool's usage limit resets, in epoch seconds: the run hit it, and waits for the reset to run again.
    #[serde(default)]
    limit_until: Option<i64>,
    /// A value of the run's secrets the runner found in what it was about to send. It then sent nothing more.
    #[serde(default)]
    leak: Option<Leak>,
    /// The tool's last non-empty line. An older runner sends none.
    #[serde(default)]
    line: Option<String>,
}

/// Where a runner found a value of its run's secrets.
#[derive(Deserialize)]
struct Leak {
    /// The item's title.
    item: String,
    /// What held the value: RESULT.md, a file of the run, or a part of a commit.
    file: String,
}

const KIND: &str =
    "SELECT t.kind FROM work.runs r JOIN work.tasks t USING (task_id) WHERE r.run_id = $1";

/// What a run stores as its cause. A task of another kind than code whose result the core cannot read carries what
/// the runner saw, as data: how the tool ended, its exit code when it had one, and its last line. Anything else keeps
/// the end's own word.
fn recorded_cause(kind: &str, report: &Report) -> String {
    let readable = report
        .result
        .as_deref()
        .and_then(RunResult::parse)
        .is_some();
    let line = report
        .line
        .as_deref()
        .unwrap_or("")
        .trim()
        .replace('\0', "");
    if kind == "code" || readable || line.is_empty() {
        return report.cause.as_str().to_owned();
    }
    let mut cause = report.cause.as_str().to_owned();
    if let Some(code) = report.exit_code {
        cause.push(' ');
        cause.push_str(&code.to_string());
    }
    cause.push_str(": ");
    cause.push_str(&line);
    cause
}

/// How often the lapsed leases are looked for, and the plain subagent's queued runs started.
pub(super) const TICK: Duration = Duration::from_secs(10);

pub(super) fn unauthorized() -> Refusal {
    Refusal::new(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "the machine token is missing or wrong",
    )
}

fn bad_code() -> Refusal {
    Refusal::new(
        StatusCode::UNAUTHORIZED,
        "bad_code",
        "the join code is unknown, used or past its time",
    )
}

/// The claim does not hold the run: it was cancelled, lost or ended.
pub(super) fn stale_claim() -> Refusal {
    Refusal::new(
        StatusCode::CONFLICT,
        "stale_claim",
        "the claim does not hold the run",
    )
}

/// Under `/api/lina/runner`, outside the app's token check. `artifact_limit` is the largest body of a run's file.
pub(super) fn routes(artifact_limit: usize) -> Router<Arc<App>> {
    Router::new()
        .route("/join", post(join))
        .route("/poll", post(poll))
        .route("/runs/{run}/end", post(end))
        .route(
            "/runs/{run}/artifacts/{*name}",
            put(upload).layer(DefaultBodyLimit::max(artifact_limit)),
        )
}

pub(super) fn bearer(headers: &HeaderMap) -> Result<&str, Refusal> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or_else(unauthorized)
}

/// The joined work machine authenticated by `Authorization: Bearer <token>`. Runs in `FromRequestParts` so
/// unauthenticated requests are rejected before reading or buffering any request body.
pub(super) struct Machine(pub(super) MachineId);

impl FromRef<Arc<App>> for Store {
    fn from_ref(app: &Arc<App>) -> Self {
        app.services.store.clone()
    }
}

impl<S> FromRequestParts<S> for Machine
where
    S: Send + Sync,
    Store: FromRef<S>,
{
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Refusal> {
        let token = bearer(&parts.headers)?;
        let store = Store::from_ref(state);
        let machine = store
            .shared(async |transaction| work::machine_by_token(transaction, token).await)
            .await
            .map_err(Refusal::store)?
            .ok_or_else(unauthorized)?;
        Ok(Self(machine))
    }
}

/// A new machine or device token: 32 random bytes, hex-encoded.
pub(super) fn mint() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the system random source");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Trades a join code for the machine's token, which only this answer carries.
async fn join(
    State(app): State<Arc<App>>,
    Json(join): Json<Join>,
) -> Result<Json<Joined>, Refusal> {
    let token = mint();
    let machine = app
        .services
        .store
        .shared(async |transaction| work::machine_join(transaction, &join.code, &token).await)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(bad_code)?;
    Ok(Json(Joined {
        machine: machine.0,
        token,
    }))
}

async fn poll(
    State(app): State<Arc<App>>,
    Machine(machine): Machine,
    Json(poll): Json<Poll>,
) -> Result<Json<Answer>, Refusal> {
    let (stop, notes, run) = app
        .services
        .store
        .shared(async |transaction| {
            // machine_tools reads tools as the set that was working, before this poll replaces it.
            work::machine_tools(transaction, machine, &poll.failing).await?;
            work::machine_seen(transaction, machine, &poll.tools, &poll.facts).await?;
            let (mut kept, mut stop) = (Vec::new(), Vec::new());
            for held in &poll.claims {
                let renewed =
                    work::run_renew(transaction, RunId(held.run), Claim(held.claim), app.lease)
                        .await?;
                if renewed {
                    kept.push(held.run);
                } else {
                    stop.push(held.run);
                }
            }
            let notes: Vec<Note> = work::run_notes_hand(transaction, &kept)
                .await?
                .into_iter()
                .map(|(run, words)| Note { run, words })
                .collect();
            let mut claimed = None;
            let mut folder = None;
            if poll.room > 0 && !poll.tools.is_empty() {
                let (tools, free, lease) = (&poll.tools, &poll.free_gpus, app.lease);
                let read = rejoin(transaction, &app.services.home).await?;
                let allows_take = read.allows_take();
                claimed = match read {
                    Read::Needless => {
                        work::run_claim(transaction, machine, tools, free, lease).await?
                    }
                    Read::Folder(read) => {
                        folder = Some(read);
                        work::run_claim(transaction, machine, tools, free, lease).await?
                    }
                    Read::Unread => {
                        work::run_claim_without_skills(transaction, machine, tools, free, lease)
                            .await?
                    }
                };
                // The leases ran on while the core was down, so no run is taken before every runner had a whole lease
                // to poll again. When the skills folder could not be read, silent runs are also left alone so a skill
                // run is not failed immediately with `skills: ...`.
                if may_take(
                    allows_take,
                    claimed.is_some(),
                    app.started.elapsed(),
                    app.lease,
                ) {
                    claimed = work::run_take(
                        transaction,
                        machine,
                        &poll.tools,
                        &poll.free_gpus,
                        app.hold,
                        app.lease,
                    )
                    .await?;
                }
            }
            let run = match claimed {
                Some(claimed) => {
                    give(transaction, &app.services.home, folder.as_ref(), claimed).await?
                }
                None => None,
            };
            Ok((stop, notes, run))
        })
        .await
        .map_err(Refusal::store)?;
    let run = match run {
        // The files first: a run they end gets no secrets, and no use of one is recorded for it.
        Some((given, entries)) => match fill(&app, given).await.map_err(Refusal::store)? {
            Some(given) => handed(&app, given, &entries)
                .await
                .map_err(Refusal::store)?,
            None => None,
        },
        None => None,
    };
    Ok(Json(Answer {
        run,
        stop,
        notes,
        lease: app.lease.as_secs_f64(),
    }))
}

async fn end(
    State(app): State<Arc<App>>,
    Machine(_machine): Machine,
    Path(run): Path<Uuid>,
    Json(report): Json<Report>,
) -> Result<StatusCode, Refusal> {
    let ended = app
        .services
        .store
        .shared(async |transaction| {
            let (run, claim) = (RunId(run), Claim(report.claim));
            if let Some(leak) = &report.leak {
                let cause = format!(
                    "secrets: the value of \"{}\" was in {}",
                    leak.item, leak.file
                );
                return work::run_unstarted(transaction, run, claim, &cause).await;
            }
            if let Some(until) = report.limit_until {
                // A reset in the past lets the run go again at once.
                let until = UNIX_EPOCH + Duration::from_secs(u64::try_from(until).unwrap_or(0));
                return work::run_waits(transaction, run, claim, until, "usage limit").await;
            }
            let kind = transaction
                .query_opt(KIND, &[&run.0])
                .await?
                .map(|row| row.get::<_, String>(0))
                .unwrap_or_default();
            let stored = recorded_cause(&kind, &report);
            let end = End {
                cause: &stored,
                exit_code: report.exit_code,
                result: report.result.as_deref(),
                head: report.head.as_deref(),
            };
            work::run_end(transaction, run, claim, end).await
        })
        .await
        .map_err(Refusal::store)?;
    if !ended {
        return Err(stale_claim());
    }
    // A run that waits for its tool's reset, or whose runner found a value, ended nothing to verify.
    if report.limit_until.is_some() || report.leak.is_some() {
        return Ok(StatusCode::NO_CONTENT);
    }
    // So the verification does not wait for the tick.
    let store = app.services.store.clone();
    tokio::spawn(async move {
        if let Err(error) = verify::one(&store, RunId(run)).await {
            store::report(&error);
        }
    });
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn invalid_name() -> Refusal {
    Refusal::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_name",
        "the name is empty, absolute or leaves the run's folder",
    )
}

fn hash_mismatch() -> Refusal {
    Refusal::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "hash_mismatch",
        "x-lina-sha256 is not the hash of the body",
    )
}

fn stage_failed(error: &std::io::Error) -> Refusal {
    eprintln!("lina-core: a run's file was not staged: {error}");
    Refusal::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "stage_failed",
        "the core could not write the file",
    )
}

/// A server error, so the runner sends the file again.
fn staging_full() -> Refusal {
    Refusal::new(
        StatusCode::INSUFFICIENT_STORAGE,
        "staging_full",
        "the core's staging is full until the forge takes its files; send the file again later",
    )
}

/// A run's file under its claim. A claim that is missing or malformed holds nothing.
async fn upload(
    State(app): State<Arc<App>>,
    Machine(_machine): Machine,
    Path((run, name)): Path<(Uuid, String)>,
    headers: HeaderMap,
    FileBody(body): FileBody,
) -> Result<StatusCode, Refusal> {
    let run = RunId(run);
    if !artifacts::valid(&name) {
        return Err(invalid_name());
    }
    let sha256 = artifacts::sha256(&body);
    let sent = headers
        .get("x-lina-sha256")
        .and_then(|value| value.to_str().ok());
    if sent.is_none_or(|sent| !sent.eq_ignore_ascii_case(&hex(&sha256))) {
        return Err(hash_mismatch());
    }
    let claim = headers
        .get("x-lina-claim")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .map(Claim)
        .ok_or_else(stale_claim)?;
    let added = artifacts::keep(
        &app.services.store,
        &app.services.home,
        run,
        claim,
        &name,
        body.into(),
    )
    .await
    .map_err(|error| match error {
        KeepError::Io(error) => stage_failed(&error),
        KeepError::Pointer => pointer_as_file(),
        KeepError::StagingFull => staging_full(),
        KeepError::Store(error) => Refusal::store(error),
    })?;
    if !added {
        return Err(stale_claim());
    }
    Ok(StatusCode::NO_CONTENT)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Applies the lost-run rule every TICK, the first one lease after the core started, as no silent machine's run is
/// taken before then either.
pub(super) async fn leases(app: Arc<App>) {
    let mut interval = tokio::time::interval_at(Instant::now() + app.lease, TICK);
    loop {
        interval.tick().await;
        lost(&app).await;
    }
}

/// Starts the queued runs of the plain subagent, at once and then every TICK. The runs that are checking are verified by
/// the goals' rules (crate::drive).
pub(super) async fn verifying(app: Arc<App>) {
    let mut interval = tokio::time::interval(TICK);
    loop {
        interval.tick().await;
        for claimed in subagent::claim(&app.services.store, app.lease).await {
            let app = Arc::clone(&app);
            tokio::spawn(async move {
                subagent::run(&app.services, &app.engine, claimed, app.lease).await;
            });
        }
    }
}

/// The lost-run rule: a running run with no machine, the plain subagent's, whose lease ran out is rejected with cause
/// lost, and its task's next attempt is queued with the same brief, in one commit. The core that held it stopped or the
/// run's own task died, so there is nobody to wait for.
async fn lost(app: &App) {
    let lost = app
        .services
        .store
        .shared(async |transaction| {
            for lapsed in work::runs_lapsed(transaction).await? {
                if work::run_lost(transaction, lapsed.run).await? {
                    let next = NewRun {
                        brief: &lapsed.brief,
                        started_by: StartedBy::Rule,
                        tool: lapsed.tool.as_deref(),
                    };
                    work::run_queue(transaction, lapsed.task, next).await?;
                }
            }
            Ok(())
        })
        .await;
    if let Err(error) = lost {
        store::report(&error);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use axum::body::Bytes;
    use axum::extract::{DefaultBodyLimit, FromRequest, Request};
    use axum::http::StatusCode;
    use axum::routing::put;
    use axum::{Extension, Router};
    use serde_json::Value;
    use tokio::net::TcpListener;
    use uuid::Uuid;

    use super::{Machine, Read, may_take, read};
    use crate::large_files::POINTER_LIMIT;
    use crate::run_skills::Folder;
    use crate::store::Store;
    use crate::work::secrets::{SecretsError, StandIn, Vault};

    #[tokio::test(start_paused = true)]
    async fn a_read_the_vault_holds_past_the_limit_is_the_backend_away() {
        let vault = Vault::StandIn {
            name: "tests".to_owned(),
            items: StandIn::default(),
        };
        let Vault::StandIn { items, .. } = &vault else {
            unreachable!("the vault is the stand-in");
        };
        let _held = items.hold().await;
        assert!(matches!(
            read(Some(&vault), &[("mail", "password")]).await,
            Err(SecretsError::Away(line)) if line == "the vault did not answer within 20 seconds"
        ));
    }

    #[test]
    fn poll_skips_run_take_when_skills_folder_is_unread() {
        let lease = Duration::from_secs(60);
        let dir = std::env::temp_dir().join(format!("lina-skills-read-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let folder = Folder::read(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(Read::Needless.allows_take());
        assert!(Read::Folder(folder).allows_take());
        assert!(!Read::Unread.allows_take());

        assert!(!may_take(Read::Unread.allows_take(), false, lease, lease));
        assert!(may_take(Read::Needless.allows_take(), false, lease, lease));
        assert!(!may_take(Read::Needless.allows_take(), true, lease, lease));
        assert!(!may_take(
            Read::Needless.allows_take(),
            false,
            lease - Duration::from_secs(1),
            lease,
        ));
    }

    struct RejectOverLimit(usize);

    impl<S: Send + Sync> FromRequest<S> for RejectOverLimit {
        type Rejection = StatusCode;

        async fn from_request(request: Request, state: &S) -> Result<Self, StatusCode> {
            if let Some(called) = request.extensions().get::<Arc<AtomicBool>>() {
                called.store(true, Ordering::SeqCst);
            }
            Bytes::from_request(request, state)
                .await
                .map(|bytes| Self(bytes.len()))
                .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)
        }
    }

    #[tokio::test]
    async fn unauthenticated_large_put_is_rejected_before_reading_body() {
        let called = Arc::new(AtomicBool::new(false));

        async fn handler(_machine: Machine, body: RejectOverLimit) -> StatusCode {
            let _ = body.0;
            StatusCode::NO_CONTENT
        }

        let router = Router::new()
            .route(
                "/runs/{run}/artifacts/{*name}",
                put(handler).layer(DefaultBodyLimit::max(POINTER_LIMIT as usize)),
            )
            .layer(Extension(Arc::clone(&called)))
            .with_state(Store::unconnected());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });

        let client = reqwest::Client::new();
        let url = format!("http://{address}/runs/{}/artifacts/a", Uuid::new_v4());
        let oversized = vec![b'x'; POINTER_LIMIT as usize + 1];

        let missing = client
            .put(&url)
            .body(oversized.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
        let body: Value = missing.json().await.unwrap();
        assert_eq!(body["error"]["code"], "unauthorized");
        assert!(!called.load(Ordering::SeqCst));

        let with_token = client
            .put(&url)
            .bearer_auth("any-token")
            .body(oversized)
            .send()
            .await
            .unwrap();
        assert_eq!(with_token.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body: Value = with_token.json().await.unwrap();
        assert_eq!(body["error"]["code"], "store_error");
        assert!(!called.load(Ordering::SeqCst));
    }
}
