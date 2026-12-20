//! Routines (on/off schedules and core jobs) and their fires.

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use super::cron::{MAX_ROUTINES, MINUTES, RoutineError, checked_slot, next_slot};
use super::{Outcome, RoutineId, event, exec, exec_hit, lock, query_col, query_map};
use crate::permissions::{decision, redact};
use crate::store::{AgentId, StoreError, Transaction};

const COUNT: &str =
    "SELECT count(*) FROM public.routines WHERE keeper = $1 AND state <> 'removed' AND job IS NULL";
const RECENT: &str = "SELECT EXISTS(SELECT FROM public.fires WHERE routine_id = $1 AND (fired_at > $2 OR dispatch = 'checking'))";

const STORED: &str = "SELECT cron, zone, prompt, state = 'on', check_script FROM public.routines
    WHERE keeper = $1 AND name = $2 AND state <> 'removed'";
/// Existing active rows keep their id and conversation; removed rows free their name for reuse.
const SET: &str = "INSERT INTO public.routines AS s
        (routine_id, keeper, conversation_id, name, cron, zone, prompt, state, next_due, check_script)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
    ON CONFLICT (keeper, name) WHERE state <> 'removed' DO UPDATE SET cron = excluded.cron, zone = excluded.zone,
        routine_revision = s.routine_revision + 1, check_script = excluded.check_script,
        prompt = excluded.prompt, state = excluded.state, next_due = excluded.next_due,
        state_at = CASE WHEN s.state = excluded.state THEN s.state_at ELSE now() END
    RETURNING routine_id";
const DUE: &str = "SELECT routine_id, keeper, conversation_id, cron, zone, prompt, next_due, check_script, routine_revision
    FROM public.routines WHERE job IS NULL AND state = 'on' AND next_due <= $1 ORDER BY next_due, routine_id";
const JOBS_DUE: &str = "SELECT routine_id, job, cron, zone, next_due
    FROM public.routines WHERE job IS NOT NULL AND state = 'on' AND next_due <= $1 ORDER BY next_due, routine_id";
const ADVANCE: &str = "UPDATE public.routines SET next_due = $3
    WHERE routine_id = $1 AND state = 'on' AND next_due = $2";
const PAUSE: &str = "UPDATE public.routines SET state = 'off', routine_revision = routine_revision + 1, state_at = now() WHERE routine_id = $1 AND keeper = $2 AND state = 'on'";
const RESUME_SCHEDULE: &str = "SELECT cron, zone FROM public.routines WHERE routine_id = $1 AND keeper = $2 AND state = 'off'";
const RESUME: &str = "UPDATE public.routines SET state = 'on', routine_revision = routine_revision + 1, state_at = now(), next_due = $3
    WHERE routine_id = $1 AND keeper = $2 AND state = 'off'";
const REMOVE: &str = "UPDATE public.routines SET state = 'removed', routine_revision = routine_revision + 1, state_at = now()
    WHERE routine_id = $1 AND keeper = $2 AND state IN ('on', 'off')";
const RUN: &str = "WITH live AS (
        SELECT routine_id, conversation_id, prompt FROM public.routines
        WHERE routine_id = $1 AND keeper = $2 AND state <> 'removed'),
    fired AS (
        INSERT INTO public.fires (routine_id, slot, missed, turn_id)
        SELECT routine_id, $3::timestamptz, 0, $4::uuid FROM live)
    SELECT conversation_id, prompt FROM live";
const AUTOMATIONS: &str = "SELECT routine_id, name, cron || ' ' || zone, state,
        CASE WHEN state = 'on' THEN extract(epoch FROM next_due)::bigint END, prompt, routine_revision
    FROM public.routines
    WHERE keeper = $1 AND state <> 'removed' AND ($2::uuid IS NULL OR routine_id = $2)
    ORDER BY name, routine_id";
const AUTOMATION_FIRES: &str =
    "SELECT routine_id, extract(epoch FROM slot)::bigint, missed, turn_id,
        extract(epoch FROM fired_at)::bigint, outcome, reason
    FROM (SELECT *, row_number() OVER (PARTITION BY routine_id ORDER BY slot DESC) AS n
          FROM public.fires WHERE routine_id = ANY($1)) AS ranked
    WHERE n <= 10 ORDER BY routine_id, n";
const CANCEL: &str = "UPDATE public.fires SET dispatch = 'cancelled'
    WHERE routine_id = $1 AND dispatch = 'checking'";

#[derive(Clone, Copy, Debug, Default)]
pub struct RoutineChange<'a> {
    pub cron: Option<&'a str>,
    pub zone: Option<&'a str>,
    pub prompt: Option<&'a str>,
    pub check_script: Option<&'a str>,
    pub condition: Option<&'a str>,
    pub on: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct Due {
    pub routine: RoutineId,
    pub keeper: AgentId,
    pub conversation: Uuid,
    pub cron: String,
    pub zone: String,
    pub prompt: String,
    pub check_script: Option<String>,
    pub revision: i64,
    pub next_due: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Keep,
    Nightly,
}

#[derive(Clone, Debug)]
pub struct JobDue {
    pub routine: RoutineId,
    pub job: Job,
    pub cron: String,
    pub zone: String,
    pub next_due: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug)]
pub struct Fire {
    pub at: DateTime<Utc>,
    pub slot: DateTime<Utc>,
    pub missed: i32,
    pub next_due: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Pause,
    Resume,
    Remove,
}

#[derive(Clone, Debug, Serialize)]
pub struct Fired {
    pub slot: i64,
    pub missed: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<Uuid>,
    pub at: i64,
    #[serde(flatten)]
    pub outcome: Option<Outcome>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Automation {
    pub id: Uuid,
    pub revision: i64,
    pub kind: &'static str,
    pub name: String,
    pub when: String,
    pub state: String,
    pub next_run: Option<i64>,
    pub fires: Vec<Fired>,
}

const MONITOR: &str = "\u{1e}lina-monitor-v1 ";

struct RoutinePrompt<'a> {
    public_condition: Option<&'a str>,
    private_action: &'a str,
}

fn split_monitor(prompt: &str) -> RoutinePrompt<'_> {
    match prompt
        .strip_prefix(MONITOR)
        .and_then(|s| s.split_once('\n'))
    {
        Some((condition, action)) => RoutinePrompt {
            public_condition: Some(condition),
            private_action: action,
        },
        None => RoutinePrompt {
            public_condition: None,
            private_action: prompt,
        },
    }
}

pub(super) fn instruction(prompt: &str) -> String {
    let RoutinePrompt {
        public_condition,
        private_action: action,
    } = split_monitor(prompt);
    match public_condition {
        Some(condition) => format!(
            "Check this condition: {condition}\nIf false, call routine_no_update. If the check fails, call routine_report_failure. Only if true:\n{action}"
        ),
        None => action.to_owned(),
    }
}

/// Creates or updates a routine, always computing `next_due` from `now` so resumed routines skip missed slots.
pub async fn routine_set(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    conv: Uuid,
    name: &str,
    change: RoutineChange<'_>,
    now: DateTime<Utc>,
) -> Result<Result<RoutineId, RoutineError>, StoreError> {
    lock(tx).await?;
    let stored = tx.query_opt(STORED, &[&keeper.as_str(), &name]).await?;
    let field = |given: Option<&str>, col: usize| {
        given
            .map(str::to_owned)
            .or_else(|| stored.as_ref().map(|r| r.get(col)))
    };
    let script = match change.check_script {
        None => stored.as_ref().and_then(|r| r.get::<_, Option<&str>>(4)),
        Some("") => None,
        Some(name) if super::script::valid(name) && redact::stored(name) == name => Some(name),
        Some(_) => return Ok(Err(RoutineError::CheckScript)),
    };
    let previous = stored.as_ref().map(|row| split_monitor(row.get(2)));
    let (Some(cron), Some(zone), Some(action)) = (
        field(change.cron, 0),
        field(change.zone, 1),
        change
            .prompt
            .or_else(|| previous.as_ref().map(|p| p.private_action)),
    ) else {
        return Ok(Err(RoutineError::Incomplete));
    };
    if action.starts_with(MONITOR) {
        return Ok(Err(RoutineError::Condition));
    }
    let condition = change
        .condition
        .or_else(|| previous.and_then(|p| p.public_condition));
    let prompt = match condition.map(str::trim) {
        Some(text) if !text.is_empty() => {
            if text.contains(['\r', '\n']) || redact::stored(text) != text {
                return Ok(Err(RoutineError::Condition));
            }
            format!("{MONITOR}{text}\n{action}")
        }
        _ => action.to_owned(),
    };
    let on = change
        .on
        .or_else(|| stored.as_ref().map(|r| r.get(3)))
        .unwrap_or(true);
    if (stored.is_none() && redact::stored(name) != name)
        || (change.prompt.is_some() && redact::stored(action) != action)
    {
        return Ok(Err(RoutineError::Secret));
    }
    let schedule = if change.cron.is_some() {
        checked_slot
    } else {
        next_slot
    };
    let next_due = match schedule(&cron, &zone, now) {
        Ok(due) => due,
        Err(err) => return Ok(Err(err)),
    };
    if stored.is_none() && query_col::<i64>(tx, COUNT, &[&keeper.as_str()]).await? >= MAX_ROUTINES {
        return Ok(Err(RoutineError::Full));
    }
    let state = if on { "on" } else { "off" };
    let id: Uuid = query_col(
        tx,
        SET,
        &[
            &Uuid::new_v4(),
            &keeper.as_str(),
            &conv,
            &name,
            &cron,
            &zone,
            &prompt,
            &state,
            &SystemTime::from(next_due),
            &script,
        ],
    )
    .await?;
    if stored.is_some() {
        exec(tx, CANCEL, &[&id]).await?;
    } else {
        let mut evidence =
            serde_json::json!({"cron": cron, "zone": zone, "prompt": instruction(&prompt)});
        if let Some(name) = script {
            evidence["check_script"] = name.into();
        }
        decision::routine(tx, keeper, conv, name, id, evidence).await?;
    }
    event(tx, id).await?;
    Ok(Ok(RoutineId(id)))
}

pub async fn routines_due(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
) -> Result<Vec<Due>, StoreError> {
    query_map(tx, DUE, &[&SystemTime::from(now)], |row| Due {
        routine: RoutineId(row.get(0)),
        keeper: AgentId::new(row.get::<_, String>(1)),
        conversation: row.get(2),
        cron: row.get(3),
        zone: row.get(4),
        prompt: instruction(row.get(5)),
        next_due: row.get::<_, SystemTime>(6).into(),
        check_script: row.get(7),
        revision: row.get(8),
    })
    .await
}

pub async fn jobs_due(tx: &Transaction<'_>, now: DateTime<Utc>) -> Result<Vec<JobDue>, StoreError> {
    Ok(tx
        .query(JOBS_DUE, &[&SystemTime::from(now)])
        .await?
        .iter()
        .filter_map(|row| {
            let job = match row.get::<_, &str>(1) {
                "keep" => Job::Keep,
                "nightly" => Job::Nightly,
                _ => return None,
            };
            Some(JobDue {
                routine: RoutineId(row.get(0)),
                job,
                cron: row.get(2),
                zone: row.get(3),
                next_due: row.get::<_, SystemTime>(4).into(),
            })
        })
        .collect())
}

async fn advance(
    tx: &Transaction<'_>,
    routine: RoutineId,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<bool, StoreError> {
    exec_hit(
        tx,
        ADVANCE,
        &[&routine.0, &SystemTime::from(from), &SystemTime::from(to)],
    )
    .await
}

async fn recent(
    tx: &Transaction<'_>,
    id: RoutineId,
    now: DateTime<Utc>,
) -> Result<bool, StoreError> {
    let since = now - chrono::TimeDelta::minutes(i64::from(MINUTES));
    query_col(tx, RECENT, &[&id.0, &SystemTime::from(since)]).await
}

pub(super) async fn claim(tx: &Transaction<'_>, due: &Due, fire: Fire) -> Result<bool, StoreError> {
    lock(tx).await?;
    let moved = exec_hit(
        tx,
        "UPDATE public.routines SET next_due = $3
        WHERE routine_id = $1 AND state = 'on' AND next_due = $2 AND routine_revision = $4",
        &[
            &due.routine.0,
            &SystemTime::from(due.next_due),
            &SystemTime::from(fire.next_due),
            &due.revision,
        ],
    )
    .await?;
    if !moved {
        return Ok(false);
    }
    event(tx, due.routine.0).await?;
    Ok(!recent(tx, due.routine, fire.at).await?)
}

/// Core jobs emit no fire row or event.
pub async fn job_fire(
    tx: &Transaction<'_>,
    due: &JobDue,
    next_due: DateTime<Utc>,
) -> Result<bool, StoreError> {
    advance(tx, due.routine, due.next_due, next_due).await
}

pub async fn routine_move(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    id: RoutineId,
    change: Move,
    now: DateTime<Utc>,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let keeper = keeper.as_str();
    let moved = match change {
        Move::Pause | Move::Remove => {
            let sql = if change == Move::Pause { PAUSE } else { REMOVE };
            exec_hit(tx, sql, &[&id.0, &keeper]).await?
        }
        Move::Resume => {
            let Some(stored) = tx.query_opt(RESUME_SCHEDULE, &[&id.0, &keeper]).await? else {
                return Ok(false);
            };
            // Schedule was validated on write by `routine_set`.
            let next_due = next_slot(stored.get(0), stored.get(1), now)
                .expect("a stored routine's schedule was checked when it was set");
            exec_hit(tx, RESUME, &[&id.0, &keeper, &SystemTime::from(next_due)]).await?
        }
    };
    if !moved {
        return Ok(false);
    }
    exec(tx, CANCEL, &[&id.0]).await?;
    event(tx, id.0).await?;
    Ok(true)
}

pub async fn routine_run(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    id: RoutineId,
    turn: Uuid,
    now: DateTime<Utc>,
) -> Result<Option<(Uuid, String)>, StoreError> {
    lock(tx).await?;
    if recent(tx, id, now).await? {
        return Ok(None);
    }
    let Some(row) = tx
        .query_opt(
            RUN,
            &[&id.0, &keeper.as_str(), &SystemTime::from(now), &turn],
        )
        .await?
    else {
        return Ok(None);
    };
    event(tx, id.0).await?;
    Ok(Some((row.get(0), instruction(row.get(1)))))
}

pub async fn automations(
    tx: &Transaction<'_>,
    keeper: &AgentId,
) -> Result<Vec<Automation>, StoreError> {
    read(tx, keeper, None).await
}

pub async fn automation(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    id: RoutineId,
) -> Result<Option<Automation>, StoreError> {
    Ok(read(tx, keeper, Some(id.0)).await?.pop())
}

async fn read(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    id: Option<Uuid>,
) -> Result<Vec<Automation>, StoreError> {
    let mut automations = query_map(tx, AUTOMATIONS, &[&keeper.as_str(), &id], |row| {
        let (kind, when) = match split_monitor(row.get(5)).public_condition {
            Some(condition) => ("monitor", condition.to_owned()),
            None => ("routine", row.get(2)),
        };
        Automation {
            id: row.get(0),
            kind,
            name: row.get(1),
            when,
            state: row.get(3),
            next_run: row.get(4),
            revision: row.get(6),
            fires: Vec::new(),
        }
    })
    .await?;
    let ids: Vec<Uuid> = automations.iter().map(|a| a.id).collect();
    for row in tx.query(AUTOMATION_FIRES, &[&ids]).await? {
        let id: Uuid = row.get(0);
        if let Some(a) = automations.iter_mut().find(|found| found.id == id) {
            a.fires.push(Fired {
                slot: row.get(1),
                missed: row.get(2),
                turn: row.get(3),
                at: row.get(4),
                outcome: row.get::<_, Option<&str>>(5).map(|value| match value {
                    "quiet" => Outcome::Quiet,
                    "skipped_by_check" => Outcome::SkippedByCheck,
                    "failed" => Outcome::Failed { reason: row.get(6) },
                    _ => unreachable!("fire_outcome constrains reported outcomes"),
                }),
            });
        }
    }
    Ok(automations)
}
