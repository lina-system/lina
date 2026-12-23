//! routine_set: sets or updates a scheduled routine, monitor, or one-time follow-up in this conversation.

use std::time::SystemTime;

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Ctx, Needs, Step, Tools, arg_str, err};
use crate::scheduler::{
    self, BuiltinCheck, Direction, EndOutcome, EndRequest, RoutineChange, RoutineKind, TargetKind,
};
use crate::store::{AgentId, Transaction};

const SCHEDULE_FIELDS: &[&str] = &[
    "kind",
    "cron",
    "zone",
    "check_script",
    "builtin_check",
    "condition",
    "reason",
    "measure",
    "direction",
    "threshold",
    "unit",
    "deadline",
    "at",
    "target_kind",
    "target_id",
    "prompt",
    "state",
    "occurrence_key",
    "volunteered",
    "promised_report_at",
    "stop_condition",
];

fn has_any(args: &Value, keys: &[&str]) -> bool {
    keys.iter().any(|key| args.get(*key).is_some())
}

pub async fn apply(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conv: Uuid,
    args: &Value,
    now: DateTime<Utc>,
) -> Result<Value, Value> {
    let name = args["name"]
        .as_str()
        .ok_or_else(|| err("routine_set needs a name"))?;
    let has_wait = args.get("external_wait_reason").is_some();
    let has_end = args.get("end_reason").is_some()
        || args.get("end_evidence").is_some()
        || args.get("end_alternatives").is_some();
    if has_wait && (has_end || has_any(args, SCHEDULE_FIELDS)) {
        return Err(err(
            "external_wait_reason cannot be combined with schedule fields or end_reason",
        ));
    }
    if has_end && has_any(args, SCHEDULE_FIELDS) {
        return Err(err(
            "end_reason cannot be combined with schedule fields or external_wait_reason",
        ));
    }
    if has_wait {
        let wait_reason = match args.get("external_wait_reason") {
            Some(v) if v.is_null() => None,
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| err("external_wait_reason must be a string or null"))?,
            ),
            None => None,
        };
        let Some(id) = scheduler::routine_id_by_name(tx, agent, name)
            .await
            .map_err(|e| err(e.to_string()))?
        else {
            return Err(err(format!(
                "no live routine, monitor, or follow-up named {name:?}"
            )));
        };
        let Some(next_due) = scheduler::record_external_wait(tx, agent, id, wait_reason)
            .await
            .map_err(|e| err(e.to_string()))?
        else {
            return Err(err(format!("{name:?} is not active")));
        };
        let wait_value = wait_reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or(Value::Null, |s| json!(s));
        return Ok(json!({
            "id": id.0,
            "name": name,
            "external_wait_reason": wait_value,
            "next_due": next_due.to_rfc3339(),
        }));
    }
    if has_end {
        let end_reason = args
            .get("end_reason")
            .and_then(Value::as_str)
            .ok_or_else(|| err("end_reason must be user_stopped, fulfilled, unattainable, or stop_condition_met"))?;
        let end_evidence = match args.get("end_evidence") {
            None => None,
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| err("end_evidence must be a string"))?,
            ),
        };
        let end_alternatives: Vec<&str> = match args.get("end_alternatives") {
            None => Vec::new(),
            Some(v) => v
                .as_array()
                .ok_or_else(|| err("end_alternatives must be an array of strings"))?
                .iter()
                .map(|item| {
                    item.as_str()
                        .ok_or_else(|| err("end_alternatives entries must be strings"))
                })
                .collect::<Result<_, _>>()?,
        };
        if end_reason != "unattainable" && !end_alternatives.is_empty() {
            return Err(err(
                "end_alternatives is only valid when end_reason is unattainable",
            ));
        }
        let request = match end_reason {
            "user_stopped" => EndRequest::UserStop { note: end_evidence },
            "fulfilled" => EndRequest::Fulfilled {
                evidence: end_evidence,
            },
            "stop_condition_met" => EndRequest::StopConditionMet {
                evidence: end_evidence.unwrap_or(""),
            },
            "unattainable" => EndRequest::Unattainable {
                evidence: end_evidence.unwrap_or(""),
                alternatives: &end_alternatives,
            },
            _ => {
                return Err(err(
                    "end_reason must be user_stopped, fulfilled, unattainable, or stop_condition_met",
                ));
            }
        };
        let Some(id) = scheduler::routine_id_by_name(tx, agent, name)
            .await
            .map_err(|e| err(e.to_string()))?
        else {
            return Err(err(format!(
                "no live routine, monitor, or follow-up named {name:?}"
            )));
        };
        return match scheduler::end_check(tx, agent, id, request)
            .await
            .map_err(|e| err(e.to_string()))?
        {
            Ok(EndOutcome::Ended { reason, report_uid }) => Ok(json!({
                "id": id.0,
                "ended": name,
                "end_reason": reason.as_str(),
                "report_uid": report_uid,
            })),
            Ok(EndOutcome::AlreadyEnded) => Ok(json!({
                "id": id.0,
                "name": name,
                "already_ended": true,
            })),
            Ok(EndOutcome::NotFound) => Err(err(format!(
                "no live routine, monitor, or follow-up named {name:?}"
            ))),
            Err(e) => Err(err(e.to_string())),
        };
    }

    let zone = args["zone"].as_str();
    let on = args
        .get("state")
        .map(|v| match v.as_str() {
            Some("on") => Ok(true),
            Some("off") => Ok(false),
            _ => Err(err("state must be on or off")),
        })
        .transpose()?;
    let kind = args
        .get("kind")
        .map(|v| {
            v.as_str()
                .and_then(RoutineKind::parse)
                .ok_or_else(|| err("kind must be routine, monitor, or follow_up"))
        })
        .transpose()?;
    let direction = args
        .get("direction")
        .map(|v| {
            v.as_str()
                .and_then(Direction::parse)
                .ok_or_else(|| err("direction must be above, below, at_least, or at_most"))
        })
        .transpose()?;
    let threshold = args
        .get("threshold")
        .map(|v| {
            v.as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(|| err("threshold must be a finite number"))
        })
        .transpose()?;
    let deadline = args
        .get("deadline")
        .map(|v| {
            let raw = v
                .as_str()
                .ok_or_else(|| err("deadline must be a timestamp string"))?;
            parse_time(raw, zone).map_err(err)
        })
        .transpose()?;
    let at = args
        .get("at")
        .map(|v| {
            let raw = v
                .as_str()
                .ok_or_else(|| err("at must be a timestamp string"))?;
            parse_time(raw, zone).map_err(err)
        })
        .transpose()?;
    let promised_report_at = args
        .get("promised_report_at")
        .map(|v| {
            let raw = v
                .as_str()
                .ok_or_else(|| err("promised_report_at must be a timestamp string"))?;
            parse_time(raw, zone).map_err(err)
        })
        .transpose()?;
    let target_kind = args
        .get("target_kind")
        .map(|v| {
            v.as_str()
                .and_then(TargetKind::parse)
                .ok_or_else(|| err("target_kind must be goal, todo, or task"))
        })
        .transpose()?;
    let target_id = args
        .get("target_id")
        .map(|v| {
            v.as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or_else(|| err("target_id must be a UUID"))
        })
        .transpose()?;
    let occurrence_key = args
        .get("occurrence_key")
        .map(|v| {
            v.as_str()
                .ok_or_else(|| err("occurrence_key must be a string"))
        })
        .transpose()?;
    let volunteered = args
        .get("volunteered")
        .map(|v| {
            v.as_bool()
                .ok_or_else(|| err("volunteered must be a boolean"))
        })
        .transpose()?;
    let stop_condition = args
        .get("stop_condition")
        .map(|v| {
            v.as_str()
                .ok_or_else(|| err("stop_condition must be a string"))
        })
        .transpose()?;
    let builtin_check = match args.get("builtin_check") {
        None => None,
        Some(v) if v.is_null() => Some(None),
        Some(v) => {
            let parsed: BuiltinCheck = serde_json::from_value(v.clone()).map_err(|_| {
                err("builtin_check must be {kind: count|state|deadline, target_kind?, target_id?}")
            })?;
            parsed.validate().map_err(|e| err(e.to_string()))?;
            Some(Some(parsed))
        }
    };
    let change = RoutineChange {
        kind,
        cron: args["cron"].as_str(),
        zone,
        check_script: args
            .get("check_script")
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| err("check_script needs a filename"))
            })
            .transpose()?,
        builtin_check,
        condition: args["condition"].as_str(),
        prompt: args["prompt"].as_str(),
        on,
        reason: args["reason"].as_str(),
        measure: args["measure"].as_str(),
        direction,
        threshold,
        unit: args["unit"].as_str(),
        deadline,
        at,
        target_kind,
        target_id,
        occurrence_key,
        volunteered,
        promised_report_at,
        stop_condition,
    };
    match scheduler::routine_set(tx, agent, conv, name, change, now)
        .await
        .map_err(|e| err(e.to_string()))?
    {
        Ok(id) => Ok(json!({"set": name, "id": id.0})),
        Err(e) => Err(err(e.to_string())),
    }
}

fn parse_time(raw: &str, zone: Option<&str>) -> Result<DateTime<Utc>, String> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Ok(dt.to_utc());
    }
    let Some(zone) = zone else {
        return Err("timestamp needs an RFC 3339 offset or a zone".to_owned());
    };
    let tz: Tz = zone
        .parse()
        .map_err(|_| format!("unknown time zone {zone:?}"))?;
    let naive = NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M"))
        .or_else(|_| NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S"))
        .or_else(|_| NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M"))
        .map_err(|_| format!("invalid timestamp {raw:?}"))?;
    tz.from_local_datetime(&naive)
        .single()
        .map(|dt| dt.to_utc())
        .ok_or_else(|| format!("ambiguous or nonexistent local time {raw:?} in {zone}"))
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "routine_set",
        "Create or change a routine, monitor, or one-time follow-up in this conversation. A routine repeats on cron with zone and prompt. A monitor (kind 'monitor') checks a condition on cron/zone until deadline and sends one card if crossed; it requires reason, measure, direction, threshold, unit, deadline, cron, and zone. A follow-up (kind 'follow_up') fires once at a future time (at) in zone with prompt, optionally linked to a goal or todo (target_kind, target_id), and drops if that target closes before its time. state 'off' pauses and 'on' resumes a routine only.",
        obj!({
            "name": {"type": "string", "description": "Short name of the routine, monitor, or follow-up; the same name updates the same active entry"},
            "kind": {"type": "string", "enum": ["routine", "monitor", "follow_up"], "description": "Entry kind: repeating routine (default), threshold monitor, or one-time follow-up"},
            "cron": {"type": "string", "description": "Five fields (min hour dom mon dow) at least 15 minutes apart, for routine or monitor"},
            "zone": {"type": "string", "description": "IANA time zone of the person's wall clock, e.g. 'Asia/Seoul'"},
            "check_script": {"type": "string", "description": "Optional filename of a pre-installed executable in routine-checks. Omit unless the operator installed a script file; pass an empty string to clear it."},
            "builtin_check": {"type": ["object", "null"], "description": "Optional built-in read-only check that reports a fixed core-worded line with no model turn ({kind: count|state|deadline, target_kind?: goal|todo, target_id?: uuid}). Pass null to clear it.", "properties": {"kind": {"type": "string", "enum": ["count", "state", "deadline"]}, "target_kind": {"type": "string", "enum": ["goal", "todo"]}, "target_id": {"type": "string"}}, "required": ["kind"], "additionalProperties": false},
            "condition": {"type": "string", "description": "Legacy single-line condition for a routine header. Omit for kind 'monitor' or 'follow_up'; pass an empty string to remove it from a routine."},
            "reason": {"type": "string", "description": "For kind 'monitor', why this monitor exists"},
            "measure": {"type": "string", "description": "For kind 'monitor', what quantity is measured"},
            "direction": {"type": "string", "enum": ["above", "below", "at_least", "at_most"], "description": "For kind 'monitor', crossing direction"},
            "threshold": {"type": "number", "description": "For kind 'monitor', finite numeric threshold"},
            "unit": {"type": "string", "description": "For kind 'monitor', unit of measure"},
            "deadline": {"type": "string", "description": "For kind 'monitor', RFC 3339 or local timestamp in zone when watching ends"},
            "at": {"type": "string", "description": "For kind 'follow_up', future RFC 3339 or local timestamp in zone to look again once"},
            "target_kind": {"type": "string", "enum": ["goal", "todo", "task"], "description": "Optional target kind for a follow-up"},
            "target_id": {"type": "string", "description": "Optional UUID of the goal, to-do, or task a follow-up is about"},
            "prompt": {"type": "string", "description": "What to do at each run, when a monitor crosses, or when a follow-up fires"},
            "state": {"type": "string", "enum": ["on", "off"], "description": "'off' pauses a routine, 'on' resumes it"},
            "occurrence_key": {"type": "string", "description": "Optional stable key for this occurrence; repeating a request with the same key resumes the existing entry"},
            "volunteered": {"type": "boolean", "description": "True when the agent volunteered this check"},
            "promised_report_at": {"type": "string", "description": "For a routine or monitor, RFC 3339 or local timestamp in zone for a promised report preserved across interval changes"},
            "stop_condition": {"type": "string", "description": "For a routine, its own single-line stop condition. Pass an empty string to clear it."},
            "external_wait_reason": {"type": ["string", "null"], "description": "Record (or pass null/empty to clear) an external wait on this active entry while keeping its next check. Do not combine with schedule fields or end_reason."},
            "end_reason": {"type": "string", "enum": ["user_stopped", "fulfilled", "unattainable", "stop_condition_met"], "description": "End an active entry with an explicit reason instead of modifying its schedule. Do not combine with schedule fields or external_wait_reason."},
            "end_evidence": {"type": "string", "description": "Supporting evidence for end_reason (required for unattainable and stop_condition_met; optional note for user_stopped or fulfilled)."},
            "end_alternatives": {"type": "array", "items": {"type": "string"}, "description": "Alternatives posted with end_evidence into the originating conversation before ending as unattainable (at least one required)."}
        }, "name"),
        Step::Other,
        None,
        |args| arg_str(args, "name").to_owned(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let now = SystemTime::now().into();
            ctx.store
                .scoped(&ctx.agent, async |tx| {
                    Ok(apply(tx, &ctx.agent, ctx.conv, &args, now).await)
                })
                .await
                .map_err(|e| err(e.to_string()))?
        },
    );
}
