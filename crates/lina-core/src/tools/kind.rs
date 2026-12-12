//! kind: the agent names the kind of the person's request, and gets the steps of that kind back.

use std::path::PathBuf;

use serde_json::json;

use super::{Ctx, Needs, Step, Tools, arg_str, err};
use crate::services::AppTools;
use crate::skills::{self, Found};
use crate::talk::kinds::{self, Route, Table};

const BUDGET: usize = 2_000;

const INTRO: &str = "Name the kind of what the person asks. Call it in your first step, in the same step as any lookup you start, whenever the request is one of the kinds marked \"steps\", and whenever you are about to start work, open a goal or ask before an act. Its result holds the steps of that kind: read them before you answer or act. When it is already clear what to ask the person, you may call it in the same step as the question. Leave it out only for plain talk: a status, a catch-up, a simple explanation or fact, a chat, or a decision that starts nothing. The kinds:";
const TWO_READINGS: &str = "When the request can be read in two ways that lead to different work, take the likelier one without asking and give reading: one line that says how you read it.";

const LOAD: &str = "Load each of these that fits with skill_view and follow it; where one differs from the base rules, the base rules hold.";
const OPEN_GOAL: &str = "Settle what to reach, what done looks like and what proof to bring, then open a goal: the work runs there, not in this turn.";
const BASE_RULES: &str = "No steps of its own: answer under the base rules.";

fn description(table: &Table) -> String {
    let kinds = table.kinds.iter().map(|k| {
        let steps = if k.route == Route::Answer {
            ""
        } else {
            " (steps)"
        };
        format!("- {}{steps}: {}", k.key, k.when)
    });
    let rules = table.rules.iter().map(|rule| format!("- {rule}"));
    [INTRO.to_owned()]
        .into_iter()
        .chain(kinds)
        .chain(["How to tell them apart:".to_owned()])
        .chain(rules)
        .chain([TWO_READINGS.to_owned()])
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Clone)]
struct Own {
    ctx: Ctx,
    home: PathBuf,
    role: String,
    /// The steps of a kind are skills, loaded with `skill_view`; a turn without that tool is offered none.
    loads: bool,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let table = kinds::table();
    let keys: Vec<&str> = table.kinds.iter().map(|k| k.key.as_str()).collect();
    let own = Own {
        ctx: Ctx::new(needs),
        home: needs.services.home.clone(),
        role: needs.role.to_owned(),
        loads: needs.services.app_tools == AppTools::All,
    };
    tools.add(
        "kind",
        description(table),
        obj!({
            "kind": {"type": "string", "enum": keys, "description": "The kind of the request, by its key"},
            "reading": {"type": "string", "description": "Only when the request had two readings: how you read it, in one line"},
            "corrects": {"type": "boolean", "description": "True when this message corrects how you sorted or handled the person's previous request. Set it even when the kind they meant is plain talk."}
        }, "kind"),
        Step::Other,
        Some(BUDGET),
        |args| kinds::get(arg_str(args, "kind")).map_or_else(String::new, |k| k.phrase.clone()),
        own,
        |own, args, _| async move {
            let key = arg_str(&args, "kind");
            let Some(kind) = kinds::get(key) else {
                return Err(err(format!("'{key}' is not a kind: name one of the keys in this tool's list")));
            };
            let reading = args["reading"].as_str().map(str::trim).filter(|r| !r.is_empty());
            let skills = if own.loads { loadable(&own, &kind.skills) } else { Vec::new() };
            let next = kind.next.as_deref().unwrap_or(match (skills.is_empty(), kind.route) {
                (false, _) => LOAD,
                (true, Route::Goal) => OPEN_GOAL,
                (true, _) => BASE_RULES,
            });
            let corrects = args["corrects"].as_bool() == Some(true);
            Ok(own.ctx.tx(async |tx| {
                kinds::name(tx, own.ctx.turn, &kind.key, reading).await?;
                if corrects {
                    kinds::correct(tx, own.ctx.turn, own.ctx.conv, &kind.key).await?;
                }
                Ok(json!({"kind": kind.key, "phrase": kind.phrase, "skills": skills, "next": next}))
            }).await)
        },
    );
}

/// The table's skills this agent may load now, in table order: a skill outside the table is never named here.
fn loadable<'a>(own: &Own, wanted: &'a [String]) -> Vec<&'a str> {
    let found = skills::resolve(&own.home, &own.ctx.agent, &own.role);
    wanted
        .iter()
        .map(String::as_str)
        .filter(|name| matches!(found.get(*name), Some(Found::One(_))))
        .collect()
}
