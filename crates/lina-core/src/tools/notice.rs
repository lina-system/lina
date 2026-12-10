//! notice: one line the goal's agent tells the person (crate::talk::notice_add).

use serde_json::json;

use super::{Ctx, Needs, Step, Tools, arg_str, one_line};
use crate::goals::session;
use crate::talk::{self, Notice};

const BUDGET: usize = 200;

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "notice",
        "Tell the person one line they should know and need not act on: something that happened in this goal. It goes to their notices, never to a to-do or a card. A tier-2 decision you record with plan is told by itself. For a decision that is theirs, use todo_open.",
        obj!({"line": {"type": "string", "description": "One sentence, in the person's language."}}, "line"),
        Step::Other,
        Some(BUDGET),
        |args| one_line(arg_str(args, "line")),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let line = arg_str(&args, "line").trim();
            ensure!(!line.is_empty(), "a notice needs a line: one sentence for the person");
            ensure!(crate::world::voice::checks::sole_sentence(line), "a notice is one line and one sentence");
            Ok(ctx.tx(async |tx| {
                let g = session::of_conversation(tx, ctx.conv).await?;
                let id = talk::notice_add(tx, &ctx.agent, Notice::Word(line), g.map(|g| g.id.0)).await?;
                Ok(json!({"notice_id": id.0}))
            }).await)
        },
    );
}
