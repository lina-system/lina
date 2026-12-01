//! Schedules: the time rule, the next instant a five-field cron expression matches a zone's wall clock, and the set of
//! an agent's schedule in its app conversation.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use croner::parser::{CronParser, FixedTimeRule, Seconds, Year};

use crate::store::{AgentId, Store, StoreError};
use crate::turn;
use crate::work::{self, ScheduleChange, ScheduleId};

#[derive(Debug, thiserror::Error)]
pub enum ScheduleError {
    #[error("bad cron expression {0:?}: {1}")]
    Cron(String, String),
    #[error("unknown time zone {0:?}")]
    Zone(String),
    #[error("a new schedule needs a cron expression, a time zone and a prompt")]
    Incomplete,
    #[error("no agent {0}")]
    Agent(String),
}

/// The first instant strictly after `after` at which `cron` matches the wall clock of `zone`.
/// croner owns the DST rule. A job whose minute and hour hold no `*` and no step runs once in
/// a repeated hour, at the first pass, and at the end of a skipped hour. Any other job matches
/// both passes of a repeated hour and nothing inside a skipped one.
pub fn next_slot(
    cron: &str,
    zone: &str,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, ScheduleError> {
    let bad = |why: String| ScheduleError::Cron(cron.to_owned(), why);
    // croner expands an @nickname to five fields before it counts the fields.
    if cron.contains('@') {
        return Err(bad("a nickname is not a five-field expression".to_owned()));
    }
    let pattern = CronParser::builder()
        .seconds(Seconds::Disallowed)
        .year(Year::Disallowed)
        // The default counts `30 1,13 * * *` as an interval job, so it would run twice at 01:30
        // on a fall-back day. Vixie cron runs it once.
        .fixed_time_rule(FixedTimeRule::NoWildcard)
        .build()
        .parse(cron)
        .map_err(|e| bad(e.to_string()))?;
    let tz: Tz = zone
        .parse()
        .map_err(|_| ScheduleError::Zone(zone.to_owned()))?;
    pattern
        .find_next_occurrence(&after.with_timezone(&tz), false)
        .map(|slot| slot.with_timezone(&Utc))
        .map_err(|e| bad(e.to_string()))
}

/// Sets the agent's schedule `name` in its app conversation, made when the agent has none.
pub async fn set(
    store: &Store,
    agent: &AgentId,
    name: &str,
    change: ScheduleChange<'_>,
    now: DateTime<Utc>,
) -> Result<Result<ScheduleId, ScheduleError>, StoreError> {
    store
        .scoped(agent, async |transaction| {
            let Some(row) = turn::agent(transaction, agent).await? else {
                return Ok(Err(ScheduleError::Agent(agent.as_str().to_owned())));
            };
            // A refused set must not leave the conversation it made: the conversation would keep the system prompt of
            // an agent whose settings may still change before its first turn.
            transaction.batch_execute("SAVEPOINT unset").await?;
            let conversation = turn::app_conversation(transaction, agent, &row).await?;
            let set =
                work::schedule_set(transaction, agent, conversation, name, change, now).await?;
            if set.is_err() {
                transaction.batch_execute("ROLLBACK TO unset").await?;
            }
            Ok(set)
        })
        .await
}
