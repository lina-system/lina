//! remember: stores one declarative line about the person on a memory page via `memory.remember_line`.

use super::{Ctx, Needs, Step, ToolErr, Tools, arg_str, err, parse_args, refuse};
use crate::permissions::redact;
use crate::store::Transaction;
use serde::Deserialize;
use serde_json::{Value, json};

const BUDGET: usize = 2_000;
const MAX_CHARS: usize = 300;

const SOURCE: &str = "SELECT m.message_id,
        to_char(coalesce(m.ts, m.observed_at) AT TIME ZONE a.timezone, 'YYYY-MM-DD')
    FROM talk.messages AS m, world.agents AS a
    WHERE m.turn_id = $1 AND m.role = 'user' AND m.speaker = 'owner' AND m.forgotten_at IS NULL
        AND (m.native -> 'input' IS NULL OR jsonb_path_exists(m.native, '$.input.parts[*] ? (@.type != \"forwarded\")'))
        AND a.agent_id = $2
    ORDER BY m.message_id DESC LIMIT 1";
const PAGE: &str = "SELECT memory.page_of('person:owner', $1)";
const REMEMBER: &str =
    "SELECT outcome, line_id FROM memory.remember_line($1, $2::text::date, $3, $4, $5, $6)";
const LINE: &str =
    "SELECT l.at::text, l.grade, l.text, l.replaced_by FROM memory.lines AS l WHERE l.line_id = $1";

#[derive(Deserialize)]
struct Arguments {
    text: String,
    about: Option<String>,
    replaces: Option<String>,
    keeps: Option<String>,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "remember",
        "Keep one line of what the person told you about themselves or their world, where a search in any later conversation finds it. It keeps what they said, never something they asked you to make, build or write: that is work for a goal or the tool that does it. The text is one plain declarative sentence of at most 300 characters, in the person's language; about: us is for what holds only between you and the person. Set replaces to the line: ref of a line a search or open showed that the new text supersedes. A line close to one already kept comes back unwritten: call again with replaces set to it if the new text supersedes it, or with keeps set to it if both hold. Nothing is shown to the person.",
        obj!({
            "text": {"type": "string", "description": "The sentence to keep"},
            "about": {"type": "string", "enum": ["person", "us"], "description": "person (default) or us"},
            "replaces": {"type": "string", "description": "A line: ref"},
            "keeps": {"type": "string", "description": "A line: ref"}
        }, "text"),
        Step::Memory,
        Some(BUDGET),
        |args| arg_str(args, "text").to_owned(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let arguments = parse_args::<Arguments>("remember", args)?;
            let text = arguments.text.trim();
            ensure!(!text.is_empty(), "text is empty: give the sentence to keep");
            ensure!(text.chars().count() <= MAX_CHARS, format!("text is longer than {MAX_CHARS} characters: keep one shorter sentence"));
            ensure!(!redact::would_mask(text), "text holds what looks like a secret, and a line reaches every agent's prompt, so nothing was kept. A secret goes in the vault: use the secrets tool.");
            let own = match arguments.about.as_deref() {
                None | Some("person") => false,
                Some("us") => true,
                Some(other) => {
                    return Err(err(format!(
                        "about {other:?} is not a page that exists: pages about agents do not exist yet. Use person, or us for what holds only between you and the person."
                    )));
                }
            };
            let replaces = line_ref("replaces", arguments.replaces.as_deref())?;
            let keeps = line_ref("keeps", arguments.keeps.as_deref())?;
            Ok(ctx.tx(async |tx| remember(tx, &ctx, text, own, replaces, keeps).await).await)
        },
    );
}

fn line_ref(name: &str, reference: Option<&str>) -> Result<Option<i64>, Value> {
    let bad = || err(format!("{name} is not a line: ref such as line:12"));
    reference
        .map(|r| {
            r.trim()
                .strip_prefix("line:")
                .and_then(|id| id.parse().ok())
                .ok_or_else(bad)
        })
        .transpose()
}

async fn remember(
    tx: &Transaction<'_>,
    ctx: &Ctx,
    text: &str,
    own: bool,
    replaces: Option<i64>,
    keeps: Option<i64>,
) -> Result<Value, ToolErr> {
    let source = tx
        .query_opt(SOURCE, &[&ctx.turn, &ctx.agent.as_str()])
        .await?
        .ok_or_else(|| err("This turn holds no message of the person's to keep a line from."))?;
    let (source, date): (i64, String) = (source.get(0), source.get(1));
    let page: String = tx.query_one(PAGE, &[&own]).await?.get(0);
    let row = tx
        .query_one(REMEMBER, &[&page, &date, &text, &source, &replaces, &keeps])
        .await?;
    let (outcome, line): (String, i64) = (row.get(0), row.get(1));
    match outcome.as_str() {
        "added" => Ok(kept(line, replaces.map(|old| (old, true)), false)),
        "repeated" => {
            // Only the old line's `replaced_by` tells whether the held line replaced it.
            let replaced = match replaces {
                Some(old) => {
                    let next = tx
                        .query_opt(LINE, &[&old])
                        .await?
                        .and_then(|r| r.get::<_, Option<i64>>(3));
                    Some((old, next == Some(line)))
                }
                None => None,
            };
            Ok(kept(line, replaced, true))
        }
        "similar" => {
            let row = tx.query_one(LINE, &[&line]).await?;
            let mut held = json!({"ref": format!("line:{line}"), "date": row.get::<_, String>(0)});
            if row.get::<_, String>(1) == "external" {
                held["grade"] = json!("external");
            } else {
                held["text"] = json!(row.get::<_, String>(2));
            }
            let msg = format!(
                "Nothing was written: a line this close is already kept. Call again with replaces set to line:{line} if the new text supersedes it, or with keeps set to line:{line} if both hold."
            );
            Ok(json!({"similar": held, "error": msg}))
        }
        "missing" => refuse(format!(
            "line:{line} is not a line of that page that you can read. Nothing was written."
        )),
        "closed" => match replaces {
            Some(old) if old != line => refuse(format!(
                "line:{old} was already replaced by line:{line}. Nothing was written. Call again with replaces set to line:{line} if the new text supersedes it."
            )),
            _ => refuse(format!(
                "line:{line} is already ended or replaced. Nothing was written."
            )),
        },
        "refused" => refuse(format!(
            "line:{line} is the person's own line: it is changed only by what the person says. Nothing was written."
        )),
        other => refuse(format!(
            "the store answered {other:?}, which remember does not know"
        )),
    }
}

fn kept(line: i64, replaced: Option<(i64, bool)>, known: bool) -> Value {
    let mut result = json!({"kept": format!("line:{line}")});
    if known {
        result["known"] = json!(true);
    }
    if let Some((old, true)) = replaced {
        result["replaced"] = json!(format!("line:{old}"));
    }
    result
}
