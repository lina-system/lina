//! Durable queue, source cursor, event-scheduled timers, and correction withdrawal accessors for
//! the inner deriver (`lina#568`, migration `0376_memory_inner_deriver.sql`).
//!
//! All rows live in schema `memory` under strict per-agent and holder RLS with zero conversation
//! text and zero numeric score or strength columns. Writes go exclusively through `SECURITY DEFINER`
//! routines in schema `memory`.

use std::time::SystemTime;

use chrono::{DateTime, NaiveDate, Utc};
use uuid::Uuid;

use crate::memory::inner::{InnerSource, MAX_SOURCE_KEY_CHARS};
use crate::store::{StoreError, Transaction};

/// Maximum Unicode character length of a job `episode_key`.
pub const MAX_EPISODE_KEY_CHARS: usize = 200;

/// Maximum Unicode character length of a cursor `stream` name.
pub const MAX_CURSOR_STREAM_CHARS: usize = 64;

/// Maximum Unicode character length of a sanitized `last_error` entry.
pub const MAX_ERROR_CHARS: usize = 240;

/// Kinds of background events admitted into `memory.inner_deriver_jobs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeriverEventKind {
    Message,
    GoalEnded,
    NoAnswer,
    AfterGap,
}

impl DeriverEventKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::GoalEnded => "goal_ended",
            Self::NoAnswer => "no_answer",
            Self::AfterGap => "after_gap",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "message" => Self::Message,
            "goal_ended" => Self::GoalEnded,
            "no_answer" => Self::NoAnswer,
            "after_gap" => Self::AfterGap,
            other => panic!("DB CHECK enforces inner_deriver_jobs.event_kind, got {other:?}"),
        }
    }
}

/// Kinds of event-scheduled timers persisted in `memory.inner_deriver_timers`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerKind {
    NoAnswer,
    MoodDecay,
    AfterGap,
}

impl TimerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoAnswer => "no_answer",
            Self::MoodDecay => "mood_decay",
            Self::AfterGap => "after_gap",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "no_answer" => Self::NoAnswer,
            "mood_decay" => Self::MoodDecay,
            "after_gap" => Self::AfterGap,
            other => panic!("DB CHECK enforces inner_deriver_timers.timer_kind, got {other:?}"),
        }
    }
}

/// Lifecycle state of a queued appraisal job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Claimed,
    Done,
    Failed,
    Withdrawn,
}

impl JobState {
    fn parse(raw: &str) -> Self {
        match raw {
            "queued" => Self::Queued,
            "claimed" => Self::Claimed,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "withdrawn" => Self::Withdrawn,
            other => panic!("DB CHECK enforces inner_deriver_jobs.state, got {other:?}"),
        }
    }
}

/// Input to enqueue one background appraisal job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewDeriverJob {
    pub person_id: String,
    pub episode_key: String,
    pub source: InnerSource,
    pub event_kind: DeriverEventKind,
    pub occurred_at: DateTime<Utc>,
    pub observed_on: NaiveDate,
    pub due_at: DateTime<Utc>,
    pub max_attempts: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnqueueOutcome {
    pub job_id: Uuid,
    pub inserted: bool,
}

/// Claimed job lease returned by [`claim_next`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedJob {
    pub job_id: Uuid,
    pub episode_key: String,
    pub source: InnerSource,
    pub event_kind: DeriverEventKind,
    pub occurred_at: DateTime<Utc>,
    pub observed_on: NaiveDate,
    pub claim_token: Uuid,
    pub activity_id: Uuid,
    pub attempts: i32,
    pub max_attempts: i32,
}

/// Stored job metadata visible to the calling agent and holder under RLS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeriverJobRecord {
    pub job_id: Uuid,
    pub episode_key: String,
    pub source: InnerSource,
    pub event_kind: DeriverEventKind,
    pub state: JobState,
    pub attempts: i32,
    pub max_attempts: i32,
    pub last_error: Option<String>,
    pub activity_id: Option<Uuid>,
    pub last_request_id: Option<Uuid>,
    pub created_note_id: Option<Uuid>,
    pub created_bond_entry_id: Option<Uuid>,
}

/// Input to schedule an event-driven timer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTimer {
    pub person_id: String,
    pub kind: TimerKind,
    pub key: String,
    pub source_message_id: Option<i64>,
    pub source_revision: Option<String>,
    pub due_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiredTimer {
    pub timer_id: Uuid,
    pub kind: TimerKind,
    pub key: String,
    pub source_message_id: Option<i64>,
    pub source_revision: Option<String>,
    pub due_at: DateTime<Utc>,
}

/// Counts returned when an explicit correction withdraws inner state for a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InnerWithdrawResult {
    pub visible: bool,
    pub withdrawn_notes: i32,
    pub withdrawn_jobs: i32,
    pub cancelled_timers: i32,
}

fn source_parts(
    source: &InnerSource,
) -> (
    &'static str,
    Option<i64>,
    Option<&str>,
    Option<Uuid>,
    Option<&str>,
) {
    match source {
        InnerSource::Message {
            message_id,
            revision,
        } => (
            "message",
            Some(*message_id),
            Some(revision.trim()),
            None,
            None,
        ),
        InnerSource::Goal(id) => ("goal", None, None, Some(*id), None),
        InnerSource::Timer(key) => ("timer", None, None, None, Some(key.trim())),
    }
}

fn parse_source(
    kind: &str,
    msg_id: Option<i64>,
    msg_rev: Option<String>,
    goal_id: Option<Uuid>,
    timer_key: Option<String>,
) -> InnerSource {
    match kind {
        "message" => InnerSource::Message {
            message_id: msg_id.expect("DB CHECK enforces source_message_id"),
            revision: msg_rev.expect("DB CHECK enforces source_revision"),
        },
        "goal" => InnerSource::Goal(goal_id.expect("DB CHECK enforces source_goal_id")),
        "timer" => InnerSource::Timer(timer_key.expect("DB CHECK enforces source_timer_key")),
        other => panic!("DB CHECK enforces source_kind, got {other:?}"),
    }
}

/// Sanitizes an error message into plain single-line text fitting `inner_valid_text(..., 240)`.
pub fn sanitize_error(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "appraisal failed".to_owned();
    }
    trimmed.chars().take(MAX_ERROR_CHARS).collect()
}

pub async fn enqueue(
    tx: &Transaction<'_>,
    input: &NewDeriverJob,
) -> Result<EnqueueOutcome, StoreError> {
    let (kind, msg_id, msg_rev, goal_id, timer_key) = source_parts(&input.source);
    let observed_on = input.observed_on.to_string();
    let occurred_at: SystemTime = input.occurred_at.into();
    let due_at: SystemTime = input.due_at.into();
    let row = tx
        .query_one(
            "SELECT job_id, inserted
             FROM memory.enqueue_inner_deriver_job(
                 $1, $2, $3, $4, $5, $6, $7, $8, $9, $10::text::date, $11, $12
             )",
            &[
                &input.person_id,
                &input.episode_key,
                &kind,
                &msg_id,
                &msg_rev,
                &goal_id,
                &timer_key,
                &input.event_kind.as_str(),
                &occurred_at,
                &observed_on,
                &due_at,
                &input.max_attempts,
            ],
        )
        .await?;
    Ok(EnqueueOutcome {
        job_id: row.get(0),
        inserted: row.get(1),
    })
}

pub async fn read_cursor(
    tx: &Transaction<'_>,
    person_id: &str,
    stream: &str,
) -> Result<i64, StoreError> {
    let row = tx
        .query_opt(
            "SELECT last_message_id
             FROM memory.inner_deriver_cursors
             WHERE person_id = $1 AND stream = $2",
            &[&person_id, &stream],
        )
        .await?;
    Ok(row.map_or(0, |r| r.get(0)))
}

pub async fn list_rescan_message_ids(
    tx: &Transaction<'_>,
    person_id: &str,
    up_to_message_id: i64,
    after_message_id: i64,
    limit: i64,
) -> Result<Vec<i64>, StoreError> {
    let rows = tx
        .query(
            "SELECT DISTINCT source_message_id
             FROM memory.inner_deriver_jobs
             WHERE person_id = $1
               AND needs_rescan
               AND source_message_id <= $2
               AND source_message_id > $3
             ORDER BY source_message_id ASC
             LIMIT $4",
            &[&person_id, &up_to_message_id, &after_message_id, &limit],
        )
        .await?;
    Ok(rows.into_iter().map(|r| r.get(0)).collect())
}

pub async fn clear_rescan(
    tx: &Transaction<'_>,
    person_id: &str,
    message_id: i64,
    expected_revision: Option<&str>,
) -> Result<bool, StoreError> {
    let row = tx
        .query_one(
            "SELECT memory.clear_inner_deriver_rescan($1, $2, $3)",
            &[&person_id, &message_id, &expected_revision],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn advance_cursor(
    tx: &Transaction<'_>,
    person_id: &str,
    stream: &str,
    last_message_id: i64,
) -> Result<i64, StoreError> {
    let row = tx
        .query_one(
            "SELECT memory.advance_inner_deriver_cursor($1, $2, $3)",
            &[&person_id, &stream, &last_message_id],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn claim_next(
    tx: &Transaction<'_>,
    person_id: &str,
    now: DateTime<Utc>,
    lease_secs: i32,
) -> Result<Option<ClaimedJob>, StoreError> {
    let now_sys: SystemTime = now.into();
    let row = tx
        .query_opt(
            "SELECT job_id, episode_key, source_kind, source_message_id, source_revision,
                    source_goal_id, source_timer_key, event_kind, occurred_at, observed_on::text,
                    claim_token, activity_id, attempts, max_attempts
             FROM memory.claim_next_inner_deriver_job($1, $2, $3)",
            &[&person_id, &now_sys, &lease_secs],
        )
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let observed_raw: String = row.get(9);
    let observed_on = NaiveDate::parse_from_str(&observed_raw, "%Y-%m-%d")
        .expect("PostgreSQL date formats as YYYY-MM-DD");
    Ok(Some(ClaimedJob {
        job_id: row.get(0),
        episode_key: row.get(1),
        source: parse_source(row.get(2), row.get(3), row.get(4), row.get(5), row.get(6)),
        event_kind: DeriverEventKind::parse(row.get(7)),
        occurred_at: DateTime::<Utc>::from(row.get::<_, SystemTime>(8)),
        observed_on,
        claim_token: row.get(10),
        activity_id: row.get(11),
        attempts: row.get(12),
        max_attempts: row.get(13),
    }))
}

/// Parameters for committing one claimed appraisal job via [`complete`].
#[derive(Clone, Copy, Debug)]
pub struct CompleteJob<'a> {
    pub job_id: Uuid,
    pub claim_token: Uuid,
    pub expected_revision: Option<&'a str>,
    pub request_id: Option<Uuid>,
    pub note_id: Option<Uuid>,
    pub bond_entry_id: Option<Uuid>,
    pub now: DateTime<Utc>,
}

pub async fn complete(tx: &Transaction<'_>, input: &CompleteJob<'_>) -> Result<bool, StoreError> {
    let now_sys: SystemTime = input.now.into();
    let row = tx
        .query_one(
            "SELECT memory.complete_inner_deriver_job($1, $2, $3, $4, $5, $6, $7)",
            &[
                &input.job_id,
                &input.claim_token,
                &input.expected_revision,
                &input.request_id,
                &input.note_id,
                &input.bond_entry_id,
                &now_sys,
            ],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn fail(
    tx: &Transaction<'_>,
    job_id: Uuid,
    claim_token: Uuid,
    request_id: Option<Uuid>,
    error: &str,
    retry_after_secs: i32,
    now: DateTime<Utc>,
) -> Result<Option<JobState>, StoreError> {
    let err = sanitize_error(error);
    let now_sys: SystemTime = now.into();
    let row = tx
        .query_one(
            "SELECT memory.fail_inner_deriver_job($1, $2, $3, $4, $5, $6)",
            &[
                &job_id,
                &claim_token,
                &request_id,
                &err,
                &retry_after_secs,
                &now_sys,
            ],
        )
        .await?;
    let state: Option<String> = row.get(0);
    Ok(state.as_deref().map(JobState::parse))
}

pub async fn withdraw_claimed(
    tx: &Transaction<'_>,
    job_id: Uuid,
    claim_token: Uuid,
    now: DateTime<Utc>,
) -> Result<bool, StoreError> {
    let now_sys: SystemTime = now.into();
    let row = tx
        .query_one(
            "SELECT memory.withdraw_inner_deriver_job($1, $2, $3)",
            &[&job_id, &claim_token, &now_sys],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn list_jobs_for_person(
    tx: &Transaction<'_>,
    person_id: &str,
) -> Result<Vec<DeriverJobRecord>, StoreError> {
    let rows = tx
        .query(
            "SELECT job_id, episode_key, source_kind, source_message_id, source_revision,
                    source_goal_id, source_timer_key, event_kind, state, attempts, max_attempts,
                    last_error, activity_id, last_request_id, created_note_id, created_bond_entry_id
             FROM memory.inner_deriver_jobs
             WHERE person_id = $1
             ORDER BY created_at ASC, job_id ASC",
            &[&person_id],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| DeriverJobRecord {
            job_id: row.get(0),
            episode_key: row.get(1),
            source: parse_source(row.get(2), row.get(3), row.get(4), row.get(5), row.get(6)),
            event_kind: DeriverEventKind::parse(row.get(7)),
            state: JobState::parse(row.get(8)),
            attempts: row.get(9),
            max_attempts: row.get(10),
            last_error: row.get(11),
            activity_id: row.get(12),
            last_request_id: row.get(13),
            created_note_id: row.get(14),
            created_bond_entry_id: row.get(15),
        })
        .collect())
}

pub async fn schedule_timer(tx: &Transaction<'_>, input: &NewTimer) -> Result<Uuid, StoreError> {
    let due_at: SystemTime = input.due_at.into();
    let key = input.key.trim();
    debug_assert!(key.chars().count() <= MAX_SOURCE_KEY_CHARS);
    let row = tx
        .query_one(
            "SELECT memory.schedule_inner_deriver_timer($1, $2, $3, $4, $5, $6)",
            &[
                &input.person_id,
                &input.kind.as_str(),
                &key,
                &input.source_message_id,
                &input.source_revision,
                &due_at,
            ],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn cancel_timer(
    tx: &Transaction<'_>,
    person_id: &str,
    timer_key: &str,
    now: DateTime<Utc>,
) -> Result<bool, StoreError> {
    let now_sys: SystemTime = now.into();
    let row = tx
        .query_one(
            "SELECT memory.cancel_inner_deriver_timer($1, $2, $3)",
            &[&person_id, &timer_key, &now_sys],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn cancel_timers_by_kind(
    tx: &Transaction<'_>,
    person_id: &str,
    kind: TimerKind,
    now: DateTime<Utc>,
) -> Result<i32, StoreError> {
    let now_sys: SystemTime = now.into();
    let row = tx
        .query_one(
            "SELECT memory.cancel_inner_deriver_timers_by_kind($1, $2, $3)",
            &[&person_id, &kind.as_str(), &now_sys],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn fire_due_timers(
    tx: &Transaction<'_>,
    person_id: &str,
    now: DateTime<Utc>,
) -> Result<Vec<FiredTimer>, StoreError> {
    let now_sys: SystemTime = now.into();
    let rows = tx
        .query(
            "SELECT timer_id, timer_kind, timer_key, source_message_id, source_revision, due_at
             FROM memory.fire_due_inner_deriver_timers($1, $2)",
            &[&person_id, &now_sys],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| FiredTimer {
            timer_id: row.get(0),
            kind: TimerKind::parse(row.get(1)),
            key: row.get(2),
            source_message_id: row.get(3),
            source_revision: row.get(4),
            due_at: DateTime::<Utc>::from(row.get::<_, SystemTime>(5)),
        })
        .collect())
}

/// Whether a timer with this key was ever scheduled, so that a fired one is not set again.
pub async fn timer_known(
    tx: &Transaction<'_>,
    person_id: &str,
    timer_key: &str,
) -> Result<bool, StoreError> {
    let row = tx
        .query_one(
            "SELECT EXISTS (SELECT FROM memory.inner_deriver_timers WHERE person_id = $1 AND timer_key = $2)",
            &[&person_id, &timer_key],
        )
        .await?;
    Ok(row.get(0))
}

/// The earliest time after `after` at which a queued or expired job or a scheduled timer comes due. What was already due
/// waits for a cause other than time, such as a model.
pub async fn next_due_at(
    tx: &Transaction<'_>,
    person_id: &str,
    after: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, StoreError> {
    let after: SystemTime = after.into();
    let row = tx
        .query_one(
            "SELECT min(due) FROM (
                 SELECT CASE WHEN state = 'claimed' THEN claim_expires_at ELSE due_at END
                 FROM memory.inner_deriver_jobs
                 WHERE person_id = $1
                   AND ((state = 'queued' AND attempts < max_attempts) OR state = 'claimed')
                 UNION ALL
                 SELECT due_at FROM memory.inner_deriver_timers
                 WHERE person_id = $1 AND state = 'scheduled'
             ) AS waiting(due)
             WHERE due > $2",
            &[&person_id, &after],
        )
        .await?;
    let ts: Option<SystemTime> = row.get(0);
    Ok(ts.map(DateTime::<Utc>::from))
}

pub async fn withdraw_for_correction(
    tx: &Transaction<'_>,
    person_id: &str,
    message_id: i64,
    at: DateTime<Utc>,
) -> Result<InnerWithdrawResult, StoreError> {
    let at_sys: SystemTime = at.into();
    let row = tx
        .query_one(
            "SELECT visible, withdrawn_notes, withdrawn_jobs, cancelled_timers
             FROM memory.withdraw_inner_for_correction($1, $2, $3)",
            &[&person_id, &message_id, &at_sys],
        )
        .await?;
    Ok(InnerWithdrawResult {
        visible: row.get(0),
        withdrawn_notes: row.get(1),
        withdrawn_jobs: row.get(2),
        cancelled_timers: row.get(3),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_error_strips_controls_and_caps_length() {
        assert_eq!(sanitize_error("  bad\noutput\t"), "bad output");
        assert_eq!(sanitize_error("   \n\t "), "appraisal failed");
        let long = "x".repeat(MAX_ERROR_CHARS + 50);
        assert_eq!(sanitize_error(&long).chars().count(), MAX_ERROR_CHARS);
    }
}
