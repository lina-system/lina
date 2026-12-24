//! expand: bounded descent from a `sum:<id>` summary to its originals following `memory.summary_inputs`.

use super::{Needs, Step, Tools, arg_str};
use crate::memory::expand;

pub fn register(tools: &mut Tools, needs: &Needs) {
    let ctx = (needs.turn.agent.clone(), needs.services.store.clone());
    let desc = format!(
        "Descend from a summary ref (sum:<id>) to its originals following the summary dependency index, with no model call. \
         Every returned block carries its path (for example sum:a > sum:b > msg:c); pictures in an original are named by their \
         part reference (msg:<uid>/pictures/<position>) rather than dropped, and external messages are wrapped in <external-data>. \
         The call stays within depth (default {}, max {}), budget_tokens at {} chars per token (default {}, max {}), and max_visits \
         (default {}, max {}), and the serialized JSON result always stays at or under {} bytes and below the {} UTF-8 byte tool \
         output limit. Ends with status \"complete\" or with the single generic marker status \"partly omitted\" (carrying no reason, \
         identical for a budget cut, depth cut, visit cap, forgotten input, or unreadable input). When 'next' is returned, call again \
         with the same ref and next to read the rest with nothing repeated or skipped. A block of kind sum was reached at the depth \
         limit: expand its own ref to read below it. When no source can be read, 'note' says so.",
        expand::DEFAULT_MAX_DEPTH,
        expand::MAX_DEPTH,
        expand::CHARS_PER_TOKEN,
        expand::DEFAULT_BUDGET_TOKENS,
        expand::MAX_BUDGET_TOKENS,
        expand::DEFAULT_MAX_VISITS,
        expand::MAX_VISITS,
        expand::EXPAND_MAX_BYTES,
        super::RESULT_MAX,
    );
    tools.add(
        "expand",
        desc,
        obj!({
            "ref": {"type": "string", "description": "The summary ref to expand (sum:<id>)."},
            "depth": {"type": "integer", "minimum": 0, "maximum": expand::MAX_DEPTH, "description": format!("Maximum summary levels to descend from the root (default {}, max {}).", expand::DEFAULT_MAX_DEPTH, expand::MAX_DEPTH)},
            "budget_tokens": {"type": "integer", "minimum": 1, "maximum": expand::MAX_BUDGET_TOKENS, "description": format!("Approximate token budget at {} chars per token (default {}, max {}).", expand::CHARS_PER_TOKEN, expand::DEFAULT_BUDGET_TOKENS, expand::MAX_BUDGET_TOKENS)},
            "max_visits": {"type": "integer", "minimum": 1, "maximum": expand::MAX_VISITS, "description": format!("Maximum summary or message nodes to visit in this call (default {}, max {}).", expand::DEFAULT_MAX_VISITS, expand::MAX_VISITS)},
            "next": {"type": "string", "description": "Continuation reference returned by an earlier expand call."}
        }, "ref"),
        Step::Memory,
        None,
        |args| arg_str(args, "ref").to_owned(),
        ctx,
        |(agent, store), args, _| async move {
            expand::run(
                &store,
                &agent,
                &args,
                super::RESULT_MAX.min(expand::EXPAND_MAX_BYTES),
            )
            .await
        },
    );
}
