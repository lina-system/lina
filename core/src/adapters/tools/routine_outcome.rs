use std::time::SystemTime;

use serde_json::{Value, json};

use super::{Ctx, Needs, Step, Tools, err, refuse};
use crate::permissions::redact;
use crate::scheduler::{self, Outcome, ReadingOutcome, Recorded};

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "routine_no_update",
        "Finish this routine quietly when the check succeeded and there is nothing to tell the person. The run is recorded as quiet only if every other call of this turn returns a result that did not fail. A check that could not finish calls routine_report_failure instead.",
        obj!({}, []),
        Step::Other,
        None,
        |_| String::new(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            if args != json!({}) {
                return Err(err("routine_no_update takes no arguments"));
            }
            record(ctx, Outcome::Quiet).await
        },
    );
    tools.add(
        "routine_report_failure",
        "Record that this routine could not finish. Give a short reason without credentials or private values. For a failed scheduled mail count with a known provider error code, set source to mail_count and give that exact code as the reason. Omit source when uncertain.",
        obj!({"reason": {"type": "string", "minLength": 1}, "source":{"type":"string","enum":["mail_count"]}}, "reason"),
        Step::Other,
        None,
        |_| String::new(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let valid_fields = args.as_object().is_some_and(|o| {
                o.len() == 1 || (o.len() == 2 && args["source"] == "mail_count")
            });
            let reason = args["reason"]
                .as_str()
                .map(redact::stored)
                .filter(|s| valid_fields && !s.trim().is_empty())
                .ok_or_else(|| err("routine_report_failure takes one non-empty reason"))?;
            record(ctx, Outcome::Failed { reason }).await
        },
    );
    tools.add(
        "monitor_report_reading",
        "Record a verified numeric reading for this monitor check after reading the source with a tool or supplying a short evidence note. The core compares value against the monitor's stored direction and threshold, posts one card if crossed, refuses readings without evidence or after a failed tool call in this turn, and keeps watching quietly if not. If no verified reading could be obtained, call routine_report_failure instead.",
        obj!({
            "value": {"type": "number", "description": "Verified finite numeric reading"},
            "note": {"type": "string", "description": "Short evidence note without secrets; required when no tool call in this turn read the source"}
        }, "value"),
        Step::Other,
        None,
        |_| String::new(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let value = args["value"]
                .as_f64()
                .filter(|v| v.is_finite())
                .ok_or_else(|| err("monitor_report_reading needs a finite numeric value"))?;
            let note = args.get("note").and_then(Value::as_str);
            let now = SystemTime::now().into();
            Ok(ctx
                .tx(async |tx| {
                    match scheduler::record_reading(
                        tx,
                        &ctx.agent,
                        ctx.conv,
                        ctx.turn,
                        value,
                        note,
                        now,
                    )
                    .await?
                    {
                        ReadingOutcome::Crossed {
                            value,
                            threshold,
                            card_written,
                        } => Ok(json!({
                            "crossed": true,
                            "value": value,
                            "threshold": threshold,
                            "card_written": card_written
                        })),
                        ReadingOutcome::NotCrossed { value, threshold } => Ok(json!({
                            "crossed": false,
                            "value": value,
                            "threshold": threshold
                        })),
                        ReadingOutcome::AlreadyCrossed => {
                            Ok(json!({"crossed": false, "already_crossed": true}))
                        }
                        ReadingOutcome::Ended => refuse("This monitor has already ended"),
                        ReadingOutcome::Superseded => {
                            refuse("This monitor was changed after this check started")
                        }
                        ReadingOutcome::AlreadyRecorded => {
                            refuse("This run already recorded a reading")
                        }
                        ReadingOutcome::AlreadyFailed => {
                            refuse("This run already reported a failure")
                        }
                        ReadingOutcome::FailedRead { reason } => refuse(format!(
                            "{reason} Cannot record a reading after a failed read."
                        )),
                        ReadingOutcome::NoEvidence => refuse(
                            "Provide a short evidence note or read the source with a tool before recording a reading",
                        ),
                        ReadingOutcome::InvalidValue => {
                            refuse("Reading value must be a finite number")
                        }
                        ReadingOutcome::NotMonitor => {
                            refuse("This turn is not a structured monitor check")
                        }
                    }
                })
                .await)
        },
    );
}

async fn record(ctx: Ctx, outcome: Outcome) -> Result<Value, Value> {
    Ok(ctx
        .tx(async |tx| {
            match scheduler::record(tx, &ctx.agent, ctx.conv, ctx.turn, &outcome).await? {
                Recorded::Taken => Ok(json!({"recorded": true})),
                Recorded::Hidden => {
                    refuse("This run already reported a failure, so it stays failed")
                }
                Recorded::Refused => refuse("This routine has no pending result for this turn"),
            }
        })
        .await)
}
