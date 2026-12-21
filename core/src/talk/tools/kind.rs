//! kind: the agent names how the person wants a request handled and what it is about, and gets the playbook of that
//! method and target back.

use serde_json::{Value, json};

use crate::playbook::{self, Pair, Table};
use crate::talk::kinds;
use crate::tools::{Ctx, Needs, Step, Tools, arg_str, err, obj};

/// Two parts of at most 1,500 characters each, their keys, and the JSON escapes of their line breaks.
const BUDGET: usize = 4_000;

const INTRO: &str = "Name how the person wants this request handled and what it is about. Call it in your first step, in the same step as any lookup you start, whenever the request fits one of the methods below, and whenever you are about to start work, open a goal or ask before an act. Name it from the message as it stands, before a lookup or a question settles what it is about: an unclear request still has a likelier method, and you may call it again when a lookup or the person's answer shows another. Its result is the playbook for that method and target: read it before you answer or act. When it is already clear what to ask the person, you may call it in the same step as the question. Leave it out for plain talk: a status, a catch-up, a simple explanation or fact, a chat, or a decision that starts nothing.";
const TWO_READINGS: &str = "When the request can be read in two ways that lead to different work, take the likelier one without asking and give reading: one line that says how you read it.";

fn description(table: &Table) -> String {
    let how = table
        .how
        .iter()
        .map(|how| format!("- {}: {}", how.key, how.when));
    let what = table
        .what
        .iter()
        .map(|what| format!("- {}: {}", what.key, what.when));
    let rules = table.rules.iter().map(|rule| format!("- {rule}"));
    [INTRO.to_owned(), "how, the method:".to_owned()]
        .into_iter()
        .chain(how)
        .chain(["what, the target (leave it out when neither the message nor the conversation names one):".to_owned()])
        .chain(what)
        .chain(["How to tell them apart:".to_owned()])
        .chain(rules)
        .chain([TWO_READINGS.to_owned()])
        .collect::<Vec<_>>()
        .join("\n")
}

/// The pair a call of `kind`, `goal_open` or `plan` names. The schema offers only the table's keys; a key it let through
/// that the table lacks is refused by name.
pub(crate) fn pair(how: &str, what: Option<&str>) -> Result<Pair, Value> {
    Pair::of(how, what).ok_or_else(|| {
        let key = if Pair::of(how, None).is_some() {
            what.unwrap_or_default()
        } else {
            how
        };
        err(format!(
            "'{key}' is not a part of the table: name the keys of the kind tool's lists"
        ))
    })
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let table = playbook::table();
    let how: Vec<&str> = table.how.iter().map(|how| how.key.as_str()).collect();
    let what: Vec<&str> = table.what.iter().map(|what| what.key.as_str()).collect();
    tools.add(
        "kind",
        description(table),
        obj!({
            "how": {"type": "string", "enum": how, "description": "The method, by its key"},
            "what": {"type": "string", "enum": what, "description": "The target, by its key. Leave it out when neither the message nor the conversation names one."},
            "reading": {"type": "string", "description": "Only when the request had two readings: how you read it, in one line"},
            "corrects": {"type": "boolean", "description": "True when this message corrects how you sorted or handled the person's previous request."}
        }, "how"),
        Step::Other,
        Some(BUDGET),
        |args| pair(arg_str(args, "how"), args["what"].as_str()).map_or_else(|_| String::new(), |pair| pair.how.key.clone()),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let pair = pair(arg_str(&args, "how"), args["what"].as_str())?;
            let reading = args["reading"].as_str().map(str::trim).filter(|r| !r.is_empty());
            let corrects = args["corrects"].as_bool() == Some(true);
            Ok(ctx.tx(async |tx| {
                kinds::name(tx, ctx.turn, &pair, reading).await?;
                if corrects {
                    kinds::correct(tx, ctx.turn, ctx.conv, &pair).await?;
                }
                Ok(json!({"playbook": pair.playbook()}))
            }).await)
        },
    );
}
