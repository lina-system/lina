//! One durable ledger per owner request with its next action, result, and per-goal request comparison (lina#2000).

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_postgres::Row;
use uuid::Uuid;

use super::recovery::{self, Cause};
use super::{GoalId, Kind, RunId, TaskId, event, lock};
use crate::store::{AgentId, StoreError, Transaction};

/// Consecutive identical failures without progress before a request surfaces a real blocker.
pub const MAX_NO_PROGRESS_FAILURES: i32 = 3;

str_enum!(pub enum EndReason [Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize] {
    Completed => "completed",
    ExplicitWithdrawal => "explicit_withdrawal",
    LossOfAccess => "loss_of_access",
    TaskDeleted => "task_deleted",
    PersonEnded => "person_ended",
});

impl EndReason {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "completed" => Some(Self::Completed),
            "explicit_withdrawal" => Some(Self::ExplicitWithdrawal),
            "loss_of_access" => Some(Self::LossOfAccess),
            "task_deleted" => Some(Self::TaskDeleted),
            "person_ended" => Some(Self::PersonEnded),
            _ => None,
        }
    }
}

str_enum!(pub enum EndBy [Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize] {
    Person => "person",
    Agent => "agent",
    Core => "core",
});

impl EndBy {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "person" => Some(Self::Person),
            "agent" => Some(Self::Agent),
            "core" => Some(Self::Core),
            _ => None,
        }
    }
}

str_enum!(pub enum LedgerState [Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize] {
    Open => "open",
    Waiting => "waiting",
    Blocked => "blocked",
    Done => "done",
    Withdrawn => "withdrawn",
    AccessLost => "access_lost",
    Deleted => "deleted",
    PersonEnded => "person_ended",
});

impl LedgerState {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "waiting" => Some(Self::Waiting),
            "blocked" => Some(Self::Blocked),
            "done" => Some(Self::Done),
            "withdrawn" => Some(Self::Withdrawn),
            "access_lost" => Some(Self::AccessLost),
            "deleted" => Some(Self::Deleted),
            "person_ended" => Some(Self::PersonEnded),
            _ => None,
        }
    }

    pub fn is_open(self) -> bool {
        matches!(self, Self::Open | Self::Waiting | Self::Blocked)
    }
}

str_enum!(pub enum BlockerKind [Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize] {
    NoProgress => "no_progress",
    AccessLost => "access_lost",
    Permission => "permission",
    Authentication => "authentication",
    MissingBinary => "missing_binary",
    WaitingOwner => "waiting_owner",
    Stalled => "stalled",
    Other => "other",
});

impl BlockerKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "no_progress" => Some(Self::NoProgress),
            "access_lost" => Some(Self::AccessLost),
            "permission" => Some(Self::Permission),
            "authentication" => Some(Self::Authentication),
            "missing_binary" => Some(Self::MissingBinary),
            "waiting_owner" => Some(Self::WaitingOwner),
            "stalled" => Some(Self::Stalled),
            "other" => Some(Self::Other),
            _ => None,
        }
    }
}

str_enum!(pub enum RequestOrigin [Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize] {
    Initial => "initial",
    Change => "change",
    Independent => "independent",
});

impl RequestOrigin {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "initial" => Some(Self::Initial),
            "change" => Some(Self::Change),
            "independent" => Some(Self::Independent),
            _ => None,
        }
    }
}

str_enum!(pub enum RequestStatus [Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize] {
    Open => "open",
    Planned => "planned",
    Satisfied => "satisfied",
    Withdrawn => "withdrawn",
    Replaced => "replaced",
    AccessLost => "access_lost",
    Deleted => "deleted",
    PersonEnded => "person_ended",
});

impl RequestStatus {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "planned" => Some(Self::Planned),
            "satisfied" => Some(Self::Satisfied),
            "withdrawn" => Some(Self::Withdrawn),
            "replaced" => Some(Self::Replaced),
            "access_lost" => Some(Self::AccessLost),
            "deleted" => Some(Self::Deleted),
            "person_ended" => Some(Self::PersonEnded),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct NewOwnerRequest<'a> {
    pub request_key: &'a str,
    pub agent: &'a AgentId,
    pub intake_decision_id: Option<Uuid>,
    pub conversation_id: Option<Uuid>,
    pub turn_id: Option<Uuid>,
    pub owner_message_id: Option<i64>,
    pub summary: &'a str,
    pub next_action: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LedgerEntry {
    pub ledger_id: Uuid,
    pub request_key: String,
    pub agent: String,
    pub intake_decision_id: Option<Uuid>,
    pub conversation_id: Option<Uuid>,
    pub turn_id: Option<Uuid>,
    pub owner_message_id: Option<i64>,
    pub summary: String,
    pub answer_turn_id: Option<Uuid>,
    pub answer_text: Option<String>,
    pub state: LedgerState,
    pub next_action: Option<String>,
    pub result: Option<String>,
    pub result_ref: Option<String>,
    pub blocker_kind: Option<BlockerKind>,
    pub blocker_reason: Option<String>,
    pub end_reason: Option<EndReason>,
    pub end_by: Option<EndBy>,
    pub end_note: Option<String>,
    pub version: i32,
    pub no_progress_count: i32,
    pub last_failure_sig: Option<String>,
    pub goal_ids: Vec<Uuid>,
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
    pub closed_at: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FailureOutcome {
    Retry {
        attempts: i32,
        next_action: String,
    },
    Blocked {
        kind: BlockerKind,
        reason: String,
        attempts: i32,
    },
    NotOpen,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedRun {
    pub run_id: Uuid,
    pub goal_id: Uuid,
    pub goal_title: String,
    pub task_id: Uuid,
    pub task_n: i32,
    pub task_title: String,
    pub attempt: i32,
    pub state: String,
    pub cause: String,
    pub node_name: Option<String>,
    pub last_report_at: Option<SystemTime>,
    pub state_at: SystemTime,
}

#[derive(Clone, Debug)]
pub struct NewGoalRequest<'a> {
    pub ledger_id: Option<Uuid>,
    pub req_key: &'a str,
    pub origin: RequestOrigin,
    pub summary: &'a str,
    pub task_id: Option<TaskId>,
    pub owner_message_id: Option<i64>,
    pub next_action: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GoalRequest {
    pub request_id: Uuid,
    pub goal_id: Uuid,
    pub ledger_id: Option<Uuid>,
    pub req_key: String,
    pub version: i32,
    pub origin: RequestOrigin,
    pub summary: String,
    pub status: RequestStatus,
    pub end_reason: Option<EndReason>,
    pub end_by: Option<EndBy>,
    pub end_message_id: Option<i64>,
    pub end_note: Option<String>,
    pub task_id: Option<Uuid>,
    pub replaced_by: Option<Uuid>,
    pub evidence_run_id: Option<Uuid>,
    pub evidence_ref: Option<String>,
    pub evidence_valid: bool,
    pub evidence_invalidated_at: Option<SystemTime>,
    pub evidence_invalidated_by: Option<Uuid>,
    pub owner_message_id: Option<i64>,
    pub next_action: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvidenceRecorded {
    Recorded,
    NotFound,
    StaleReplaced,
    NotActive(RequestStatus),
    NotVerified,
    WrongTask,
    TaskRechecked,
    EmptyRef,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndGap {
    pub req_key: String,
    pub version: i32,
    pub origin: RequestOrigin,
    pub status: RequestStatus,
    pub end_reason: Option<EndReason>,
    pub summary: String,
    pub reason: String,
    pub next_action: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndComparison {
    pub ready: bool,
    pub satisfied: Vec<String>,
    pub kept_independent: Vec<String>,
    pub withdrawn: Vec<String>,
    pub invalidated: Vec<String>,
    pub gaps: Vec<EndGap>,
}

impl EndComparison {
    pub fn refusal_message(&self) -> String {
        let items: Vec<String> = self
            .gaps
            .iter()
            .map(|g| {
                format!(
                    "{} v{} ({}): {} — next: {}",
                    g.req_key, g.version, g.reason, g.summary, g.next_action
                )
            })
            .collect();
        format!(
            "Request ledger blocks closing the goal: {}",
            items.join("; ")
        )
    }
}

const LEDGER_COLS: &str = "l.ledger_id, l.request_key, l.agent, l.intake_decision_id,
    l.conversation_id, l.turn_id, l.owner_message_id, l.summary, l.answer_turn_id, l.answer_text,
    l.state, l.next_action, l.result, l.result_ref, l.blocker_kind, l.blocker_reason,
    l.end_reason, l.end_by, l.end_note, l.version, l.no_progress_count, l.last_failure_sig,
    ARRAY(SELECT lg.goal_id FROM goals.request_ledger_goals lg
          WHERE lg.ledger_id = l.ledger_id ORDER BY lg.linked_at, lg.goal_id) AS goal_ids,
    l.created_at, l.updated_at, l.closed_at";

const GOAL_REQ_COLS: &str = "request_id, goal_id, ledger_id, req_key, version, origin, summary,
    status, end_reason, end_by, end_message_id, end_note, task_id, replaced_by,
    evidence_run_id, evidence_ref, evidence_valid, evidence_invalidated_at,
    evidence_invalidated_by, owner_message_id, next_action";

fn ledger_from_row(row: &Row) -> LedgerEntry {
    LedgerEntry {
        ledger_id: row.get(0),
        request_key: row.get(1),
        agent: row.get(2),
        intake_decision_id: row.get(3),
        conversation_id: row.get(4),
        turn_id: row.get(5),
        owner_message_id: row.get(6),
        summary: row.get(7),
        answer_turn_id: row.get(8),
        answer_text: row.get(9),
        state: LedgerState::parse(row.get(10)).unwrap_or(LedgerState::Open),
        next_action: row.get(11),
        result: row.get(12),
        result_ref: row.get(13),
        blocker_kind: row.get::<_, Option<&str>>(14).and_then(BlockerKind::parse),
        blocker_reason: row.get(15),
        end_reason: row.get::<_, Option<&str>>(16).and_then(EndReason::parse),
        end_by: row.get::<_, Option<&str>>(17).and_then(EndBy::parse),
        end_note: row.get(18),
        version: row.get(19),
        no_progress_count: row.get(20),
        last_failure_sig: row.get(21),
        goal_ids: row.get(22),
        created_at: row.get(23),
        updated_at: row.get(24),
        closed_at: row.get(25),
    }
}

fn goal_req_from_row(row: &Row) -> GoalRequest {
    GoalRequest {
        request_id: row.get(0),
        goal_id: row.get(1),
        ledger_id: row.get(2),
        req_key: row.get(3),
        version: row.get(4),
        origin: RequestOrigin::parse(row.get(5)).unwrap_or(RequestOrigin::Initial),
        summary: row.get(6),
        status: RequestStatus::parse(row.get(7)).unwrap_or(RequestStatus::Open),
        end_reason: row.get::<_, Option<&str>>(8).and_then(EndReason::parse),
        end_by: row.get::<_, Option<&str>>(9).and_then(EndBy::parse),
        end_message_id: row.get(10),
        end_note: row.get(11),
        task_id: row.get(12),
        replaced_by: row.get(13),
        evidence_run_id: row.get(14),
        evidence_ref: row.get(15),
        evidence_valid: row.get(16),
        evidence_invalidated_at: row.get(17),
        evidence_invalidated_by: row.get(18),
        owner_message_id: row.get(19),
        next_action: row.get(20),
    }
}

fn clipped_summary(text: &str) -> String {
    let line = crate::text::one_line(text);
    if line.is_empty() {
        return "owner request".to_owned();
    }
    line.chars().take(240).collect()
}

/// Inserts one ledger item for an owner request, returning the existing item on replay of `request_key`.
pub async fn record_owner_request(
    tx: &Transaction<'_>,
    new: NewOwnerRequest<'_>,
) -> Result<LedgerEntry, StoreError> {
    let key = new.request_key.trim();
    let summary = clipped_summary(new.summary);
    let next_action = crate::text::one_line(new.next_action);
    let next_action = if next_action.is_empty() {
        "review request and plan next step".to_owned()
    } else {
        next_action
    };
    let insert = "INSERT INTO goals.request_ledger (
            request_key, agent, intake_decision_id, conversation_id, turn_id,
            owner_message_id, summary, state, next_action
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'open', $8)
         ON CONFLICT (request_key) DO NOTHING";
    tx.execute(
        insert,
        &[
            &key,
            &new.agent.as_str(),
            &new.intake_decision_id,
            &new.conversation_id,
            &new.turn_id,
            &new.owner_message_id,
            &summary,
            &next_action,
        ],
    )
    .await?;
    Ok(find_by_request_key(tx, key)
        .await?
        .expect("conflict or insert on request_key must leave a row"))
}

/// Attaches a direct answer turn/text to an owner request item. When `close_as_done` is true,
/// closes the item as `completed`; otherwise keeps it open with `next_action` so one item spans
/// both the direct answer and the goals it started.
pub async fn record_direct_answer(
    tx: &Transaction<'_>,
    ledger_id: Uuid,
    answer_turn_id: Option<Uuid>,
    answer_text: &str,
    next_action: Option<&str>,
    close_as_done: bool,
) -> Result<bool, StoreError> {
    let answer_trimmed = answer_text.trim();
    let updated = if close_as_done {
        if answer_trimmed.is_empty() {
            return Ok(false);
        }
        tx.execute(
            "UPDATE goals.request_ledger
             SET answer_turn_id = coalesce($2, answer_turn_id),
                 answer_text = $3,
                 result = $3,
                 state = 'done',
                 end_reason = 'completed',
                 end_by = 'agent',
                 next_action = NULL,
                 blocker_kind = NULL,
                 blocker_reason = NULL,
                 closed_at = now(),
                 updated_at = now()
             WHERE ledger_id = $1 AND state IN ('open', 'waiting', 'blocked')",
            &[&ledger_id, &answer_turn_id, &answer_trimmed],
        )
        .await?
    } else {
        let next = next_action
            .map(crate::text::one_line)
            .filter(|s| !s.is_empty());
        tx.execute(
            "UPDATE goals.request_ledger
             SET answer_turn_id = coalesce($2, answer_turn_id),
                 answer_text = nullif($3, ''),
                 next_action = coalesce($4, next_action),
                 updated_at = now()
             WHERE ledger_id = $1 AND state IN ('open', 'waiting', 'blocked')",
            &[&ledger_id, &answer_turn_id, &answer_trimmed, &next],
        )
        .await?
    };
    Ok(updated > 0)
}

/// Links a goal started from an owner request to the request's single ledger item.
pub async fn link_goal(
    tx: &Transaction<'_>,
    ledger_id: Uuid,
    goal_id: GoalId,
    next_action: Option<&str>,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO goals.request_ledger_goals (ledger_id, goal_id)
         VALUES ($1, $2)
         ON CONFLICT DO NOTHING",
        &[&ledger_id, &goal_id.0],
    )
    .await?;
    if let Some(next) = next_action
        .map(crate::text::one_line)
        .filter(|s| !s.is_empty())
    {
        tx.execute(
            "UPDATE goals.request_ledger
             SET next_action = $2, updated_at = now()
             WHERE ledger_id = $1 AND state IN ('open', 'waiting', 'blocked')",
            &[&ledger_id, &next],
        )
        .await?;
    }
    Ok(())
}

/// Links a newly opened goal to the ledger item created for the same agent turn, if one exists.
pub async fn link_goal_for_turn(
    tx: &Transaction<'_>,
    turn_id: Uuid,
    goal_id: GoalId,
) -> Result<Option<Uuid>, StoreError> {
    let Some(row) = tx
        .query_opt(
            "SELECT ledger_id FROM goals.request_ledger
             WHERE turn_id = $1
             ORDER BY created_at DESC LIMIT 1",
            &[&turn_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let ledger_id: Uuid = row.get(0);
    let next = format!("follow goal {}", goal_id.0);
    link_goal(tx, ledger_id, goal_id, Some(&next)).await?;
    Ok(Some(ledger_id))
}

/// Records the committed reply of a turn on any open owner request item referencing that turn.
/// Items without linked goals close as `completed`; items with linked goals keep tracking them.
pub async fn record_direct_answer_for_turn(
    tx: &Transaction<'_>,
    turn_id: Uuid,
    answer_text: &str,
) -> Result<u64, StoreError> {
    let text = answer_text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    let rows = tx
        .query(
            "SELECT l.ledger_id,
                    EXISTS (SELECT 1 FROM goals.request_ledger_goals lg
                            WHERE lg.ledger_id = l.ledger_id) AS has_goals
             FROM goals.request_ledger l
             WHERE l.turn_id = $1
               AND l.state IN ('open', 'waiting', 'blocked')",
            &[&turn_id],
        )
        .await?;
    let mut updated = 0;
    for row in rows {
        let ledger_id: Uuid = row.get(0);
        let has_goals: bool = row.get(1);
        if record_direct_answer(tx, ledger_id, Some(turn_id), text, None, !has_goals).await? {
            updated += 1;
        }
    }
    Ok(updated)
}

/// Updates the `next_action` (and non-terminal `open`/`waiting` state) of an open ledger item.
pub async fn set_next_action(
    tx: &Transaction<'_>,
    ledger_id: Uuid,
    state: LedgerState,
    next_action: &str,
) -> Result<bool, StoreError> {
    let next = crate::text::one_line(next_action);
    if !matches!(state, LedgerState::Open | LedgerState::Waiting) || next.is_empty() {
        return Ok(false);
    }
    let updated = tx
        .execute(
            "UPDATE goals.request_ledger
             SET state = $2, next_action = $3, blocker_kind = NULL, blocker_reason = NULL,
                 updated_at = now()
             WHERE ledger_id = $1 AND state IN ('open', 'waiting', 'blocked')",
            &[&ledger_id, &state.as_str(), &next],
        )
        .await?;
    Ok(updated > 0)
}

/// Records a failure on an open ledger item. Non-recoverable causes and repeated identical failures
/// without progress surface a real blocker instead of retrying indefinitely.
pub async fn record_failure(
    tx: &Transaction<'_>,
    ledger_id: Uuid,
    failure_sig: &str,
    cause_text: &str,
    detail: &str,
) -> Result<FailureOutcome, StoreError> {
    let Some(row) = tx
        .query_opt(
            "SELECT state, no_progress_count, last_failure_sig, blocker_kind, blocker_reason
             FROM goals.request_ledger WHERE ledger_id = $1 FOR UPDATE",
            &[&ledger_id],
        )
        .await?
    else {
        return Ok(FailureOutcome::NotOpen);
    };
    let state = LedgerState::parse(row.get(0)).unwrap_or(LedgerState::Open);
    if !state.is_open() {
        return Ok(FailureOutcome::NotOpen);
    }
    let prev_count: i32 = row.get(1);
    let prev_sig: Option<String> = row.get(2);
    let sig = failure_sig.trim();
    let count = if prev_sig.as_deref() == Some(sig) && !sig.is_empty() {
        prev_count + 1
    } else {
        1
    };
    let cause = match Cause::recorded(cause_text) {
        Cause::Other => recovery::classify(None, cause_text),
        classified => classified,
    };
    let immediate_blocker = match cause {
        Cause::Authentication => Some(BlockerKind::Authentication),
        Cause::Permission => Some(BlockerKind::Permission),
        Cause::MissingBinary => Some(BlockerKind::MissingBinary),
        _ => None,
    };
    // Lost access lets the goal's independent steps go on, so it must not take the place of a blocker that stops them.
    if immediate_blocker.is_some()
        && state == LedgerState::Blocked
        && row.get::<_, Option<&str>>(3) == Some(BlockerKind::NoProgress.as_str())
    {
        return Ok(FailureOutcome::Blocked {
            kind: BlockerKind::NoProgress,
            reason: row.get(4),
            attempts: prev_count,
        });
    }
    let blocker_kind = immediate_blocker
        .or_else(|| (count >= MAX_NO_PROGRESS_FAILURES).then_some(BlockerKind::NoProgress));
    if let Some(kind) = blocker_kind {
        let reason = if detail.trim().is_empty() {
            cause.line().to_owned()
        } else {
            format!("{}: {}", cause.line(), crate::text::one_line(detail))
        };
        let next_action = match kind {
            BlockerKind::Authentication => {
                "ask owner to refresh credentials before retrying".to_owned()
            }
            BlockerKind::Permission | BlockerKind::AccessLost => {
                "ask owner for required access or narrow the request".to_owned()
            }
            BlockerKind::MissingBinary => {
                "restore the missing program or change the approach".to_owned()
            }
            _ => format!(
                "blocked after {count} identical failures without progress; review and change approach"
            ),
        };
        tx.execute(
            "UPDATE goals.request_ledger
             SET state = 'blocked', blocker_kind = $2, blocker_reason = $3,
                 next_action = $4, no_progress_count = $5, last_failure_sig = $6,
                 updated_at = now()
             WHERE ledger_id = $1",
            &[
                &ledger_id,
                &kind.as_str(),
                &reason,
                &next_action,
                &count,
                &sig,
            ],
        )
        .await?;
        return Ok(FailureOutcome::Blocked {
            kind,
            reason,
            attempts: count,
        });
    }
    let next_action = format!(
        "retry after failure ({count}/{MAX_NO_PROGRESS_FAILURES}): {}",
        crate::text::one_line(detail)
    );
    tx.execute(
        "UPDATE goals.request_ledger
         SET state = 'open', next_action = $2, no_progress_count = $3, last_failure_sig = $4,
             updated_at = now()
         WHERE ledger_id = $1",
        &[&ledger_id, &next_action, &count, &sig],
    )
    .await?;
    Ok(FailureOutcome::Retry {
        attempts: count,
        next_action,
    })
}

/// Records a run failure against every open owner request linked to `goal`.
/// Returns blocker reasons for any item that transitioned to `blocked`.
pub(super) async fn record_failure_for_goal(
    tx: &Transaction<'_>,
    goal: GoalId,
    failure_sig: &str,
    cause_text: &str,
    detail: &str,
) -> Result<Vec<String>, StoreError> {
    let ids = tx
        .query(
            "SELECT l.ledger_id
             FROM goals.request_ledger_goals lg
             JOIN goals.request_ledger l USING (ledger_id)
             WHERE lg.goal_id = $1
               AND l.state IN ('open', 'waiting', 'blocked')
             ORDER BY l.created_at, l.ledger_id",
            &[&goal.0],
        )
        .await?;
    let mut blockers = Vec::new();
    for row in ids {
        let ledger_id: Uuid = row.get(0);
        if let FailureOutcome::Blocked { reason, .. } =
            record_failure(tx, ledger_id, failure_sig, cause_text, detail).await?
        {
            blockers.push(reason);
        }
    }
    Ok(blockers)
}

/// Resets consecutive identical failure tracking after a run on `goal` makes verified progress.
pub(super) async fn record_progress_for_goal(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<u64, StoreError> {
    Ok(tx
        .execute(
            "UPDATE goals.request_ledger l
             SET no_progress_count = 0, last_failure_sig = NULL, updated_at = now()
             FROM goals.request_ledger_goals lg
             WHERE lg.ledger_id = l.ledger_id
               AND lg.goal_id = $1
               AND l.state IN ('open', 'waiting')",
            &[&goal.0],
        )
        .await?)
}

/// Clears a surfaced blocker when a stopped goal is resumed so execution can proceed again.
pub(super) async fn clear_blocker_for_goal(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<u64, StoreError> {
    Ok(tx
        .execute(
            "UPDATE goals.request_ledger l
             SET state = 'open',
                 blocker_kind = NULL,
                 blocker_reason = NULL,
                 no_progress_count = 0,
                 last_failure_sig = NULL,
                 updated_at = now()
             FROM goals.request_ledger_goals lg
             WHERE lg.ledger_id = l.ledger_id
               AND lg.goal_id = $1
               AND l.state = 'blocked'",
            &[&goal.0],
        )
        .await?)
}

/// Returns the first surfaced blocker reason that stops all of `goal`, on any owner request linked to it. Lost access
/// holds only the steps that need it (crate::goals::access).
pub(super) async fn blocked_reason_for_goal(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_opt(
            concat!(
                "SELECT l.blocker_reason
             FROM goals.request_ledger_goals lg
             JOIN goals.request_ledger l USING (ledger_id)
             WHERE lg.goal_id = $1 AND l.state = 'blocked' AND coalesce(l.blocker_kind, '') NOT IN ",
                super::access::kinds!(),
                "
             ORDER BY l.updated_at DESC, l.ledger_id
             LIMIT 1"
            ),
            &[&goal.0],
        )
        .await?
        .and_then(|row| row.get(0)))
}

/// Updates or closes owner request items linked to a goal that finished or stopped with a reason.
pub(super) async fn sync_goal_ended(
    tx: &Transaction<'_>,
    goal: GoalId,
    reason: EndReason,
    by: EndBy,
    result_or_note: &str,
) -> Result<u64, StoreError> {
    let rows = tx
        .query(
            "SELECT l.ledger_id
             FROM goals.request_ledger_goals lg
             JOIN goals.request_ledger l USING (ledger_id)
             WHERE lg.goal_id = $1
               AND l.state IN ('open', 'waiting', 'blocked')
             ORDER BY l.created_at, l.ledger_id",
            &[&goal.0],
        )
        .await?;
    let mut updated = 0;
    let remaining_sql = if matches!(reason, EndReason::Completed | EndReason::PersonEnded) {
        "SELECT g.goal_id FROM goals.request_ledger_goals lg
         JOIN goals.goals g USING (goal_id)
         WHERE lg.ledger_id = $1 AND lg.goal_id <> $2 AND g.state <> 'done'
         ORDER BY lg.linked_at, g.goal_id LIMIT 1"
    } else {
        "SELECT g.goal_id FROM goals.request_ledger_goals lg
         JOIN goals.goals g USING (goal_id)
         WHERE lg.ledger_id = $1 AND lg.goal_id <> $2 AND g.state = 'open'
         ORDER BY lg.linked_at, g.goal_id LIMIT 1"
    };
    for row in rows {
        let ledger_id: Uuid = row.get(0);
        if let Some(other) = tx.query_opt(remaining_sql, &[&ledger_id, &goal.0]).await? {
            let other_id: Uuid = other.get(0);
            let next = format!("follow goal {other_id}");
            if set_next_action(tx, ledger_id, LedgerState::Open, &next).await? {
                updated += 1;
            }
        } else if close_owner_request(tx, ledger_id, reason, by, result_or_note, None).await? {
            updated += 1;
        }
    }
    Ok(updated)
}

/// Closes an owner request item with an explicit reason. `ExplicitWithdrawal` and `PersonEnded`
/// require `EndBy::Person`; `Completed` requires a non-empty result and all linked goals done.
pub async fn close_owner_request(
    tx: &Transaction<'_>,
    ledger_id: Uuid,
    reason: EndReason,
    by: EndBy,
    result_or_note: &str,
    result_ref: Option<&str>,
) -> Result<bool, StoreError> {
    if matches!(
        reason,
        EndReason::ExplicitWithdrawal | EndReason::PersonEnded
    ) && by != EndBy::Person
    {
        return Ok(false);
    }
    let text = result_or_note.trim();
    if reason == EndReason::Completed {
        if text.is_empty() {
            return Ok(false);
        }
        let open_goal: bool = tx
            .query_one(
                "SELECT EXISTS (
                    SELECT 1 FROM goals.request_ledger_goals lg
                    JOIN goals.goals g USING (goal_id)
                    WHERE lg.ledger_id = $1 AND g.state <> 'done'
                )",
                &[&ledger_id],
            )
            .await?
            .get(0);
        if open_goal {
            return Ok(false);
        }
    }
    let state = match reason {
        EndReason::Completed => LedgerState::Done,
        EndReason::ExplicitWithdrawal => LedgerState::Withdrawn,
        EndReason::LossOfAccess => LedgerState::AccessLost,
        EndReason::TaskDeleted => LedgerState::Deleted,
        EndReason::PersonEnded => LedgerState::PersonEnded,
    };
    let result = (reason == EndReason::Completed).then_some(text);
    let note = (reason != EndReason::Completed && !text.is_empty()).then_some(text);
    let updated = tx
        .execute(
            "UPDATE goals.request_ledger
             SET state = $2, end_reason = $3, end_by = $4,
                 result = coalesce($5, result),
                 result_ref = coalesce($6, result_ref),
                 end_note = $7,
                 next_action = NULL,
                 blocker_kind = NULL,
                 blocker_reason = NULL,
                 closed_at = now(),
                 updated_at = now()
             WHERE ledger_id = $1 AND state IN ('open', 'waiting', 'blocked')",
            &[
                &ledger_id,
                &state.as_str(),
                &reason.as_str(),
                &by.as_str(),
                &result,
                &result_ref,
                &note,
            ],
        )
        .await?;
    Ok(updated > 0)
}

/// Reads open/waiting/blocked request ledger items first for restart recovery, ordered so
/// actionable open/waiting items precede already-blocked items, oldest first.
pub async fn open_items_for_recovery(
    tx: &Transaction<'_>,
    agent: Option<&AgentId>,
) -> Result<Vec<LedgerEntry>, StoreError> {
    let sql = format!(
        "SELECT {LEDGER_COLS}
         FROM goals.request_ledger l
         WHERE l.state IN ('open', 'waiting', 'blocked')
           AND ($1::text IS NULL OR l.agent = $1)
         ORDER BY (l.state = 'blocked'), l.updated_at, l.ledger_id"
    );
    let agent_s = agent.map(AgentId::as_str);
    Ok(tx
        .query(&sql, &[&agent_s])
        .await?
        .iter()
        .map(ledger_from_row)
        .collect())
}

pub async fn get_owner_request(
    tx: &Transaction<'_>,
    ledger_id: Uuid,
) -> Result<Option<LedgerEntry>, StoreError> {
    let sql = format!("SELECT {LEDGER_COLS} FROM goals.request_ledger l WHERE l.ledger_id = $1");
    Ok(tx
        .query_opt(&sql, &[&ledger_id])
        .await?
        .as_ref()
        .map(ledger_from_row))
}

pub async fn find_by_request_key(
    tx: &Transaction<'_>,
    request_key: &str,
) -> Result<Option<LedgerEntry>, StoreError> {
    let sql = format!("SELECT {LEDGER_COLS} FROM goals.request_ledger l WHERE l.request_key = $1");
    Ok(tx
        .query_opt(&sql, &[&request_key])
        .await?
        .as_ref()
        .map(ledger_from_row))
}

pub async fn list_owner_requests(
    tx: &Transaction<'_>,
    agent: &AgentId,
    include_closed: bool,
    limit: i64,
) -> Result<Vec<LedgerEntry>, StoreError> {
    let limit = limit.clamp(1, 200);
    let sql = format!(
        "SELECT {LEDGER_COLS}
         FROM goals.request_ledger l
         WHERE l.agent = $1
           AND ($2::bool OR l.state IN ('open', 'waiting', 'blocked'))
         ORDER BY (l.state NOT IN ('open', 'waiting', 'blocked')),
                  (l.state = 'blocked'),
                  l.updated_at DESC, l.ledger_id DESC
         LIMIT $3"
    );
    Ok(tx
        .query(&sql, &[&agent.as_str(), &include_closed, &limit])
        .await?
        .iter()
        .map(ledger_from_row)
        .collect())
}

/// Links a goal's owner request item once an intake decision finishes creating a cross-agent goal.
pub async fn link_goal_for_intake_decision(
    tx: &Transaction<'_>,
    decision_id: Uuid,
    goal_id: GoalId,
) -> Result<Option<Uuid>, StoreError> {
    let Some(row) = tx
        .query_opt(
            "SELECT ledger_id FROM goals.request_ledger WHERE intake_decision_id = $1",
            &[&decision_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let ledger_id: Uuid = row.get(0);
    let next = format!("follow goal {}", goal_id.0);
    link_goal(tx, ledger_id, goal_id, Some(&next)).await?;
    Ok(Some(ledger_id))
}

/// Idempotently registers a goal's initial unbound request row so closing before any task is
/// planned is blocked as `omitted_from_initial_plan`.
pub async fn register_initial_goal_request(
    tx: &Transaction<'_>,
    goal: GoalId,
    ledger_id: Option<Uuid>,
    summary: &str,
) -> Result<Option<GoalRequest>, StoreError> {
    let exists: bool = tx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM goals.goal_requests WHERE goal_id = $1 AND req_key = 'initial')",
            &[&goal.0],
        )
        .await?
        .get(0);
    if exists {
        return Ok(None);
    }
    let text = if summary.trim().is_empty() {
        "Fulfill goal request"
    } else {
        summary
    };
    register_request(
        tx,
        goal,
        NewGoalRequest {
            ledger_id,
            req_key: "initial",
            origin: RequestOrigin::Initial,
            summary: text,
            task_id: None,
            owner_message_id: None,
            next_action: Some("plan initial tasks for goal"),
        },
    )
    .await
    .map(Some)
}

/// Records a newly planned non-replacement task in `goals.goal_requests`, binding the goal's
/// unbound `initial` row first, or an unbound attached change row matching `owner_message_id`.
pub async fn sync_added_task(
    tx: &Transaction<'_>,
    goal: GoalId,
    task_id: TaskId,
    summary: &str,
    owner_message_id: Option<i64>,
) -> Result<GoalRequest, StoreError> {
    let ledger_id: Option<Uuid> = tx
        .query_opt(
            "SELECT ledger_id FROM goals.request_ledger_goals
             WHERE goal_id = $1 ORDER BY linked_at DESC, ledger_id LIMIT 1",
            &[&goal.0],
        )
        .await?
        .map(|row| row.get(0));
    let next = format!("complete task {}", crate::text::one_line(summary));
    if let Some(row) = tx
        .query_opt(
            "SELECT request_id FROM goals.goal_requests
             WHERE goal_id = $1
               AND (
                   req_key = 'initial'
                   OR (
                       origin = 'change'
                       AND req_key LIKE 'intake:%'
                       AND $2::bigint IS NOT NULL
                       AND owner_message_id = $2
                   )
               )
               AND status = 'open' AND task_id IS NULL
             ORDER BY (req_key <> 'initial'), created_at, request_id
             LIMIT 1 FOR UPDATE",
            &[&goal.0, &owner_message_id],
        )
        .await?
    {
        let request_id: Uuid = row.get(0);
        let sql = format!(
            "UPDATE goals.goal_requests
             SET task_id = $2, status = 'planned', next_action = $3,
                 ledger_id = coalesce(ledger_id, $4), updated_at = now()
             WHERE request_id = $1
             RETURNING {GOAL_REQ_COLS}"
        );
        let updated = tx
            .query_one(&sql, &[&request_id, &task_id.0, &next, &ledger_id])
            .await?;
        return Ok(goal_req_from_row(&updated));
    }
    let has_any: bool = tx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM goals.goal_requests WHERE goal_id = $1)",
            &[&goal.0],
        )
        .await?
        .get(0);
    let origin = if owner_message_id.is_some() {
        RequestOrigin::Change
    } else if !has_any {
        RequestOrigin::Initial
    } else {
        RequestOrigin::Independent
    };
    let req_key = format!("task:{}", task_id.0);
    register_request(
        tx,
        goal,
        NewGoalRequest {
            ledger_id,
            req_key: &req_key,
            origin,
            summary: if summary.trim().is_empty() {
                &req_key
            } else {
                summary
            },
            task_id: Some(task_id),
            owner_message_id,
            next_action: Some(&next),
        },
    )
    .await
}

/// Lists every run owned by `agent` with its core-recorded `last_report_at`, but no run of a duty's shell check.
pub async fn lead_runs(tx: &Transaction<'_>, agent: &AgentId) -> Result<Vec<OwnedRun>, StoreError> {
    let sql = format!(
        concat!(
            "SELECT r.run_id, g.goal_id, g.title, t.task_id, t.n, t.title, r.attempt,
                r.state, r.cause, m.name, r.last_report_at, r.state_at
         FROM goals.runs r
         JOIN goals.tasks t USING (task_id)
         JOIN goals.goals g USING (goal_id)
         LEFT JOIN {} m ON m.node_id = r.node_id
         WHERE g.agent = $1 AND NOT ",
            super::duty::carries_check!("g.goal_id"),
            " ORDER BY coalesce(r.last_report_at, r.state_at) DESC, r.attempt DESC, r.run_id"
        ),
        crate::nodes::NODE_NAMES
    );
    Ok(tx
        .query(&sql, &[&agent.as_str()])
        .await?
        .into_iter()
        .map(|row| OwnedRun {
            run_id: row.get(0),
            goal_id: row.get(1),
            goal_title: row.get(2),
            task_id: row.get(3),
            task_n: row.get(4),
            task_title: row.get(5),
            attempt: row.get(6),
            state: row.get(7),
            cause: row.get(8),
            node_name: row.get(9),
            last_report_at: row.get(10),
            state_at: row.get(11),
        })
        .collect())
}

/// Registers an initial, changed, or independent request on a goal. When `task_id` is `None`,
/// the row starts `open` (omitted from plan) and blocks goal completion until planned or withdrawn.
pub async fn register_request(
    tx: &Transaction<'_>,
    goal: GoalId,
    new: NewGoalRequest<'_>,
) -> Result<GoalRequest, StoreError> {
    lock(tx).await?;
    let req_key = new.req_key.trim();
    let summary = clipped_summary(new.summary);
    let next_ver: i32 = tx
        .query_one(
            "SELECT coalesce(max(version), 0) + 1 FROM goals.goal_requests
             WHERE goal_id = $1 AND req_key = $2",
            &[&goal.0, &req_key],
        )
        .await?
        .get(0);
    let status = if new.task_id.is_some() {
        RequestStatus::Planned
    } else {
        RequestStatus::Open
    };
    let next_action = new
        .next_action
        .map(crate::text::one_line)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if new.task_id.is_some() {
                "wait for task run verification".to_owned()
            } else {
                format!("plan task for request '{req_key}'")
            }
        });
    let sql = format!(
        "INSERT INTO goals.goal_requests (
            goal_id, ledger_id, req_key, version, origin, summary, status,
            task_id, owner_message_id, next_action
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         RETURNING {GOAL_REQ_COLS}"
    );
    let row = tx
        .query_one(
            &sql,
            &[
                &goal.0,
                &new.ledger_id,
                &req_key,
                &next_ver,
                &new.origin.as_str(),
                &summary,
                &status.as_str(),
                &new.task_id.map(|t| t.0),
                &new.owner_message_id,
                &next_action,
            ],
        )
        .await?;
    Ok(goal_req_from_row(&row))
}

/// Binds a planned task to an open (previously omitted) goal request.
pub async fn bind_task(
    tx: &Transaction<'_>,
    request_id: Uuid,
    task_id: TaskId,
    next_action: Option<&str>,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let next = next_action
        .map(crate::text::one_line)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "wait for task run verification".to_owned());
    let updated = tx
        .query_opt(
            "UPDATE goals.goal_requests
             SET task_id = $2, status = 'planned', end_reason = NULL, end_by = NULL,
                 end_note = NULL, next_action = $3, updated_at = now()
             WHERE request_id = $1 AND status IN ('open', 'deleted')
             RETURNING goal_id",
            &[&request_id, &task_id.0, &next],
        )
        .await?;
    if let Some(row) = updated {
        event(tx, Kind::Goal, row.get(0)).await?;
        return Ok(true);
    }
    Ok(false)
}

/// Replaces the current version of `req_key` with a new `change` version and invalidates the
/// earlier version's evidence without affecting independent requests in the same goal.
pub async fn replace_request(
    tx: &Transaction<'_>,
    goal: GoalId,
    req_key: &str,
    new_summary: &str,
    new_task_id: Option<TaskId>,
    owner_message_id: Option<i64>,
    next_action: Option<&str>,
) -> Result<Option<GoalRequest>, StoreError> {
    lock(tx).await?;
    let key = req_key.trim();
    let Some(old_row) = tx
        .query_opt(
            "SELECT request_id, ledger_id, version
             FROM goals.goal_requests
             WHERE goal_id = $1 AND req_key = $2
               AND status IN ('open', 'planned', 'satisfied', 'access_lost', 'deleted')
             FOR UPDATE",
            &[&goal.0, &key],
        )
        .await?
    else {
        return Ok(None);
    };
    let old_id: Uuid = old_row.get(0);
    let ledger_id: Option<Uuid> = old_row.get(1);
    let old_ver: i32 = old_row.get(2);
    let new_id = Uuid::new_v4();
    let status = if new_task_id.is_some() {
        RequestStatus::Planned
    } else {
        RequestStatus::Open
    };
    let summary = clipped_summary(new_summary);
    let next = next_action
        .map(crate::text::one_line)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if new_task_id.is_some() {
                format!("verify replacement for '{key}' v{}", old_ver + 1)
            } else {
                format!("plan replacement task for '{key}' v{}", old_ver + 1)
            }
        });
    // Mark the old row replaced before inserting the new version so the partial unique index frees
    // the active (goal_id, req_key) slot; the deferred FK validates replaced_by on commit.
    tx.execute(
        "UPDATE goals.goal_requests
         SET status = 'replaced',
             replaced_by = $2,
             end_reason = NULL,
             end_by = NULL,
             evidence_valid = false,
             evidence_invalidated_at = CASE WHEN evidence_ref IS NOT NULL THEN now() ELSE evidence_invalidated_at END,
             evidence_invalidated_by = CASE WHEN evidence_ref IS NOT NULL THEN $2 ELSE evidence_invalidated_by END,
             next_action = NULL,
             updated_at = now()
         WHERE request_id = $1",
        &[&old_id, &new_id],
    )
    .await?;
    let sql = format!(
        "INSERT INTO goals.goal_requests (
            request_id, goal_id, ledger_id, req_key, version, origin, summary, status,
            task_id, owner_message_id, next_action
         ) VALUES ($1, $2, $3, $4, $5, 'change', $6, $7, $8, $9, $10)
         RETURNING {GOAL_REQ_COLS}"
    );
    let row = tx
        .query_one(
            &sql,
            &[
                &new_id,
                &goal.0,
                &ledger_id,
                &key,
                &(old_ver + 1),
                &summary,
                &status.as_str(),
                &new_task_id.map(|t| t.0),
                &owner_message_id,
                &next,
            ],
        )
        .await?;
    Ok(Some(goal_req_from_row(&row)))
}

/// Automatically advances any active request linked to `old_task` when a replacement task is planned.
pub(super) async fn sync_replacement_for_task(
    tx: &Transaction<'_>,
    goal: GoalId,
    old_task: TaskId,
    new_task: TaskId,
    new_summary: &str,
    owner_message_id: Option<i64>,
) -> Result<bool, StoreError> {
    let Some(row) = tx
        .query_opt(
            "SELECT req_key FROM goals.goal_requests
             WHERE goal_id = $1 AND task_id = $2
               AND status IN ('open', 'planned', 'satisfied', 'access_lost', 'deleted')
             LIMIT 1",
            &[&goal.0, &old_task.0],
        )
        .await?
    else {
        return Ok(false);
    };
    let req_key: String = row.get(0);
    let replaced = replace_request(
        tx,
        goal,
        &req_key,
        new_summary,
        Some(new_task),
        owner_message_id,
        None,
    )
    .await?;
    if let Some(ref new_req) = replaced
        && let Some(msg) = owner_message_id
    {
        // Reconcile only attached change rows tied to the exact cited owner message (idempotent).
        tx.execute(
            "UPDATE goals.goal_requests
             SET status = 'replaced',
                 replaced_by = $2,
                 evidence_valid = false,
                 next_action = NULL,
                 updated_at = now()
             WHERE goal_id = $1
               AND origin = 'change'
               AND req_key LIKE 'intake:%'
               AND status = 'open'
               AND task_id IS NULL
               AND owner_message_id = $3",
            &[&goal.0, &new_req.request_id, &msg],
        )
        .await?;
    }
    Ok(replaced.is_some())
}

/// Drops the active request bound to `task_id` because the person explicitly withdrew it,
/// without requiring a replacement.
pub async fn withdraw_request_for_task(
    tx: &Transaction<'_>,
    goal: GoalId,
    task_id: TaskId,
    owner_message_id: i64,
    note: &str,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let note = note.trim();
    let updated = tx
        .execute(
            "UPDATE goals.goal_requests
             SET status = 'withdrawn',
                 end_reason = 'explicit_withdrawal',
                 end_by = 'person',
                 end_message_id = $3,
                 end_note = nullif($4, ''),
                 evidence_valid = false,
                 next_action = NULL,
                 updated_at = now()
             WHERE goal_id = $1 AND task_id = $2
               AND status IN ('open', 'planned', 'satisfied', 'access_lost', 'deleted')",
            &[&goal.0, &task_id.0, &owner_message_id, &note],
        )
        .await?;
    if updated > 0 {
        // Reconcile only attached withdrawal rows tied to the exact cited owner message (idempotent).
        tx.execute(
            "UPDATE goals.goal_requests
             SET status = 'withdrawn',
                 end_reason = 'explicit_withdrawal',
                 end_by = 'person',
                 end_message_id = $2,
                 end_note = nullif($3, ''),
                 evidence_valid = false,
                 next_action = NULL,
                 updated_at = now()
             WHERE goal_id = $1
               AND origin = 'change'
               AND req_key LIKE 'intake:%'
               AND status = 'open'
               AND task_id IS NULL
               AND owner_message_id = $2",
            &[&goal.0, &owner_message_id, &note],
        )
        .await?;
    }
    Ok(updated > 0)
}

/// Drops a request directly because the person explicitly withdrew it, without requiring a replacement.
pub async fn withdraw_request(
    tx: &Transaction<'_>,
    goal: GoalId,
    req_key: &str,
    owner_message_id: i64,
    note: &str,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let note = note.trim();
    let updated = tx
        .execute(
            "UPDATE goals.goal_requests
             SET status = 'withdrawn',
                 end_reason = 'explicit_withdrawal',
                 end_by = 'person',
                 end_message_id = $3,
                 end_note = nullif($4, ''),
                 evidence_valid = false,
                 next_action = NULL,
                 updated_at = now()
             WHERE goal_id = $1 AND req_key = $2
               AND status IN ('open', 'planned', 'satisfied', 'access_lost', 'deleted')",
            &[&goal.0, &req_key.trim(), &owner_message_id, &note],
        )
        .await?;
    if updated > 0 {
        event(tx, Kind::Goal, goal.0).await?;
    }
    Ok(updated > 0)
}

/// Records loss of access on a request as a distinct reason from withdrawal, task deletion, or person end.
pub async fn mark_request_access_lost(
    tx: &Transaction<'_>,
    goal: GoalId,
    req_key: &str,
    note: &str,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let note = note.trim();
    let updated = tx
        .execute(
            "UPDATE goals.goal_requests
             SET status = 'access_lost',
                 end_reason = 'loss_of_access',
                 end_by = 'core',
                 end_note = nullif($3, ''),
                 evidence_valid = false,
                 next_action = 'restore access or obtain owner withdrawal',
                 updated_at = now()
             WHERE goal_id = $1 AND req_key = $2
               AND status IN ('open', 'planned', 'satisfied', 'deleted')",
            &[&goal.0, &req_key.trim(), &note],
        )
        .await?;
    if updated > 0 {
        event(tx, Kind::Goal, goal.0).await?;
    }
    Ok(updated > 0)
}

/// Marks requests linked to a dropped task as `task_deleted` without waiving the request.
/// Preserves explicit owner withdrawals, replacements, access loss, and person ends.
pub(super) async fn mark_request_task_deleted(
    tx: &Transaction<'_>,
    task: TaskId,
    why: &str,
) -> Result<u64, StoreError> {
    let note = why.trim();
    Ok(tx
        .execute(
            "UPDATE goals.goal_requests
             SET status = 'deleted',
                 end_reason = 'task_deleted',
                 end_by = 'agent',
                 end_note = nullif($2, ''),
                 evidence_valid = false,
                 next_action = 'restore or replace deleted task, or obtain explicit owner withdrawal',
                 updated_at = now()
             WHERE task_id = $1
               AND status IN ('open', 'planned', 'satisfied')",
            &[&task.0, &note],
        )
        .await?)
}

/// Marks unresolved requests on a goal as `person_ended` when the owner ends the goal themselves.
/// Preserves completed, explicitly withdrawn, replaced, access-lost, and task-deleted history.
pub(super) async fn mark_request_person_ended(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<u64, StoreError> {
    Ok(tx
        .execute(
            "UPDATE goals.goal_requests
             SET status = 'person_ended',
                 end_reason = 'person_ended',
                 end_by = 'person',
                 evidence_valid = false,
                 next_action = NULL,
                 updated_at = now()
             WHERE goal_id = $1
               AND status IN ('open', 'planned')",
            &[&goal.0],
        )
        .await?)
}

/// Records verified run evidence for one request version, refusing replaced versions, wrong tasks,
/// rechecked tasks, unverified runs, and blank evidence references.
pub async fn record_request_evidence(
    tx: &Transaction<'_>,
    goal: GoalId,
    req_key: &str,
    run_id: RunId,
    evidence_ref: &str,
) -> Result<EvidenceRecorded, StoreError> {
    lock(tx).await?;
    let ev = evidence_ref.trim();
    if ev.is_empty() {
        return Ok(EvidenceRecorded::EmptyRef);
    }
    let Some(row) = tx
        .query_opt(
            "SELECT request_id, status, task_id
             FROM goals.goal_requests
             WHERE goal_id = $1 AND req_key = $2
             ORDER BY version DESC LIMIT 1
             FOR UPDATE",
            &[&goal.0, &req_key.trim()],
        )
        .await?
    else {
        return Ok(EvidenceRecorded::NotFound);
    };
    let request_id: Uuid = row.get(0);
    let status = RequestStatus::parse(row.get(1)).unwrap_or(RequestStatus::Open);
    if status == RequestStatus::Replaced {
        return Ok(EvidenceRecorded::StaleReplaced);
    }
    if !matches!(status, RequestStatus::Open | RequestStatus::Planned) {
        return Ok(EvidenceRecorded::NotActive(status));
    }
    let Some(req_task_id): Option<Uuid> = row.get(2) else {
        return Ok(EvidenceRecorded::WrongTask);
    };
    let Some(run_row) = tx
        .query_opt(
            "SELECT r.task_id, r.state, t.state, t.recheck,
                    EXISTS (SELECT 1 FROM goals.tasks newer
                            WHERE newer.goal_id = t.goal_id
                              AND newer.needs->>'replaces' = t.n::text)
             FROM goals.runs r JOIN goals.tasks t USING (task_id)
             WHERE r.run_id = $1 AND t.goal_id = $2",
            &[&run_id.0, &goal.0],
        )
        .await?
    else {
        return Ok(EvidenceRecorded::NotVerified);
    };
    let run_task_id: Uuid = run_row.get(0);
    let run_state: &str = run_row.get(1);
    let task_state: &str = run_row.get(2);
    let recheck: bool = run_row.get(3);
    let task_replaced: bool = run_row.get(4);
    if run_task_id != req_task_id || task_replaced {
        return Ok(EvidenceRecorded::WrongTask);
    }
    if recheck {
        return Ok(EvidenceRecorded::TaskRechecked);
    }
    if !matches!(run_state, "proven" | "accepted") || task_state != "done" {
        return Ok(EvidenceRecorded::NotVerified);
    }
    tx.execute(
        "UPDATE goals.goal_requests
         SET status = 'satisfied',
             end_reason = 'completed',
             end_by = 'core',
             evidence_run_id = $2,
             evidence_ref = $3,
             evidence_valid = true,
             next_action = NULL,
             updated_at = now()
         WHERE request_id = $1",
        &[&request_id, &run_id.0, &ev],
    )
    .await?;
    event(tx, Kind::Goal, goal.0).await?;
    Ok(EvidenceRecorded::Recorded)
}

/// Automatically attaches verified evidence when a run finishes `proven`/`accepted`, ignoring
/// replaced, withdrawn, deleted, or access-lost requests so delayed old successes never revive them.
pub(super) async fn sync_request_evidence_for_run(
    tx: &Transaction<'_>,
    run_id: RunId,
) -> Result<u64, StoreError> {
    let ev = format!("run:{}", run_id.0);
    Ok(tx
        .execute(
            "UPDATE goals.goal_requests q
             SET status = 'satisfied',
                 end_reason = 'completed',
                 end_by = 'core',
                 evidence_run_id = r.run_id,
                 evidence_ref = $2,
                 evidence_valid = true,
                 next_action = NULL,
                 updated_at = now()
             FROM goals.runs r JOIN goals.tasks t USING (task_id)
             WHERE r.run_id = $1
               AND q.task_id = r.task_id
               AND q.status = 'planned'
               AND r.state IN ('proven', 'accepted')
               AND t.state = 'done'
               AND NOT t.recheck
               AND NOT EXISTS (SELECT 1 FROM goals.tasks newer
                               WHERE newer.goal_id = t.goal_id
                                 AND newer.needs->>'replaces' = t.n::text)",
            &[&run_id.0, &ev],
        )
        .await?)
}

/// Automatically attaches completed linked-goal evidence when `HAND_BACK` finishes a delegated
/// parent task without running a direct worker run on the parent task.
pub(super) async fn sync_request_evidence_for_linked_goal(
    tx: &Transaction<'_>,
    parent_task: TaskId,
    child_goal: GoalId,
) -> Result<u64, StoreError> {
    let ev = format!("goal:{}", child_goal.0);
    Ok(tx
        .execute(
            "UPDATE goals.goal_requests q
             SET status = 'satisfied',
                 end_reason = 'completed',
                 end_by = 'core',
                 evidence_run_id = NULL,
                 evidence_ref = $3,
                 evidence_valid = true,
                 next_action = NULL,
                 updated_at = now()
             FROM goals.tasks t
             JOIN goals.goals child ON child.task_id = t.task_id
             WHERE t.task_id = $1
               AND child.goal_id = $2
               AND q.task_id = t.task_id
               AND q.status = 'planned'
               AND child.state = 'done'
               AND t.state = 'done'
               AND NOT t.recheck
               AND NOT EXISTS (SELECT 1 FROM goals.tasks newer
                               WHERE newer.goal_id = t.goal_id
                                 AND newer.needs->>'replaces' = t.n::text)",
            &[&parent_task.0, &child_goal.0, &ev],
        )
        .await?)
}

/// Restores goal requests and owner ledger items that were marked `person_ended` by the done
/// mark at `done_at` when the owner undoes that done mark.
pub(super) async fn restore_after_undo_done(
    tx: &Transaction<'_>,
    goal: GoalId,
    done_at: SystemTime,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE goals.goal_requests
         SET status = CASE WHEN task_id IS NOT NULL THEN 'planned' ELSE 'open' END,
             end_reason = NULL,
             end_by = NULL,
             next_action = coalesce(
                 next_action,
                 CASE WHEN task_id IS NOT NULL THEN 'complete task' ELSE 'plan task for request' END
             ),
             updated_at = now()
         WHERE goal_id = $1
           AND status = 'person_ended'
           AND end_reason = 'person_ended'
           AND end_by = 'person'
           AND updated_at = $2",
        &[&goal.0, &done_at],
    )
    .await?;
    let next = format!("follow goal {}", goal.0);
    tx.execute(
        "UPDATE goals.request_ledger l
         SET state = 'open',
             end_reason = NULL,
             end_by = NULL,
             end_note = NULL,
             next_action = $3,
             closed_at = NULL,
             updated_at = now()
         FROM goals.request_ledger_goals lg
         WHERE lg.ledger_id = l.ledger_id
           AND lg.goal_id = $1
           AND l.state = 'person_ended'
           AND l.end_reason = 'person_ended'
           AND l.end_by = 'person'
           AND l.closed_at = $2",
        &[&goal.0, &done_at, &next],
    )
    .await?;
    Ok(())
}

/// Reopens only missing or stale work on a goal, preserving validly satisfied independent effects
/// and explicit owner withdrawals.
pub async fn reopen_missing_for_goal(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Vec<GoalRequest>, StoreError> {
    lock(tx).await?;
    let cmp = compare_for_end(tx, goal).await?;
    let mut reopened = Vec::new();
    let sql = format!(
        "UPDATE goals.goal_requests
         SET status = 'open',
             end_reason = NULL,
             end_by = NULL,
             end_note = NULL,
             evidence_valid = false,
             evidence_invalidated_at = CASE WHEN evidence_ref IS NOT NULL THEN now() ELSE evidence_invalidated_at END,
             next_action = $3,
             updated_at = now()
         WHERE goal_id = $1 AND req_key = $2 AND status IN ('deleted', 'satisfied')
         RETURNING {GOAL_REQ_COLS}"
    );
    for gap in cmp.gaps {
        if matches!(
            gap.status,
            RequestStatus::Deleted | RequestStatus::Satisfied
        ) {
            let next = format!("reopen missing work for '{}'", gap.req_key);
            if let Some(row) = tx.query_opt(&sql, &[&goal.0, &gap.req_key, &next]).await? {
                reopened.push(goal_req_from_row(&row));
            }
        }
    }
    if !reopened.is_empty() {
        event(tx, Kind::Goal, goal.0).await?;
    }
    Ok(reopened)
}

/// Compares a goal's initial requests, valid changes, and independent requests result-by-result
/// before the goal may end. Goals with no rows in `goals.goal_requests` pass unchanged.
pub async fn compare_for_end(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<EndComparison, StoreError> {
    let rows = tx
        .query(
            "SELECT q.req_key, q.version, q.origin, q.summary, q.status, q.end_reason,
                    q.next_action, q.evidence_valid, q.evidence_ref, q.task_id,
                    r.state AS run_state, t.state AS task_state, coalesce(t.recheck, false) AS recheck,
                    EXISTS (SELECT 1 FROM goals.tasks newer
                            WHERE newer.goal_id = q.goal_id
                              AND t.n IS NOT NULL
                              AND newer.needs->>'replaces' = t.n::text) AS task_replaced,
                    (q.evidence_run_id IS NULL AND EXISTS (
                        SELECT 1 FROM goals.goals child
                        WHERE child.task_id = q.task_id
                          AND child.state = 'done'
                          AND q.evidence_ref = 'goal:' || child.goal_id::text
                    )) AS linked_goal_done,
                    goals.step_skipped(q.task_id) IS NOT NULL AS skipped
             FROM goals.goal_requests q
             LEFT JOIN goals.tasks t ON t.task_id = q.task_id
             LEFT JOIN goals.runs r ON r.run_id = q.evidence_run_id
             WHERE q.goal_id = $1
             ORDER BY q.created_at, q.req_key, q.version",
            &[&goal.0],
        )
        .await?;
    let mut satisfied = Vec::new();
    let mut kept_independent = Vec::new();
    let mut withdrawn = Vec::new();
    let mut invalidated = Vec::new();
    let mut gaps = Vec::new();
    for row in rows {
        let req_key: String = row.get(0);
        let version: i32 = row.get(1);
        let origin = RequestOrigin::parse(row.get(2)).unwrap_or(RequestOrigin::Initial);
        let summary: String = row.get(3);
        let status = RequestStatus::parse(row.get(4)).unwrap_or(RequestStatus::Open);
        let end_reason = row.get::<_, Option<&str>>(5).and_then(EndReason::parse);
        let next_action = row.get::<_, Option<String>>(6);
        let evidence_valid: bool = row.get(7);
        let evidence_ref: Option<String> = row.get(8);
        let task_id: Option<Uuid> = row.get(9);
        let run_state: Option<String> = row.get(10);
        let task_state: Option<String> = row.get(11);
        let recheck: bool = row.get(12);
        let task_replaced: bool = row.get(13);
        let linked_goal_done: bool = row.get(14);

        match status {
            RequestStatus::Replaced => {
                invalidated.push(format!("{req_key}@{version}"));
            }
            RequestStatus::Withdrawn => {
                withdrawn.push(req_key);
            }
            RequestStatus::PersonEnded => {}
            // Its task's condition is false, so there is no result to compare (lina#675).
            RequestStatus::Planned if row.get("skipped") => {}
            RequestStatus::Satisfied => {
                let backing_ok = evidence_valid
                    && evidence_ref
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
                    && task_id.is_some()
                    && (matches!(run_state.as_deref(), Some("proven" | "accepted"))
                        || linked_goal_done)
                    && task_state.as_deref() == Some("done")
                    && !recheck
                    && !task_replaced;
                if backing_ok {
                    if origin == RequestOrigin::Independent {
                        kept_independent.push(req_key.clone());
                    }
                    satisfied.push(req_key);
                } else {
                    gaps.push(EndGap {
                        next_action: next_action.unwrap_or_else(|| {
                            format!("re-verify request '{req_key}' with fresh evidence")
                        }),
                        req_key,
                        version,
                        origin,
                        status,
                        end_reason,
                        summary,
                        reason: "stale_evidence".to_owned(),
                    });
                }
            }
            RequestStatus::Open => {
                let reason = if origin == RequestOrigin::Initial && task_id.is_none() {
                    "omitted_from_initial_plan"
                } else {
                    "missing_work"
                };
                gaps.push(EndGap {
                    next_action: next_action
                        .unwrap_or_else(|| format!("plan task for request '{req_key}'")),
                    req_key,
                    version,
                    origin,
                    status,
                    end_reason,
                    summary,
                    reason: reason.to_owned(),
                });
            }
            RequestStatus::Planned => {
                gaps.push(EndGap {
                    next_action: next_action
                        .unwrap_or_else(|| format!("verify task for request '{req_key}'")),
                    req_key,
                    version,
                    origin,
                    status,
                    end_reason,
                    summary,
                    reason: "unverified".to_owned(),
                });
            }
            RequestStatus::Deleted => {
                gaps.push(EndGap {
                    next_action: next_action.unwrap_or_else(|| {
                        format!("replace deleted task for '{req_key}' or record explicit owner withdrawal")
                    }),
                    req_key,
                    version,
                    origin,
                    status,
                    end_reason,
                    summary,
                    reason: "task_deleted".to_owned(),
                });
            }
            RequestStatus::AccessLost => {
                gaps.push(EndGap {
                    next_action: next_action.unwrap_or_else(|| {
                        format!(
                            "restore access for '{req_key}' or obtain explicit owner withdrawal"
                        )
                    }),
                    req_key,
                    version,
                    origin,
                    status,
                    end_reason,
                    summary,
                    reason: "loss_of_access".to_owned(),
                });
            }
        }
    }
    Ok(EndComparison {
        ready: gaps.is_empty(),
        satisfied,
        kept_independent,
        withdrawn,
        invalidated,
        gaps,
    })
}

pub async fn requests_for_goal(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Vec<GoalRequest>, StoreError> {
    let sql = format!(
        "SELECT {GOAL_REQ_COLS} FROM goals.goal_requests
         WHERE goal_id = $1 ORDER BY created_at, req_key, version"
    );
    Ok(tx
        .query(&sql, &[&goal.0])
        .await?
        .iter()
        .map(goal_req_from_row)
        .collect())
}

/// A digest line for an item of the request ledger. `summary` stands between `before` and `after`.
#[derive(Default)]
pub(super) struct DigestLine {
    pub before: String,
    pub summary: String,
    pub after: String,
    /// Where the person's message with the request is, if the item names it.
    pub turn: Option<Uuid>,
    pub message: Option<i64>,
    /// The intake decision, which is also the turn that delivers the request to a goal of another agent.
    pub decision: Option<Uuid>,
    /// The summary is what the person sent, not a title the agent gave.
    pub sent: bool,
}

/// Compact digest lines for a goal's request ledger items, empty when none exist.
pub(super) async fn digest_lines(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Vec<DigestLine>, StoreError> {
    let mut lines = Vec::new();
    let owner_rows = tx
        .query(
            "SELECT l.state, l.summary, l.next_action, l.blocker_reason, l.result, l.turn_id, l.owner_message_id,
                 l.intake_decision_id IS NOT NULL OR l.owner_message_id IS NOT NULL, l.intake_decision_id
             FROM goals.request_ledger_goals lg
             JOIN goals.request_ledger l USING (ledger_id)
             WHERE lg.goal_id = $1
             ORDER BY (l.state NOT IN ('open', 'waiting', 'blocked')), l.updated_at, l.ledger_id",
            &[&goal.0],
        )
        .await?;
    for row in owner_rows {
        let state: &str = row.get(0);
        let next: Option<&str> = row.get(2);
        let blocker: Option<&str> = row.get(3);
        let result: Option<&str> = row.get(4);
        let mut after = String::new();
        if let Some(next) = next {
            after.push_str(&format!("; next: {next}"));
        }
        if let Some(blocker) = blocker {
            after.push_str(&format!("; blocker: {blocker}"));
        }
        if let Some(result) = result {
            after.push_str(&format!("; result: {result}"));
        }
        lines.push(DigestLine {
            before: format!("[{state}] "),
            summary: row.get(1),
            after,
            turn: row.get(5),
            message: row.get(6),
            sent: row.get(7),
            decision: row.get(8),
        });
    }
    for req in requests_for_goal(tx, goal).await? {
        let mut line = format!(
            "{} v{} ({}, {})",
            req.req_key,
            req.version,
            req.origin.as_str(),
            req.status.as_str()
        );
        if let Some(reason) = req.end_reason {
            line.push_str(&format!(" [{}]", reason.as_str()));
        }
        if let Some(next) = req.next_action.as_deref() {
            line.push_str(&format!("; next: {next}"));
        }
        if req.status == RequestStatus::Replaced {
            line.push_str("; prior evidence invalidated");
        }
        lines.push(DigestLine {
            before: line,
            ..DigestLine::default()
        });
    }
    Ok(lines)
}
