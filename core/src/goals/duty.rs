//! Standing duties (lina#2115): work that never finishes, kept as a record with a model-free check. A check answers
//! `ok`, `violation` or `unknown`, and an incident of violations gets one goal over its whole life
//! (docs/core/goals.md, Standing duties).

use std::path::Path;
use std::time::SystemTime;

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::drive::LIMITS;
use super::handoff::{self, Handed};
use super::plan::{Needs, NewTask, TaskKind, TaskNeeds};
use super::{
    CatchAll, DutyId, GoalId, GoalTitle, Kind, event, exec, exec_hit, goal_stop, lock, node_tools,
    plan_change,
};
use crate::permissions::redact;
use crate::quoted::{self, Quoted};
use crate::scheduler::cron::{self, RoutineError};
use crate::scheduler::script;
use crate::store::{self, AgentId, Store, StoreError, Transaction};
use crate::text::one_line;

/// A shell check waits for a node and runs there, so it gets longer than a pre-check in the core.
const SHELL_LIMIT: TimeDelta = TimeDelta::hours(1);
/// A node hands over the first 64 KiB of `RESULT.md`, cut before a character that would cross the limit, so a result of
/// up to three bytes less may have lost its last line too.
const RESULT_CUT: usize = 64 * 1024 - 3;
const EVIDENCE_MAX: usize = 2_000;
const KIND_MAX: usize = 64;

const LOAD: &str =
    "SELECT duty_id, agent, title, target, criteria, actions, check_file, check_script, check_needs,
        cron, zone, until, next_due, state, revision, incident_seq
    FROM goals.duties WHERE duty_id = $1";
const ADD: &str =
    "INSERT INTO goals.duties (agent, title, target, criteria, actions, check_file, check_script, check_needs,
        cron, zone, until, next_due, state_at, created_at)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13) RETURNING duty_id";
const CHANGE: &str =
    "UPDATE goals.duties SET title = $2, target = $3, criteria = $4, actions = $5, check_file = $6,
        check_script = $7, check_needs = $8, cron = $9, zone = $10, until = $11, next_due = $12, revision = revision + 1
    WHERE duty_id = $1";
const MOVE: &str =
    "UPDATE goals.duties SET state = $2, state_why = $3, state_at = $4, next_due = $5, revision = revision + 1
    WHERE duty_id = $1";
/// The running check of a duty that changed: whatever it answers later is ignored.
const DROP_CHECK: &str = "UPDATE goals.duty_checks SET result = 'dropped', ended_at = $2
    WHERE duty_id = $1 AND result IS NULL RETURNING goal_id";
/// Duties the tick has work for: one past its end time, one whose check is due and one whose check still runs.
const TO_STEP: &str = "SELECT d.duty_id, d.agent FROM goals.duties d
    WHERE (d.state <> 'ended' AND d.until <= $1)
       OR (d.state = 'active' AND (d.next_due <= $1
           OR EXISTS (SELECT FROM goals.duty_checks c WHERE c.duty_id = d.duty_id AND c.result IS NULL)))
    ORDER BY d.next_due, d.duty_id";
const RUNNING: &str = "SELECT check_id, deadline, goal_id FROM goals.duty_checks
    WHERE duty_id = $1 AND result IS NULL";
const HELD: &str = "SELECT FROM goals.duty_checks WHERE check_id = $1 AND result IS NULL";
const START: &str =
    "INSERT INTO goals.duty_checks (check_id, duty_id, revision, due, started_at, deadline, goal_id)
    VALUES ($1, $2, $3, $4, $5, $6, $7)";
/// A check settles once, and only while its duty is active at the revision the check read.
const SETTLING: &str =
    "SELECT c.duty_id, c.goal_id FROM goals.duty_checks c JOIN goals.duties d USING (duty_id)
    WHERE c.check_id = $1 AND c.result IS NULL AND d.state = 'active' AND d.revision = c.revision";
/// The run's own end counts: the core's later review of the run adds nothing to the answer.
const SHELL_END: &str = "SELECT coalesce(r.state IN ('queued', 'running'), g.state = 'open'), r.exit_code, r.cause, r.result
    FROM goals.goals g LEFT JOIN LATERAL (
        SELECT r.state, r.exit_code, r.cause, r.result FROM goals.runs r JOIN goals.tasks t USING (task_id)
        WHERE t.goal_id = g.goal_id ORDER BY r.attempt DESC LIMIT 1) r ON true
    WHERE g.goal_id = $1";
const INCIDENT: &str = "SELECT incident_id FROM goals.duty_incidents
    WHERE duty_id = $1 AND target = $2 AND kind = $3 AND recovered_at IS NULL";
const OPEN_INCIDENT: &str =
    "INSERT INTO goals.duty_incidents (duty_id, target, kind, seq, goal_id, opened_at)
    VALUES ($1, $2, $3, $4, $5, $6) RETURNING incident_id";
/// A check reads the duty's current target, so its ok says nothing about an incident of an earlier one.
const RECOVER: &str = "UPDATE goals.duty_incidents SET recovered_at = $2
    WHERE duty_id = $1 AND target = $3 AND recovered_at IS NULL";
const NEXT_SEQ: &str = "UPDATE goals.duties SET incident_seq = incident_seq + 1 WHERE duty_id = $1";
const SETTLED: &str =
    "UPDATE goals.duty_checks SET result = $2, evidence = $3, incident_id = $4, ended_at = $5
    WHERE check_id = $1";
const READ_WELL: &str =
    "UPDATE goals.duties SET next_due = $2, last_good_at = $3, last_good_evidence = $4, failure_streak = 0
    WHERE duty_id = $1";
const READ_FAILED: &str =
    "UPDATE goals.duties SET next_due = $2, failure_streak = failure_streak + 1 WHERE duty_id = $1";

macro_rules! epoch {
    ($at:literal) => {
        concat!("floor(extract(epoch FROM ", $at, "))::bigint")
    };
}
macro_rules! receipt {
    () => {
        concat!(
            "jsonb_build_object('goal_id', i.goal_id, 'ended', r.ended, 'why', r.why, 'known', r.line IS NOT NULL,
                'line', coalesce(r.line, 'result unknown'), 'at', ",
            epoch!("r.at"),
            ")"
        )
    };
}
const READ: &str = concat!(
    "SELECT jsonb_build_object('id', d.duty_id, 'agent', d.agent, 'title', d.title, 'target', d.target,
        'criteria', d.criteria, 'actions', d.actions,
        'check', CASE WHEN d.check_file IS NOT NULL THEN jsonb_build_object('file', d.check_file)
                      ELSE jsonb_build_object('script', d.check_script, 'needs', d.check_needs) END,
        'cron', d.cron, 'zone', d.zone, 'until', ",
    epoch!("d.until"),
    ", 'state', d.state, 'state_why', d.state_why, 'revision', d.revision, 'failure_streak', d.failure_streak,
        'next_check', CASE WHEN d.state = 'active' THEN ",
    epoch!("d.next_due"),
    " END,
        'last_good', CASE WHEN d.last_good_at IS NOT NULL THEN jsonb_build_object('at', ",
    epoch!("d.last_good_at"),
    ", 'evidence', d.last_good_evidence) END,
        'receipt', (SELECT ",
    receipt!(),
    " FROM goals.duty_receipts r JOIN goals.duty_incidents i USING (incident_id)
            WHERE i.duty_id = d.duty_id ORDER BY r.receipt_id DESC LIMIT 1),
        'incidents', (SELECT coalesce(jsonb_agg(jsonb_build_object('id', i.incident_id, 'target', i.target,
                'kind', i.kind, 'sequence', i.seq, 'goal_id', i.goal_id, 'opened_at', ",
    epoch!("i.opened_at"),
    ", 'recovered_at', ",
    epoch!("i.recovered_at"),
    ", 'violations', (SELECT count(*) FROM goals.duty_checks c WHERE c.incident_id = i.incident_id),
                'receipts', (SELECT coalesce(jsonb_agg(",
    receipt!(),
    " ORDER BY r.receipt_id), '[]') FROM goals.duty_receipts r WHERE r.incident_id = i.incident_id))
                ORDER BY i.opened_at DESC, i.incident_id), '[]')
            FROM (SELECT * FROM goals.duty_incidents i WHERE i.duty_id = d.duty_id
                  ORDER BY i.recovered_at IS NULL DESC, i.opened_at DESC LIMIT 10) i),
        'checks', (SELECT coalesce(jsonb_agg(jsonb_build_object('at', ",
    epoch!("c.ended_at"),
    ", 'result', c.result, 'evidence', c.evidence, 'kind', i.kind) ORDER BY c.ended_at DESC, c.check_id), '[]')
            FROM (SELECT * FROM goals.duty_checks c WHERE c.duty_id = d.duty_id AND c.result <> 'dropped'
                  ORDER BY c.ended_at DESC LIMIT 10) c LEFT JOIN goals.duty_incidents i USING (incident_id)))
    FROM goals.duties d WHERE ($1::text IS NULL OR d.agent = $1) AND ($2::uuid IS NULL OR d.duty_id = $2)
    ORDER BY d.created_at, d.duty_id"
);

const OF_GOAL: &str = "SELECT i.incident_id, d.duty_id, d.title, i.target, d.criteria, d.actions, i.kind, i.seq,
        i.recovered_at, n.found, f.at, f.evidence, l.at, l.evidence
    FROM goals.duty_incidents i JOIN goals.duties d USING (duty_id)
    CROSS JOIN LATERAL (SELECT count(*) AS found FROM goals.duty_checks c WHERE c.incident_id = i.incident_id) n
    CROSS JOIN LATERAL (SELECT c.ended_at AS at, c.evidence FROM goals.duty_checks c
        WHERE c.incident_id = i.incident_id ORDER BY c.ended_at, c.check_id LIMIT 1) f
    CROSS JOIN LATERAL (SELECT c.ended_at AS at, c.evidence FROM goals.duty_checks c
        WHERE c.incident_id = i.incident_id ORDER BY c.ended_at DESC, c.check_id DESC LIMIT 1) l
    WHERE i.goal_id = $1";
/// What was done about this incident, then about the latest others of the duty.
const EARLIER: &str = "SELECT r.incident_id = $2, i.seq, r.at, r.ended, r.why, r.line
    FROM goals.duty_receipts r JOIN goals.duty_incidents i USING (incident_id)
    WHERE i.duty_id = $1 ORDER BY r.incident_id = $2 DESC, r.receipt_id DESC LIMIT 5";
const INCIDENT_OF: &str = "SELECT i.incident_id, g.agent
    FROM goals.duty_incidents i JOIN goals.goals g USING (goal_id) WHERE i.goal_id = $1";
const WORK: &str = "SELECT count(*) FILTER (WHERE r.state = 'proven'), count(*) FILTER (WHERE r.state = 'accepted'),
        coalesce(array_agg(DISTINCT r.pull_request) FILTER (WHERE r.pull_request IS NOT NULL), '{}')
    FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE t.goal_id = $1";
const COST: &str = "SELECT receipt->>'cost', coalesce((receipt->>'at_least')::boolean, false)
    FROM goals.goal_receipts(ARRAY[$1::uuid])";
const RECEIPT: &str =
    "INSERT INTO goals.duty_receipts (incident_id, ended, why, line) VALUES ($1, $2, $3, $4)";

/// True for a goal that only carries a duty's shell check, which no list, notice or count shows.
macro_rules! carries_check {
    ($goal:literal) => {
        concat!(
            "EXISTS (SELECT FROM goals.duty_checks c WHERE c.goal_id = ",
            $goal,
            ")"
        )
    };
}
pub(crate) use carries_check;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum CheckSpec {
    /// A file of the core's pre-check folder.
    File { file: String },
    /// A shell script for a node that meets `needs`.
    Shell {
        script: String,
        #[serde(default)]
        needs: Needs,
    },
}

/// What a set or change names. A field left out keeps its stored value; a new duty needs all but `actions` and `until`.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DutyChange {
    pub title: Option<String>,
    pub target: Option<String>,
    pub criteria: Option<String>,
    pub actions: Option<Vec<String>>,
    pub check: Option<CheckSpec>,
    pub cron: Option<String>,
    pub zone: Option<String>,
    /// An RFC 3339 time, or null to take the end time away.
    #[serde(default, deserialize_with = "given")]
    pub until: Option<Option<String>>,
}

fn given<'de, D: Deserializer<'de>>(value: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(value).map(Some)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DutyMove<'a> {
    Pause(&'a str),
    Resume,
    End(&'a str),
}

#[derive(Debug, thiserror::Error)]
pub enum DutyError {
    #[error("no duty of this agent has this id")]
    Unknown,
    #[error("the core serves no agent {0}")]
    Agent(String),
    #[error("an ended duty cannot be changed; set a new one")]
    Ended,
    #[error("a new duty needs a {0}")]
    Missing(&'static str),
    #[error("{0} is empty")]
    Blank(&'static str),
    #[error("use a reference instead of a secret in {0}")]
    Secret(&'static str),
    #[error(transparent)]
    Title(#[from] CatchAll),
    #[error("the check file must be a single filename with no path or arguments")]
    CheckFile,
    #[error("the check's needs do not fit a shell run: {0}")]
    Needs(String),
    #[error("the schedule does not work: {0}")]
    Schedule(#[from] RoutineError),
    #[error("until must be an RFC 3339 time in the future")]
    Until,
}

#[derive(Clone, PartialEq)]
struct Spec {
    title: String,
    target: String,
    criteria: String,
    actions: Vec<String>,
    check: CheckSpec,
    cron: String,
    zone: String,
    until: Option<DateTime<Utc>>,
}

struct Duty {
    id: DutyId,
    agent: AgentId,
    spec: Spec,
    next_due: DateTime<Utc>,
    state: String,
    revision: i64,
    incident_seq: i32,
}

async fn load(tx: &Transaction<'_>, id: DutyId) -> Result<Option<Duty>, StoreError> {
    let Some(row) = tx.query_opt(LOAD, &[&id.0]).await? else {
        return Ok(None);
    };
    let time = |name: &str| {
        row.get::<_, Option<SystemTime>>(name)
            .map(DateTime::<Utc>::from)
    };
    let check = match row.get::<_, Option<String>>("check_file") {
        Some(file) => CheckSpec::File { file },
        None => CheckSpec::Shell {
            script: row.get("check_script"),
            needs: row.get::<_, Json<Needs>>("check_needs").0,
        },
    };
    Ok(Some(Duty {
        id,
        agent: AgentId::new(row.get::<_, String>("agent")),
        spec: Spec {
            title: row.get("title"),
            target: row.get("target"),
            criteria: row.get("criteria"),
            actions: row.get("actions"),
            check,
            cron: row.get("cron"),
            zone: row.get("zone"),
            until: time("until"),
        },
        next_due: row.get::<_, SystemTime>("next_due").into(),
        state: row.get("state"),
        revision: row.get("revision"),
        incident_seq: row.get("incident_seq"),
    }))
}

fn worded(name: &'static str, text: &str) -> Result<String, DutyError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(DutyError::Blank(name));
    }
    if redact::stored(text) != text {
        return Err(DutyError::Secret(name));
    }
    Ok(text.to_owned())
}

fn merged(held: Option<Spec>, change: DutyChange, now: DateTime<Utc>) -> Result<Spec, DutyError> {
    let field = |name, new: Option<String>, held: Option<&String>| match (new, held) {
        (Some(new), _) => worded(name, &new),
        (None, Some(held)) => Ok(held.clone()),
        (None, None) => Err(DutyError::Missing(name)),
    };
    let held = held.as_ref();
    let title = field("title", change.title, held.map(|h| &h.title))?;
    GoalTitle::parse(&title)?;
    let actions = match change.actions {
        Some(actions) => actions
            .iter()
            .map(|action| worded("actions", action))
            .collect::<Result<_, _>>()?,
        None => held.map(|h| h.actions.clone()).unwrap_or_default(),
    };
    let check = match change.check {
        Some(CheckSpec::File { file }) if !script::valid(&file) => {
            return Err(DutyError::CheckFile);
        }
        Some(CheckSpec::Shell { script, needs }) => {
            TaskNeeds::standalone_shell(needs.clone()).map_err(DutyError::Needs)?;
            let script = worded("check", &script)?;
            CheckSpec::Shell { script, needs }
        }
        Some(file) => file,
        None => held
            .map(|h| h.check.clone())
            .ok_or(DutyError::Missing("check"))?,
    };
    let until = match change.until {
        Some(Some(at)) => Some(
            DateTime::parse_from_rfc3339(&at)
                .ok()
                .map(|at| at.to_utc())
                .filter(|at| *at > now)
                .ok_or(DutyError::Until)?,
        ),
        Some(None) => None,
        None => held.and_then(|h| h.until),
    };
    Ok(Spec {
        title,
        target: field("target", change.target, held.map(|h| &h.target))?,
        criteria: field("criteria", change.criteria, held.map(|h| &h.criteria))?,
        actions,
        check,
        cron: field("cron", change.cron, held.map(|h| &h.cron))?,
        zone: field("zone", change.zone, held.map(|h| &h.zone))?,
        until,
    })
}

/// Sets a new duty of `agent`, or changes the one named by `id`. A change drops the check that is running.
pub async fn duty_set(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: Option<DutyId>,
    change: DutyChange,
    now: DateTime<Utc>,
) -> Result<Result<DutyId, DutyError>, StoreError> {
    lock(tx).await?;
    let held = match id {
        Some(id) => match owned(tx, agent, id).await? {
            Ok(duty) => Some(duty),
            Err(error) => return Ok(Err(error)),
        },
        None if handoff::taker(tx, agent).await?.is_none() => {
            return Ok(Err(DutyError::Agent(agent.as_str().to_owned())));
        }
        None => None,
    };
    let spec = match merged(held.as_ref().map(|d| d.spec.clone()), change, now) {
        Ok(spec) => spec,
        Err(error) => return Ok(Err(error)),
    };
    let next_due = match &held {
        Some(duty) if duty.spec == spec => return Ok(Ok(duty.id)),
        Some(duty) if (&duty.spec.cron, &duty.spec.zone) == (&spec.cron, &spec.zone) => {
            duty.next_due
        }
        _ => match cron::checked_slot(&spec.cron, &spec.zone, now) {
            Ok(slot) => slot,
            Err(error) => return Ok(Err(error.into())),
        },
    };
    let (file, script, needs) = match &spec.check {
        CheckSpec::File { file } => (Some(file), None, None),
        CheckSpec::Shell { script, needs } => (None, Some(script), Some(Json(needs))),
    };
    let until = spec.until.map(SystemTime::from);
    let next_due = SystemTime::from(next_due);
    let id = match held {
        Some(duty) => {
            exec(
                tx,
                CHANGE,
                &[
                    &duty.id.0,
                    &spec.title,
                    &spec.target,
                    &spec.criteria,
                    &spec.actions,
                    &file,
                    &script,
                    &needs,
                    &spec.cron,
                    &spec.zone,
                    &until,
                    &next_due,
                ],
            )
            .await?;
            drop_check(tx, duty.id, now).await?;
            duty.id
        }
        None => DutyId(
            tx.query_one(
                ADD,
                &[
                    &agent.as_str(),
                    &spec.title,
                    &spec.target,
                    &spec.criteria,
                    &spec.actions,
                    &file,
                    &script,
                    &needs,
                    &spec.cron,
                    &spec.zone,
                    &until,
                    &next_due,
                    &SystemTime::from(now),
                ],
            )
            .await?
            .get(0),
        ),
    };
    event(tx, Kind::Duty, id.0).await?;
    Ok(Ok(id))
}

/// Pauses, resumes or ends a duty of `agent`. A paused or ended duty runs no check, and the running one is dropped.
/// The goal of an open incident goes on.
pub async fn duty_move(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: DutyId,
    to: DutyMove<'_>,
    now: DateTime<Utc>,
) -> Result<Result<(), DutyError>, StoreError> {
    lock(tx).await?;
    let duty = match owned(tx, agent, id).await? {
        Ok(duty) => duty,
        Err(error) => return Ok(Err(error)),
    };
    let (state, why, next_due) = match to {
        DutyMove::Pause(why) => ("paused", why, duty.next_due),
        DutyMove::End(why) => ("ended", why, duty.next_due),
        DutyMove::Resume => match cron::next_slot(&duty.spec.cron, &duty.spec.zone, now) {
            Ok(slot) => ("active", "", slot),
            Err(error) => return Ok(Err(error.into())),
        },
    };
    let why = match why {
        "" => String::new(),
        why => match worded("why", why) {
            Ok(why) => why,
            Err(error) => return Ok(Err(error)),
        },
    };
    if duty.state != state {
        moved(tx, id, state, &why, next_due, now).await?;
    }
    Ok(Ok(()))
}

async fn moved(
    tx: &Transaction<'_>,
    id: DutyId,
    state: &str,
    why: &str,
    next_due: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<(), StoreError> {
    let (at, next_due) = (SystemTime::from(now), SystemTime::from(next_due));
    exec(tx, MOVE, &[&id.0, &state, &why, &at, &next_due]).await?;
    drop_check(tx, id, now).await?;
    event(tx, Kind::Duty, id.0).await
}

async fn owned(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: DutyId,
) -> Result<Result<Duty, DutyError>, StoreError> {
    Ok(match load(tx, id).await? {
        Some(duty) if duty.agent != *agent => Err(DutyError::Unknown),
        Some(duty) if duty.state == "ended" => Err(DutyError::Ended),
        Some(duty) => Ok(duty),
        None => Err(DutyError::Unknown),
    })
}

async fn drop_check(
    tx: &Transaction<'_>,
    id: DutyId,
    now: DateTime<Utc>,
) -> Result<(), StoreError> {
    let row = tx
        .query_opt(DROP_CHECK, &[&id.0, &SystemTime::from(now)])
        .await?;
    if let Some(goal) = row.and_then(|row| row.get(0)) {
        goal_stop(tx, GoalId(goal), "the duty changed").await?;
    }
    Ok(())
}

/// The duties as clients read them (`Duty` in contracts/openapi/goals.yaml): all, one agent's, or one.
pub async fn duties(
    tx: &Transaction<'_>,
    agent: Option<&AgentId>,
    id: Option<DutyId>,
) -> Result<Vec<Value>, StoreError> {
    let rows = tx
        .query(READ, &[&agent.map(AgentId::as_str), &id.map(|id| id.0)])
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// Whose duty it is, for an owner's change of it.
pub async fn duty_agent(tx: &Transaction<'_>, id: DutyId) -> Result<Option<AgentId>, StoreError> {
    Ok(load(tx, id).await?.map(|duty| duty.agent))
}

/// What a check found. Every failed read is `Unknown`, with why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Ok { evidence: String },
    Violation { kind: String, evidence: String },
    Unknown { why: String },
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "lowercase", deny_unknown_fields)]
enum Said {
    Ok { evidence: String },
    Violation { kind: String, evidence: String },
}

impl Answer {
    fn unknown(why: impl Into<String>) -> Self {
        Self::Unknown { why: why.into() }
    }

    /// Reads the last non-empty line of a check that ended cleanly.
    pub fn read(output: &[u8]) -> Self {
        let said = script::last_object(output).and_then(|line| serde_json::from_str(line).ok());
        let clean = |text: String| -> String {
            redact::stored(text.trim())
                .chars()
                .take(EVIDENCE_MAX)
                .collect()
        };
        let named = |kind: &str| {
            kind.len() <= KIND_MAX
                && kind.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                && kind.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                })
        };
        match said {
            Some(Said::Ok { evidence }) if !evidence.trim().is_empty() => Self::Ok {
                evidence: clean(evidence),
            },
            Some(Said::Violation { kind, evidence })
                if named(&kind) && !evidence.trim().is_empty() =>
            {
                Self::Violation {
                    kind,
                    evidence: clean(evidence),
                }
            }
            _ => Self::unknown("the last output line is not an answer of a duty's check"),
        }
    }
}

/// One started pre-check, to run outside the transaction that claimed it.
#[derive(Clone)]
pub struct DutyCheck {
    id: Uuid,
    duty: DutyId,
    agent: AgentId,
    file: String,
}

impl DutyCheck {
    pub async fn run(
        &self,
        store: &Store,
        home: &Path,
        program: &Path,
    ) -> Result<Answer, StoreError> {
        let answer = script::duty_output(program, home, &self.file, self.duty.0);
        Ok(
            match script::while_held(answer, store, HELD, self.id).await? {
                Some(Ok(output)) => Answer::read(&output),
                Some(Err(why)) => Answer::unknown(why),
                None => Answer::unknown("the check was dropped"),
            },
        )
    }

    /// Whether the answer counted: a check settles once, and not after its duty changed, paused or ended.
    pub async fn finish(
        &self,
        store: &Store,
        answer: Answer,
        now: DateTime<Utc>,
    ) -> Result<bool, StoreError> {
        let id = self.id;
        store
            .scoped(&self.agent, async |tx| settle(tx, id, answer, now).await)
            .await
    }
}

/// One pass over the duties for the scheduler's tick: ends the ones past their time, settles checks that ended on a
/// node or ran out of time, and starts the due ones. Answers the pre-checks to run.
pub async fn tick(store: &Store, now: DateTime<Utc>) -> Vec<DutyCheck> {
    let found = store
        .shared(async |tx| Ok(tx.query(TO_STEP, &[&SystemTime::from(now)]).await?))
        .await
        .unwrap_or_else(|error| {
            store::report(&error);
            Vec::new()
        });
    let mut started = Vec::new();
    for row in found {
        let agent = AgentId::new(row.get::<_, String>(1));
        match store
            .scoped(&agent, async |tx| step(tx, DutyId(row.get(0)), now).await)
            .await
        {
            Ok(check) => started.extend(check),
            Err(error) => store::report(&error),
        }
    }
    started
}

async fn step(
    tx: &Transaction<'_>,
    id: DutyId,
    now: DateTime<Utc>,
) -> Result<Option<DutyCheck>, StoreError> {
    lock(tx).await?;
    // Read again under the writers' lock: another tick or a change may have come first.
    let Some(duty) = load(tx, id).await?.filter(|duty| duty.state != "ended") else {
        return Ok(None);
    };
    if duty.spec.until.is_some_and(|until| until <= now) {
        moved(tx, id, "ended", "its end time passed", duty.next_due, now).await?;
        return Ok(None);
    }
    if duty.state != "active" {
        return Ok(None);
    }
    if let Some(running) = tx.query_opt(RUNNING, &[&id.0]).await? {
        let answer = match running.get::<_, Option<Uuid>>("goal_id") {
            Some(goal) => shell_answer(tx, goal).await?,
            None => None,
        };
        let late = DateTime::<Utc>::from(running.get::<_, SystemTime>("deadline")) <= now;
        let answer = answer.or_else(|| late.then(|| Answer::unknown("the check ran out of time")));
        if let Some(answer) = answer {
            settle(tx, running.get("check_id"), answer, now).await?;
        }
        return Ok(None);
    }
    if duty.next_due > now {
        return Ok(None);
    }
    start(tx, &duty, now).await
}

async fn start(
    tx: &Transaction<'_>,
    duty: &Duty,
    now: DateTime<Utc>,
) -> Result<Option<DutyCheck>, StoreError> {
    let Some(taker) = handoff::taker(tx, &duty.agent).await? else {
        return Ok(None);
    };
    let (goal, limit, file) = match &duty.spec.check {
        CheckSpec::File { file } => (
            None,
            TimeDelta::from_std(script::TIMEOUT).expect("the pre-check limit is a minute"),
            Some(file),
        ),
        CheckSpec::Shell { script, needs } => {
            let goal = carry(tx, &taker, duty, script, needs).await?;
            (Some(goal.0), SHELL_LIMIT, None)
        }
    };
    let id = Uuid::new_v4();
    exec(
        tx,
        START,
        &[
            &id,
            &duty.id.0,
            &duty.revision,
            &SystemTime::from(duty.next_due),
            &SystemTime::from(now),
            &SystemTime::from(now + limit),
            &goal,
        ],
    )
    .await?;
    Ok(file.map(|file| DutyCheck {
        id,
        duty: duty.id,
        agent: duty.agent.clone(),
        file: file.clone(),
    }))
}

/// Opens the goal that carries one shell check to a node. The driver queues its run and ends it without a model turn, as
/// for any model-free shell run.
async fn carry(
    tx: &Transaction<'_>,
    taker: &handoff::Taker,
    duty: &Duty,
    script: &str,
    needs: &Needs,
) -> Result<GoalId, StoreError> {
    let title = format!("Check: {}", duty.spec.title);
    let handed = Handed {
        title: GoalTitle::parse(&title).expect("a title that starts with Check names its work"),
        direction: "Run the check of a standing duty.",
        purpose: None,
        area: None,
    };
    let goal = handoff::hand(tx, taker, handed).await?;
    let task = NewTask {
        purpose: title.clone(),
        title,
        done_when: "The last output line answers ok or violation.".to_owned(),
        kind: TaskKind::Other { doer: None },
        // A node hands back RESULT.md, so the script's output goes there and both kinds of check answer alike.
        brief: format!("exec > RESULT.md\n{script}"),
        skills: Vec::new(),
        tool: Some(node_tools::SHELL.to_owned()),
        after: Vec::new(),
        needs: TaskNeeds::standalone_shell(needs.clone())
            .expect("the needs were checked when the duty was set"),
        secrets: Vec::new(),
        proof: Vec::new(),
        outward: Vec::new(),
    };
    plan_change(tx, goal, &[task], &[]).await?;
    Ok(goal)
}

/// The answer of a shell check once its run ended, none before that.
async fn shell_answer(tx: &Transaction<'_>, goal: Uuid) -> Result<Option<Answer>, StoreError> {
    let row = tx.query_one(SHELL_END, &[&goal]).await?;
    if row.get(0) {
        return Ok(None);
    }
    let (exit, cause, result): (Option<i32>, Option<&str>, Option<&str>) =
        (row.get(1), row.get(2), row.get(3));
    // The core's own check of the run adds its words after a colon.
    let ended = cause
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default();
    Ok(Some(match (exit, result) {
        _ if ended != "exit" && !ended.starts_with("exit ") => {
            Answer::unknown(match redact::stored(ended).trim() {
                "" => "the check did not run".to_owned(),
                cause => format!("the check did not end by itself: {cause}"),
            })
        }
        (Some(0), Some(result)) if result.len() >= RESULT_CUT => {
            Answer::unknown(script::OUTPUT_OVER)
        }
        (Some(0), result) => Answer::read(result.unwrap_or_default().as_bytes()),
        (None, _) => Answer::unknown("the check has no exit code"),
        _ => Answer::unknown(script::EXIT_FAILED),
    }))
}

/// Stores the observation, the incident with its goal, and the next check together. Runs in the scope of the duty's agent.
async fn settle(
    tx: &Transaction<'_>,
    check: Uuid,
    answer: Answer,
    now: DateTime<Utc>,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(SETTLING, &[&check]).await? else {
        return Ok(false);
    };
    let (id, carrier): (Uuid, Option<Uuid>) = (row.get(0), row.get(1));
    let Some(duty) = load(tx, DutyId(id)).await? else {
        return Ok(false);
    };
    let next = match cron::next_slot(&duty.spec.cron, &duty.spec.zone, now) {
        Ok(next) => SystemTime::from(next),
        Err(error) => {
            eprintln!("lina-core: duty {id}: {error}");
            return Ok(false);
        }
    };
    let at = SystemTime::from(now);
    let mut incident = None;
    let (result, evidence) = match answer {
        Answer::Ok { evidence } => {
            // The sequence moves on only when something recovered, so one ok after another changes nothing.
            if exec_hit(tx, RECOVER, &[&id, &at, &duty.spec.target]).await? {
                exec(tx, NEXT_SEQ, &[&id]).await?;
            }
            ("ok", evidence)
        }
        Answer::Violation { kind, evidence } => {
            incident = incident_of(tx, &duty, &kind, at).await?;
            match incident {
                Some(_) => ("violation", evidence),
                None => (
                    "unknown",
                    "the core no longer serves the duty's agent".into(),
                ),
            }
        }
        Answer::Unknown { why } => ("unknown", why),
    };
    exec(tx, SETTLED, &[&check, &result, &evidence, &incident, &at]).await?;
    if result == "unknown" {
        exec(tx, READ_FAILED, &[&id, &next]).await?;
    } else {
        exec(tx, READ_WELL, &[&id, &next, &at, &evidence]).await?;
    }
    if let Some(goal) = carrier {
        goal_stop(tx, GoalId(goal), "the check is over").await?;
    }
    event(tx, Kind::Duty, id).await?;
    Ok(true)
}

/// The incident a violation belongs to. A new one opens its goal here; one that exists keeps the goal it has, ended or not.
async fn incident_of(
    tx: &Transaction<'_>,
    duty: &Duty,
    kind: &str,
    at: SystemTime,
) -> Result<Option<Uuid>, StoreError> {
    let (id, target, seq) = (&duty.id.0, &duty.spec.target, &duty.incident_seq);
    if let Some(row) = tx.query_opt(INCIDENT, &[id, target, &kind]).await? {
        return Ok(Some(row.get(0)));
    }
    let Some(taker) = handoff::taker(tx, &duty.agent).await? else {
        return Ok(None);
    };
    let handed = Handed {
        title: GoalTitle::parse(&duty.spec.title).expect("the title was checked when it was set"),
        direction: "Bring what this standing duty looks after back within its criteria.",
        purpose: Some(&duty.spec.criteria),
        area: None,
    };
    let goal = handoff::hand(tx, &taker, handed).await?;
    let row = tx
        .query_one(OPEN_INCIDENT, &[id, target, &kind, seq, &goal.0, &at])
        .await?;
    Ok(Some(row.get(0)))
}

fn stamp(at: SystemTime) -> String {
    DateTime::<Utc>::from(at).to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// What the session of an incident's goal reads about its duty. Empty for any other goal.
pub(super) async fn digest_lines(
    tx: &Transaction<'_>,
    goal: GoalId,
    runs: i64,
    wakes: i32,
) -> Result<Vec<String>, StoreError> {
    let Some(row) = tx.query_opt(OF_GOAL, &[&goal.0]).await? else {
        return Ok(Vec::new());
    };
    let (incident, duty): (Uuid, Uuid) = (row.get(0), row.get(1));
    let (title, target, criteria): (&str, &str, &str) = (row.get(2), row.get(3), row.get(4));
    let (actions, kind): (Vec<String>, &str) = (row.get(5), row.get(6));
    let (seq, found): (i32, i64) = (row.get(7), row.get(9));
    let (first, last) = (stamp(row.get(10)), stamp(row.get(12)));
    let mut lines = vec![
        format!("Standing duty: {title} (duty {duty}). Target: {target}"),
        format!("Its criteria: {criteria}"),
        if actions.is_empty() {
            "It names no allowed actions.".to_owned()
        } else {
            format!(
                "Actions in its scope, which grant no permission: {}",
                actions.join("; ")
            )
        },
        format!(
            "Why this goal opened: a check without a model found the criteria broken at {first} (incident {seq}). \
             Checks that found it so far: {found}, the latest at {last}."
        ),
    ];
    let item = |date, text: &str| (date, format!("{kind}: {text}"));
    let mut found_items = vec![item(&last, row.get(13))];
    if found > 1 {
        found_items.push(item(&first, row.get(11)));
    }
    let source = format!("duty:{duty}");
    let items: Vec<Quoted<'_>> = found_items
        .iter()
        .map(|(date, text)| Quoted {
            source: &source,
            date,
            origin: "the duty's check",
            text,
        })
        .collect();
    lines.push(quoted::block(&items));
    if let Some(at) = row.get::<_, Option<SystemTime>>(8) {
        lines.push(format!("The check was ok again at {}.", stamp(at)));
    }
    let earlier: Vec<String> = tx
        .query(EARLIER, &[&duty, &incident])
        .await?
        .iter()
        .map(earlier_line)
        .collect();
    if earlier.is_empty() {
        lines.push("Earlier actions on this incident: none.".to_owned());
    } else {
        lines.push("Earlier actions of this duty:".to_owned());
        lines.extend(earlier);
    }
    lines.push(format!(
        "Left of this goal's limits: {} runs, {} wakes.",
        (LIMITS.runs - runs).max(0),
        (LIMITS.wakes - wakes).max(0)
    ));
    lines.push(
        "When you end or stop the goal, the line you give goal_set becomes the duty's receipt: say what you checked or \
         changed. It proves no recovery, only a later ok check does."
            .to_owned(),
    );
    Ok(lines)
}

fn earlier_line(row: &Row) -> String {
    let which = if row.get(0) {
        "this incident".to_owned()
    } else {
        format!("incident {}", row.get::<_, i32>(1))
    };
    let (at, ended, why): (SystemTime, &str, &str) = (row.get(2), row.get(3), row.get(4));
    let line = row.get::<_, Option<&str>>(5).unwrap_or("result unknown");
    let why = match why {
        "" | "person" => String::new(),
        why => format!(" ({})", one_line(why)),
    };
    format!("- {}, {which}, {ended}{why}: {line}", stamp(at))
}

/// Writes the duty's receipt for the end of an incident's goal, in the transaction that ends it. `line` is the goal's own
/// account; without one the result stays unknown. Does nothing for any other goal.
pub(super) async fn receipt(
    tx: &Transaction<'_>,
    goal: GoalId,
    done: bool,
    why: &str,
    line: Option<&str>,
) -> Result<(), StoreError> {
    let Some(row) = tx.query_opt(INCIDENT_OF, &[&goal.0]).await? else {
        return Ok(());
    };
    let incident: Uuid = row.get(0);
    let agent = AgentId::new(row.get::<_, String>(1));
    let ended = match why {
        "person" => "person",
        _ if done => "done",
        _ => "stopped",
    };
    let line = match line.map(one_line).filter(|line| !line.is_empty()) {
        Some(line) => Some(format!(
            "{} {}",
            sentence(line),
            account(tx, &agent, goal).await?
        )),
        None => None,
    };
    exec(tx, RECEIPT, &[&incident, &ended, &why, &line]).await
}

fn sentence(mut line: String) -> String {
    if !line.ends_with(['.', '!', '?', '。']) {
        line.push('.');
    }
    line
}

/// The evidence and the cost of a goal's work, from the core's own records.
async fn account(
    tx: &Transaction<'_>,
    agent: &AgentId,
    goal: GoalId,
) -> Result<String, StoreError> {
    let work = tx.query_one(WORK, &[&goal.0]).await?;
    let (proven, accepted, pulls): (i64, i64, Vec<String>) =
        (work.get(0), work.get(1), work.get(2));
    let mut evidence = format!("{proven} proven and {accepted} accepted runs");
    for pull in pulls {
        evidence.push_str(", pull request ");
        evidence.push_str(&pull);
    }
    // The receipt function answers only for the goal's own agent, and a person's end has no agent scope.
    let cost = store::within(tx, agent, async || {
        Ok(tx.query_opt(COST, &[&goal.0]).await?)
    })
    .await?;
    let cost = cost.and_then(|row| {
        let cost: Option<String> = row.get(0);
        let floor = if row.get(1) { "at least " } else { "" };
        cost.map(|cost| format!("{floor}USD {cost}"))
    });
    let cost = cost.unwrap_or_else(|| "unknown".to_owned());
    Ok(format!("Evidence: {evidence}. Cost: {cost}."))
}
