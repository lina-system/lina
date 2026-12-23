//! Bind a task's operational deadline to a project milestone and one-time reminder (lina#1604).

use std::collections::HashMap;
use std::time::SystemTime;

use chrono::{
    DateTime, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone, Timelike, Utc,
};
use chrono_tz::{GapInfo, Tz};
use serde::{Serialize, Serializer};
use tokio_postgres::Row;
use uuid::Uuid;

use super::{Kind, TaskId, event, lock};
use crate::day::parse_zone;
use crate::memory::impact::{self, Input, Root};
use crate::memory::milestones::{self, ClaimId, Due as MilestoneDue, MilestoneId};
use crate::memory::ontology::Consumer;
use crate::outgoing;
use crate::scheduler::cron::RoutineError;
use crate::scheduler::{self, RoutineChange, RoutineId, RoutineKind, TargetKind};
use crate::store::{AgentId, StoreError, Transaction};

const TASK_META: &str = "SELECT g.agent, g.conversation_id, t.title
    FROM goals.tasks t JOIN goals.goals g USING (goal_id)
    WHERE t.task_id = $1";

const SELECT_ONE: &str = "SELECT task_id, milestone_id, claim_id, due_at,
        to_char(due_date, 'YYYY-MM-DD'), zone,
        trunc(extract(epoch FROM lead) * 1000000)::bigint,
        trunc(extract(epoch FROM reminder_lead) * 1000000)::bigint,
        to_char(reminder_at, 'HH24:MI:SS.US'),
        follow_up_id, version, auto_version, reminder_auto_version, edit_origin
    FROM goals.task_deadlines
    WHERE task_id = $1";

const SELECT_LOCKED: &str = "SELECT task_id, milestone_id, claim_id, due_at,
        to_char(due_date, 'YYYY-MM-DD'), zone,
        trunc(extract(epoch FROM lead) * 1000000)::bigint,
        trunc(extract(epoch FROM reminder_lead) * 1000000)::bigint,
        to_char(reminder_at, 'HH24:MI:SS.US'),
        follow_up_id, version, auto_version, reminder_auto_version, edit_origin
    FROM goals.task_deadlines
    WHERE task_id = $1
    FOR UPDATE";

const SELECT_MANY: &str = "SELECT task_id, milestone_id, claim_id, due_at,
        to_char(due_date, 'YYYY-MM-DD'), zone,
        trunc(extract(epoch FROM lead) * 1000000)::bigint,
        trunc(extract(epoch FROM reminder_lead) * 1000000)::bigint,
        to_char(reminder_at, 'HH24:MI:SS.US'),
        follow_up_id, version, auto_version, reminder_auto_version, edit_origin
    FROM goals.task_deadlines
    WHERE task_id = ANY($1::uuid[])";

const INSERT_DEADLINE: &str = "INSERT INTO goals.task_deadlines (
        task_id, milestone_id, claim_id, due_at, due_date, zone,
        lead, reminder_lead, reminder_at, follow_up_id,
        version, auto_version, reminder_auto_version, edit_origin, updated_at
    ) VALUES (
        $1, $2, $3, $4, $5::text::date, $6,
        $7::text::interval, $8::text::interval, $9::text::time, $10,
        1, 1, $11, 'agent', clock_timestamp()
    )";

const UPDATE_BIND: &str = "UPDATE goals.task_deadlines SET
        milestone_id = $2,
        claim_id = $3,
        due_at = $4,
        due_date = $5::text::date,
        zone = $6,
        lead = $7::text::interval,
        reminder_lead = $8::text::interval,
        reminder_at = $9::text::time,
        follow_up_id = $10,
        version = $11,
        auto_version = $11,
        reminder_auto_version = $12,
        edit_origin = 'agent',
        updated_at = clock_timestamp()
    WHERE task_id = $1";

const UPDATE_MOVE: &str = "UPDATE goals.task_deadlines SET
        due_at = $2,
        due_date = $3::text::date,
        zone = $4,
        follow_up_id = $5,
        version = $6,
        auto_version = $7,
        reminder_auto_version = $8,
        edit_origin = $9,
        updated_at = clock_timestamp()
    WHERE task_id = $1";

const DEFAULT_REMINDER_TIME: (u32, u32, u32) = (9, 0, 0);
const MICROS_PER_DAY: i64 = 86_400_000_000;
const MICROS_PER_SEC: i64 = 1_000_000;

/// Operational due value stored on `goals.task_deadlines`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskDue {
    Time {
        #[serde(serialize_with = "ser_datetime")]
        at: DateTime<Utc>,
        zone: String,
    },
    Date {
        #[serde(serialize_with = "ser_date")]
        date: NaiveDate,
        zone: String,
    },
    Unknown,
}

impl TaskDue {
    /// Calendar date contract exposed by `goals.items.due`.
    pub fn date(&self) -> Option<NaiveDate> {
        match self {
            Self::Time { at, zone } => Some(at.with_timezone(&parse_zone(zone)).date_naive()),
            Self::Date { date, .. } => Some(*date),
            Self::Unknown => None,
        }
    }

    /// An unknown deadline is never overdue.
    pub fn is_overdue(&self, today: NaiveDate) -> bool {
        self.date().is_some_and(|d| d < today)
    }

    fn as_columns(&self) -> (Option<SystemTime>, Option<String>, Option<String>) {
        match self {
            Self::Time { at, zone } => (Some(SystemTime::from(*at)), None, Some(zone.clone())),
            Self::Date { date, zone } => (
                None,
                Some(date.format("%Y-%m-%d").to_string()),
                Some(zone.clone()),
            ),
            Self::Unknown => (None, None, None),
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Time { at, zone } => {
                let tz = parse_zone(zone);
                format!(
                    "{} {zone}",
                    at.with_timezone(&tz).format("%Y-%m-%dT%H:%M:%S")
                )
            }
            Self::Date { date, .. } => date.format("%Y-%m-%d").to_string(),
            Self::Unknown => "unknown".to_owned(),
        }
    }
}

/// Who wrote a task deadline change; reconciliation advances `auto_version` and `reminder_auto_version`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EditOrigin {
    Person,
    Agent,
    Reconciliation,
}

impl EditOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Agent => "agent",
            Self::Reconciliation => "reconciliation",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "person" => Self::Person,
            "agent" => Self::Agent,
            "reconciliation" => Self::Reconciliation,
            other => unreachable!("goals.task_deadlines.edit_origin checked: {other}"),
        }
    }
}

/// State and scheduled time of the task's #1601 one-time follow-up reminder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Reminder {
    pub follow_up_id: Uuid,
    #[serde(serialize_with = "ser_opt_datetime")]
    pub due_at: Option<DateTime<Utc>>,
    pub zone: String,
    pub state: String,
    pub version: i64,
    pub decision: Option<String>,
}

/// Stored deadline binding together with its current follow-up reminder state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Deadline {
    #[serde(serialize_with = "ser_task_id")]
    pub task_id: TaskId,
    #[serde(serialize_with = "ser_milestone_id")]
    pub milestone_id: MilestoneId,
    #[serde(serialize_with = "ser_opt_claim_id")]
    pub claim_id: Option<ClaimId>,
    pub due: TaskDue,
    pub lead_secs: i64,
    pub reminder_lead_secs: i64,
    pub reminder_at: Option<String>,
    pub reminder: Option<Reminder>,
    pub version: i64,
    pub auto_version: i64,
    pub reminder_auto_version: i64,
    pub edit_origin: EditOrigin,
}

fn ser_datetime<S: Serializer>(at: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&at.to_rfc3339())
}

fn ser_opt_datetime<S: Serializer>(at: &Option<DateTime<Utc>>, s: S) -> Result<S::Ok, S::Error> {
    match at {
        Some(dt) => ser_datetime(dt, s),
        None => s.serialize_none(),
    }
}

fn ser_date<S: Serializer>(date: &NaiveDate, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&date.format("%Y-%m-%d").to_string())
}

fn ser_task_id<S: Serializer>(id: &TaskId, s: S) -> Result<S::Ok, S::Error> {
    id.0.serialize(s)
}

fn ser_milestone_id<S: Serializer>(id: &MilestoneId, s: S) -> Result<S::Ok, S::Error> {
    id.0.serialize(s)
}

fn ser_opt_claim_id<S: Serializer>(id: &Option<ClaimId>, s: S) -> Result<S::Ok, S::Error> {
    id.map(|c| c.0).serialize(s)
}

/// Optional deadline binding passed to [`super::plan_change_in`] per added task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeadlineSpec {
    pub milestone: MilestoneId,
    pub lead: TimeDelta,
    pub reminder_lead: TimeDelta,
    pub reminder_at: Option<NaiveTime>,
}

impl DeadlineSpec {
    pub fn new(milestone: MilestoneId, lead: TimeDelta) -> Self {
        Self {
            milestone,
            lead,
            reminder_lead: TimeDelta::days(1),
            reminder_at: None,
        }
    }
}

/// Outcome of [`move_due`] / [`move_due_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoveOutcome {
    Moved(Box<Deadline>),
    Stale { current_version: i64 },
}

#[derive(Debug, thiserror::Error)]
pub enum DeadlineError {
    #[error("task {0:?} does not exist")]
    TaskNotFound(TaskId),
    #[error("task {0:?} has no bound deadline")]
    DeadlineNotFound(TaskId),
    #[error("task {0:?} cannot follow its milestone: it is absent or not visible here")]
    MilestoneNotVisible(TaskId),
    #[error("unknown time zone {0:?}")]
    UnknownZone(String),
    #[error("deadline list length {got} does not match added tasks {expected}")]
    MismatchedDeadlines { expected: usize, got: usize },
    #[error(transparent)]
    Scheduler(#[from] RoutineError),
    #[error(transparent)]
    Outgoing(#[from] outgoing::OutgoingError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<tokio_postgres::Error> for DeadlineError {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Store(StoreError::from(error))
    }
}

struct TaskMeta {
    keeper: AgentId,
    conversation: Uuid,
    title: String,
}

struct StoredRow {
    task_id: TaskId,
    milestone_id: MilestoneId,
    claim_id: Option<ClaimId>,
    due: TaskDue,
    zone: Option<String>,
    lead: TimeDelta,
    reminder_lead: TimeDelta,
    reminder_at: Option<NaiveTime>,
    follow_up_id: Option<Uuid>,
    version: i64,
    auto_version: i64,
    reminder_auto_version: i64,
    edit_origin: EditOrigin,
}

impl StoredRow {
    fn from_pg(row: &Row) -> Self {
        let due_at: Option<SystemTime> = row.get(3);
        let due_date: Option<String> = row.get(4);
        let zone: Option<String> = row.get(5);
        let due = match (due_at, due_date, zone.clone()) {
            (Some(at), _, Some(zone)) => TaskDue::Time {
                at: at.into(),
                zone,
            },
            (None, Some(date), zone) => TaskDue::Date {
                date: NaiveDate::parse_from_str(&date, "%Y-%m-%d").expect("date formatted by PG"),
                zone: zone.unwrap_or_else(|| "UTC".to_owned()),
            },
            _ => TaskDue::Unknown,
        };
        let lead = TimeDelta::microseconds(row.get(6));
        let reminder_lead = TimeDelta::microseconds(row.get(7));
        let reminder_at = row
            .get::<_, Option<String>>(8)
            .map(|s| NaiveTime::parse_from_str(&s, "%H:%M:%S.%f").expect("time formatted by PG"));
        Self {
            task_id: TaskId(row.get(0)),
            milestone_id: MilestoneId(row.get(1)),
            claim_id: row.get::<_, Option<Uuid>>(2).map(ClaimId),
            due,
            zone,
            lead,
            reminder_lead,
            reminder_at,
            follow_up_id: row.get(9),
            version: row.get(10),
            auto_version: row.get(11),
            reminder_auto_version: row.get(12),
            edit_origin: EditOrigin::parse(row.get(13)),
        }
    }

    fn into_deadline(self, reminder: Option<Reminder>) -> Deadline {
        Deadline {
            task_id: self.task_id,
            milestone_id: self.milestone_id,
            claim_id: self.claim_id,
            due: self.due,
            lead_secs: self.lead.num_seconds(),
            reminder_lead_secs: self.reminder_lead.num_seconds(),
            reminder_at: self.reminder_at.map(format_time),
            reminder,
            version: self.version,
            auto_version: self.auto_version,
            reminder_auto_version: self.reminder_auto_version,
            edit_origin: self.edit_origin,
        }
    }
}

fn whole_days(delta: TimeDelta) -> Option<i64> {
    let us = delta.num_microseconds()?;
    (us % MICROS_PER_DAY == 0).then_some(us / MICROS_PER_DAY)
}

fn interval_sql(delta: TimeDelta) -> String {
    if delta == TimeDelta::zero() {
        return "0 seconds".to_owned();
    }
    if let Some(us) = delta.num_microseconds() {
        if us % MICROS_PER_DAY == 0 {
            let days = us / MICROS_PER_DAY;
            return if days.abs() == 1 {
                format!("{days} day")
            } else {
                format!("{days} days")
            };
        }
        if us % MICROS_PER_SEC == 0 {
            return format!("{} seconds", us / MICROS_PER_SEC);
        }
        return format!("{us} microseconds");
    }
    format!("{} seconds", delta.num_seconds())
}

fn format_time(t: NaiveTime) -> String {
    if t.nanosecond() == 0 {
        t.format("%H:%M:%S").to_string()
    } else {
        t.format("%H:%M:%S%.6f").to_string()
    }
}

fn resolve_local(tz: Tz, naive: NaiveDateTime) -> DateTime<Utc> {
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) => dt,
        LocalResult::Ambiguous(first, _) => first,
        LocalResult::None => GapInfo::new(&naive, &tz)
            .and_then(|g| g.end)
            .or_else(|| {
                tz.from_local_datetime(&(naive + TimeDelta::hours(1)))
                    .earliest()
            })
            .expect("local time resolves in zone"),
    }
    .with_timezone(&Utc)
}

fn compute_due(claim_due: &MilestoneDue, lead: TimeDelta, default_zone: &str) -> TaskDue {
    match claim_due {
        MilestoneDue::Time { at, zone } => {
            let at_utc = DateTime::<Utc>::from(*at);
            let tz = parse_zone(zone);
            let shifted = match whole_days(lead) {
                Some(0) => at_utc,
                Some(days) => {
                    let local = at_utc.with_timezone(&tz);
                    resolve_local(
                        tz,
                        (local.date_naive() - TimeDelta::days(days)).and_time(local.time()),
                    )
                }
                None => at_utc - lead,
            };
            TaskDue::Time {
                at: shifted,
                zone: zone.clone(),
            }
        }
        MilestoneDue::Date(raw) => {
            let date = NaiveDate::parse_from_str(raw, "%Y-%m-%d").expect("date formatted by PG");
            let days = whole_days(lead).unwrap_or_else(|| lead.num_days());
            TaskDue::Date {
                date: date - TimeDelta::days(days),
                zone: default_zone.to_owned(),
            }
        }
        MilestoneDue::Unknown => TaskDue::Unknown,
    }
}

fn compute_reminder(
    due: &TaskDue,
    reminder_lead: TimeDelta,
    reminder_at: Option<NaiveTime>,
) -> Option<(DateTime<Utc>, String)> {
    match due {
        TaskDue::Unknown => None,
        TaskDue::Date { date, zone } => {
            let tz = parse_zone(zone);
            let (h, m, s) = DEFAULT_REMINDER_TIME;
            let time = reminder_at
                .unwrap_or_else(|| NaiveTime::from_hms_opt(h, m, s).expect("valid default time"));
            let at = match whole_days(reminder_lead) {
                Some(days) => resolve_local(tz, (*date - TimeDelta::days(days)).and_time(time)),
                None => resolve_local(tz, date.and_time(time)) - reminder_lead,
            };
            Some((at, zone.clone()))
        }
        TaskDue::Time { at, zone } => {
            let tz = parse_zone(zone);
            let rem_at = match whole_days(reminder_lead) {
                Some(0) if reminder_at.is_none() => *at,
                Some(days) => {
                    let local = at.with_timezone(&tz);
                    let time = reminder_at.unwrap_or_else(|| local.time());
                    resolve_local(
                        tz,
                        (local.date_naive() - TimeDelta::days(days)).and_time(time),
                    )
                }
                None => {
                    let shifted = *at - reminder_lead;
                    match reminder_at {
                        Some(time) => {
                            let local_date = shifted.with_timezone(&tz).date_naive();
                            resolve_local(tz, local_date.and_time(time))
                        }
                        None => shifted,
                    }
                }
            };
            Some((rem_at, zone.clone()))
        }
    }
}

fn follow_up_name(task: TaskId) -> String {
    format!("task-deadline-{}", task.0)
}

fn reminder_prompt(title: &str, due: &TaskDue) -> String {
    format!("Reminder for task \"{title}\", due {}.", due.label())
}

async fn task_meta(tx: &Transaction<'_>, task: TaskId) -> Result<TaskMeta, DeadlineError> {
    let Some(row) = tx.query_opt(TASK_META, &[&task.0]).await? else {
        return Err(DeadlineError::TaskNotFound(task));
    };
    Ok(TaskMeta {
        keeper: AgentId::new(row.get::<_, String>(0)),
        conversation: row.get(1),
        title: row.get(2),
    })
}

async fn create_follow_up(
    tx: &Transaction<'_>,
    meta: &TaskMeta,
    task: TaskId,
    at: DateTime<Utc>,
    zone: &str,
    prompt: &str,
    now: DateTime<Utc>,
) -> Result<(Uuid, i64), DeadlineError> {
    let name = follow_up_name(task);
    let change = RoutineChange {
        kind: Some(RoutineKind::FollowUp),
        zone: Some(zone),
        prompt: Some(prompt),
        at: Some(at),
        target_kind: Some(TargetKind::Task),
        target_id: Some(task.0),
        ..Default::default()
    };
    let id =
        scheduler::routine_set(tx, &meta.keeper, meta.conversation, &name, change, now).await??;
    let info = scheduler::follow_up(tx, id).await?;
    let version = info.map_or(1, |f| f.version);
    Ok((id.0, version))
}

fn reminder_from_info(info: scheduler::FollowUpInfo) -> Reminder {
    Reminder {
        follow_up_id: info.id.0,
        due_at: info.next_due,
        zone: info.zone,
        state: info.state,
        version: info.version,
        decision: info.decision,
    }
}

/// Record that the task takes its due value from `milestone` and its reminder from the task, so a
/// correction finds both.
async fn register_uses(
    tx: &Transaction<'_>,
    task: TaskId,
    replaced: Option<MilestoneId>,
    milestone: MilestoneId,
    follow_up: Option<Uuid>,
) -> Result<(), DeadlineError> {
    let consumer = Consumer::Task(task.0.as_u128());
    let reminder = follow_up.map(|id| Consumer::Reminder(id.as_u128()));
    if let Some(old) = replaced {
        if let Some(reminder) = reminder {
            impact::undepend(tx, reminder, Root::Task(task.0)).await?;
        }
        impact::undepend(tx, consumer, Root::Milestone(old.0)).await?;
    }
    register(tx, task, consumer, Input::Milestone(milestone)).await?;
    if let Some(reminder) = reminder {
        register(tx, task, reminder, Input::Task(task.0)).await?;
    }
    Ok(())
}

/// A use that cannot be recorded would never be corrected, so it is an error.
async fn register(
    tx: &Transaction<'_>,
    task: TaskId,
    consumer: Consumer,
    input: Input,
) -> Result<(), DeadlineError> {
    impact::depend(tx, consumer, &input)
        .await?
        .map(drop)
        .ok_or(DeadlineError::MilestoneNotVisible(task))
}

/// Bind `task` to `milestone` using the milestone's current claim at the current clock time.
pub async fn bind(
    tx: &Transaction<'_>,
    task: TaskId,
    milestone: MilestoneId,
    lead: TimeDelta,
    reminder_lead: TimeDelta,
    reminder_at: Option<NaiveTime>,
) -> Result<Deadline, DeadlineError> {
    bind_at(
        tx,
        task,
        milestone,
        lead,
        reminder_lead,
        reminder_at,
        outgoing::now_utc(),
    )
    .await
}

/// Bind `task` to `milestone` using `now` as the scheduler clock for checking the reminder time.
pub async fn bind_at(
    tx: &Transaction<'_>,
    task: TaskId,
    milestone: MilestoneId,
    lead: TimeDelta,
    reminder_lead: TimeDelta,
    reminder_at: Option<NaiveTime>,
    now: DateTime<Utc>,
) -> Result<Deadline, DeadlineError> {
    lock(tx).await?;
    impact::lock_bindings(tx, &[task.0], &[milestone]).await?;
    let meta = task_meta(tx, task).await?;
    let default_zone = super::drive::zone_in_tx(tx, &meta.keeper).await?;
    let known_at: SystemTime = tx.query_one("SELECT clock_timestamp()", &[]).await?.get(0);
    let claim = milestones::due_at(tx, milestone, known_at).await?;
    let (claim_id, due) = match claim {
        Some(c) => (Some(c.id), compute_due(&c.due, lead, &default_zone)),
        None => (None, TaskDue::Unknown),
    };
    let reminder_spec = compute_reminder(&due, reminder_lead, reminder_at);
    let prompt = reminder_prompt(&meta.title, &due);
    let existing = tx
        .query_opt(SELECT_LOCKED, &[&task.0])
        .await?
        .map(|row| StoredRow::from_pg(&row));

    let lead_sql = interval_sql(lead);
    let rem_lead_sql = interval_sql(reminder_lead);
    let rem_at_sql = reminder_at.map(format_time);
    let (due_at_col, due_date_col, zone_col) = due.as_columns();
    let claim_uuid = claim_id.map(|id| id.0);
    let replaced = existing
        .as_ref()
        .map(|prev| prev.milestone_id)
        .filter(|old| *old != milestone);

    let follow_up = match existing {
        None => {
            let (follow_up_id, reminder_auto_version) = match reminder_spec {
                Some((at, zone)) if at > now => {
                    let (id, rev) =
                        create_follow_up(tx, &meta, task, at, &zone, &prompt, now).await?;
                    (Some(id), rev)
                }
                _ => (None, 1),
            };
            tx.execute(
                INSERT_DEADLINE,
                &[
                    &task.0,
                    &milestone.0,
                    &claim_uuid,
                    &due_at_col,
                    &due_date_col,
                    &zone_col,
                    &lead_sql,
                    &rem_lead_sql,
                    &rem_at_sql,
                    &follow_up_id,
                    &reminder_auto_version,
                ],
            )
            .await?;
            follow_up_id
        }
        Some(prev) => {
            let (follow_up_id, reminder_auto_version) = match (prev.follow_up_id, reminder_spec) {
                (Some(fid), Some((at, zone))) if at > now => {
                    let moved = scheduler::reschedule_follow_up(
                        tx,
                        RoutineId(fid),
                        at,
                        &zone,
                        Some(&prompt),
                        now,
                    )
                    .await??;
                    (Some(fid), moved.unwrap_or(prev.reminder_auto_version))
                }
                (None, Some((at, zone))) if at > now => {
                    let (id, rev) =
                        create_follow_up(tx, &meta, task, at, &zone, &prompt, now).await?;
                    (Some(id), rev)
                }
                (Some(fid), _) => {
                    scheduler::cancel_waiting_follow_up(tx, RoutineId(fid)).await?;
                    (Some(fid), prev.reminder_auto_version)
                }
                (None, _) => (None, prev.reminder_auto_version),
            };
            let new_version = prev.version + 1;
            tx.execute(
                UPDATE_BIND,
                &[
                    &task.0,
                    &milestone.0,
                    &claim_uuid,
                    &due_at_col,
                    &due_date_col,
                    &zone_col,
                    &lead_sql,
                    &rem_lead_sql,
                    &rem_at_sql,
                    &follow_up_id,
                    &new_version,
                    &reminder_auto_version,
                ],
            )
            .await?;
            follow_up_id
        }
    };
    register_uses(tx, task, replaced, milestone, follow_up).await?;

    event(tx, Kind::Task, task.0).await?;
    Ok(read(tx, task).await?.expect("bound deadline row exists"))
}

/// Move a bound task's due value under optimistic concurrency (`expected_version`).
/// Never re-arms a reminder that already fired or was cancelled.
pub async fn move_due(
    tx: &Transaction<'_>,
    task: TaskId,
    due: TaskDue,
    expected_version: i64,
    origin: EditOrigin,
) -> Result<MoveOutcome, DeadlineError> {
    move_due_at(tx, task, due, expected_version, origin, outgoing::now_utc()).await
}

/// Move a bound task's due value using `now` as the scheduler clock.
pub async fn move_due_at(
    tx: &Transaction<'_>,
    task: TaskId,
    due: TaskDue,
    expected_version: i64,
    origin: EditOrigin,
    now: DateTime<Utc>,
) -> Result<MoveOutcome, DeadlineError> {
    lock(tx).await?;
    impact::lock_bindings(tx, &[task.0], &[]).await?;
    let Some(row) = tx.query_opt(SELECT_LOCKED, &[&task.0]).await? else {
        return Err(DeadlineError::DeadlineNotFound(task));
    };
    let prev = StoredRow::from_pg(&row);
    if prev.version != expected_version {
        return Ok(MoveOutcome::Stale {
            current_version: prev.version,
        });
    }
    match &due {
        TaskDue::Time { zone, .. } | TaskDue::Date { zone, .. } => {
            zone.parse::<Tz>()
                .map_err(|_| DeadlineError::UnknownZone(zone.clone()))?;
        }
        TaskDue::Unknown => {}
    }

    let meta = task_meta(tx, task).await?;
    let prompt = reminder_prompt(&meta.title, &due);
    let reminder_spec = compute_reminder(&due, prev.reminder_lead, prev.reminder_at);

    let (follow_up_id, moved_rev) = match (prev.follow_up_id, reminder_spec) {
        (Some(fid), Some((at, zone))) if at > now => {
            let rev =
                scheduler::reschedule_follow_up(tx, RoutineId(fid), at, &zone, Some(&prompt), now)
                    .await??;
            (Some(fid), rev)
        }
        (None, Some((at, zone))) if at > now => {
            let (id, rev) = create_follow_up(tx, &meta, task, at, &zone, &prompt, now).await?;
            let reminder = Consumer::Reminder(id.as_u128());
            register(tx, task, reminder, Input::Task(task.0)).await?;
            (Some(id), Some(rev))
        }
        (Some(fid), _) => {
            scheduler::cancel_waiting_follow_up(tx, RoutineId(fid)).await?;
            (Some(fid), None)
        }
        (None, _) => (None, None),
    };

    let new_version = prev.version + 1;
    let new_auto_version = if origin == EditOrigin::Reconciliation {
        new_version
    } else {
        prev.auto_version
    };
    let new_reminder_auto_version = if origin == EditOrigin::Reconciliation {
        moved_rev.unwrap_or(prev.reminder_auto_version)
    } else {
        prev.reminder_auto_version
    };
    let (due_at_col, due_date_col, mut zone_col) = due.as_columns();
    if matches!(due, TaskDue::Unknown) {
        zone_col = prev.zone;
    }

    tx.execute(
        UPDATE_MOVE,
        &[
            &task.0,
            &due_at_col,
            &due_date_col,
            &zone_col,
            &follow_up_id,
            &new_version,
            &new_auto_version,
            &new_reminder_auto_version,
            &origin.as_str(),
        ],
    )
    .await?;

    event(tx, Kind::Task, task.0).await?;
    Ok(MoveOutcome::Moved(Box::new(
        read(tx, task).await?.expect("moved deadline row exists"),
    )))
}

/// Read a task's deadline binding together with its follow-up's current time and state.
pub async fn read(tx: &Transaction<'_>, task: TaskId) -> Result<Option<Deadline>, StoreError> {
    let Some(row) = tx.query_opt(SELECT_ONE, &[&task.0]).await? else {
        return Ok(None);
    };
    let stored = StoredRow::from_pg(&row);
    let reminder = match stored.follow_up_id {
        Some(fid) => scheduler::follow_up(tx, RoutineId(fid))
            .await?
            .map(reminder_from_info),
        None => None,
    };
    Ok(Some(stored.into_deadline(reminder)))
}

/// Batch read deadline bindings and their follow-up reminder states for item views.
pub(crate) async fn read_many(
    tx: &Transaction<'_>,
    tasks: &[TaskId],
) -> Result<HashMap<Uuid, Deadline>, StoreError> {
    if tasks.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<Uuid> = tasks.iter().map(|t| t.0).collect();
    let stored: Vec<StoredRow> = tx
        .query(SELECT_MANY, &[&ids])
        .await?
        .iter()
        .map(StoredRow::from_pg)
        .collect();
    let follow_up_ids: Vec<RoutineId> = stored
        .iter()
        .filter_map(|s| s.follow_up_id.map(RoutineId))
        .collect();
    let reminders = scheduler::follow_ups(tx, &follow_up_ids).await?;
    let mut out = HashMap::with_capacity(stored.len());
    for row in stored {
        let reminder = row
            .follow_up_id
            .and_then(|fid| reminders.get(&fid).cloned())
            .map(reminder_from_info);
        out.insert(row.task_id.0, row.into_deadline(reminder));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_lead_preserves_second_dst_fallback_instant() {
        let second = DateTime::parse_from_rfc3339("2030-11-03T06:30:00Z")
            .unwrap()
            .to_utc();
        let claim = MilestoneDue::Time {
            at: SystemTime::from(second),
            zone: "America/New_York".into(),
        };
        let due = compute_due(&claim, TimeDelta::zero(), "UTC");
        assert_eq!(
            due,
            TaskDue::Time {
                at: second,
                zone: "America/New_York".into(),
            }
        );
        let reminder = compute_reminder(&due, TimeDelta::zero(), None);
        assert_eq!(reminder, Some((second, "America/New_York".into())));
    }
}
