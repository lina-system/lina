use super::{Ctx, Needs, Step, Tools, err};
use crate::memory::notebook;

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "notebook",
        "Before trying a new idea, search your lab notebook by query. Reuse a matching id or open an idea with the exact result line expected before testing. Read the evidence, then record a try with its method and one measured line from a source read this turn. Keep only a match. Drop or reopen by id when asked. After a drop, reopen and say what changed on the next try.",
        obj!({
            "action": {"type": "string", "enum": ["search", "open", "try", "keep", "drop", "reopen"]},
            "query": {"type": "string"},
            "idea": {"type": "string", "maxLength": 300},
            "expected": {"type": "string", "maxLength": 500},
            "id": {"type": "string", "format": "uuid"},
            "method": {"type": "string", "maxLength": 500},
            "measured": {"type": "string", "maxLength": 500},
            "changed": {"type": "string", "maxLength": 500}
        }, "action"),
        Step::Memory,
        Some(4_000),
        |_| String::new(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let action = serde_json::from_value(args).map_err(|_| err("Invalid notebook arguments."))?;
            Ok(ctx.tx(async |tx| Ok(notebook::run(tx, ctx.turn, action).await?)).await)
        },
    );
}
