use serde_json::{Value, json};

use super::{Ctx, Needs, Step, Tools, err, refuse};
use crate::permissions::redact;
use crate::scheduler::{self, Outcome, Recorded};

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
            let reason = args["reason"].as_str().map(redact::stored)
                .filter(|s| valid_fields && !s.trim().is_empty())
                .ok_or_else(|| err("routine_report_failure takes one non-empty reason"))?;
            record(ctx, Outcome::Failed { reason }).await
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
