//! forget: core-enforced forgetting of designated memory lines, messages, sources, spans, rules, or Brain pages.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Ctx, Needs, Step, Tools, err, parse_args};
use crate::memory::forget::{self, ForgetError, Scope, TargetRef};

const BUDGET: usize = 2_000;

#[derive(Deserialize)]
struct Arguments {
    refs: Vec<String>,
    scope: Option<String>,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let forge = needs.services.forge.clone();
    tools.add(
        "forget",
        "Forget only the items the person explicitly designated or unambiguously asked to remove in their current message. Each ref is one target (line:, msg:, page:, source:, span:, rule:, style:, or chan:). A shared memory line and its source message are separate targets: pass only line: when the person asked to remove a memory, and pass msg: or source: only when they explicitly asked to remove the source. Pass scope: page_and_history only when the person explicitly asked to remove a Brain page and its history. For a detail to stop keeping from now on, use exclude. The core checks the person's current message and authority before deleting anything. Tell the person what the result names as still kept, pending or outside LINA's control.",
        obj!({
            "refs": {
                "type": "array",
                "items": {"type": "string"},
                "description": "Target references to forget (line:, msg:, page:, source:, span:, rule:, style:, or chan:)"
            },
            "scope": {
                "type": "string",
                "enum": ["item", "page_and_history"],
                "description": "item (default) or page_and_history when the person explicitly asks to erase a Brain page and its history"
            }
        }, "refs"),
        Step::Memory,
        Some(BUDGET),
        |args| {
            args["refs"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default()
        },
        (Ctx::new(needs), forge),
        |(ctx, forge), args, _| async move {
            let arguments = parse_args::<Arguments>("forget", args)?;
            let scope = Scope::parse(arguments.scope.as_deref()).map_err(err)?;
            let mut refs = Vec::with_capacity(arguments.refs.len());
            for raw in &arguments.refs {
                refs.push(TargetRef::parse(raw).map_err(err)?);
            }
            match forget::run(
                &ctx.store,
                forge.as_deref(),
                &ctx.agent,
                ctx.turn,
                &refs,
                scope,
            )
            .await
            {
                Ok(outcome) => Ok(serde_json::to_value(outcome).expect("outcome serializes")),
                Err(ForgetError::Refused { message, clarify }) => Ok(json!({
                    "error": message,
                    "clarify": clarify,
                })),
                Err(ForgetError::Repo(message)) => Ok(json!({
                    "error": message,
                    "retryable": true,
                })),
                Err(ForgetError::Store(e)) => Ok(super::store_err(e)),
            }
        },
    );
}
