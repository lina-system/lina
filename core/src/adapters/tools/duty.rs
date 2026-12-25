//! duty: lists, sets, changes, pauses, resumes and ends the agent's own standing duties.

use std::time::SystemTime;

use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Ctx, Needs, Step, Tools, arg_str, err, parse_args, refuse};
use crate::goals::{self, CheckSpec, DutyChange, DutyId, DutyMove};
use crate::permissions::policy;
use crate::quoted::{self, Quoted};

const BUDGET: usize = 16_000;
const DESCRIPTION: &str = "Look after something that never finishes: dependencies stay current, a nightly run stays green, a deadline is kept. A check without a model runs on a schedule and answers ok, violation or unknown. A violation opens one goal for its incident, and only a later ok closes the incident. Until then the same kind of violation joins that incident and the duty opens no second goal, even after the goal ended: a stopped goal can be resumed, and a done goal is never reopened but gets a new goal that follows it when the person asks. Use a routine for a scheduled report and a follow-up for one later look. list shows your duties, their latest checks, incidents and receipts. set makes a duty, or changes the one named by id: a field left out keeps its value. pause and end stop its checks and leave a goal it opened running; resume starts them again. The check's last output line is one JSON object: {\"result\":\"ok\",\"evidence\":\"...\"} or {\"result\":\"violation\",\"kind\":\"short-slug\",\"evidence\":\"...\"}. Name one kind of violation in a check, and give states that can fail independently a duty each, so one cannot hide the other. The check must read the current state: anything else, a failure or a timeout counts as unknown, never as ok.";

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "duty",
        DESCRIPTION,
        obj!({
            "action": {"type": "string", "enum": ["list", "set", "pause", "resume", "end"]},
            "id": {"type": "string", "description": "The duty's id. Leave it out to list all of yours or to set a new one"},
            "why": {"type": "string", "description": "For pause and end: why, in one sentence"},
            "title": {"type": "string", "description": "What the duty looks after, in a few words"},
            "target": {"type": "string", "description": "The one thing the check reads, such as a repository or a deadline"},
            "criteria": {"type": "string", "description": "What must hold, in the person's words"},
            "actions": {"type": "array", "items": {"type": "string"}, "description": "What a goal of this duty may do. It grants no permission"},
            "check": {"type": "object", "description": "Either file, a reviewed pre-check in the core's folder, or script, a shell script for a node, with what the node needs", "properties": {
                "file": {"type": "string"},
                "script": {"type": "string"},
                "needs": {"type": "object", "properties": {
                    "os": {"type": "string", "enum": ["linux", "macos"]},
                    "memory": {"type": "integer"}, "gpu_memory": {"type": "integer"},
                    "gpu_vendor": {"type": "string", "enum": ["nvidia", "amd", "apple"]},
                    "steady": {"type": "boolean"}, "fast_link": {"type": "boolean"}
                }}
            }},
            "cron": {"type": "string", "description": "When to check: five fields, at least 15 minutes apart"},
            "zone": {"type": "string", "description": "The IANA time zone cron is read in"},
            "until": {"type": "string", "description": "An RFC 3339 time at which the duty ends by itself"}
        }, "action"),
        Step::Goal,
        Some(BUDGET),
        |args| {
            let what = [arg_str(args, "title"), arg_str(args, "id")];
            let what = what.into_iter().find(|text| !text.is_empty());
            format!("{} {}", arg_str(args, "action"), what.unwrap_or_default()).trim().to_owned()
        },
        Ctx::new(needs),
        |ctx, args, _| async move { run(&ctx, args).await },
    );
}

async fn run(ctx: &Ctx, mut args: Value) -> Result<Value, Value> {
    let fields = args.as_object_mut().expect("the tool table checked it");
    let mut take = |name: &str| match fields.remove(name) {
        None => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.trim().to_owned()),
        Some(_) => Err(err(format!("{name} must be a string"))),
    };
    let (action, id, why) = (take("action")?, take("id")?, take("why")?);
    let id = match id.as_str() {
        "" => None,
        id => Some(DutyId(
            Uuid::parse_str(id).map_err(|_| err("id must be a duty's id"))?,
        )),
    };
    if action == "set" {
        let change: DutyChange = parse_args("duty", args)?;
        if let Some(CheckSpec::Shell { script, .. }) = &change.check {
            policy::check_shell_command(script).map_err(err)?;
        }
        return Ok(ctx
            .tx(async |tx| {
                let set =
                    goals::duty_set(tx, &ctx.agent, id, change, SystemTime::now().into()).await?;
                match set {
                    Ok(id) => shown(goals::duties(tx, Some(&ctx.agent), Some(id)).await?),
                    Err(error) => refuse(error.to_string()),
                }
            })
            .await);
    }
    ensure!(
        fields.is_empty(),
        format!("{action} takes only an id and a why")
    );
    if action == "list" {
        return Ok(ctx
            .tx(async |tx| shown(goals::duties(tx, Some(&ctx.agent), id).await?))
            .await);
    }
    let Some(id) = id else {
        return Err(err(format!("{action} needs the duty's id")));
    };
    ensure!(
        action == "resume" || !why.is_empty(),
        format!("{action} needs a why")
    );
    let to = match action.as_str() {
        "pause" => DutyMove::Pause(&why),
        "resume" => DutyMove::Resume,
        "end" => DutyMove::End(&why),
        _ => return Err(err("action must be list, set, pause, resume or end")),
    };
    Ok(ctx
        .tx(async |tx| {
            match goals::duty_move(tx, &ctx.agent, id, to, SystemTime::now().into()).await? {
                Ok(()) => shown(goals::duties(tx, Some(&ctx.agent), Some(id)).await?),
                Err(error) => refuse(error.to_string()),
            }
        })
        .await)
}

/// The duties as a model reads them: every word a check returned moves into the quoted block.
fn shown(duties: Vec<Value>) -> Result<Value, super::ToolErr> {
    let duties: Vec<Value> = duties.into_iter().map(quoting).collect();
    Ok(json!({"duties": duties}))
}

fn quoting(mut duty: Value) -> Value {
    let time = |at: &Value| {
        at.as_i64()
            .and_then(|at| DateTime::from_timestamp(at, 0))
            .map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true))
            .unwrap_or_default()
    };
    let mut said: Vec<(String, String, String)> = Vec::new();
    let mut say = |name: String, at: &Value, kind: &Value, text: &Value| {
        let words = [kind, text].map(|v| v.as_str().unwrap_or_default());
        let words = words.into_iter().filter(|w| !w.is_empty());
        said.push((name, time(at), words.collect::<Vec<_>>().join(": ")));
    };
    if let Some(good) = duty["last_good"].as_object_mut()
        && let Some(evidence) = good.remove("evidence")
    {
        say(
            "last good check".into(),
            &good["at"],
            &Value::Null,
            &evidence,
        );
    }
    for incident in duty["incidents"].as_array_mut().into_iter().flatten() {
        let kind = incident["kind"].take();
        let name = format!("incident {}", incident["sequence"]);
        say(name, &incident["opened_at"], &kind, &Value::Null);
        incident
            .as_object_mut()
            .expect("an incident is an object")
            .remove("kind");
    }
    for check in duty["checks"].take().as_array().into_iter().flatten() {
        let name = format!("check, {}", check["result"].as_str().unwrap_or_default());
        say(name, &check["at"], &check["kind"], &check["evidence"]);
    }
    let items: Vec<Quoted<'_>> = said
        .iter()
        .map(|(source, date, text)| Quoted {
            source,
            date,
            origin: "the duty's check",
            text,
        })
        .collect();
    duty["checks"] = json!(quoted::block(&items));
    duty
}
