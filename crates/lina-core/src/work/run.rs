//! Runs (task attempts), their state machine, and notes left for running runs.

use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::{
    Claim, Kind, MachineId, RunId, TaskId, TaskNeeds, emit, event, exec, exec_hit, lock, query_map,
    query_opt_col, secrets,
};
use crate::runner_tools;
use crate::store::{AgentId, StoreError, Transaction};

const CORE: &str = "core";

const QUEUE: &str = "INSERT INTO work.runs (run_id, task_id, attempt, brief, started_by, tool)
    SELECT $1, t.task_id, (SELECT coalesce(max(attempt), 0) + 1 FROM work.runs WHERE task_id = t.task_id), $3, $4, $5
    FROM work.tasks t JOIN work.goals g USING (goal_id)
    WHERE t.task_id = $2 AND t.state = 'planned' AND t.doer IS NULL AND g.state = 'open'
    ON CONFLICT (task_id) WHERE state IN ('queued','running','checking','unverified') DO NOTHING
    RETURNING (SELECT goal_id FROM work.tasks WHERE task_id = $2)";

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
        ORDER BY q.state_at FOR UPDATE OF q SKIP LOCKED LIMIT 1)
      AND task.task_id = r.task_id AND m.machine_id = $1
    RETURNING r.run_id, r.claim, r.task_id, r.brief, r.tool, task.goal_id, task.repo, task.base,
        task.skills, task.secrets, r.gpu"
        )
    });
    SQL.as_str()
}

const START: &str = "UPDATE work.runs r SET state = 'running', claim = gen_random_uuid(),
        lease_until = now() + make_interval(secs => $1), tool = 'subagent', state_at = now()
    FROM work.tasks task
    WHERE r.run_id = (
        SELECT q.run_id FROM work.runs q JOIN work.tasks t USING (task_id)
        WHERE q.state = 'queued' AND q.not_before <= now() AND t.doer IS NULL
          AND coalesce(q.tool, t.tool) = 'subagent'
        ORDER BY q.state_at FOR UPDATE OF q SKIP LOCKED LIMIT 1)
      AND task.task_id = r.task_id
    RETURNING r.run_id, r.claim, r.task_id, r.brief, r.tool, task.goal_id, task.repo, task.base,
        task.skills, task.secrets, r.gpu";

const WITH_SKILLS: &str = "SELECT r.run_id, t.task_id, t.skills, t.needs, t.tool
    FROM work.runs r JOIN work.tasks t USING (task_id) WHERE r.state = 'queued' AND cardinality(t.skills) > 0";
const NEEDS_SET: &str = "UPDATE work.tasks t SET needs = $2
    FROM (SELECT needs FROM work.tasks WHERE task_id = $1) AS was
    WHERE t.task_id = $1 AND was.needs->'joined' IS DISTINCT FROM $2::jsonb->'joined'
    RETURNING t.task_id";
const VERSION_SET: &str = "UPDATE work.tasks SET needs = $2 WHERE task_id = $1";
const RENEW: &str = "UPDATE work.runs SET lease_until = now() + make_interval(secs => $3)
    WHERE run_id = $1 AND claim = $2 AND state = 'running'";
/// Plain subagent runs only: a machine's run stays held until another machine takes it or the person cancels it.
const LAPSED: &str =
    "SELECT r.run_id, r.task_id, r.brief, t.tool FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE r.state = 'running' AND r.machine_id IS NULL AND r.lease_until < now()";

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
    ORDER BY r.lease_until FOR UPDATE OF r SKIP LOCKED LIMIT 1"
        )
    });
    SQL.as_str()
}

fn tools_object(tools: &str) -> String {
    format!(
        "(SELECT coalesce(jsonb_object_agg(tool, '{{}}'::jsonb), '{{}}'::jsonb) \
         FROM (SELECT DISTINCT tool FROM unnest({tools}::text[]) AS named(tool)) AS offered)"
    )
}

/// SQL predicate: whether a machine with `tools` and `facts` meets `run_tool` and `needs`.
pub(crate) fn machine_can_take(tools: &str, facts: &str, run_tool: &str, needs: &str) -> String {
    let rows = tool_rows();
    let names = rows
        .iter()
        .map(|(n, _)| format!("'{n}'"))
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
            .map(|(n, j)| {
                format!(
                    "({run_tool} IS DISTINCT FROM '{n}' OR work.machine_has({facts}, '{j}'::jsonb))"
                )
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    };
    format!(
        "(CASE WHEN {run_tool} IS NULL THEN {plain} ELSE {offered} END AND work.machine_has({facts}, {needs}) AND ({row}))"
    )
}

fn tool_rows() -> Vec<(&'static str, String)> {
    runner_tools::TOOLS
        .iter()
        .filter(|t| !t.needs.is_empty())
        .map(|t| {
            (
                t.name,
                serde_json::to_string(&t.needs)
                    .expect("tool needs serialize")
                    .replace('\'', "''"),
            )
        })
        .collect()
}

const SILENT: &str =
    "SELECT r.run_id, r.task_id, r.brief, t.tool FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE r.run_id = $1 AND r.state = 'running' AND r.machine_id IS NOT NULL
      AND r.lease_until < now() - make_interval(secs => $2) FOR UPDATE OF r";
const MOVE: &str = "UPDATE work.runs r SET state = $3, state_at = now(), claim = NULL, lease_until = NULL,
        cause = coalesce($4, r.cause), verified_by = coalesce($5, r.verified_by),
        exit_code = coalesce($6, r.exit_code), result = coalesce($7, r.result), head = coalesce($8, r.head)
    FROM work.tasks t
    WHERE r.run_id = $1 AND r.state = ANY ($2) AND t.task_id = r.task_id
      AND ($9::uuid IS NULL OR r.claim = $9) AND (NOT $10 OR r.lease_until < now())
    RETURNING t.task_id, t.goal_id";
const WAITS: &str =
    "UPDATE work.runs r SET state = 'queued', claim = NULL, lease_until = NULL, tool = t.tool,
        machine_id = NULL, gpu = NULL, not_before = $3, cause = $4, state_at = now()
    FROM work.tasks t
    WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'running' AND t.task_id = r.task_id
    RETURNING t.goal_id";
const TASK_DONE: &str = "UPDATE work.tasks SET state = 'done', state_at = now() WHERE task_id = $1 AND state = 'planned' RETURNING goal_id";
const NOTE_RUNNING: &str = "SELECT tool FROM work.runs WHERE run_id = $1 AND state = 'running'";
const NOTE_LEAVE: &str =
    "INSERT INTO work.run_notes (note_id, run_id, words) VALUES (gen_random_uuid(), $1, $2)";
const NOTE_HAND: &str = "WITH handed AS (
        UPDATE work.run_notes SET handed_at = now() WHERE run_id = ANY ($1) AND handed_at IS NULL
        RETURNING run_id, words, at)
    SELECT run_id, words FROM handed ORDER BY at";

str_enum!(enum State [Clone, Copy, PartialEq] {
    Queued => "queued",
    Running => "running",
    Checking => "checking",
    Unverified => "unverified",
    Proven => "proven",
    Accepted => "accepted",
    Rejected => "rejected",
    Cancelled => "cancelled",
});

str_enum!(pub enum StartedBy [Clone, Copy, Debug, PartialEq, Eq] {
    Plan => "plan",
    Rule => "rule",
    Agent => "agent",
});

#[derive(Clone, Copy, Debug)]
pub struct NewRun<'a> {
    pub brief: &'a str,
    pub started_by: StartedBy,
    pub tool: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claimed {
    pub run: RunId,
    pub claim: Claim,
    pub task: TaskId,
    pub brief: String,
    pub tool: Option<String>,
    pub repo: Option<String>,
    pub base: Option<String>,
    pub skills: Vec<String>,
    pub secrets: Vec<secrets::Entry>,
    pub gpu: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct WithSkills {
    pub run: RunId,
    pub task: TaskId,
    pub skills: Vec<String>,
    pub needs: TaskNeeds,
    pub tool: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lapsed {
    pub run: RunId,
    pub task: TaskId,
    pub brief: String,
    pub tool: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct End<'a> {
    pub cause: &'a str,
    pub exit_code: Option<i32>,
    pub result: Option<&'a str>,
    pub head: Option<&'a str>,
}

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Noted {
    Left,
    NotRunning,
    NoNotes(String),
}

struct Move<'a> {
    leaves: &'a [State],
    enters: State,
    cause: Option<&'a str>,
    verified_by: Option<&'a str>,
    claim: Option<Claim>,
    lapsed: bool,
    end: Option<&'a End<'a>>,
}

impl<'a> Move<'a> {
    fn to(leaves: &'a [State], enters: State) -> Self {
        Self {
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

async fn move_run(
    tx: &Transaction<'_>,
    run: RunId,
    m: Move<'_>,
) -> Result<Option<TaskId>, StoreError> {
    let leaves: Vec<&str> = m.leaves.iter().map(|s| s.as_str()).collect();
    let Some(row) = tx
        .query_opt(
            MOVE,
            &[
                &run.0,
                &leaves,
                &m.enters.as_str(),
                &m.cause,
                &m.verified_by,
                &m.end.and_then(|e| e.exit_code),
                &m.end.and_then(|e| e.result),
                &m.end.and_then(|e| e.head),
                &m.claim.map(|c| c.0),
                &m.lapsed,
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    emit(tx, Kind::Run, run.0, Some(row.get(1))).await?;
    Ok(Some(TaskId(row.get(0))))
}

async fn move_locked(tx: &Transaction<'_>, run: RunId, m: Move<'_>) -> Result<bool, StoreError> {
    lock(tx).await?;
    Ok(move_run(tx, run, m).await?.is_some())
}

pub(super) async fn cancel(transaction: &Transaction<'_>, run: RunId) -> Result<(), StoreError> {
    move_run(
        transaction,
        run,
        Move::to(&[State::Queued, State::Running], State::Cancelled),
    )
    .await?;
    Ok(())
}

async fn task_done(tx: &Transaction<'_>, task: TaskId) -> Result<(), StoreError> {
    if let Some(goal) = query_opt_col(tx, TASK_DONE, &[&task.0]).await? {
        emit(tx, Kind::Task, task.0, Some(goal)).await?;
    }
    Ok(())
}

pub async fn run_queue(
    transaction: &Transaction<'_>,
    task: TaskId,
    new: NewRun<'_>,
) -> Result<Option<RunId>, StoreError> {
    lock(transaction).await?;
    let run = RunId(Uuid::new_v4());
    let Some(goal) = query_opt_col(
        transaction,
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
    emit(transaction, Kind::Run, run.0, Some(goal)).await?;
    Ok(Some(run))
}

pub async fn run_claim(
    transaction: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
    lease: Duration,
) -> Result<Option<Claimed>, StoreError> {
    claim_queued(transaction, machine, tools, free_gpus, lease, None, true).await
}

/// Like [`run_claim`], restricted to skill-less tasks when the core's skills folder could not be read.
pub async fn run_claim_without_skills(
    transaction: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
    lease: Duration,
) -> Result<Option<Claimed>, StoreError> {
    claim_queued(transaction, machine, tools, free_gpus, lease, None, false).await
}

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

fn plain(tools: &[String]) -> Option<&str> {
    tools
        .iter()
        .map(String::as_str)
        .find(|&t| runner_tools::needs(t).is_empty())
}

async fn claim_queued(
    tx: &Transaction<'_>,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
    lease: Duration,
    only: Option<RunId>,
    skills: bool,
) -> Result<Option<Claimed>, StoreError> {
    lock(tx).await?;
    let (only, free) = (only.map(|r| r.0), indexes(free_gpus));
    let row = tx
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
    granted(tx, row).await
}

fn indexes(gpus: &[u32]) -> Vec<i64> {
    gpus.iter().map(|&g| i64::from(g)).collect()
}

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

async fn granted(tx: &Transaction<'_>, row: Option<Row>) -> Result<Option<Claimed>, StoreError> {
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
            .and_then(|g| u32::try_from(g).ok()),
    };
    emit(tx, Kind::Run, claimed.run.0, Some(row.get(5))).await?;
    Ok(Some(claimed))
}

pub async fn run_renew(
    transaction: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    lease: Duration,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    exec_hit(
        transaction,
        RENEW,
        &[&run.0, &claim.0, &lease.as_secs_f64()],
    )
    .await
}

pub async fn runs_lapsed(transaction: &Transaction<'_>) -> Result<Vec<Lapsed>, StoreError> {
    query_map(transaction, LAPSED, &[], lapsed).await
}

fn lapsed(row: &Row) -> Lapsed {
    Lapsed {
        run: RunId(row.get(0)),
        task: TaskId(row.get(1)),
        brief: row.get(2),
        tool: row.get(3),
    }
}

async fn queue_again(tx: &Transaction<'_>, lost: &Lapsed) -> Result<Option<RunId>, StoreError> {
    run_queue(
        tx,
        lost.task,
        NewRun {
            brief: &lost.brief,
            started_by: StartedBy::Rule,
            tool: lost.tool.as_deref(),
        },
    )
    .await
}

pub async fn run_end(
    transaction: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    end: End<'_>,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    Ok(move_run(
        transaction,
        run,
        Move {
            cause: Some(end.cause),
            claim: Some(claim),
            end: Some(&end),
            ..Move::to(&[State::Running], State::Checking)
        },
    )
    .await?
    .is_some())
}

pub async fn run_waits(
    transaction: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    until: SystemTime,
    cause: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let Some(goal) = query_opt_col(transaction, WAITS, &[&run.0, &claim.0, &until, &cause]).await?
    else {
        return Ok(false);
    };
    emit(transaction, Kind::Run, run.0, Some(goal)).await?;
    Ok(true)
}

pub async fn run_unstarted(
    transaction: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    cause: &str,
) -> Result<bool, StoreError> {
    move_locked(
        transaction,
        run,
        Move {
            cause: Some(cause),
            claim: Some(claim),
            ..Move::to(&[State::Running], State::Unverified)
        },
    )
    .await
}

pub async fn runs_with_skills(
    transaction: &Transaction<'_>,
) -> Result<Vec<WithSkills>, StoreError> {
    lock(transaction).await?;
    query_map(transaction, WITH_SKILLS, &[], |row| WithSkills {
        run: RunId(row.get(0)),
        task: TaskId(row.get(1)),
        skills: row.get(2),
        needs: row.get::<_, Json<TaskNeeds>>(3).0,
        tool: row.get(4),
    })
    .await
}

/// Updates re-joined task needs; emits a task event only when `joined` changed (without touching the goal).
pub async fn task_needs_set(
    transaction: &Transaction<'_>,
    task: TaskId,
    needs: &TaskNeeds,
) -> Result<(), StoreError> {
    lock(transaction).await?;
    let needs = Json(needs);
    if exec_hit(transaction, NEEDS_SET, &[&task.0, &needs]).await? {
        event(transaction, Kind::Task, task.0).await?;
    } else {
        exec(transaction, VERSION_SET, &[&task.0, &needs]).await?;
    }
    Ok(())
}

pub async fn run_unjoined(
    transaction: &Transaction<'_>,
    run: RunId,
    cause: &str,
) -> Result<bool, StoreError> {
    move_locked(
        transaction,
        run,
        Move {
            cause: Some(cause),
            ..Move::to(&[State::Queued], State::Unverified)
        },
    )
    .await
}

pub async fn run_lost(transaction: &Transaction<'_>, run: RunId) -> Result<bool, StoreError> {
    move_locked(
        transaction,
        run,
        Move {
            cause: Some("lost"),
            verified_by: Some(CORE),
            lapsed: true,
            ..Move::to(&[State::Running], State::Rejected)
        },
    )
    .await
}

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
    move_run(
        transaction,
        run,
        Move {
            cause: Some("lost"),
            ..Move::to(&[State::Running], State::Cancelled)
        },
    )
    .await?;
    queue_again(transaction, &lapsed(&row)).await?;
    Ok(true)
}

pub async fn run_check(
    transaction: &Transaction<'_>,
    run: RunId,
    check: Check<'_>,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    let (enters, cause, by) = match check {
        Check::Proven => (State::Proven, None, Some(CORE)),
        Check::Rejected(c) => (State::Rejected, Some(c), Some(CORE)),
        Check::Unverified(c) => (State::Unverified, Some(c), None),
    };
    let Some(task) = move_run(
        transaction,
        run,
        Move {
            cause,
            verified_by: by,
            ..Move::to(&[State::Checking], enters)
        },
    )
    .await?
    else {
        return Ok(false);
    };
    if enters == State::Proven {
        task_done(transaction, task).await?;
    }
    Ok(true)
}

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
    let Some(task) = move_run(
        transaction,
        run,
        Move {
            cause: Some(note),
            verified_by: Some(by.as_str()),
            ..Move::to(&[State::Unverified], enters)
        },
    )
    .await?
    else {
        return Ok(false);
    };
    if verdict == Verdict::Accepted {
        task_done(transaction, task).await?;
    }
    Ok(true)
}

/// Leaves `words` for a running run (no event, as lease renewals emit none).
pub async fn run_note(
    transaction: &Transaction<'_>,
    run: RunId,
    words: &str,
) -> Result<Noted, StoreError> {
    lock(transaction).await?;
    let Some(tool) = query_opt_col::<Option<String>>(transaction, NOTE_RUNNING, &[&run.0]).await?
    else {
        return Ok(Noted::NotRunning);
    };
    let tool = tool.unwrap_or_default();
    if !runner_tools::takes_notes(&tool) {
        return Ok(Noted::NoNotes(tool));
    }
    exec(transaction, NOTE_LEAVE, &[&run.0, &words]).await?;
    Ok(Noted::Left)
}

pub async fn run_notes_hand(
    transaction: &Transaction<'_>,
    runs: &[Uuid],
) -> Result<Vec<(Uuid, String)>, StoreError> {
    lock(transaction).await?;
    query_map(transaction, NOTE_HAND, &[&runs], |row| {
        (row.get(0), row.get(1))
    })
    .await
}
