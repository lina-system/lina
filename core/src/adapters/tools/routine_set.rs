//! routine_set: sets or updates a scheduled routine, monitor, or one-time follow-up in this conversation.

use std::time::SystemTime;

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::json;
use uuid::Uuid;

use super::{Ctx, Needs, Step, Tools, arg_str, err};
use crate::scheduler::{self, BuiltinCheck, Direction, RoutineChange, RoutineKind, TargetKind};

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
            "state": {"type": "string", "enum": ["on", "off"], "description": "'off' pauses a routine, 'on' resumes it"}
        }, "name"),
        Step::Other,
        None,
        |args| arg_str(args, "name").to_owned(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let name = args["name"]
                .as_str()
                .ok_or_else(|| err("routine_set needs a name"))?;
            let zone = args["zone"].as_str();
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
                        .ok_or_else(|| {
                            err("direction must be above, below, at_least, or at_most")
                        })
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
                on: args["state"].as_str().map(|s| s == "on"),
                reason: args["reason"].as_str(),
                measure: args["measure"].as_str(),
                direction,
                threshold,
                unit: args["unit"].as_str(),
                deadline,
                at,
                target_kind,
                target_id,
                ..Default::default()
            };
            let now = SystemTime::now().into();
            match ctx
                .store
                .scoped(&ctx.agent, async |tx| {
                    scheduler::routine_set(tx, &ctx.agent, ctx.conv, name, change, now).await
                })
                .await
            {
                Ok(Ok(id)) => Ok(json!({"set": name, "id": id.0})),
                Ok(Err(e)) => Err(err(e.to_string())),
                Err(e) => Err(err(e.to_string())),
            }
        },
    );
}
