//! exclude: stops keeping one kind of detail from now on, or releases it, on the person's word alone.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Ctx, Needs, Step, Tools, arg_str, err, parse_args};
use crate::memory::exclusion::{self, Change};
use crate::memory::forget::ForgetError;

const BUDGET: usize = 2_000;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Exclude,
    Release,
    List,
}

#[derive(Deserialize)]
struct Arguments {
    action: Action,
    detail: Option<String>,
    #[serde(default)]
    values: Vec<String>,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "exclude",
        "Stop keeping one kind of detail from now on, when the person says to use it now without keeping it, or not to keep it in future. Call it in that same turn, before any other tool that writes or sends something: the value then serves this turn only, and when the turn ends the whole sentence that states it leaves the records. What you wrote with the value earlier in this turn keeps it: a to-do, goal, standing duty, report, routine, note, feed proposal, sent message, file, or the record of a command. If there is any, tell the person which, and never say that the value is kept nowhere. It binds every agent, also when the person states the detail again, until they release it in words. It erases nothing kept before: use forget for that. When it is unclear whether they mean the past record or the future, ask, and call neither.",
        obj!({
            "action": {"type": "string", "enum": ["exclude", "release", "list"], "description": "release only when the person says LINA may keep the detail again; stating it again is no release"},
            "detail": {"type": "string", "description": "The kind of detail in the person's own words and never its value, such as studio room number"},
            "values": {"type": "array", "items": {"type": "string"}, "description": "The value itself in the exact words of the current message, such as KX2031 or Dana Reed. Pass it whenever the message states it: then the turn's other messages and results, the pages it read and its notices lose it too, and later calls that would write it are refused"}
        }, "action"),
        Step::Memory,
        Some(BUDGET),
        |args| arg_str(args, "detail").to_owned(),
        (Ctx::new(needs), needs.services.home.clone()),
        |(ctx, home), args, _| async move {
            let arguments = parse_args::<Arguments>("exclude", args)?;
            let change = match arguments.action {
                Action::Exclude => Change::Exclude,
                Action::Release => Change::Release,
                Action::List => {
                    return Ok(ctx.tx(async |tx| Ok(exclusion::active(tx).await?)).await);
                }
            };
            let Some(detail) = arguments.detail else {
                return Err(err("detail is missing: name the kind of detail"));
            };
            match crate::talk::change_exclusion(
                &ctx.store,
                &home,
                &ctx.agent,
                ctx.turn,
                change,
                &detail,
                &arguments.values,
            )
            .await
            {
                Ok(done) => Ok(done),
                Err(ForgetError::Refused { message, clarify }) => Ok(json!({
                    "error": message,
                    "clarify": clarify,
                })),
                Err(ForgetError::Repo(message)) => Ok(err(message)),
                Err(ForgetError::Store(error)) => Ok(super::store_err(error)),
            }
        },
    );
}

pub(super) fn is_mutating(args: &Value) -> bool {
    args["action"].as_str() != Some("list")
}
