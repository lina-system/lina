//! Built-in, read-only routine checks that report a fixed core-worded line with no model turn
//! (lina#1772), plus one-line notices when a model-needing routine fails.

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use super::cron::RoutineError;
use super::{Due, Fire, TargetKind, event, lock};
use crate::goals;
use crate::outgoing;
use crate::permissions::redact;
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::{self, Notice, NoticeId, failure::Cause};

pub(super) const HEADER: &str = "\u{1e}lina-check-v1 ";
const TITLE_LIMIT: usize = 120;

const FIRE_REPORTED: &str = "INSERT INTO public.fires
    (routine_id, slot, missed, gap_from, gap_to, turn_id, fired_at, outcome, dispatch, routine_revision)
    VALUES ($1, $2, $3, $4, $5, NULL, $6, 'reported', 'reported', $7)";

const FIND_TURN_FIRE: &str = "SELECT f.routine_id, r.name, r.zone, f.slot
    FROM public.fires f
    JOIN public.routines r USING (routine_id)
    WHERE f.turn_id = $1 AND r.keeper = $2 AND f.outcome IS NULL AND NOT f.quiet
        AND f.reading_crossed IS DISTINCT FROM true AND r.job IS NULL
    FOR UPDATE OF f";

const MARK_FIRE_FAILED: &str = "UPDATE public.fires
    SET outcome = 'failed', reason = $3
    WHERE routine_id = $1 AND slot = $2 AND outcome IS NULL AND NOT quiet
        AND reading_crossed IS DISTINCT FROM true";

/// Read-only check executed directly by the core without waking a model or running a shell script.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BuiltinCheck {
    Count,
    State {
        target_kind: TargetKind,
        target_id: Uuid,
    },
    Deadline {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_kind: Option<TargetKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_id: Option<Uuid>,
    },
}

impl BuiltinCheck {
    pub fn validate(&self) -> Result<(), RoutineError> {
        if let Some((TargetKind::Task, _)) = self.target() {
            return Err(RoutineError::BuiltinCheckInvalid);
        }
        if let Self::Deadline {
            target_kind,
            target_id,
        } = self
            && target_kind.is_some() != target_id.is_some()
        {
            return Err(RoutineError::BuiltinCheckInvalid);
        }
        Ok(())
    }

    pub fn target(&self) -> Option<(TargetKind, Uuid)> {
        match self {
            Self::Count => None,
            Self::State {
                target_kind,
                target_id,
            } => Some((*target_kind, *target_id)),
            Self::Deadline {
                target_kind: Some(kind),
                target_id: Some(id),
            } => Some((*kind, *id)),
            Self::Deadline { .. } => None,
        }
    }

    /// Parses the CLI form: `""` clears, otherwise `count`, `state:<goal|todo>:<uuid>`, or
    /// `deadline[:<goal|todo>:<uuid>]`.
    pub fn parse_cli(raw: &str) -> Result<Option<Self>, RoutineError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let parts: Vec<&str> = trimmed.split(':').collect();
        let parsed = match parts.as_slice() {
            ["count"] | ["open_todos"] => Self::Count,
            ["deadline"] => Self::Deadline {
                target_kind: None,
                target_id: None,
            },
            ["state", kind, id] => Self::State {
                target_kind: TargetKind::parse(kind).ok_or(RoutineError::BuiltinCheckInvalid)?,
                target_id: Uuid::parse_str(id).map_err(|_| RoutineError::BuiltinCheckInvalid)?,
            },
            ["deadline", kind, id] => Self::Deadline {
                target_kind: Some(
                    TargetKind::parse(kind).ok_or(RoutineError::BuiltinCheckInvalid)?,
                ),
                target_id: Some(
                    Uuid::parse_str(id).map_err(|_| RoutineError::BuiltinCheckInvalid)?,
                ),
            },
            _ => return Err(RoutineError::BuiltinCheckInvalid),
        };
        parsed.validate()?;
        Ok(Some(parsed))
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Count => "Built-in open to-dos count check",
            Self::State { .. } => "Built-in state check",
            Self::Deadline { .. } => "Built-in deadline check",
        }
    }
}

pub(super) fn split(prompt: &str) -> (Option<BuiltinCheck>, &str) {
    let Some(rest) = prompt.strip_prefix(HEADER) else {
        return (None, prompt);
    };
    let (json, body) = match rest.split_once('\n') {
        Some((line, body)) => (line, body),
        None => (rest, ""),
    };
    match serde_json::from_str::<BuiltinCheck>(json) {
        Ok(check) if check.validate().is_ok() => (Some(check), body),
        _ => (None, prompt),
    }
}

pub(super) fn encode(check: &BuiltinCheck, body: &str) -> String {
    let spec = serde_json::to_string(check).expect("builtin check serializes");
    format!("{HEADER}{spec}\n{body}")
}

fn clean_single_line(raw: &str, max_chars: usize) -> String {
    let redacted = redact::stored(raw);
    let collapsed = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{truncated}…")
    } else {
        truncated
    }
}

fn deterministic_id(scope: &str, routine_id: Uuid, slot: DateTime<Utc>) -> Uuid {
    let mut hasher = Sha256::new();
    hasher.update(scope.as_bytes());
    hasher.update(b":");
    hasher.update(routine_id.as_bytes());
    hasher.update(b":");
    hasher.update(slot.timestamp_micros().to_be_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

pub(super) fn failure_cause(cause: Cause) -> &'static str {
    match cause {
        Cause::Unreachable => "model gateway unavailable.",
        Cause::Limit { .. } => "model rate limit reached.",
        Cause::Refused => "model request refused.",
        Cause::EndedEarly => "model run ended early.",
        Cause::Repeated => "model run stopped after repeated failures.",
        Cause::Store => "store error.",
    }
}

pub(super) async fn evaluate(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    name: &str,
    check: &BuiltinCheck,
    zone: &str,
    now: DateTime<Utc>,
) -> Result<String, StoreError> {
    let label = clean_single_line(name, TITLE_LIMIT);
    let line = match check {
        BuiltinCheck::Count => {
            let count = goals::follow_up::open_todo_count(tx, keeper).await?;
            let noun = if count == 1 { "to-do" } else { "to-dos" };
            format!("{label}: {count} open {noun}.")
        }
        BuiltinCheck::State {
            target_kind,
            target_id,
        } => {
            let kind = target_kind.as_str();
            match goals::follow_up::target_state(tx, keeper, kind, *target_id).await? {
                Some((state, title)) => {
                    format!(
                        "{label}: {kind} '{}' is {}.",
                        clean_single_line(&title, TITLE_LIMIT),
                        clean_single_line(&state, 32)
                    )
                }
                None => format!("{label}: {kind} {target_id} was not found."),
            }
        }
        BuiltinCheck::Deadline {
            target_kind: Some(target_kind),
            target_id: Some(target_id),
        } => {
            let kind = target_kind.as_str();
            let tz: Tz = zone.parse().unwrap_or(Tz::UTC);
            let today = now.with_timezone(&tz).date_naive();
            match goals::follow_up::target_deadline(tx, keeper, kind, *target_id).await? {
                Some((state, title, Some(due))) if state != "open" => {
                    format!(
                        "{label}: {kind} '{}' is {} (was due {due}).",
                        clean_single_line(&title, TITLE_LIMIT),
                        clean_single_line(&state, 32)
                    )
                }
                Some((state, title, None)) if state != "open" => {
                    format!(
                        "{label}: {kind} '{}' is {}.",
                        clean_single_line(&title, TITLE_LIMIT),
                        clean_single_line(&state, 32)
                    )
                }
                Some((_, title, Some(due))) => {
                    let title = clean_single_line(&title, TITLE_LIMIT);
                    let days = (due - today).num_days();
                    if days < 0 {
                        format!("{label}: {kind} '{title}' is overdue (due {due}).")
                    } else if days == 0 {
                        format!("{label}: {kind} '{title}' is due today ({due}).")
                    } else if days == 1 {
                        format!("{label}: {kind} '{title}' is due {due} (in 1 day).")
                    } else {
                        format!("{label}: {kind} '{title}' is due {due} (in {days} days).")
                    }
                }
                Some((_, title, None)) => {
                    format!(
                        "{label}: {kind} '{}' has no deadline.",
                        clean_single_line(&title, TITLE_LIMIT)
                    )
                }
                None => format!("{label}: {kind} {target_id} was not found."),
            }
        }
        BuiltinCheck::Deadline { .. } => {
            let tz: Tz = zone.parse().unwrap_or(Tz::UTC);
            let today = now.with_timezone(&tz).date_naive();
            let (next, overdue) = goals::follow_up::next_deadline(tx, keeper, today).await?;
            match next {
                Some((kind, title, due)) if overdue > 0 => format!(
                    "{label}: next deadline is {kind} '{}' due {due} ({overdue} overdue).",
                    clean_single_line(&title, TITLE_LIMIT)
                ),
                Some((kind, title, due)) => format!(
                    "{label}: next deadline is {kind} '{}' due {due}.",
                    clean_single_line(&title, TITLE_LIMIT)
                ),
                None => format!("{label}: no open deadlines."),
            }
        }
    };
    Ok(clean_single_line(&line, 300))
}

pub(super) async fn emit_report(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    conversation: Uuid,
    routine_id: Uuid,
    zone: &str,
    slot: DateTime<Utc>,
    line: &str,
) -> Result<(), StoreError> {
    let slot_us = slot.timestamp_micros();
    let nid = NoticeId(deterministic_id("routine-report", routine_id, slot));
    let once_key = format!("routine-report:{routine_id}:{slot_us}");
    let uid = format!("core:routine:{routine_id}:{slot_us}");
    talk::notice_add_once(
        tx,
        keeper,
        nid,
        Notice::Word(line),
        None,
        outgoing::Kind::Report,
        &once_key,
        zone,
        false,
    )
    .await?;
    talk::point::core_note(tx, keeper, conversation, &uid, line, serde_json::json!({})).await?;
    Ok(())
}

/// Finishes a claimed scheduled occurrence of a built-in read-only check without a model turn.
pub(super) async fn fire(
    tx: &Transaction<'_>,
    due: &Due,
    fire: Fire,
    check: &BuiltinCheck,
) -> Result<(), StoreError> {
    let line = evaluate(tx, &due.keeper, &due.name, check, &due.zone, fire.at).await?;
    let gap_from = fire.gap_from.map(SystemTime::from);
    let gap_to = fire.gap_to.map(SystemTime::from);
    tx.execute(
        FIRE_REPORTED,
        &[
            &due.routine.0,
            &SystemTime::from(fire.slot),
            &fire.missed,
            &gap_from,
            &gap_to,
            &SystemTime::from(fire.at),
            &due.revision,
        ],
    )
    .await?;
    emit_report(
        tx,
        &due.keeper,
        due.conversation,
        due.routine.0,
        &due.zone,
        fire.slot,
        &line,
    )
    .await?;
    Ok(())
}

/// Records a failed model-needing routine turn with its cause and emits one notice line.
/// Caller holds `events::LOCK` and has verified the turn is still `queued` or `running`.
pub async fn record_turn_failure(
    tx: &Transaction<'_>,
    agent: &AgentId,
    turn_id: Uuid,
    cause: Cause,
) -> Result<(), StoreError> {
    lock(tx).await?;
    let Some(row) = tx
        .query_opt(FIND_TURN_FIRE, &[&turn_id, &agent.as_str()])
        .await?
    else {
        return Ok(());
    };
    let routine_id: Uuid = row.get(0);
    let name: String = row.get(1);
    let zone: String = row.get(2);
    let slot: DateTime<Utc> = row.get::<_, SystemTime>(3).into();
    let cause_text = failure_cause(cause);
    let reason = format!("Missed: {cause_text}");
    if tx
        .execute(
            MARK_FIRE_FAILED,
            &[&routine_id, &SystemTime::from(slot), &reason],
        )
        .await?
        == 0
    {
        return Ok(());
    }
    let label = clean_single_line(&name, TITLE_LIMIT);
    let line = clean_single_line(&format!("Missed routine '{label}': {cause_text}"), 300);
    let slot_us = slot.timestamp_micros();
    let nid = NoticeId(deterministic_id("routine-missed", routine_id, slot));
    let once_key = format!("routine-missed:{routine_id}:{slot_us}");
    talk::notice_add_once(
        tx,
        agent,
        nid,
        Notice::Word(&line),
        None,
        outgoing::Kind::Notice,
        &once_key,
        &zone,
        true,
    )
    .await?;
    event(tx, routine_id).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cli_and_header_round_trip() {
        assert_eq!(BuiltinCheck::parse_cli("").unwrap(), None);
        assert_eq!(
            BuiltinCheck::parse_cli("count").unwrap(),
            Some(BuiltinCheck::Count)
        );
        let id = Uuid::new_v4();
        let state = BuiltinCheck::parse_cli(&format!("state:goal:{id}"))
            .unwrap()
            .unwrap();
        assert_eq!(
            state,
            BuiltinCheck::State {
                target_kind: TargetKind::Goal,
                target_id: id,
            }
        );
        let encoded = encode(&state, "Watch goal");
        assert_eq!(split(&encoded), (Some(state), "Watch goal"));

        let deadline = BuiltinCheck::parse_cli("deadline").unwrap().unwrap();
        assert_eq!(
            deadline,
            BuiltinCheck::Deadline {
                target_kind: None,
                target_id: None,
            }
        );
        assert!(BuiltinCheck::parse_cli("state:goal:not-a-uuid").is_err());
        assert!(BuiltinCheck::parse_cli("deadline:goal").is_err());
        assert!(BuiltinCheck::parse_cli(&format!("state:task:{id}")).is_err());
        assert!(BuiltinCheck::parse_cli(&format!("deadline:task:{id}")).is_err());
        assert!(
            BuiltinCheck::State {
                target_kind: TargetKind::Task,
                target_id: id,
            }
            .validate()
            .is_err()
        );
        assert!(
            BuiltinCheck::Deadline {
                target_kind: Some(TargetKind::Todo),
                target_id: None,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn clean_single_line_collapses_newlines_and_redacts_secrets() {
        let cleaned = clean_single_line("Ship\nPassword: synthetic-secret-42", 120);
        assert!(!cleaned.contains('\n'), "{cleaned:?}");
        assert!(!cleaned.contains("synthetic-secret-42"), "{cleaned:?}");
    }

    #[test]
    fn deterministic_id_is_stable_per_scope_routine_and_slot() {
        let id = Uuid::new_v4();
        let slot = DateTime::parse_from_rfc3339("2030-01-01T08:00:00Z")
            .unwrap()
            .to_utc();
        let later = DateTime::parse_from_rfc3339("2030-01-01T09:00:00Z")
            .unwrap()
            .to_utc();
        assert_eq!(
            deterministic_id("routine-report", id, slot),
            deterministic_id("routine-report", id, slot)
        );
        assert_ne!(
            deterministic_id("routine-report", id, slot),
            deterministic_id("routine-report", id, later)
        );
        assert_ne!(
            deterministic_id("routine-report", id, slot),
            deterministic_id("routine-missed", id, slot)
        );
    }
}
