//! Routines (on/off schedules and core jobs), structured monitors, one-time follow-ups, and their fires.

use std::collections::HashMap;
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::builtin::{self, BuiltinCheck};
use super::cron::{MAX_ROUTINES, MINUTES, RoutineError, checked_slot, next_slot};
use super::{Outcome, RoutineId, event, exec, exec_hit, lock, query_col, query_map};
use crate::goals;
use crate::outgoing::{self, NewOutgoing, OutgoingError};
use crate::permissions::{decision, redact};
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk;

const COUNT: &str = "SELECT count(*) FROM public.routines
    WHERE keeper = $1 AND state IN ('on', 'off', 'watching', 'waiting') AND job IS NULL";
const RECENT: &str = "SELECT EXISTS(SELECT FROM public.fires WHERE routine_id = $1 AND (fired_at > $2 OR dispatch = 'checking'))";

const STORED: &str = "SELECT kind, cron, zone, prompt, state, check_script,
        monitor_reason, monitor_measure, monitor_direction, monitor_threshold, monitor_unit,
        monitor_deadline, follow_up_target_kind, follow_up_target_id, next_due, routine_revision,
        routine_id, occurrence_key, volunteered, promised_report_at, promised_reported_at, stop_condition
    FROM public.routines
    WHERE keeper = $1 AND name = $2 AND state <> 'removed'";
const STORED_BY_OCCURRENCE: &str = "SELECT routine_id, kind
    FROM public.routines
    WHERE keeper = $1 AND occurrence_key = $2 AND state <> 'removed'";
/// Existing active rows keep their id and conversation; removed rows free their name for reuse.
const SET: &str = "INSERT INTO public.routines AS s
        (routine_id, keeper, conversation_id, name, kind, cron, zone, prompt, state, next_due, check_script,
         monitor_reason, monitor_measure, monitor_direction, monitor_threshold, monitor_unit, monitor_deadline,
         follow_up_target_kind, follow_up_target_id, occurrence_key, volunteered, promised_report_at, stop_condition)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23)
    ON CONFLICT (keeper, name) WHERE state <> 'removed' DO UPDATE SET
        cron = excluded.cron,
        zone = excluded.zone,
        routine_revision = s.routine_revision + 1,
        check_script = excluded.check_script,
        prompt = excluded.prompt,
        state = excluded.state,
        next_due = excluded.next_due,
        monitor_reason = excluded.monitor_reason,
        monitor_measure = excluded.monitor_measure,
        monitor_direction = excluded.monitor_direction,
        monitor_threshold = excluded.monitor_threshold,
        monitor_unit = excluded.monitor_unit,
        monitor_deadline = excluded.monitor_deadline,
        follow_up_target_kind = excluded.follow_up_target_kind,
        follow_up_target_id = excluded.follow_up_target_id,
        occurrence_key = coalesce(s.occurrence_key, excluded.occurrence_key),
        volunteered = excluded.volunteered,
        promised_report_at = excluded.promised_report_at,
        stop_condition = excluded.stop_condition,
        state_at = CASE WHEN s.state = excluded.state THEN s.state_at ELSE now() END
    RETURNING routine_id, routine_revision";
const DUE: &str = "SELECT routine_id, keeper, conversation_id, kind, cron, zone, prompt, next_due,
        check_script, routine_revision,
        monitor_reason, monitor_measure, monitor_direction, monitor_threshold, monitor_unit, monitor_deadline,
        follow_up_target_kind, follow_up_target_id, name,
        promised_report_at, promised_reported_at, stop_condition, state
    FROM public.routines
    WHERE job IS NULL
      AND (
          (kind = 'routine' AND state = 'on' AND (
              next_due <= $1
              OR (promised_report_at IS NOT NULL AND promised_reported_at IS NULL AND promised_report_at <= $1)
          ))
          OR (kind = 'monitor' AND (
              (state = 'watching' AND monitor_deadline > $1 AND next_due <= $1)
              OR (
                  (state IN ('watching', 'crossed') OR (state = 'ended' AND end_reason = 'deadline_expired'))
                  AND promised_report_at IS NOT NULL AND promised_reported_at IS NULL AND promised_report_at <= $1
              )
          ))
          OR (kind = 'follow_up' AND state = 'waiting' AND next_due <= $1)
      )
    ORDER BY least(next_due, coalesce(promised_report_at, next_due)), routine_id";
const JOBS_DUE: &str = "SELECT routine_id, job, cron, zone, next_due
    FROM public.routines WHERE job IS NOT NULL AND state = 'on' AND next_due <= $1 ORDER BY next_due, routine_id";
const ADVANCE: &str = "UPDATE public.routines SET next_due = $3
    WHERE routine_id = $1 AND state = 'on' AND next_due = $2";
const EXPIRE_MONITORS: &str = "UPDATE public.routines
    SET state = 'ended', state_at = now(), routine_revision = routine_revision + 1,
        end_reason = 'deadline_expired', ended_at = now(), external_wait_reason = NULL
    WHERE kind = 'monitor' AND state = 'watching' AND monitor_deadline <= $1
    RETURNING routine_id";
const CLAIM: &str = "UPDATE public.routines SET next_due = $3
    WHERE routine_id = $1 AND next_due = $2 AND routine_revision = $4
      AND (
          (kind = 'routine' AND state = 'on')
          OR (kind = 'monitor' AND state = 'watching' AND monitor_deadline > $5)
      )";
const CLAIM_PROMISED_ONLY: &str = "UPDATE public.routines
    SET promised_reported_at = promised_report_at
    WHERE routine_id = $1 AND routine_revision = $2
      AND promised_report_at IS NOT NULL AND promised_reported_at IS NULL
      AND promised_report_at <= $3
      AND (
          (kind = 'routine' AND state = 'on')
          OR (kind = 'monitor' AND (
              state IN ('watching', 'crossed')
              OR (state = 'ended' AND end_reason = 'deadline_expired')
          ))
      )";
const CLAIM_WITH_PROMISED: &str = "UPDATE public.routines
    SET next_due = $3,
        promised_reported_at = promised_report_at
    WHERE routine_id = $1 AND next_due = $2 AND routine_revision = $4
      AND promised_report_at IS NOT NULL AND promised_reported_at IS NULL
      AND promised_report_at <= $5
      AND (
          (kind = 'routine' AND state = 'on')
          OR (kind = 'monitor' AND state = 'watching' AND monitor_deadline > $5)
      )";
const CLAIM_FOLLOW_UP: &str = "UPDATE public.routines
    SET state = 'fired', state_at = now(), routine_revision = routine_revision + 1,
        follow_up_decision = 'fired', external_wait_reason = NULL
    WHERE routine_id = $1 AND kind = 'follow_up' AND state = 'waiting' AND routine_revision = $2
    RETURNING routine_revision";
const DROP_FOLLOW_UP: &str = "UPDATE public.routines
    SET state = 'dropped', state_at = now(), routine_revision = routine_revision + 1,
        follow_up_decision = 'target_closed', follow_up_target_closed_at = $3,
        end_reason = 'target_closed', external_wait_reason = NULL
    WHERE routine_id = $1 AND kind = 'follow_up' AND state = 'waiting' AND routine_revision = $2";
const PAUSE: &str = "UPDATE public.routines SET state = 'off', routine_revision = routine_revision + 1, state_at = now()
    WHERE routine_id = $1 AND keeper = $2 AND kind = 'routine' AND state = 'on'";
const RESUME_SCHEDULE: &str = "SELECT cron, zone FROM public.routines
    WHERE routine_id = $1 AND keeper = $2 AND kind = 'routine' AND state = 'off'";
const RESUME: &str = "UPDATE public.routines SET state = 'on', routine_revision = routine_revision + 1, state_at = now(), next_due = $3
    WHERE routine_id = $1 AND keeper = $2 AND kind = 'routine' AND state = 'off'";
const REMOVE: &str = "UPDATE public.routines
    SET state = 'removed', routine_revision = routine_revision + 1, state_at = now(),
        external_wait_reason = NULL
    WHERE routine_id = $1 AND keeper = $2 AND state <> 'removed'
    RETURNING kind, follow_up_target_kind, routine_revision";
const RECORD_EXTERNAL_WAIT: &str = "UPDATE public.routines
    SET external_wait_reason = $3
    WHERE routine_id = $1 AND keeper = $2 AND state IN ('on', 'watching', 'waiting')
    RETURNING next_due";
const ID_BY_NAME: &str = "SELECT routine_id FROM public.routines
    WHERE keeper = $1 AND name = $2 AND state <> 'removed'";
const END_CHECK_LOOKUP: &str = "SELECT kind, state, conversation_id, name, stop_condition,
        follow_up_target_kind, routine_revision
    FROM public.routines
    WHERE routine_id = $1 AND keeper = $2 AND state <> 'removed'
    FOR UPDATE";
const END_CHECK: &str = "UPDATE public.routines
    SET state = 'ended', state_at = now(), routine_revision = routine_revision + 1,
        external_wait_reason = NULL, end_reason = $3, end_evidence = $4,
        end_alternatives = $5, end_report_uid = $6, ended_at = now()
    WHERE routine_id = $1 AND keeper = $2 AND state IN ('on', 'off', 'watching', 'waiting')";
const RESCHEDULE_FOLLOW_UP: &str = "UPDATE public.routines
    SET next_due = $2,
        zone = $3,
        prompt = coalesce($4, prompt),
        routine_revision = routine_revision + 1
    WHERE routine_id = $1 AND kind = 'follow_up' AND state = 'waiting'
    RETURNING keeper, name, prompt, routine_revision, follow_up_target_kind";
const FOLLOW_UP_BY_ID: &str =
    "SELECT routine_id, state, next_due, zone, routine_revision, follow_up_decision, prompt
    FROM public.routines
    WHERE routine_id = $1 AND kind = 'follow_up'";
const FOLLOW_UPS_BY_IDS: &str =
    "SELECT routine_id, state, next_due, zone, routine_revision, follow_up_decision, prompt
    FROM public.routines
    WHERE routine_id = ANY($1::uuid[]) AND kind = 'follow_up'";
const CANCEL_WAITING_FOLLOW_UP: &str = "UPDATE public.routines
    SET state = 'removed', routine_revision = routine_revision + 1, state_at = now(),
        external_wait_reason = NULL
    WHERE routine_id = $1 AND kind = 'follow_up' AND state = 'waiting'
    RETURNING follow_up_target_kind, routine_revision";
const FOLLOW_UP_GATE: &str = "SELECT r.state, r.follow_up_decision, r.routine_revision,
        EXISTS (
            SELECT 1 FROM public.fires f
            WHERE f.routine_id = r.routine_id
              AND f.routine_revision = $2::bigint + 1
              AND f.dispatch IS NOT NULL
        )
    FROM public.routines r
    WHERE r.routine_id = $1 AND r.kind = 'follow_up'";
const RUN: &str = "WITH live AS (
        SELECT routine_id, conversation_id, kind, prompt, routine_revision, name, zone,
               monitor_reason, monitor_measure, monitor_direction, monitor_threshold, monitor_unit, monitor_deadline,
               stop_condition
        FROM public.routines
        WHERE routine_id = $1 AND keeper = $2
          AND (
              (kind = 'routine' AND state IN ('on', 'off'))
              OR (kind = 'monitor' AND state = 'watching' AND monitor_deadline > $3::timestamptz)
          )),
    fired AS (
        INSERT INTO public.fires (routine_id, slot, missed, turn_id, dispatch, routine_revision)
        SELECT routine_id, $3::timestamptz, 0, $4::uuid,
               CASE WHEN kind = 'monitor' THEN 'queued' END,
               CASE WHEN kind = 'monitor' THEN routine_revision END
        FROM live)
    SELECT conversation_id, kind, prompt,
           monitor_reason, monitor_measure, monitor_direction, monitor_threshold, monitor_unit, monitor_deadline,
           name, zone, stop_condition
    FROM live";
const RUN_BUILTIN_LOOKUP: &str =
    "SELECT routine_id, conversation_id, name, zone, prompt, routine_revision, stop_condition
    FROM public.routines
    WHERE routine_id = $1 AND keeper = $2 AND kind = 'routine' AND state IN ('on', 'off')";
const RUN_BUILTIN_FIRE: &str = "INSERT INTO public.fires
    (routine_id, slot, missed, turn_id, fired_at, outcome, dispatch, routine_revision)
    VALUES ($1, $2, 0, NULL, $2, 'reported', 'reported', $3)";
const AUTOMATIONS: &str = "SELECT routine_id, name, kind, cron, zone, state,
        extract(epoch FROM next_due)::bigint, prompt, routine_revision,
        monitor_reason, monitor_measure, monitor_direction, monitor_threshold, monitor_unit,
        extract(epoch FROM monitor_deadline)::bigint,
        extract(epoch FROM monitor_crossed_at)::bigint, monitor_crossed_value,
        follow_up_target_kind, follow_up_target_id, follow_up_decision,
        occurrence_key, volunteered,
        extract(epoch FROM promised_report_at)::bigint,
        extract(epoch FROM promised_reported_at)::bigint,
        stop_condition, external_wait_reason, end_reason, end_evidence,
        end_alternatives, end_report_uid,
        extract(epoch FROM ended_at)::bigint
    FROM public.routines
    WHERE keeper = $1 AND state <> 'removed' AND ($2::uuid IS NULL OR routine_id = $2)
    ORDER BY name, routine_id";
const AUTOMATION_FIRES: &str =
    "SELECT routine_id, extract(epoch FROM slot)::bigint, missed, turn_id,
        extract(epoch FROM fired_at)::bigint, outcome, reason,
        extract(epoch FROM gap_from)::bigint, extract(epoch FROM gap_to)::bigint,
        reading_value, reading_crossed
    FROM (SELECT *, row_number() OVER (PARTITION BY routine_id ORDER BY slot DESC) AS n
          FROM public.fires WHERE routine_id = ANY($1)) AS ranked
    WHERE n <= 10 ORDER BY routine_id, n";
const CANCEL: &str = "UPDATE public.fires SET dispatch = 'cancelled'
    WHERE routine_id = $1 AND dispatch = 'checking'";
const READING_LOOKUP: &str = "SELECT r.routine_id, r.name, r.conversation_id, r.state,
        r.monitor_reason, r.monitor_measure, r.monitor_direction, r.monitor_threshold, r.monitor_unit, r.monitor_deadline,
        f.slot, f.reading_value, f.outcome, r.routine_revision, f.routine_revision
    FROM public.fires f
    JOIN public.routines r USING (routine_id)
    WHERE f.turn_id = $1 AND r.keeper = $2 AND r.conversation_id = $3 AND r.kind = 'monitor'
    FOR UPDATE OF f, r";
const UNDO_LOOKUP: &str =
    "SELECT kind, state FROM public.routines WHERE routine_id = $1 AND keeper = $2 FOR UPDATE";
const END_ONE_MONITOR: &str = "UPDATE public.routines
    SET state = 'ended', state_at = now(), routine_revision = routine_revision + 1,
        end_reason = 'user_stopped', ended_at = now(), external_wait_reason = NULL
    WHERE routine_id = $1 AND kind = 'monitor' AND state = 'watching'";
const EXPIRE_ONE_MONITOR: &str = "UPDATE public.routines
    SET state = 'ended', state_at = now(), routine_revision = routine_revision + 1,
        end_reason = 'deadline_expired', ended_at = now(), external_wait_reason = NULL
    WHERE routine_id = $1 AND kind = 'monitor' AND state = 'watching'";
const CROSS_MONITOR: &str = "UPDATE public.routines
    SET state = 'crossed', state_at = now(), routine_revision = routine_revision + 1,
        monitor_crossed_at = $2, monitor_crossed_value = $3, external_wait_reason = NULL
    WHERE routine_id = $1 AND kind = 'monitor' AND state = 'watching' AND monitor_deadline > $2";
const SET_READING_QUIET: &str = "UPDATE public.fires
    SET reading_value = $3, reading_crossed = false, reading_note = $4, quiet = true
    WHERE routine_id = $1 AND slot = $2 AND reading_value IS NULL";
const SET_READING_CROSSED: &str = "UPDATE public.fires
    SET reading_value = $3, reading_crossed = true, reading_note = $4
    WHERE routine_id = $1 AND slot = $2 AND reading_value IS NULL";
const SET_READING_ONLY: &str = "UPDATE public.fires
    SET reading_value = $3, reading_crossed = $4, reading_note = $5
    WHERE routine_id = $1 AND slot = $2 AND reading_value IS NULL";
const FAIL_READING: &str = "UPDATE public.fires
    SET outcome = 'failed', reason = $3
    WHERE routine_id = $1 AND slot = $2 AND outcome IS NULL AND reading_value IS NULL";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoutineKind {
    Routine,
    Monitor,
    FollowUp,
}

impl RoutineKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Routine => "routine",
            Self::Monitor => "monitor",
            Self::FollowUp => "follow_up",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "routine" => Some(Self::Routine),
            "monitor" => Some(Self::Monitor),
            "follow_up" => Some(Self::FollowUp),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Above,
    Below,
    AtLeast,
    AtMost,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Above => "above",
            Self::Below => "below",
            Self::AtLeast => "at_least",
            Self::AtMost => "at_most",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "above" => Some(Self::Above),
            "below" => Some(Self::Below),
            "at_least" => Some(Self::AtLeast),
            "at_most" => Some(Self::AtMost),
            _ => None,
        }
    }

    pub fn crossed(self, value: f64, threshold: f64) -> bool {
        match self {
            Self::Above => value > threshold,
            Self::Below => value < threshold,
            Self::AtLeast => value >= threshold,
            Self::AtMost => value <= threshold,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Goal,
    Todo,
    Task,
}

impl TargetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Goal => "goal",
            Self::Todo => "todo",
            Self::Task => "task",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "goal" => Some(Self::Goal),
            "todo" => Some(Self::Todo),
            "task" => Some(Self::Task),
            _ => None,
        }
    }
}

/// Outgoing `once_key` for one scheduled version of a follow-up (`follow_up:<id>:<version>`).
pub fn follow_up_once_key(id: Uuid, version: i64) -> String {
    format!("follow_up:{id}:{version}")
}

/// Parses a scheduled follow-up outgoing `once_key` (`follow_up:<id>:<version>`).
pub fn parse_follow_up_once_key(once_key: &str) -> Option<(RoutineId, i64)> {
    let rest = once_key.strip_prefix("follow_up:")?;
    let (id, version) = rest.split_once(':')?;
    Some((RoutineId(Uuid::parse_str(id).ok()?), version.parse().ok()?))
}

/// Dispatch eligibility of a pre-created outgoing row for a scheduled follow-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowUpGate {
    /// The scheduler atomically decided to fire this exact version.
    Allow,
    /// The scheduler has not yet decided whether this version fires or drops.
    Wait,
    /// This version was cancelled, dropped because its target closed, or superseded.
    Drop,
}

/// Current state and version of a one-time follow-up reminder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowUpInfo {
    pub id: RoutineId,
    pub state: String,
    pub next_due: Option<DateTime<Utc>>,
    pub zone: String,
    pub version: i64,
    pub decision: Option<String>,
    pub prompt: String,
}

/// Distinct terminal reason recorded on `public.routines.end_reason` (lina#2215).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    UserStopped,
    Fulfilled,
    Unattainable,
    StopConditionMet,
    TargetClosed,
    DeadlineExpired,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserStopped => "user_stopped",
            Self::Fulfilled => "fulfilled",
            Self::Unattainable => "unattainable",
            Self::StopConditionMet => "stop_condition_met",
            Self::TargetClosed => "target_closed",
            Self::DeadlineExpired => "deadline_expired",
        }
    }
}

/// Request to terminate an active routine, monitor, or follow-up with an explicit reason.
#[derive(Clone, Debug)]
pub enum EndRequest<'a> {
    UserStop {
        note: Option<&'a str>,
    },
    Fulfilled {
        evidence: Option<&'a str>,
    },
    Unattainable {
        evidence: &'a str,
        alternatives: &'a [&'a str],
    },
    StopConditionMet {
        evidence: &'a str,
    },
}

/// Result of [`end_check`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndOutcome {
    Ended {
        reason: EndReason,
        report_uid: Option<String>,
    },
    AlreadyEnded,
    NotFound,
}

#[derive(Clone, Debug, Default)]
pub struct RoutineChange<'a> {
    pub kind: Option<RoutineKind>,
    pub cron: Option<&'a str>,
    pub zone: Option<&'a str>,
    pub prompt: Option<&'a str>,
    pub check_script: Option<&'a str>,
    pub builtin_check: Option<Option<BuiltinCheck>>,
    pub condition: Option<&'a str>,
    pub on: Option<bool>,
    pub reason: Option<&'a str>,
    pub measure: Option<&'a str>,
    pub direction: Option<Direction>,
    pub threshold: Option<f64>,
    pub unit: Option<&'a str>,
    pub deadline: Option<DateTime<Utc>>,
    pub at: Option<DateTime<Utc>>,
    pub target_kind: Option<TargetKind>,
    pub target_id: Option<Uuid>,
    pub occurrence_key: Option<&'a str>,
    pub volunteered: Option<bool>,
    pub promised_report_at: Option<DateTime<Utc>>,
    pub stop_condition: Option<&'a str>,
}

#[derive(Clone, Debug)]
pub struct Due {
    pub routine: RoutineId,
    pub keeper: AgentId,
    pub conversation: Uuid,
    pub name: String,
    pub kind: RoutineKind,
    pub cron: Option<String>,
    pub zone: String,
    pub prompt: String,
    pub promised_prompt: String,
    pub check_script: Option<String>,
    pub builtin_check: Option<BuiltinCheck>,
    pub revision: i64,
    pub next_due: DateTime<Utc>,
    pub target_kind: Option<TargetKind>,
    pub target_id: Option<Uuid>,
    pub promised_report_at: Option<DateTime<Utc>>,
    pub promised_reported_at: Option<DateTime<Utc>>,
    pub monitor_deadline: Option<DateTime<Utc>>,
    pub stop_condition: Option<String>,
    pub state: String,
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
    pub gap_from: Option<DateTime<Utc>>,
    pub gap_to: Option<DateTime<Utc>>,
    pub next_due: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Pause,
    Resume,
    Remove,
}

pub enum ManualRun {
    Turn(Uuid, String),
    Reported,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReadingOutcome {
    Crossed {
        value: f64,
        threshold: f64,
        card_written: bool,
    },
    NotCrossed {
        value: f64,
        threshold: f64,
    },
    AlreadyCrossed,
    AlreadyRecorded,
    AlreadyFailed,
    FailedRead {
        reason: String,
    },
    NoEvidence,
    Ended,
    Superseded,
    InvalidValue,
    NotMonitor,
}

#[derive(Clone, Debug, Serialize)]
pub struct Fired {
    pub slot: i64,
    pub missed: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gap_from: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gap_to: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<Uuid>,
    pub at: i64,
    #[serde(flatten)]
    pub outcome: Option<Outcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reading: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crossed: Option<bool>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crossed_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crossed_value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occurrence_key: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub volunteered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promised_report_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promised_reported_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_condition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_wait_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_evidence: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_alternatives: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_report_uid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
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

pub(super) fn format_number(value: f64) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        value.to_string()
    }
}

fn monitor_condition(measure: &str, direction: Direction, threshold: f64, unit: &str) -> String {
    format!(
        "{measure} {} {} {unit}",
        direction.as_str(),
        format_number(threshold)
    )
}

pub(super) struct MonitorSpec<'a> {
    pub(super) reason: &'a str,
    pub(super) measure: &'a str,
    pub(super) direction: Direction,
    pub(super) threshold: f64,
    pub(super) unit: &'a str,
    pub(super) deadline: DateTime<Utc>,
}

pub(super) fn monitor_instruction(spec: MonitorSpec<'_>, action: &str) -> String {
    let condition = monitor_condition(spec.measure, spec.direction, spec.threshold, spec.unit);
    format!(
        "Monitor check for: {}\nCondition: {condition}\nDeadline: {}\nRead the current value with your tools, then call monitor_report_reading with the numeric value (and an optional short note). If you cannot obtain a verified reading, call routine_report_failure instead and do not perform the action below. Only if monitor_report_reading returns crossed: true (and not already_crossed):\n{action}",
        spec.reason,
        spec.deadline.to_rfc3339()
    )
}

pub(super) fn instruction(prompt: &str) -> String {
    let (_, without_builtin) = builtin::split(prompt);
    let RoutinePrompt {
        public_condition,
        private_action: action,
    } = split_monitor(without_builtin);
    match public_condition {
        Some(condition) => format!(
            "Check this condition: {condition}\nIf false, call routine_no_update. If the check fails, call routine_report_failure. Only if true:\n{action}"
        ),
        None => action.to_owned(),
    }
}

fn append_stop_condition(prompt: String, name: &str, stop_condition: Option<&str>) -> String {
    match stop_condition {
        Some(cond) => {
            let quoted_name = serde_json::to_string(name).unwrap_or_else(|_| format!("{name:?}"));
            format!(
                "{prompt}\nStop condition: {cond}\nIf this stop condition is met, call routine_set with name={quoted_name}, end_reason=\"stop_condition_met\", and end_evidence explaining what satisfied it."
            )
        }
        None => prompt,
    }
}

pub(super) fn instruction_for(
    kind: RoutineKind,
    name: &str,
    prompt: &str,
    monitor: Option<MonitorSpec<'_>>,
    stop_condition: Option<&str>,
) -> String {
    match (kind, monitor) {
        (RoutineKind::Monitor, Some(spec)) => monitor_instruction(spec, prompt),
        (RoutineKind::FollowUp, _) => prompt.to_owned(),
        (RoutineKind::Routine, _) => {
            append_stop_condition(instruction(prompt), name, stop_condition)
        }
        _ => instruction(prompt),
    }
}

fn promised_instruction_for(
    kind: RoutineKind,
    name: &str,
    promised_at: Option<DateTime<Utc>>,
    prompt: &str,
    monitor: Option<&MonitorSpec<'_>>,
    stop_condition: Option<&str>,
) -> String {
    let at = promised_at
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_else(|| "scheduled time".to_owned());
    match (kind, monitor) {
        (RoutineKind::Monitor, Some(spec)) => {
            let condition =
                monitor_condition(spec.measure, spec.direction, spec.threshold, spec.unit);
            format!(
                "Promised report due at {at} for '{name}'.\nMonitor check for: {}\nCondition: {condition}\nDeadline: {}\nRead the current value with your tools, then call monitor_report_reading with the numeric value (and an optional short note). If you cannot obtain a verified reading, call routine_report_failure and still report the failure instead of performing the action below. Report the current status visibly in this conversation even if the threshold was not crossed or already crossed; do not call routine_no_update. Only if monitor_report_reading returns crossed: true (and not already_crossed):\n{prompt}",
                spec.reason,
                spec.deadline.to_rfc3339()
            )
        }
        (RoutineKind::FollowUp, _) => prompt.to_owned(),
        _ => {
            let (_, without_builtin) = builtin::split(prompt);
            let RoutinePrompt {
                public_condition,
                private_action: action,
            } = split_monitor(without_builtin);
            let base = match public_condition {
                Some(condition) => format!(
                    "Promised report due at {at} for '{name}'.\nCheck this condition: {condition}\nReport the current status visibly in this conversation even if the condition is false or nothing changed; do not call routine_no_update. If the check fails, call routine_report_failure and still report the failure. Only if true:\n{action}"
                ),
                None => format!(
                    "Promised report due at {at} for '{name}'.\nReport the current status visibly in this conversation even if nothing changed; do not call routine_no_update.\n{action}"
                ),
            };
            append_stop_condition(base, name, stop_condition)
        }
    }
}

fn has_monitor_fields(change: &RoutineChange<'_>) -> bool {
    change.reason.is_some()
        || change.measure.is_some()
        || change.direction.is_some()
        || change.threshold.is_some()
        || change.unit.is_some()
        || change.deadline.is_some()
}

fn has_follow_up_fields(change: &RoutineChange<'_>) -> bool {
    change.at.is_some() || change.target_kind.is_some() || change.target_id.is_some()
}

fn clean_single_line(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.contains(['\r', '\n']) || redact::stored(trimmed) != trimmed {
        return None;
    }
    Some(trimmed.to_owned())
}

fn format_follow_up_time(due: DateTime<Utc>, zone: &str) -> String {
    match zone.parse::<Tz>() {
        Ok(tz) => format!("{} {zone}", due.with_timezone(&tz).to_rfc3339()),
        Err(_) => format!("{} {zone}", due.to_rfc3339()),
    }
}

fn resolve_promised_report_at(
    stored: Option<&tokio_postgres::Row>,
    given: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, RoutineError> {
    let prev = stored
        .and_then(|r| r.get::<_, Option<SystemTime>>(19))
        .map(DateTime::<Utc>::from);
    let reported = stored.and_then(|r| r.get::<_, Option<SystemTime>>(20));
    match given {
        None => Ok(prev),
        Some(at) if reported.is_some() => {
            if prev == Some(at) {
                Ok(prev)
            } else {
                Err(RoutineError::Closed)
            }
        }
        Some(at) if at <= now => Err(RoutineError::PastTime),
        Some(at) => Ok(Some(at)),
    }
}

fn resolve_stop_condition(
    stored: Option<&tokio_postgres::Row>,
    given: Option<&str>,
) -> Result<Option<String>, RoutineError> {
    match given {
        None => Ok(stored.and_then(|r| r.get::<_, Option<String>>(21))),
        Some(raw) if raw.trim().is_empty() => Ok(None),
        Some(raw) => clean_single_line(raw)
            .map(Some)
            .ok_or(RoutineError::Condition),
    }
}

fn clean_occurrence_key(raw: &str) -> Result<String, RoutineError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(['\r', '\n']) {
        return Err(RoutineError::Condition);
    }
    if redact::stored(trimmed) != trimmed {
        return Err(RoutineError::Secret);
    }
    Ok(trimmed.to_owned())
}

/// Returns whether `turn_id` was opened by a scheduled routine fire.
pub(crate) async fn is_routine_turn(
    tx: &Transaction<'_>,
    turn_id: Uuid,
) -> Result<bool, StoreError> {
    let row = tx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM public.fires WHERE turn_id = $1)",
            &[&turn_id],
        )
        .await?;
    Ok(row.get(0))
}

/// Creates or updates a routine, structured monitor, or one-time follow-up.
/// Always computes `next_due` from `now` so resumed routines skip missed slots.
/// When `occurrence_key` matches an existing non-removed entry for `keeper`, returns that entry's
/// ID without creating a duplicate or resetting its schedule.
pub async fn routine_set(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    conv: Uuid,
    name: &str,
    change: RoutineChange<'_>,
    now: DateTime<Utc>,
) -> Result<Result<RoutineId, RoutineError>, StoreError> {
    if name.trim().is_empty() {
        return Ok(Err(RoutineError::Name));
    }
    lock(tx).await?;
    let occurrence_key = match change.occurrence_key {
        Some(raw) => match clean_occurrence_key(raw) {
            Ok(key) => Some(key),
            Err(err) => return Ok(Err(err)),
        },
        None => None,
    };
    let stored = tx.query_opt(STORED, &[&keeper.as_str(), &name]).await?;
    let stored_id = stored.as_ref().map(|r| r.get::<_, Uuid>(16));
    let stored_occ = stored.as_ref().and_then(|r| r.get::<_, Option<String>>(17));
    if let Some(ref key) = occurrence_key {
        if let Some(existing) = tx
            .query_opt(STORED_BY_OCCURRENCE, &[&keeper.as_str(), key])
            .await?
        {
            let existing_id: Uuid = existing.get(0);
            let existing_kind = RoutineKind::parse(existing.get::<_, &str>(1));
            if let Some(id) = stored_id
                && id != existing_id
            {
                return Ok(Err(RoutineError::OccurrenceConflict));
            }
            if let (Some(req_kind), Some(prev_kind)) = (change.kind, existing_kind)
                && req_kind != prev_kind
            {
                return Ok(Err(RoutineError::KindChange));
            }
            return Ok(Ok(RoutineId(existing_id)));
        }
        if let Some(ref prev_key) = stored_occ
            && prev_key != key
        {
            return Ok(Err(RoutineError::OccurrenceConflict));
        }
    }
    let stored_kind = stored
        .as_ref()
        .and_then(|r| RoutineKind::parse(r.get::<_, &str>(0)));
    let stored_state = stored.as_ref().map(|r| r.get::<_, String>(4));
    let stored_deadline = stored
        .as_ref()
        .and_then(|r| r.get::<_, Option<SystemTime>>(11))
        .map(DateTime::<Utc>::from);
    if matches!(
        stored_state.as_deref(),
        Some("crossed" | "ended" | "fired" | "dropped")
    ) || (stored_kind == Some(RoutineKind::Monitor)
        && stored_state.as_deref() == Some("watching")
        && stored_deadline.is_some_and(|dl| dl <= now))
    {
        return Ok(Err(RoutineError::Closed));
    }

    let requested_kind = match change.kind {
        Some(k) => k,
        None => {
            if has_monitor_fields(&change) {
                RoutineKind::Monitor
            } else if has_follow_up_fields(&change) {
                RoutineKind::FollowUp
            } else if let Some(k) = stored_kind {
                k
            } else {
                RoutineKind::Routine
            }
        }
    };
    if let Some(prev) = stored_kind
        && prev != requested_kind
    {
        return Ok(Err(RoutineError::KindChange));
    }
    if stored.is_none() && redact::stored(name) != name {
        return Ok(Err(RoutineError::Secret));
    }
    if stored.is_none() && query_col::<i64>(tx, COUNT, &[&keeper.as_str()]).await? >= MAX_ROUTINES {
        return Ok(Err(RoutineError::Full));
    }

    match requested_kind {
        RoutineKind::Routine => {
            set_routine(tx, keeper, conv, name, stored.as_ref(), change, now).await
        }
        RoutineKind::Monitor => {
            set_monitor(tx, keeper, conv, name, stored.as_ref(), change, now).await
        }
        RoutineKind::FollowUp => {
            set_follow_up(tx, keeper, conv, name, stored.as_ref(), change, now).await
        }
    }
}

async fn set_routine(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    conv: Uuid,
    name: &str,
    stored: Option<&tokio_postgres::Row>,
    change: RoutineChange<'_>,
    now: DateTime<Utc>,
) -> Result<Result<RoutineId, RoutineError>, StoreError> {
    if has_monitor_fields(&change) || has_follow_up_fields(&change) {
        return Ok(Err(RoutineError::KindChange));
    }
    let field = |given: Option<&str>, col: usize| {
        given
            .map(str::to_owned)
            .or_else(|| stored.and_then(|r| r.get::<_, Option<String>>(col)))
    };
    let script = match change.check_script {
        None => stored.and_then(|r| r.get::<_, Option<&str>>(5)),
        Some("") => None,
        Some(name) if super::script::valid(name) && redact::stored(name) == name => Some(name),
        Some(_) => return Ok(Err(RoutineError::CheckScript)),
    };
    let (prev_builtin, previous) = match stored {
        Some(row) => {
            let (b, rest) = builtin::split(row.get(3));
            (b, Some(split_monitor(rest)))
        }
        None => (None, None),
    };
    let active_builtin = match change.builtin_check {
        None => prev_builtin,
        Some(None) => None,
        Some(Some(ref spec)) => {
            if let Err(err) = spec.validate() {
                return Ok(Err(err));
            }
            Some(spec.clone())
        }
    };
    let (Some(cron), Some(zone)) = (field(change.cron, 1), field(change.zone, 2)) else {
        return Ok(Err(RoutineError::Incomplete));
    };
    let action_owned = change
        .prompt
        .map(str::to_owned)
        .or_else(|| {
            previous
                .as_ref()
                .map(|p| p.private_action)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| active_builtin.as_ref().map(|b| b.label().to_owned()));
    let Some(action) = action_owned else {
        return Ok(Err(RoutineError::Incomplete));
    };
    if action.starts_with(MONITOR) || action.starts_with(builtin::HEADER) {
        return Ok(Err(RoutineError::Condition));
    }
    let condition = change
        .condition
        .or_else(|| previous.and_then(|p| p.public_condition));
    let has_condition = condition.is_some_and(|text| !text.trim().is_empty());
    if active_builtin.is_some() && (script.is_some() || has_condition) {
        return Ok(Err(RoutineError::BuiltinCheckFields));
    }
    if let Some(ref check) = active_builtin
        && let Some((target_kind, target_id)) = check.target()
        && goals::follow_up::target_status(tx, keeper, target_kind.as_str(), target_id)
            .await?
            .is_none()
    {
        return Ok(Err(RoutineError::BuiltinCheckTarget));
    }
    let prompt = if let Some(ref check) = active_builtin {
        builtin::encode(check, &action)
    } else {
        match condition.map(str::trim) {
            Some(text) if !text.is_empty() => {
                if text.contains(['\r', '\n']) || redact::stored(text) != text {
                    return Ok(Err(RoutineError::Condition));
                }
                format!("{MONITOR}{text}\n{action}")
            }
            _ => action.clone(),
        }
    };
    let on = change
        .on
        .or_else(|| stored.map(|r| r.get::<_, &str>(4) == "on"))
        .unwrap_or(true);
    if change.prompt.is_some() && redact::stored(&action) != action {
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
    let state = if on { "on" } else { "off" };
    let volunteered = change
        .volunteered
        .or_else(|| stored.map(|r| r.get::<_, bool>(18)))
        .unwrap_or(false);
    let promised_report_at =
        match resolve_promised_report_at(stored, change.promised_report_at, now) {
            Ok(val) => val.map(SystemTime::from),
            Err(err) => return Ok(Err(err)),
        };
    let stop_condition = match resolve_stop_condition(stored, change.stop_condition) {
        Ok(val) => val,
        Err(err) => return Ok(Err(err)),
    };
    let occurrence_key = change
        .occurrence_key
        .map(|s| s.trim().to_owned())
        .or_else(|| stored.and_then(|r| r.get::<_, Option<String>>(17)));
    let id: Uuid = tx
        .query_one(
            SET,
            &[
                &Uuid::new_v4(),
                &keeper.as_str(),
                &conv,
                &name,
                &RoutineKind::Routine.as_str(),
                &Some(cron.as_str()),
                &zone,
                &prompt,
                &state,
                &SystemTime::from(next_due),
                &script,
                &None::<&str>,
                &None::<&str>,
                &None::<&str>,
                &None::<f64>,
                &None::<&str>,
                &None::<SystemTime>,
                &None::<&str>,
                &None::<Uuid>,
                &occurrence_key,
                &volunteered,
                &promised_report_at,
                &stop_condition,
            ],
        )
        .await?
        .get(0);
    if stored.is_some() {
        exec(tx, CANCEL, &[&id]).await?;
    } else {
        let mut evidence =
            serde_json::json!({"cron": cron, "zone": zone, "prompt": instruction(&prompt)});
        if let Some(name) = script {
            evidence["check_script"] = name.into();
        }
        if let Some(ref check) = active_builtin {
            evidence["builtin_check"] = serde_json::to_value(check).expect("check serializes");
        }
        decision::routine(tx, keeper, conv, name, id, evidence).await?;
    }
    event(tx, id).await?;
    Ok(Ok(RoutineId(id)))
}

async fn set_monitor(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    conv: Uuid,
    name: &str,
    stored: Option<&tokio_postgres::Row>,
    change: RoutineChange<'_>,
    now: DateTime<Utc>,
) -> Result<Result<RoutineId, RoutineError>, StoreError> {
    if has_follow_up_fields(&change) || change.builtin_check.is_some() {
        return Ok(Err(RoutineError::KindChange));
    }
    if change.stop_condition.is_some() {
        return Ok(Err(RoutineError::PromisedReportFields));
    }
    if change.condition.is_some() {
        return Ok(Err(RoutineError::Condition));
    }
    if change.on == Some(false) {
        return Ok(Err(RoutineError::State));
    }
    let script = match change.check_script {
        None => stored.and_then(|r| r.get::<_, Option<&str>>(5)),
        Some("") => None,
        Some(name) if super::script::valid(name) && redact::stored(name) == name => Some(name),
        Some(_) => return Ok(Err(RoutineError::CheckScript)),
    };
    let field_opt = |given: Option<&str>, col: usize| {
        given
            .map(str::to_owned)
            .or_else(|| stored.and_then(|r| r.get::<_, Option<String>>(col)))
    };
    let (Some(cron), Some(zone), Some(reason_raw), Some(measure_raw), Some(unit_raw)) = (
        field_opt(change.cron, 1),
        field_opt(change.zone, 2),
        field_opt(change.reason, 6),
        field_opt(change.measure, 7),
        field_opt(change.unit, 10),
    ) else {
        return Ok(Err(RoutineError::MonitorIncomplete));
    };
    let Some(direction) = change.direction.or_else(|| {
        stored
            .and_then(|r| r.get::<_, Option<&str>>(8))
            .and_then(Direction::parse)
    }) else {
        return Ok(Err(RoutineError::MonitorIncomplete));
    };
    let Some(threshold) = change
        .threshold
        .or_else(|| stored.and_then(|r| r.get::<_, Option<f64>>(9)))
    else {
        return Ok(Err(RoutineError::MonitorIncomplete));
    };
    if !threshold.is_finite() {
        return Ok(Err(RoutineError::InvalidThreshold));
    }
    let Some(deadline) = change.deadline.or_else(|| {
        stored
            .and_then(|r| r.get::<_, Option<SystemTime>>(11))
            .map(DateTime::<Utc>::from)
    }) else {
        return Ok(Err(RoutineError::MonitorIncomplete));
    };
    let (Some(reason), Some(measure), Some(unit)) = (
        clean_single_line(&reason_raw),
        clean_single_line(&measure_raw),
        clean_single_line(&unit_raw),
    ) else {
        return Ok(Err(RoutineError::Condition));
    };
    let action = change
        .prompt
        .map(str::to_owned)
        .or_else(|| stored.map(|r| r.get::<_, String>(3)))
        .unwrap_or_else(|| reason.clone());
    if action.starts_with(MONITOR) {
        return Ok(Err(RoutineError::Condition));
    }
    if change.prompt.is_some() && redact::stored(&action) != action {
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
    if deadline <= now || deadline <= next_due {
        return Ok(Err(RoutineError::InvalidDeadline));
    }
    let volunteered = change
        .volunteered
        .or_else(|| stored.map(|r| r.get::<_, bool>(18)))
        .unwrap_or(false);
    let promised_report_at =
        match resolve_promised_report_at(stored, change.promised_report_at, now) {
            Ok(val) => val.map(SystemTime::from),
            Err(err) => return Ok(Err(err)),
        };
    let occurrence_key = change
        .occurrence_key
        .map(|s| s.trim().to_owned())
        .or_else(|| stored.and_then(|r| r.get::<_, Option<String>>(17)));
    let id: Uuid = tx
        .query_one(
            SET,
            &[
                &Uuid::new_v4(),
                &keeper.as_str(),
                &conv,
                &name,
                &RoutineKind::Monitor.as_str(),
                &Some(cron.as_str()),
                &zone,
                &action,
                &"watching",
                &SystemTime::from(next_due),
                &script,
                &Some(reason.as_str()),
                &Some(measure.as_str()),
                &Some(direction.as_str()),
                &Some(threshold),
                &Some(unit.as_str()),
                &Some(SystemTime::from(deadline)),
                &None::<&str>,
                &None::<Uuid>,
                &occurrence_key,
                &volunteered,
                &promised_report_at,
                &None::<&str>,
            ],
        )
        .await?
        .get(0);
    if stored.is_some() {
        exec(tx, CANCEL, &[&id]).await?;
    } else {
        let mut evidence = serde_json::json!({
            "kind": "monitor",
            "cron": cron,
            "zone": zone,
            "reason": reason,
            "measure": measure,
            "direction": direction.as_str(),
            "threshold": threshold,
            "unit": unit,
            "deadline": deadline.to_rfc3339(),
        });
        if let Some(name) = script {
            evidence["check_script"] = name.into();
        }
        decision::routine(tx, keeper, conv, name, id, evidence).await?;
    }
    event(tx, id).await?;
    Ok(Ok(RoutineId(id)))
}

async fn set_follow_up(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    conv: Uuid,
    name: &str,
    stored: Option<&tokio_postgres::Row>,
    change: RoutineChange<'_>,
    now: DateTime<Utc>,
) -> Result<Result<RoutineId, RoutineError>, StoreError> {
    if change.cron.is_some()
        || change.check_script.is_some()
        || change.builtin_check.is_some()
        || change.condition.is_some()
        || has_monitor_fields(&change)
    {
        return Ok(Err(RoutineError::FollowUpFields));
    }
    if change.promised_report_at.is_some() || change.stop_condition.is_some() {
        return Ok(Err(RoutineError::PromisedReportFields));
    }
    if change.on == Some(false) {
        return Ok(Err(RoutineError::State));
    }
    let Some(zone) = change
        .zone
        .map(str::to_owned)
        .or_else(|| stored.map(|r| r.get::<_, String>(2)))
    else {
        return Ok(Err(RoutineError::PastTime));
    };
    if zone.parse::<Tz>().is_err() {
        return Ok(Err(RoutineError::Zone(zone)));
    }
    let Some(at) = change.at.or_else(|| {
        stored
            .and_then(|r| r.get::<_, Option<SystemTime>>(14))
            .map(DateTime::<Utc>::from)
    }) else {
        return Ok(Err(RoutineError::PastTime));
    };
    if at <= now {
        return Ok(Err(RoutineError::PastTime));
    }
    let Some(prompt) = change
        .prompt
        .map(str::to_owned)
        .or_else(|| stored.map(|r| r.get::<_, String>(3)))
        .filter(|p| !p.trim().is_empty())
    else {
        return Ok(Err(RoutineError::PastTime));
    };
    if prompt.starts_with(MONITOR) {
        return Ok(Err(RoutineError::Condition));
    }
    if change.prompt.is_some() && redact::stored(&prompt) != prompt {
        return Ok(Err(RoutineError::Secret));
    }
    let target = match (change.target_kind, change.target_id) {
        (Some(kind), Some(id)) => {
            if goals::follow_up::target_status(tx, keeper, kind.as_str(), id)
                .await?
                .is_none()
            {
                return Ok(Err(RoutineError::Target));
            }
            Some((kind, id))
        }
        (None, None) => stored.and_then(|r| {
            let kind = r.get::<_, Option<&str>>(12).and_then(TargetKind::parse)?;
            let id = r.get::<_, Option<Uuid>>(13)?;
            Some((kind, id))
        }),
        _ => return Ok(Err(RoutineError::Target)),
    };
    let (target_kind, target_id) = match target {
        Some((k, id)) => (Some(k.as_str()), Some(id)),
        None => (None, None),
    };
    let volunteered = change
        .volunteered
        .or_else(|| stored.map(|r| r.get::<_, bool>(18)))
        .unwrap_or(false);
    let occurrence_key = change
        .occurrence_key
        .map(|s| s.trim().to_owned())
        .or_else(|| stored.and_then(|r| r.get::<_, Option<String>>(17)));
    let row = tx
        .query_one(
            SET,
            &[
                &Uuid::new_v4(),
                &keeper.as_str(),
                &conv,
                &name,
                &RoutineKind::FollowUp.as_str(),
                &None::<&str>,
                &zone,
                &prompt,
                &"waiting",
                &SystemTime::from(at),
                &None::<&str>,
                &None::<&str>,
                &None::<&str>,
                &None::<&str>,
                &None::<f64>,
                &None::<&str>,
                &None::<SystemTime>,
                &target_kind,
                &target_id,
                &occurrence_key,
                &volunteered,
                &None::<SystemTime>,
                &None::<&str>,
            ],
        )
        .await?;
    let id: Uuid = row.get(0);
    let new_rev: i64 = row.get(1);
    if let Some(prev) = stored
        && prev.get::<_, Option<&str>>(12) == Some(TargetKind::Task.as_str())
    {
        let prev_rev: i64 = prev.get(15);
        outgoing::drop_by_once_key(tx, &follow_up_once_key(id, prev_rev)).await?;
    }
    if target_kind == Some(TargetKind::Task.as_str()) {
        record_follow_up_outgoing(tx, keeper, id, new_rev, name, &prompt, at, &zone, now).await?;
    }
    if stored.is_some() {
        exec(tx, CANCEL, &[&id]).await?;
    } else {
        let mut evidence = serde_json::json!({
            "kind": "follow_up",
            "at": at.to_rfc3339(),
            "zone": zone,
            "prompt": prompt,
        });
        if let (Some(kind), Some(target)) = (target_kind, target_id) {
            evidence["target_kind"] = kind.into();
            evidence["target_id"] = target.to_string().into();
        }
        decision::routine(tx, keeper, conv, name, id, evidence).await?;
    }
    event(tx, id).await?;
    Ok(Ok(RoutineId(id)))
}

/// Records the outgoing row for one version of a task follow-up without calling `sync_for_item`.
#[allow(
    clippy::too_many_arguments,
    reason = "maps the scheduled follow-up version directly onto public.outgoing"
)]
pub(super) async fn record_follow_up_outgoing(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    id: Uuid,
    version: i64,
    title: &str,
    body: &str,
    at: DateTime<Utc>,
    zone: &str,
    now: DateTime<Utc>,
) -> Result<(), StoreError> {
    let item_id = id.to_string();
    let once_key = follow_up_once_key(id, version);
    let display_title = if title.starts_with("task-deadline-") && !body.trim().is_empty() {
        body.lines().next().unwrap_or(body).trim()
    } else {
        title
    };
    let res = outgoing::record(
        tx,
        NewOutgoing {
            agent: keeper.as_str(),
            kind: outgoing::Kind::FollowUp,
            purpose: Some(outgoing::Purpose::Answer),
            item_kind: Some("follow_up"),
            item_id: Some(&item_id),
            title: display_title,
            body,
            attention: None,
            due_at: Some(at),
            deliver_after: Some(at),
            once_key: Some(&once_key),
            blocking: false,
            irreversible_loss_on_wait: false,
            monitor_exceeded: false,
            failed_or_stopped_run: false,
        },
        now,
        zone,
    )
    .await;
    match res {
        Ok(_) => Ok(()),
        Err(OutgoingError::Store(err)) => Err(err),
        Err(_) => Ok(()),
    }
}

/// Reschedules a waiting follow-up in place, keeping its ID and raising `routine_revision`.
/// Never re-arms a follow-up that has already fired, dropped, or been removed.
/// For task reminders, drops only the superseded outgoing row by exact `once_key` and records
/// a new outgoing row for the new version and delivery time.
pub async fn reschedule_follow_up(
    tx: &Transaction<'_>,
    id: RoutineId,
    at: DateTime<Utc>,
    zone: &str,
    prompt: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Result<Option<i64>, RoutineError>, StoreError> {
    lock(tx).await?;
    if zone.parse::<Tz>().is_err() {
        return Ok(Err(RoutineError::Zone(zone.to_owned())));
    }
    if at <= now {
        return Ok(Err(RoutineError::PastTime));
    }
    if let Some(p) = prompt {
        if p.trim().is_empty() {
            return Ok(Err(RoutineError::PastTime));
        }
        if p.starts_with(MONITOR) {
            return Ok(Err(RoutineError::Condition));
        }
        if redact::stored(p) != p {
            return Ok(Err(RoutineError::Secret));
        }
    }
    let Some(row) = tx
        .query_opt(
            RESCHEDULE_FOLLOW_UP,
            &[&id.0, &SystemTime::from(at), &zone, &prompt],
        )
        .await?
    else {
        return Ok(Ok(None));
    };
    let keeper = AgentId::new(row.get::<_, String>(0));
    let name: String = row.get(1);
    let stored_prompt: String = row.get(2);
    let new_rev: i64 = row.get(3);
    let target_kind: Option<String> = row.get(4);
    exec(tx, CANCEL, &[&id.0]).await?;
    if target_kind.as_deref() == Some(TargetKind::Task.as_str()) {
        outgoing::drop_by_once_key(tx, &follow_up_once_key(id.0, new_rev - 1)).await?;
        record_follow_up_outgoing(
            tx,
            &keeper,
            id.0,
            new_rev,
            &name,
            &stored_prompt,
            at,
            zone,
            now,
        )
        .await?;
    }
    event(tx, id.0).await?;
    Ok(Ok(Some(new_rev)))
}

fn follow_up_from_row(row: &tokio_postgres::Row) -> FollowUpInfo {
    FollowUpInfo {
        id: RoutineId(row.get(0)),
        state: row.get(1),
        next_due: row.get::<_, Option<SystemTime>>(2).map(Into::into),
        zone: row.get(3),
        version: row.get(4),
        decision: row.get(5),
        prompt: row.get(6),
    }
}

pub async fn follow_up(
    tx: &Transaction<'_>,
    id: RoutineId,
) -> Result<Option<FollowUpInfo>, StoreError> {
    Ok(tx
        .query_opt(FOLLOW_UP_BY_ID, &[&id.0])
        .await?
        .as_ref()
        .map(follow_up_from_row))
}

pub async fn follow_ups(
    tx: &Transaction<'_>,
    ids: &[RoutineId],
) -> Result<HashMap<Uuid, FollowUpInfo>, StoreError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let raw: Vec<Uuid> = ids.iter().map(|id| id.0).collect();
    let rows = tx.query(FOLLOW_UPS_BY_IDS, &[&raw]).await?;
    Ok(rows
        .iter()
        .map(|row| {
            let info = follow_up_from_row(row);
            (info.id.0, info)
        })
        .collect())
}

/// Cancels a follow-up only while it is still `waiting` (never alters fired or dropped rows)
/// and drops its pending/held outgoing row. Returns `true` when a waiting follow-up was cancelled.
pub async fn cancel_waiting_follow_up(
    tx: &Transaction<'_>,
    id: RoutineId,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(CANCEL_WAITING_FOLLOW_UP, &[&id.0]).await? else {
        return Ok(false);
    };
    let target_kind: Option<&str> = row.get(0);
    let new_rev: i64 = row.get(1);
    if target_kind == Some(TargetKind::Task.as_str()) {
        outgoing::drop_by_once_key(tx, &follow_up_once_key(id.0, new_rev - 1)).await?;
    }
    exec(tx, CANCEL, &[&id.0]).await?;
    event(tx, id.0).await?;
    Ok(true)
}

/// Gates outgoing dispatch for a scheduled follow-up version until the scheduler atomically
/// records the `fired` decision for that exact version.
pub async fn follow_up_dispatch_gate(
    tx: &Transaction<'_>,
    id: RoutineId,
    version: i64,
) -> Result<FollowUpGate, StoreError> {
    let Some(row) = tx.query_opt(FOLLOW_UP_GATE, &[&id.0, &version]).await? else {
        return Ok(FollowUpGate::Drop);
    };
    let state: &str = row.get(0);
    let decision: Option<&str> = row.get(1);
    let rev: i64 = row.get(2);
    let has_fire: bool = row.get(3);
    Ok(match state {
        "waiting" if rev == version => FollowUpGate::Wait,
        "fired" if decision == Some("fired") && (rev == version + 1 || has_fire) => {
            FollowUpGate::Allow
        }
        _ => FollowUpGate::Drop,
    })
}

/// Ends all watching monitors whose deadline is at or before `now` and cancels any checking fires.
pub async fn end_expired_monitors(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
) -> Result<Vec<RoutineId>, StoreError> {
    let at = SystemTime::from(now);
    let has_expired: bool = tx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM public.routines WHERE kind = 'monitor' AND state = 'watching' AND monitor_deadline <= $1)",
            &[&at],
        )
        .await?
        .get(0);
    if !has_expired {
        return Ok(Vec::new());
    }
    lock(tx).await?;
    let rows = tx.query(EXPIRE_MONITORS, &[&at]).await?;
    let mut ended = Vec::with_capacity(rows.len());
    for row in rows {
        let id: Uuid = row.get(0);
        exec(tx, CANCEL, &[&id]).await?;
        event(tx, id).await?;
        ended.push(RoutineId(id));
    }
    Ok(ended)
}

pub async fn routines_due(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
) -> Result<Vec<Due>, StoreError> {
    query_map(tx, DUE, &[&SystemTime::from(now)], |row| {
        let kind = RoutineKind::parse(row.get::<_, &str>(3)).unwrap_or(RoutineKind::Routine);
        let raw_prompt: &str = row.get(6);
        let monitor = match (
            row.get::<_, Option<&str>>(10),
            row.get::<_, Option<&str>>(11),
            row.get::<_, Option<&str>>(12).and_then(Direction::parse),
            row.get::<_, Option<f64>>(13),
            row.get::<_, Option<&str>>(14),
            row.get::<_, Option<SystemTime>>(15),
        ) {
            (
                Some(reason),
                Some(measure),
                Some(direction),
                Some(threshold),
                Some(unit),
                Some(deadline),
            ) => Some(MonitorSpec {
                reason,
                measure,
                direction,
                threshold,
                unit,
                deadline: deadline.into(),
            }),
            _ => None,
        };
        let (builtin_check, body) = builtin::split(raw_prompt);
        let promised_report_at = row.get::<_, Option<SystemTime>>(19).map(Into::into);
        let name: String = row.get(18);
        let stop_condition: Option<String> = row.get(21);
        let promised_prompt = promised_instruction_for(
            kind,
            &name,
            promised_report_at,
            body,
            monitor.as_ref(),
            stop_condition.as_deref(),
        );
        Due {
            routine: RoutineId(row.get(0)),
            keeper: AgentId::new(row.get::<_, String>(1)),
            conversation: row.get(2),
            prompt: instruction_for(kind, &name, body, monitor, stop_condition.as_deref()),
            name,
            kind,
            cron: row.get(4),
            zone: row.get(5),
            promised_prompt,
            next_due: row.get::<_, SystemTime>(7).into(),
            check_script: row.get(8),
            builtin_check,
            revision: row.get(9),
            target_kind: row.get::<_, Option<&str>>(16).and_then(TargetKind::parse),
            target_id: row.get(17),
            promised_report_at,
            promised_reported_at: row.get::<_, Option<SystemTime>>(20).map(Into::into),
            monitor_deadline: row.get::<_, Option<SystemTime>>(15).map(Into::into),
            stop_condition,
            state: row.get(22),
        }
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
        CLAIM,
        &[
            &due.routine.0,
            &SystemTime::from(due.next_due),
            &SystemTime::from(fire.next_due),
            &due.revision,
            &SystemTime::from(fire.at),
        ],
    )
    .await?;
    if !moved {
        return Ok(false);
    }
    event(tx, due.routine.0).await?;
    Ok(!recent(tx, due.routine, fire.at).await?)
}

pub(super) async fn claim_promised_only(
    tx: &Transaction<'_>,
    due: &Due,
    now: DateTime<Utc>,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let moved = exec_hit(
        tx,
        CLAIM_PROMISED_ONLY,
        &[&due.routine.0, &due.revision, &SystemTime::from(now)],
    )
    .await?;
    if moved {
        event(tx, due.routine.0).await?;
    }
    Ok(moved)
}

pub(super) async fn claim_with_promised(
    tx: &Transaction<'_>,
    due: &Due,
    fire: Fire,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let moved = exec_hit(
        tx,
        CLAIM_WITH_PROMISED,
        &[
            &due.routine.0,
            &SystemTime::from(due.next_due),
            &SystemTime::from(fire.next_due),
            &due.revision,
            &SystemTime::from(fire.at),
        ],
    )
    .await?;
    if moved {
        event(tx, due.routine.0).await?;
    }
    Ok(moved)
}

/// Looks up the active or terminal (non-removed) entry ID by `(keeper, name)`.
pub async fn routine_id_by_name(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    name: &str,
) -> Result<Option<RoutineId>, StoreError> {
    Ok(tx
        .query_opt(ID_BY_NAME, &[&keeper.as_str(), &name])
        .await?
        .map(|row| RoutineId(row.get(0))))
}

/// Records an external wait on an active routine, monitor, or follow-up without ending it or
/// moving its scheduled `next_due`. Keeps `routine_revision` unchanged so any in-flight scripted
/// check still resolves cleanly. Passing `None` or blank clears the wait note.
pub async fn record_external_wait(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    id: RoutineId,
    reason: Option<&str>,
) -> Result<Option<DateTime<Utc>>, StoreError> {
    lock(tx).await?;
    let cleaned = reason.and_then(clean_single_line);
    let Some(row) = tx
        .query_opt(RECORD_EXTERNAL_WAIT, &[&id.0, &keeper.as_str(), &cleaned])
        .await?
    else {
        return Ok(None);
    };
    event(tx, id.0).await?;
    Ok(Some(row.get::<_, SystemTime>(0).into()))
}

/// Ends an active routine, monitor, or follow-up with an explicit terminal reason.
/// Must run inside `store.scoped(keeper, ...)` because `Unattainable` posts its report into
/// `talk.messages` under per-agent RLS.
/// Ending as `unattainable` requires non-empty supporting evidence and at least one alternative,
/// and posts both into the originating conversation in the same transaction.
/// Ending on a routine's own stop condition requires a configured `stop_condition` and evidence.
pub async fn end_check(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    id: RoutineId,
    request: EndRequest<'_>,
) -> Result<Result<EndOutcome, RoutineError>, StoreError> {
    lock(tx).await?;
    let Some(row) = tx
        .query_opt(END_CHECK_LOOKUP, &[&id.0, &keeper.as_str()])
        .await?
    else {
        return Ok(Ok(EndOutcome::NotFound));
    };
    let kind = RoutineKind::parse(row.get::<_, &str>(0)).unwrap_or(RoutineKind::Routine);
    let state: &str = row.get(1);
    if !matches!(state, "on" | "off" | "watching" | "waiting") {
        return Ok(Ok(EndOutcome::AlreadyEnded));
    }
    let conversation: Uuid = row.get(2);
    let name: String = row.get(3);
    let stop_condition: Option<String> = row.get(4);
    let target_kind: Option<String> = row.get(5);
    let rev: i64 = row.get(6);

    let (reason, evidence, alternatives, report_uid) = match request {
        EndRequest::UserStop { note } => (
            EndReason::UserStopped,
            note.and_then(clean_single_line),
            None,
            None,
        ),
        EndRequest::Fulfilled { evidence } => (
            EndReason::Fulfilled,
            evidence.and_then(clean_single_line),
            None,
            None,
        ),
        EndRequest::StopConditionMet { evidence } => {
            if kind != RoutineKind::Routine || stop_condition.is_none() {
                return Ok(Err(RoutineError::NoStopCondition));
            }
            let Some(clean_ev) = clean_single_line(evidence) else {
                return Ok(Err(RoutineError::MissingEvidence));
            };
            (EndReason::StopConditionMet, Some(clean_ev), None, None)
        }
        EndRequest::Unattainable {
            evidence,
            alternatives,
        } => {
            let clean_ev = clean_single_line(evidence);
            let clean_alts: Vec<String> = alternatives
                .iter()
                .filter_map(|a| clean_single_line(a))
                .collect();
            let Some(ev) = clean_ev.filter(|_| !clean_alts.is_empty()) else {
                return Ok(Err(RoutineError::UnattainableNeedsEvidence));
            };
            let uid = format!("core:routine-unattainable:{}", id.0);
            let line = format!(
                "{name}: ended as unattainable.\nEvidence: {ev}\nAlternatives: {}",
                clean_alts.join("; ")
            );
            // Post the evidence and alternatives into the originating conversation before ending.
            talk::point::core_note(tx, keeper, conversation, &uid, &line).await?;
            (
                EndReason::Unattainable,
                Some(ev),
                Some(clean_alts),
                Some(uid),
            )
        }
    };

    tx.execute(
        END_CHECK,
        &[
            &id.0,
            &keeper.as_str(),
            &reason.as_str(),
            &evidence,
            &alternatives,
            &report_uid,
        ],
    )
    .await?;
    if kind == RoutineKind::FollowUp && target_kind.as_deref() == Some(TargetKind::Task.as_str()) {
        outgoing::drop_by_once_key(tx, &follow_up_once_key(id.0, rev)).await?;
    }
    exec(tx, CANCEL, &[&id.0]).await?;
    event(tx, id.0).await?;
    Ok(Ok(EndOutcome::Ended { reason, report_uid }))
}

pub(super) async fn claim_follow_up(
    tx: &Transaction<'_>,
    due: &Due,
) -> Result<Option<i64>, StoreError> {
    let row = tx
        .query_opt(CLAIM_FOLLOW_UP, &[&due.routine.0, &due.revision])
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    event(tx, due.routine.0).await?;
    Ok(Some(row.get(0)))
}

pub(super) async fn drop_follow_up(
    tx: &Transaction<'_>,
    due: &Due,
    closed_at: Option<DateTime<Utc>>,
) -> Result<bool, StoreError> {
    let closed_sys = closed_at.map(SystemTime::from);
    let dropped = exec_hit(
        tx,
        DROP_FOLLOW_UP,
        &[&due.routine.0, &due.revision, &closed_sys],
    )
    .await?;
    if dropped {
        if due.target_kind == Some(TargetKind::Task) {
            outgoing::drop_by_once_key(tx, &follow_up_once_key(due.routine.0, due.revision))
                .await?;
        }
        event(tx, due.routine.0).await?;
    }
    Ok(dropped)
}

async fn drop_removed_task_outgoing(
    tx: &Transaction<'_>,
    id: Uuid,
    row: &tokio_postgres::Row,
) -> Result<(), StoreError> {
    let kind: &str = row.get(0);
    let target_kind: Option<&str> = row.get(1);
    let new_rev: i64 = row.get(2);
    if kind == RoutineKind::FollowUp.as_str() && target_kind == Some(TargetKind::Task.as_str()) {
        outgoing::drop_by_once_key(tx, &follow_up_once_key(id, new_rev - 1)).await?;
    }
    Ok(())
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
        Move::Pause => exec_hit(tx, PAUSE, &[&id.0, &keeper]).await?,
        Move::Remove => {
            let Some(row) = tx.query_opt(REMOVE, &[&id.0, &keeper]).await? else {
                return Ok(false);
            };
            drop_removed_task_outgoing(tx, id.0, &row).await?;
            true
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

/// Undoes the creation decision for a routine, monitor, or follow-up:
/// pauses an active routine, ends a watching monitor, or removes a waiting follow-up.
pub async fn routine_undo(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    id: RoutineId,
) -> Result<Option<&'static str>, StoreError> {
    lock(tx).await?;
    let keeper = keeper.as_str();
    let Some(row) = tx.query_opt(UNDO_LOOKUP, &[&id.0, &keeper]).await? else {
        return Ok(None);
    };
    let (sql, label) = match (row.get::<_, &str>(0), row.get::<_, &str>(1)) {
        ("routine", "on") => (PAUSE, "paused the routine"),
        ("monitor", "watching") => (END_ONE_MONITOR, "ended the monitor"),
        ("follow_up", "waiting") => (REMOVE, "cancelled the follow-up"),
        _ => return Ok(None),
    };
    let moved = match sql {
        END_ONE_MONITOR => exec_hit(tx, sql, &[&id.0]).await?,
        REMOVE => {
            let Some(removed) = tx.query_opt(REMOVE, &[&id.0, &keeper]).await? else {
                return Ok(None);
            };
            drop_removed_task_outgoing(tx, id.0, &removed).await?;
            true
        }
        _ => exec_hit(tx, sql, &[&id.0, &keeper]).await?,
    };
    if !moved {
        return Ok(None);
    }
    exec(tx, CANCEL, &[&id.0]).await?;
    event(tx, id.0).await?;
    Ok(Some(label))
}

pub async fn routine_run(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    id: RoutineId,
    turn: Uuid,
    now: DateTime<Utc>,
) -> Result<Option<(Uuid, String)>, StoreError> {
    match routine_run_or_report(tx, keeper, id, turn, now).await? {
        Some(ManualRun::Turn(conv, prompt)) => Ok(Some((conv, prompt))),
        Some(ManualRun::Reported) | None => Ok(None),
    }
}

pub async fn routine_run_or_report(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    id: RoutineId,
    turn: Uuid,
    now: DateTime<Utc>,
) -> Result<Option<ManualRun>, StoreError> {
    lock(tx).await?;
    if recent(tx, id, now).await? {
        return Ok(None);
    }
    if let Some(row) = tx
        .query_opt(RUN_BUILTIN_LOOKUP, &[&id.0, &keeper.as_str()])
        .await?
        && row.get::<_, Option<&str>>(6).is_none()
        && let (Some(check), _) = builtin::split(row.get::<_, &str>(4))
    {
        let routine_id: Uuid = row.get(0);
        let conversation: Uuid = row.get(1);
        let name: String = row.get(2);
        let zone: String = row.get(3);
        let revision: i64 = row.get(5);
        let line = builtin::evaluate(tx, keeper, &name, &check, &zone, now).await?;
        tx.execute(
            RUN_BUILTIN_FIRE,
            &[&routine_id, &SystemTime::from(now), &revision],
        )
        .await?;
        builtin::emit_report(tx, keeper, conversation, routine_id, &zone, now, &line).await?;
        event(tx, routine_id).await?;
        return Ok(Some(ManualRun::Reported));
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
    let kind = RoutineKind::parse(row.get::<_, &str>(1)).unwrap_or(RoutineKind::Routine);
    let raw_prompt: &str = row.get(2);
    let name: &str = row.get(9);
    let zone: &str = row.get(10);
    let stop_condition: Option<&str> = row.get(11);
    let (builtin_check, body) = builtin::split(raw_prompt);
    let monitor = match (
        row.get::<_, Option<&str>>(3),
        row.get::<_, Option<&str>>(4),
        row.get::<_, Option<&str>>(5).and_then(Direction::parse),
        row.get::<_, Option<f64>>(6),
        row.get::<_, Option<&str>>(7),
        row.get::<_, Option<SystemTime>>(8),
    ) {
        (
            Some(reason),
            Some(measure),
            Some(direction),
            Some(threshold),
            Some(unit),
            Some(deadline),
        ) => Some(MonitorSpec {
            reason,
            measure,
            direction,
            threshold,
            unit,
            deadline: deadline.into(),
        }),
        _ => None,
    };
    let mut prompt = instruction_for(kind, name, body, monitor, stop_condition);
    if let Some(check) = builtin_check {
        let line = builtin::evaluate(tx, keeper, name, &check, zone, now).await?;
        prompt = format!("Built-in check result: {line}\n{prompt}");
    }
    Ok(Some(ManualRun::Turn(row.get(0), prompt)))
}

/// Records a verified numeric reading for a structured monitor check turn (lina#148).
/// Evaluates the threshold server-side, transitions `watching -> crossed` at most once,
/// and posts one card into the monitor's original conversation.
pub async fn record_reading(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    turn: Uuid,
    value: f64,
    note: Option<&str>,
    now: DateTime<Utc>,
) -> Result<ReadingOutcome, StoreError> {
    if !value.is_finite() {
        return Ok(ReadingOutcome::InvalidValue);
    }
    lock(tx).await?;
    let Some(row) = tx
        .query_opt(READING_LOOKUP, &[&turn, &agent.as_str(), &conversation])
        .await?
    else {
        return Ok(ReadingOutcome::NotMonitor);
    };
    let routine_id: Uuid = row.get(0);
    let name: String = row.get(1);
    let orig_conv: Uuid = row.get(2);
    let state: String = row.get(3);
    let reason: String = row.get(4);
    let measure: String = row.get(5);
    let direction = Direction::parse(row.get::<_, &str>(6)).expect("monitor_direction checked");
    let threshold: f64 = row.get(7);
    let unit: String = row.get(8);
    let deadline: DateTime<Utc> = row.get::<_, SystemTime>(9).into();
    let slot: SystemTime = row.get(10);
    let existing_reading: Option<f64> = row.get(11);
    let existing_outcome: Option<String> = row.get(12);
    let routine_revision: i64 = row.get(13);
    let fire_revision: Option<i64> = row.get(14);

    if existing_reading.is_some() {
        return Ok(ReadingOutcome::AlreadyRecorded);
    }
    if existing_outcome.as_deref() == Some("failed") {
        return Ok(ReadingOutcome::AlreadyFailed);
    }

    let clean_note = note.map(redact::stored).filter(|s| !s.trim().is_empty());
    let crossed = direction.crossed(value, threshold);
    let promised = talk::is_promised_report_turn(tx, turn).await?;

    if state == "ended" || deadline <= now {
        if state == "watching" {
            exec(tx, EXPIRE_ONE_MONITOR, &[&routine_id]).await?;
            exec(tx, CANCEL, &[&routine_id]).await?;
        }
        exec(
            tx,
            SET_READING_ONLY,
            &[&routine_id, &slot, &value, &crossed, &clean_note],
        )
        .await?;
        event(tx, routine_id).await?;
        return Ok(ReadingOutcome::Ended);
    }

    if state == "crossed" {
        set_reading_keep_or_quiet(
            tx,
            routine_id,
            slot,
            value,
            crossed,
            clean_note.as_deref(),
            promised,
        )
        .await?;
        event(tx, routine_id).await?;
        return Ok(ReadingOutcome::AlreadyCrossed);
    }

    if fire_revision != Some(routine_revision) {
        return Ok(ReadingOutcome::Superseded);
    }

    match talk::lines::tool_evidence(tx, turn).await? {
        talk::lines::ToolEvidence::Failed(reason) => {
            if exec_hit(tx, FAIL_READING, &[&routine_id, &slot, &reason]).await? {
                event(tx, routine_id).await?;
            }
            return Ok(ReadingOutcome::FailedRead { reason });
        }
        talk::lines::ToolEvidence::None if clean_note.is_none() => {
            return Ok(ReadingOutcome::NoEvidence);
        }
        talk::lines::ToolEvidence::HasResult | talk::lines::ToolEvidence::None => {}
    }

    if !crossed {
        set_reading_keep_or_quiet(
            tx,
            routine_id,
            slot,
            value,
            false,
            clean_note.as_deref(),
            promised,
        )
        .await?;
        event(tx, routine_id).await?;
        return Ok(ReadingOutcome::NotCrossed { value, threshold });
    }

    let transitioned = exec_hit(
        tx,
        CROSS_MONITOR,
        &[&routine_id, &SystemTime::from(now), &value],
    )
    .await?;
    if !transitioned {
        set_reading_keep_or_quiet(
            tx,
            routine_id,
            slot,
            value,
            crossed,
            clean_note.as_deref(),
            promised,
        )
        .await?;
        event(tx, routine_id).await?;
        return Ok(ReadingOutcome::AlreadyCrossed);
    }
    exec(
        tx,
        SET_READING_CROSSED,
        &[&routine_id, &slot, &value, &clean_note],
    )
    .await?;
    exec(tx, CANCEL, &[&routine_id]).await?;
    let mut line = format!(
        "{reason}: {measure} is {} {unit} ({} {} {unit})",
        format_number(value),
        direction.as_str(),
        format_number(threshold),
    );
    if let Some(n) = clean_note.as_deref() {
        line.push_str(" — ");
        line.push_str(n.trim());
    }
    let card_written = talk::point::monitor_card(tx, orig_conv, routine_id, &name, &line)
        .await?
        .is_some();
    event(tx, routine_id).await?;
    Ok(ReadingOutcome::Crossed {
        value,
        threshold,
        card_written,
    })
}

async fn set_reading_keep_or_quiet(
    tx: &Transaction<'_>,
    routine_id: Uuid,
    slot: SystemTime,
    value: f64,
    crossed: bool,
    clean_note: Option<&str>,
    promised: bool,
) -> Result<(), StoreError> {
    if promised {
        exec(
            tx,
            SET_READING_ONLY,
            &[&routine_id, &slot, &value, &crossed, &clean_note],
        )
        .await
    } else {
        exec(
            tx,
            SET_READING_QUIET,
            &[&routine_id, &slot, &value, &clean_note],
        )
        .await
    }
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
        let db_kind = RoutineKind::parse(row.get::<_, &str>(2)).unwrap_or(RoutineKind::Routine);
        let cron: Option<String> = row.get(3);
        let zone: String = row.get(4);
        let state: String = row.get(5);
        let next_due: Option<i64> = row.get(6);
        let prompt: &str = row.get(7);
        let revision: i64 = row.get(8);
        let reason: Option<String> = row.get(9);
        let measure: Option<String> = row.get(10);
        let direction_str: Option<String> = row.get(11);
        let threshold: Option<f64> = row.get(12);
        let unit: Option<String> = row.get(13);
        let deadline: Option<i64> = row.get(14);
        let crossed_at: Option<i64> = row.get(15);
        let crossed_value: Option<f64> = row.get(16);
        let target_kind: Option<String> = row.get(17);
        let target_id: Option<Uuid> = row.get(18);
        let decision: Option<String> = row.get(19);
        let occurrence_key: Option<String> = row.get(20);
        let volunteered: bool = row.get(21);
        let promised_report_at: Option<i64> = row.get(22);
        let promised_reported_at: Option<i64> = row.get(23);
        let stop_condition: Option<String> = row.get(24);
        let external_wait_reason: Option<String> = row.get(25);
        let end_reason: Option<String> = row.get(26);
        let end_evidence: Option<String> = row.get(27);
        let end_alternatives: Option<Vec<String>> = row.get(28);
        let end_report_uid: Option<String> = row.get(29);
        let ended_at: Option<i64> = row.get(30);

        let (kind, when, next_run, out_zone) = match db_kind {
            RoutineKind::Routine => {
                let schedule = format!("{} {zone}", cron.as_deref().unwrap_or(""));
                let next = (state == "on").then_some(next_due).flatten();
                match split_monitor(prompt).public_condition {
                    Some(condition) => ("monitor", condition.to_owned(), next, None),
                    None => ("routine", schedule, next, None),
                }
            }
            RoutineKind::Monitor => {
                let dir = direction_str
                    .as_deref()
                    .and_then(Direction::parse)
                    .expect("monitor_direction checked");
                let when = monitor_condition(
                    measure.as_deref().unwrap_or(""),
                    dir,
                    threshold.unwrap_or(0.0),
                    unit.as_deref().unwrap_or(""),
                );
                let next = match (state.as_str(), next_due, deadline) {
                    ("watching", Some(nd), Some(dl)) if nd < dl => Some(nd),
                    _ => None,
                };
                ("monitor", when, next, Some(zone))
            }
            RoutineKind::FollowUp => {
                let due_dt = next_due.and_then(|s| DateTime::<Utc>::from_timestamp(s, 0));
                let when = due_dt
                    .map(|dt| format_follow_up_time(dt, &zone))
                    .unwrap_or_else(|| zone.clone());
                let next = (state == "waiting").then_some(next_due).flatten();
                ("follow_up", when, next, Some(zone))
            }
        };

        Automation {
            id: row.get(0),
            kind,
            name: row.get(1),
            when,
            state,
            next_run,
            revision,
            reason,
            measure,
            direction: direction_str,
            threshold,
            unit,
            deadline,
            crossed_at,
            crossed_value,
            zone: out_zone,
            target_kind,
            target_id,
            decision,
            occurrence_key,
            volunteered,
            promised_report_at,
            promised_reported_at,
            stop_condition,
            external_wait_reason,
            end_reason,
            end_evidence,
            end_alternatives,
            end_report_uid,
            ended_at,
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
                    "reported" => Outcome::Reported,
                    "failed" => Outcome::Failed { reason: row.get(6) },
                    _ => unreachable!("fire_outcome constrains reported outcomes"),
                }),
                gap_from: row.get(7),
                gap_to: row.get(8),
                reading: row.get(9),
                crossed: row.get(10),
            });
        }
    }
    Ok(automations)
}
