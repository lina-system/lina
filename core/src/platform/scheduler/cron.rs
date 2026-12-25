//! Routines: cron slot calculation and per-agent routine updates.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use croner::parser::{CronParser, FixedTimeRule, Seconds, Year};

use crate::scheduler::{self, RoutineChange, RoutineId};
use crate::store::{AgentId, Store, StoreError};
use crate::talk;

pub(super) const MINUTES: u16 = 15;
pub(super) const MAX_ROUTINES: i64 = 20;

#[derive(Debug, thiserror::Error)]
pub enum RoutineError {
    #[error("bad cron expression {0:?}: {1}")]
    Cron(String, String),
    #[error("unknown time zone {0:?}")]
    Zone(String),
    #[error("a routine, monitor, or follow-up needs a name")]
    Name,
    #[error("a new routine needs a cron expression, a time zone and a prompt")]
    Incomplete,
    #[error("no agent {0}")]
    Agent(String),
    #[error("routine runs must be at least {MINUTES} minutes apart")]
    TooOften,
    #[error("an agent can have at most {MAX_ROUTINES} routines, including paused routines")]
    Full,
    #[error("use a reference instead of a secret in a routine")]
    Secret,
    #[error("give a single public condition separately from the action")]
    Condition,
    #[error("check_script must be a single filename with no path or arguments")]
    CheckScript,
    #[error(
        "a monitor needs a reason, measure, direction, finite threshold, unit, deadline, cron, and zone"
    )]
    MonitorIncomplete,
    #[error("a monitor deadline must be after now and after its first scheduled check")]
    InvalidDeadline,
    #[error("monitor direction must be one of above, below, at_least, or at_most")]
    InvalidDirection,
    #[error("monitor threshold must be a finite number")]
    InvalidThreshold,
    #[error("a follow-up needs a future time, a time zone, and a prompt")]
    PastTime,
    #[error("a follow-up target must name an existing goal, to-do, or task owned by this agent")]
    Target,
    #[error("a follow-up cannot specify cron, check_script, condition, or monitor fields")]
    FollowUpFields,
    #[error("cannot change the kind of an existing routine, monitor, or follow-up")]
    KindChange,
    #[error("a completed monitor or follow-up cannot be changed")]
    Closed,
    #[error("invalid state for this kind of automation")]
    State,
    #[error("a built-in check cannot be combined with check_script or condition")]
    BuiltinCheckFields,
    #[error(
        "invalid built-in check (expected count, state:goal|todo:<uuid>, or deadline[:goal|todo:<uuid>])"
    )]
    BuiltinCheckInvalid,
    #[error("a built-in check target must name an existing goal or to-do owned by this agent")]
    BuiltinCheckTarget,
    #[error("this occurrence key is already assigned to another routine, monitor, or follow-up")]
    OccurrenceConflict,
    #[error("ending as unattainable requires supporting evidence and at least one alternative")]
    UnattainableNeedsEvidence,
    #[error("this routine has no configured stop condition")]
    NoStopCondition,
    #[error("stopping on a routine condition requires supporting evidence")]
    MissingEvidence,
    #[error("a follow-up cannot specify promised_report_at or stop_condition")]
    PromisedReportFields,
}

/// The first instant strictly after `after` at which `cron` matches the wall clock of `zone`. It reads a saved schedule
/// ([`parse_saved`]); a new one goes through [`checked_slot`].
pub fn next_slot(
    cron: &str,
    zone: &str,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, RoutineError> {
    slot(&parse_saved(cron)?, zone, after)
}

pub(super) fn previous_slot(cron: &str, zone: &str, end: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let tz: Tz = zone.parse().ok()?;
    let pattern = parse_saved(cron).ok()?;
    let previous = pattern
        .find_previous_occurrence(&end.with_timezone(&tz), false)
        .ok()?
        .to_utc();
    (slot(&pattern, zone, previous).ok()? == end).then_some(previous)
}

pub(crate) fn checked_slot(
    cron: &str,
    zone: &str,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, RoutineError> {
    let parsed = parse(cron)?;
    let next = slot(&parsed, zone, after)?;
    let minutes = parsed.pattern.minutes.values();
    let hours = parsed.pattern.hours.values();
    let close = minutes.windows(2).any(|pair| pair[1] - pair[0] < MINUTES);
    let wraps = 60 + minutes[0] - minutes[minutes.len() - 1] < MINUTES;
    if close
        || (wraps
            && (hours.windows(2).any(|pair| pair[1] == pair[0] + 1)
                || (hours.first() == Some(&0) && hours.last() == Some(&23))))
    {
        return Err(RoutineError::TooOften);
    }
    Ok(next)
}

fn parse(cron: &str) -> Result<croner::Cron, RoutineError> {
    let bad = |why: String| RoutineError::Cron(cron.to_owned(), why);
    // croner expands an @nickname to five fields before it counts the fields.
    if cron.contains('@') {
        return Err(bad("a nickname is not a five-field expression".to_owned()));
    }
    CronParser::builder()
        .seconds(Seconds::Disallowed)
        .year(Year::Disallowed)
        // FixedTimeRule::NoWildcard matches Vixie cron (one pass at 01:30 on fall-back day).
        .fixed_time_rule(FixedTimeRule::NoWildcard)
        .build()
        .parse(cron)
        .map_err(|e| bad(e.to_string()))
}

/// A schedule that was accepted when it was saved. croner before 5.1 ignored text after `W` in the day of the month
/// (`15W5` ran as `15W`) and now refuses it, so such a schedule is read without that text and keeps its times.
fn parse_saved(cron: &str) -> Result<croner::Cron, RoutineError> {
    parse(cron).or_else(|refused| {
        let mut fields: Vec<_> = cron.split_whitespace().map(str::to_owned).collect();
        let Some(days) = fields.get_mut(2) else {
            return Err(refused);
        };
        let kept: Vec<_> = days
            .split(',')
            .map(|day| match day.find(['W', 'w']) {
                Some(at) if !day.contains(['/', '-']) => &day[..=at],
                _ => day,
            })
            .collect();
        *days = kept.join(",");
        parse(&fields.join(" ")).map_err(|_| refused)
    })
}

fn slot(
    pattern: &croner::Cron,
    zone: &str,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, RoutineError> {
    let tz: Tz = zone
        .parse()
        .map_err(|_| RoutineError::Zone(zone.to_owned()))?;
    pattern
        .find_next_occurrence(&after.with_timezone(&tz), false)
        .map(|slot| slot.with_timezone(&Utc))
        .map_err(|e| RoutineError::Cron(pattern.to_string(), e.to_string()))
}

/// Sets the agent's routine `name` in its app conversation, creating one when the agent has none.
pub async fn set(
    store: &Store,
    agent: &AgentId,
    name: &str,
    change: RoutineChange<'_>,
    now: DateTime<Utc>,
) -> Result<Result<RoutineId, RoutineError>, StoreError> {
    store
        .scoped(agent, async |tx| {
            let Some(row) = talk::agent(tx, agent).await? else {
                return Ok(Err(RoutineError::Agent(agent.as_str().to_owned())));
            };
            // Roll back any newly created app conversation if routine_set refuses the change.
            tx.batch_execute("SAVEPOINT unset").await?;
            let conv = talk::app_conversation(tx, agent, &row).await?;
            let set = scheduler::routine_set(tx, agent, conv, name, change, now).await?;
            if set.is_err() {
                tx.batch_execute("ROLLBACK TO unset").await?;
            }
            Ok(set)
        })
        .await
}
