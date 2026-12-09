//! A run is one attempt at a task, and its state is its state machine. The claim moves it from queued to running, and a
//! usage limit or a vault that did not answer back; every other change goes through [`move_run`].

use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use tokio_postgres::types::Json;
use uuid::Uuid;

use super::{
    Claim, GoalId, Kind, MachineId, RunId, TaskId, TaskNeeds, event, lock, secrets, touch,
};
use crate::runner_tools;
use crate::store::{AgentId, StoreError, Transaction};

/// The `verified_by` of a run the core verified itself.
const CORE: &str = "core";

/// Only while the task is planned and its goal open, and never for a task with a doer, which its linked goal does;
/// the conflict on runs_one_live refuses a second live run.
const QUEUE: &str = "INSERT INTO work.runs (run_id, task_id, attempt, brief, started_by, tool)
    SELECT $1, t.task_id, (SELECT coalesce(max(attempt), 0) + 1 FROM work.runs WHERE task_id = t.task_id), $3, $4, $5
    FROM work.tasks t JOIN work.goals g USING (goal_id)
    WHERE t.task_id = $2 AND t.state = 'planned' AND t.doer IS NULL AND g.state = 'open'
    ON CONFLICT (task_id) WHERE state IN ('queued','running','checking','unverified') DO NOTHING
    RETURNING (SELECT goal_id FROM work.tasks WHERE task_id = $2)";

/// The oldest queued run this machine may take: the design's claim statement. $4 narrows it to one run, and a false $5
/// leaves out every run whose task names skills. Whether the machine can take the run is [`machine_can_take`], read
/// against the tools $2 and the facts the same poll stored. A batch run, whose needs have `gpu_memory`, also needs a
/// free GPU among $6: it takes the smallest that fits, and waits in its place while none does. A run that names no
/// tool gets $7, the machine's first tool whose row has no needs.
fn claim_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let fit = machine_can_take(
            &tools_object("$2"),
            "f.facts",
            "q.tool",
            "t.needs->'joined'",
        );
        format!(
            "UPDATE work.runs r SET state = 'running', machine_id = $1, claim = gen_random_uuid(),
        lease_until = now() + make_interval(secs => $3), tool = coalesce(r.tool, $7), state_at = now(),
        gpu = work.gpu_for(m.facts, task.needs->'joined', $6)
    FROM work.tasks task, work.machines m
    WHERE r.run_id = (
        SELECT q.run_id FROM work.runs q JOIN work.tasks t USING (task_id), work.machines f
        WHERE f.machine_id = $1 AND q.state = 'queued' AND q.not_before <= now() AND t.doer IS NULL
          AND {fit}
          AND coalesce(q.tool, t.tool) IS DISTINCT FROM 'subagent'
          AND (q.pin IS NULL OR q.pin = $1 OR q.state_at < now() - interval '5 minutes')
          AND ($4::uuid IS NULL OR q.run_id = $4)
          AND ($5 OR cardinality(t.skills) = 0)
          AND (t.needs->'joined'->>'gpu_memory' IS NULL OR work.gpu_for(f.facts, t.needs->'joined', $6) IS NOT NULL)
        ORDER BY q.state_at
        FOR UPDATE OF q SKIP LOCKED LIMIT 1)
      AND task.task_id = r.task_id AND m.machine_id = $1
    RETURNING r.run_id, r.claim, r.task_id, r.brief, r.tool, task.goal_id, task.repo, task.base,
        task.skills, task.secrets, r.gpu"
        )
    });
    SQL.as_str()
}

/// The oldest queued run of the plain subagent, which the core runs itself: it has no machine.
const START: &str = "UPDATE work.runs r SET state = 'running', claim = gen_random_uuid(),
        lease_until = now() + make_interval(secs => $1), tool = 'subagent', state_at = now()
    FROM work.tasks task
    WHERE r.run_id = (
        SELECT q.run_id FROM work.runs q JOIN work.tasks t USING (task_id)
        WHERE q.state = 'queued' AND q.not_before <= now() AND t.doer IS NULL
          AND coalesce(q.tool, t.tool) = 'subagent'
        ORDER BY q.state_at
        FOR UPDATE OF q SKIP LOCKED LIMIT 1)
      AND task.task_id = r.task_id
    RETURNING r.run_id, r.claim, r.task_id, r.brief, r.tool, task.goal_id, task.repo, task.base,
        task.skills, task.secrets, r.gpu";

/// The queued runs whose task names skills, with the task's needs: the claim joins them again first when the skills
/// folder changed since.
const WITH_SKILLS: &str = "SELECT r.run_id, t.task_id, t.skills, t.needs, t.tool FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE r.state = 'queued' AND cardinality(t.skills) > 0";

/// A row only when the joined needs changed, which is what the match and the `no_machine` reading read.
const NEEDS_SET: &str = "UPDATE work.tasks t SET needs = $2
    FROM (SELECT needs FROM work.tasks WHERE task_id = $1) AS was
    WHERE t.task_id = $1 AND was.needs->'joined' IS DISTINCT FROM $2::jsonb->'joined'
    RETURNING t.task_id";

const VERSION_SET: &str = "UPDATE work.tasks SET needs = $2 WHERE task_id = $1";

/// Only under the claim that holds the run; a renewal moves no state, so it appends no event.
const RENEW: &str = "UPDATE work.runs SET lease_until = now() + make_interval(secs => $3)
    WHERE run_id = $1 AND claim = $2 AND state = 'running'";

/// With the task's own tool, not the one the lost machine chose, so the next attempt may go to any machine. Only a run
/// with no machine: a machine's run is held for it until another machine takes it or the person cancels it.
const LAPSED: &str =
    "SELECT r.run_id, r.task_id, r.brief, t.tool FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE r.state = 'running' AND r.machine_id IS NULL AND r.lease_until < now()";

/// The silent run the machine $3 with the tools $1 may take, the oldest lease first. Its hold is over: the larger of $2
/// seconds and the time it had been running when its lease ran out, so more work at stake is waited for longer, and at
/// most 12 hours, the runner's default wall time. [`machine_can_take`] decides the match. A GPU among the free ones $4
/// must fit when the task's joined needs ask for one, so a machine that could not take the next attempt leaves the
/// silent run held.
fn open_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let fit = machine_can_take(
            &tools_object("$1"),
            "m.facts",
            "t.tool",
            "t.needs->'joined'",
        );
        format!(
            "SELECT r.run_id, r.task_id, r.brief, t.tool
    FROM work.runs r JOIN work.tasks t USING (task_id), work.machines m
    WHERE m.machine_id = $3 AND r.state = 'running' AND r.machine_id IS NOT NULL
      AND {fit}
      AND (t.needs->'joined'->>'gpu_memory' IS NULL OR work.gpu_for(m.facts, t.needs->'joined', $4) IS NOT NULL)
      AND r.lease_until < now()
          - least(greatest(make_interval(secs => $2), r.lease_until - r.state_at), interval '12 hours')
    ORDER BY r.lease_until
    FOR UPDATE OF r SKIP LOCKED LIMIT 1"
        )
    });
    SQL.as_str()
}

/// The proven tools `tools` (a `text[]`) as the jsonb object [`machine_can_take`] reads.
fn tools_object(tools: &str) -> String {
    format!(
        "(SELECT coalesce(jsonb_object_agg(tool, '{{}}'::jsonb), '{{}}'::jsonb) \
         FROM (SELECT DISTINCT tool FROM unnest({tools}::text[]) AS named(tool)) AS offered)"
    )
}

/// SQL boolean: this machine can take this run. `tools` is its proven tools as a jsonb object, `facts` its facts,
/// `run_tool` the run's tool (null when the run names none) and `needs` the task's joined needs.
///
/// A run that names no tool fits only a machine that offers a proven tool whose row has no needs. A run that names a
/// tool fits only a machine that offers it and whose facts meet the task's needs joined with that row's. The
/// queued-state rule and the claim both read this.
pub(crate) fn machine_can_take(tools: &str, facts: &str, run_tool: &str, needs: &str) -> String {
    let rows = tool_rows();
    let names = rows
        .iter()
        .map(|(name, _)| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let plain = format!(
        "EXISTS (SELECT 1 FROM jsonb_object_keys(\
            CASE WHEN jsonb_typeof({tools}) = 'object' THEN {tools} ELSE '{{}}'::jsonb END\
         ) AS offered(name) WHERE offered.name <> ALL (ARRAY[{names}]::text[]))"
    );
    let offered = format!("jsonb_typeof({tools}) = 'object' AND ({tools}) ? {run_tool}");
    let row = if rows.is_empty() {
        "true".to_owned()
    } else {
        rows.iter()
            .map(|(name, json)| {
                format!(
                    "({run_tool} IS DISTINCT FROM '{name}' OR work.machine_has({facts}, '{json}'::jsonb))"
                )
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    };
    format!(
        "(CASE WHEN {run_tool} IS NULL THEN {plain} ELSE {offered} END \
          AND work.machine_has({facts}, {needs}) AND ({row}))"
    )
}

/// The tool rows that name needs, as `(name, json)` for the match.
fn tool_rows() -> Vec<(&'static str, String)> {
    runner_tools::TOOLS
        .iter()
        .filter(|tool| !tool.needs.is_empty())
        .map(|tool| {
            let json = serde_json::to_string(&tool.needs).expect("a tool row's needs serialize");
            (tool.name, json.replace('\'', "''"))
        })
        .collect()
}

/// The run, when its machine has been silent for longer than $2 seconds.
const SILENT: &str =
    "SELECT r.run_id, r.task_id, r.brief, t.tool FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE r.run_id = $1 AND r.state = 'running' AND r.machine_id IS NOT NULL
      AND r.lease_until < now() - make_interval(secs => $2)
    FOR UPDATE OF r";

/// No state but `running` holds a claim, so every move clears it with its lease.
const MOVE: &str = "UPDATE work.runs r SET state = $3, state_at = now(), claim = NULL, lease_until = NULL,
        cause = coalesce($4, r.cause), verified_by = coalesce($5, r.verified_by),
        exit_code = coalesce($6, r.exit_code), result = coalesce($7, r.result), head = coalesce($8, r.head)
    FROM work.tasks t
    WHERE r.run_id = $1 AND r.state = ANY ($2) AND t.task_id = r.task_id
      AND ($9::uuid IS NULL OR r.claim = $9) AND (NOT $10 OR r.lease_until < now())
    RETURNING t.task_id, t.goal_id";

/// Only under the claim that holds the run; the run waits in the queue until `not_before`.
const WAITS: &str =
    "UPDATE work.runs r SET state = 'queued', claim = NULL, lease_until = NULL, tool = t.tool,
        machine_id = NULL, gpu = NULL, not_before = $3, cause = $4, state_at = now()
    FROM work.tasks t
    WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'running' AND t.task_id = r.task_id
    RETURNING t.goal_id";

const TASK_DONE: &str = "UPDATE work.tasks SET state = 'done', state_at = now()
    WHERE task_id = $1 AND state = 'planned' RETURNING goal_id";

#[derive(Clone, Copy, PartialEq)]
enum State {
    Queued,
    Running,
    Checking,
    Unverified,
    Proven,
    Accepted,
    Rejected,
    Cancelled,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            State::Queued => "queued",
            State::Running => "running",
            State::Checking => "checking",
            State::Unverified => "unverified",
            State::Proven => "proven",
            State::Accepted => "accepted",
            State::Rejected => "rejected",
            State::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartedBy {
    Plan,
    Rule,
    Agent,
}

impl StartedBy {
    fn as_str(self) -> &'static str {
        match self {
            StartedBy::Plan => "plan",
            StartedBy::Rule => "rule",
            StartedBy::Agent => "agent",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct NewRun<'a> {
    pub brief: &'a str,
    pub started_by: StartedBy,
    /// The coding tool the run must use; None lets the machine that claims it choose.
    pub tool: Option<&'a str>,
}

/// What a runner was given with its claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claimed {
    pub run: RunId,
    pub claim: Claim,
    pub task: TaskId,
    pub brief: String,
    pub tool: Option<String>,
    /// The task's repository and base branch, for a task of kind code.
    pub repo: Option<String>,
    pub base: Option<String>,
    /// The task's skills.
    pub skills: Vec<String>,
    /// The vault items the task's run needs.
    pub secrets: Vec<secrets::Entry>,
    /// The index on its machine of the GPU a batch run holds; None for any other run.
    pub gpu: Option<u32>,
}

/// A queued run whose task names skills.
#[derive(Clone, Debug)]
pub struct WithSkills {
    pub run: RunId,
    pub task: TaskId,
    pub skills: Vec<String>,
    pub needs: TaskNeeds,
    /// The task's tool, whose row is joined first.
    pub tool: Option<String>,
}

/// A running run whose lease ran out, with what queues its task's next attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lapsed {
    pub run: RunId,
    pub task: TaskId,
    pub brief: String,
    /// The task's own tool.
    pub tool: Option<String>,
}

/// The claim holder's end report.
#[derive(Clone, Copy, Debug)]
pub struct End<'a> {
    /// How the tool ended: exit, timeout or stopped.
    pub cause: &'a str,
    pub exit_code: Option<i32>,
    pub result: Option<&'a str>,
    /// The commit the runner pushed.
    pub head: Option<&'a str>,
}

/// What the core's own check of an ended run found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check<'a> {
    Proven,
    Rejected(&'a str),
    Unverified(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Accepted,
    Rejected,
}

/// One change of a run's state, applied by [`move_run`].
struct Move<'a> {
    leaves: &'a [State],
    enters: State,
    cause: Option<&'a str>,
    verified_by: Option<&'a str>,
    /// Moves the run only under this claim.
    claim: Option<Claim>,
    /// Moves the run only when its lease ran out.
    lapsed: bool,
    end: Option<&'a End<'a>>,
}

impl<'a> Move<'a> {
    fn new(leaves: &'a [State], enters: State) -> Self {
        Move {
            leaves,
            enters,
            cause: None,
            verified_by: None,
            claim: None,
            lapsed: false,
            end: None,
        }
    }
}

/// The one UPDATE of a run's state but the claim. Records the change and returns the run's task, or None when the run
/// was not in a state the change leaves.
async fn move_run(
    transaction: &Transaction<'_>,
    run: RunId,
    change: Move<'_>,
) -> Result<Option<TaskId>, StoreError> {
    let leaves: Vec<&str> = change.leaves.iter().map(|state| state.as_str()).collect();
    let Some(row) = transaction
        .query_opt(
            MOVE,
            &[
                &run.0,
                &leaves,
                &change.enters.as_str(),
                &change.cause,
                &change.verified_by,
                &change.end.and_then(|end| end.exit_code),
                &change.end.and_then(|end| end.result),
                &change.end.and_then(|end| end.head),
                &change.claim.map(|claim| claim.0),
                &change.lapsed,
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    event(transaction, Kind::Run, run.0).await?;
    touch(transaction, GoalId(row.get(1))).await?;
    Ok(Some(TaskId(row.get(0))))
}

/// Cancels a queued or running run, for a stopped goal or a dropped task; the caller holds the events lock.
pub(super) async fn cancel(transaction: &Transaction<'_>, run: RunId) -> Result<(), StoreError> {
    move_run(
        transaction,
        run,
        Move::new(&[State::Queued, State::Running], State::Cancelled),
    )
    .await?;
    Ok(())
}

/// The task of a proven or accepted run is done.
async fn task_done(transaction: &Transaction<'_>, task: TaskId) -> Result<(), StoreError> {
    if let Some(row) = transaction.query_opt(TASK_DONE, &[&task.0]).await? {
        event(transaction, Kind::Task, task.0).await?;
        touch(transaction, GoalId(row.get(0))).await?;
    }
    Ok(())
}

/// Queues the task's next attempt, while the task is planned, its goal open and it has no live run.
pub async fn run_queue(
    transaction: &Transaction<'_>,
    task: TaskId,
    new: NewRun<'_>,
) -> Result<Option<RunId>, StoreError> {
    lock(transaction).await?;
    let run = RunId(Uuid::new_v4());
    let Some(row) = transaction
        .query_opt(
            QUEUE,
            &[
                &run.0,
                &task.0,
                &new.brief,
                &new.started_by.as_str(),
                &new.tool,
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    event(transaction, Kind::Run, run.0).await?;
    touch(transaction, GoalId(row.get(0))).await?;
    Ok(Some(run))
}

/// Gives the machine the oldest queued run it may take with one of `tools` and its `free_gpus`, under a new claim held
/// for `lease`. It never gives the plain subagent's run: the core starts that one itself ([`run_start`]).
pub async fn run_claim(
    transaction: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
    lease: Duration,
) -> Result<Option<Claimed>, StoreError> {
    lock(transaction).await?;
    claim_queued(transaction, machine, tools, free_gpus, lease, None, true).await
}

/// [`run_claim`] of a run whose task names no skills: the core's skills folder could not be read, so no task's needs
/// could be joined at the version its run would be given. A run that names skills waits for a poll that reads it.
pub async fn run_claim_without_skills(
    transaction: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
    lease: Duration,
) -> Result<Option<Claimed>, StoreError> {
    lock(transaction).await?;
    claim_queued(transaction, machine, tools, free_gpus, lease, None, false).await
}

/// Takes one silent run whose hold is over for a machine with one of `tools`: the run is rejected as lost, and its
/// task's next attempt runs on this machine under a new claim, all in the caller's transaction.
pub async fn run_take(
    transaction: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
    hold: Duration,
    lease: Duration,
) -> Result<Option<Claimed>, StoreError> {
    lock(transaction).await?;
    let free = indexes(free_gpus);
    let Some(row) = transaction
        .query_opt(
            open_sql(),
            &[&tools, &hold.as_secs_f64(), &machine.0, &free],
        )
        .await?
    else {
        return Ok(None);
    };
    let silent = lapsed(&row);
    run_lost(transaction, silent.run).await?;
    let Some(next) = queue_again(transaction, &silent).await? else {
        return Ok(None);
    };
    claim_queued(
        transaction,
        machine,
        tools,
        free_gpus,
        lease,
        Some(next),
        true,
    )
    .await
}

/// The first of `tools` whose row has no needs: the one a run that names no tool is given, so a tool with needs takes
/// only the runs that name it.
fn plain(tools: &[String]) -> Option<&str> {
    tools
        .iter()
        .map(String::as_str)
        .find(|&tool| runner_tools::needs(tool).is_empty())
}

/// The claim of the oldest queued run the machine may take, or of `only` that one.
async fn claim_queued(
    transaction: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
    lease: Duration,
    only: Option<RunId>,
    skills: bool,
) -> Result<Option<Claimed>, StoreError> {
    let only = only.map(|run| run.0);
    let free = indexes(free_gpus);
    let row = transaction
        .query_opt(
            claim_sql(),
            &[
                &machine.0,
                &tools,
                &lease.as_secs_f64(),
                &only,
                &skills,
                &free,
                &plain(tools),
            ],
        )
        .await?;
    granted(transaction, row).await
}

/// GPU indexes as the store's bigint.
fn indexes(gpus: &[u32]) -> Vec<i64> {
    gpus.iter().map(|&gpu| i64::from(gpu)).collect()
}

/// Gives the core the oldest queued run of the plain subagent, under a new claim held for `lease`, with no machine.
/// The lease lapses with the core, and the lost-run rule queues the run again.
pub async fn run_start(
    transaction: &Transaction<'_>,
    lease: Duration,
) -> Result<Option<Claimed>, StoreError> {
    lock(transaction).await?;
    let row = transaction
        .query_opt(START, &[&lease.as_secs_f64()])
        .await?;
    granted(transaction, row).await
}

/// The claim a claiming statement made, with its event.
async fn granted(
    transaction: &Transaction<'_>,
    row: Option<tokio_postgres::Row>,
) -> Result<Option<Claimed>, StoreError> {
    let Some(row) = row else { return Ok(None) };
    let claimed = Claimed {
        run: RunId(row.get(0)),
        claim: Claim(row.get(1)),
        task: TaskId(row.get(2)),
        brief: row.get(3),
        tool: row.get(4),
        repo: row.get(6),
        base: row.get(7),
        skills: row.get(8),
        secrets: row.get::<_, Json<Vec<secrets::Entry>>>(9).0,
        gpu: row
            .get::<_, Option<i64>>(10)
            .and_then(|gpu| u32::try_from(gpu).ok()),
    };
    event(transaction, Kind::Run, claimed.run.0).await?;
    touch(transaction, GoalId(row.get(5))).await?;
    Ok(Some(claimed))
}

/// Holds a running run under `claim` for another `lease`; false when the claim no longer holds it.
pub async fn run_renew(
    transaction: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    lease: Duration,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let renewed = transaction
        .execute(RENEW, &[&run.0, &claim.0, &lease.as_secs_f64()])
        .await?;
    Ok(renewed > 0)
}

/// The running runs with no machine whose lease ran out.
pub async fn runs_lapsed(transaction: &Transaction<'_>) -> Result<Vec<Lapsed>, StoreError> {
    let rows = transaction.query(LAPSED, &[]).await?;
    Ok(rows.iter().map(lapsed).collect())
}

fn lapsed(row: &tokio_postgres::Row) -> Lapsed {
    Lapsed {
        run: RunId(row.get(0)),
        task: TaskId(row.get(1)),
        brief: row.get(2),
        tool: row.get(3),
    }
}

/// Queues the next attempt of a run its holder lost, for any machine, with the same brief.
async fn queue_again(
    transaction: &Transaction<'_>,
    lost: &Lapsed,
) -> Result<Option<RunId>, StoreError> {
    let next = NewRun {
        brief: &lost.brief,
        started_by: StartedBy::Rule,
        tool: lost.tool.as_deref(),
    };
    run_queue(transaction, lost.task, next).await
}

/// Moves a running run to checking with the end report, only under `claim`; a stale claim changes nothing.
pub async fn run_end(
    transaction: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    end: End<'_>,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let change = Move {
        cause: Some(end.cause),
        claim: Some(claim),
        end: Some(&end),
        ..Move::new(&[State::Running], State::Checking)
    };
    Ok(move_run(transaction, run, change).await?.is_some())
}

/// Puts a running run back in the queue until `until` with `cause`, only under `claim`: its tool hit its usage limit,
/// or the vault did not answer its claim. The same row waits, so it is no new attempt and no rule follows it up.
pub async fn run_waits(
    transaction: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    until: SystemTime,
    cause: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction
        .query_opt(WAITS, &[&run.0, &claim.0, &until, &cause])
        .await?
    else {
        return Ok(false);
    };
    event(transaction, Kind::Run, run.0).await?;
    touch(transaction, GoalId(row.get(0))).await?;
    Ok(true)
}

/// A run the core could not give its skills, the files of the tasks its task comes after or its secrets, or whose runner
/// found a value of its secrets in what it was about to send, only under `claim`; it waits for the goal's agent, as
/// everything the core did not prove does.
pub async fn run_unstarted(
    transaction: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    cause: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let change = Move {
        cause: Some(cause),
        claim: Some(claim),
        ..Move::new(&[State::Running], State::Unverified)
    };
    Ok(move_run(transaction, run, change).await?.is_some())
}

/// Every queued run whose task names skills.
pub async fn runs_with_skills(
    transaction: &Transaction<'_>,
) -> Result<Vec<WithSkills>, StoreError> {
    lock(transaction).await?;
    let rows = transaction.query(WITH_SKILLS, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| WithSkills {
            run: RunId(row.get(0)),
            task: TaskId(row.get(1)),
            skills: row.get(2),
            needs: row.get::<_, Json<TaskNeeds>>(3).0,
            tool: row.get(4),
        })
        .collect())
}

/// Writes the task's needs joined again for its queued run. A change of the joined needs may change what its run's
/// `no_machine` reads, so it is a task event; a new version alone is not. It does not touch the goal: no agent is woken
/// for it.
pub async fn task_needs_set(
    transaction: &Transaction<'_>,
    task: TaskId,
    needs: &TaskNeeds,
) -> Result<(), StoreError> {
    lock(transaction).await?;
    let needs = Json(needs);
    if transaction.execute(NEEDS_SET, &[&task.0, &needs]).await? > 0 {
        event(transaction, Kind::Task, task.0).await?;
    } else {
        transaction.execute(VERSION_SET, &[&task.0, &needs]).await?;
    }
    Ok(())
}

/// A queued run whose task's needs could not be joined again with its skills as they are now; it waits for the goal's
/// agent, as a run whose skill is missing does.
pub async fn run_unjoined(
    transaction: &Transaction<'_>,
    run: RunId,
    cause: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let change = Move {
        cause: Some(cause),
        ..Move::new(&[State::Queued], State::Unverified)
    };
    Ok(move_run(transaction, run, change).await?.is_some())
}

/// Rejects a running run whose lease ran out: its holder was lost.
pub async fn run_lost(transaction: &Transaction<'_>, run: RunId) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let change = Move {
        cause: Some("lost"),
        verified_by: Some(CORE),
        lapsed: true,
        ..Move::new(&[State::Running], State::Rejected)
    };
    Ok(move_run(transaction, run, change).await?.is_some())
}

/// The person's cancel of a silent run: it is cancelled with cause lost, which counts as no attempt, and its task's next
/// attempt is queued. False when the run's machine has not been silent for longer than `hold`.
pub async fn run_cancel_silent(
    transaction: &Transaction<'_>,
    run: RunId,
    hold: Duration,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction
        .query_opt(SILENT, &[&run.0, &hold.as_secs_f64()])
        .await?
    else {
        return Ok(false);
    };
    let change = Move {
        cause: Some("lost"),
        ..Move::new(&[State::Running], State::Cancelled)
    };
    move_run(transaction, run, change).await?;
    queue_again(transaction, &lapsed(&row)).await?;
    Ok(true)
}

/// Applies the core's check: a proven run makes its task done; a rejected one is rejected; an unverified one waits for
/// the goal's agent.
pub async fn run_check(
    transaction: &Transaction<'_>,
    run: RunId,
    check: Check<'_>,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let change = match check {
        Check::Proven => Move {
            verified_by: Some(CORE),
            ..Move::new(&[State::Checking], State::Proven)
        },
        Check::Rejected(cause) => Move {
            cause: Some(cause),
            verified_by: Some(CORE),
            ..Move::new(&[State::Checking], State::Rejected)
        },
        Check::Unverified(cause) => Move {
            cause: Some(cause),
            ..Move::new(&[State::Checking], State::Unverified)
        },
    };
    let proven = change.enters == State::Proven;
    let Some(task) = move_run(transaction, run, change).await? else {
        return Ok(false);
    };
    if proven {
        task_done(transaction, task).await?;
    }
    Ok(true)
}

/// The agent's verdict on an unverified run, with a note; accepted makes its task done.
pub async fn run_verdict(
    transaction: &Transaction<'_>,
    run: RunId,
    by: &AgentId,
    verdict: Verdict,
    note: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let enters = match verdict {
        Verdict::Accepted => State::Accepted,
        Verdict::Rejected => State::Rejected,
    };
    let change = Move {
        cause: Some(note),
        verified_by: Some(by.as_str()),
        ..Move::new(&[State::Unverified], enters)
    };
    let Some(task) = move_run(transaction, run, change).await? else {
        return Ok(false);
    };
    if verdict == Verdict::Accepted {
        task_done(transaction, task).await?;
    }
    Ok(true)
}
