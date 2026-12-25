//! remember: stores one declarative line about the person or another agent on a memory page via `memory.remember_line`.

use super::{Ctx, Needs, Step, ToolErr, Tools, arg_str, err, parse_args, refuse, refuse_unserved};
use crate::goals;
use crate::memory::{admission, exclusion, forget, trust};
use crate::permissions::redact;
use crate::store::{AgentId, Transaction};
use crate::world::agent;
use serde::Deserialize;
use serde_json::{Value, json};

const BUDGET: usize = 2_000;
const MAX_CHARS: usize = 300;
const MAX_SUBJECT_KEY_CHARS: usize = 80;

/// Quotes nothing, so a forget leaves it in the stored result: `talk.emptied_result` in the store holds the same text.
const NO_MESSAGE: &str = "This turn holds no message of the person's to keep a line from.";
const PAGE: &str = "SELECT memory.page_of($1, $2)";
const REMEMBER: &str =
    "SELECT outcome, line_id FROM memory.remember_line($1, $2::text::date, $3, $4, $5, $6, $7)";
const LINE: &str = "SELECT l.at::text, l.grade, l.text FROM memory.lines AS l WHERE l.line_id = $1";

#[derive(Deserialize)]
struct Arguments {
    text: String,
    about: Option<String>,
    replaces: Option<String>,
    keeps: Option<String>,
    subject_key: Option<String>,
}

enum About<'a> {
    Person,
    Us,
    Agent(&'a str),
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "remember",
        "Keep one line of what the person told you about themselves or their world, where a search in any later conversation finds it. It keeps what they said, never something they asked you to make, build or write: that is work for a goal or the tool that does it. The text is one plain declarative sentence of at most 300 characters, in the person's language; about: us is for what holds only between you and the person, and about set to another agent's id keeps the line on that agent's shared page. Set replaces to the line: ref of a line a search or open showed that the new text supersedes. A line close to one already kept comes back unwritten: call again with replaces set to it if the new text supersedes it, or with keeps set to it if both hold. Nothing is shown to the person.",
        obj!({
            "text": {"type": "string", "description": "The sentence to keep"},
            "about": {"type": "string", "description": "person (default), us, or another agent's id"},
            "replaces": {"type": "string", "description": "A line: ref"},
            "keeps": {"type": "string", "description": "A line: ref"},
            "subject_key": {"type": "string", "description": "Optional short key for the fact's topic so updates reconcile by date"}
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
            let about = match arguments.about.as_deref().map(str::trim) {
                None | Some("person") => About::Person,
                Some("us") => About::Us,
                Some(other) => About::Agent(other),
            };
            let replaces = line_ref("replaces", arguments.replaces.as_deref())?;
            let keeps = line_ref("keeps", arguments.keeps.as_deref())?;
            let subject_key = arguments
                .subject_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(key) = subject_key {
                ensure!(
                    key.chars().count() <= MAX_SUBJECT_KEY_CHARS,
                    format!("subject_key is longer than {MAX_SUBJECT_KEY_CHARS} characters")
                );
                ensure!(
                    !redact::would_mask(key),
                    "subject_key holds what looks like a secret, so nothing was kept."
                );
            }
            Ok(ctx.tx(async |tx| remember(tx, &ctx, text, about, replaces, keeps, subject_key).await).await)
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

fn refs(texts: &[String]) -> Vec<&str> {
    texts.iter().map(String::as_str).collect()
}

async fn remember(
    tx: &Transaction<'_>,
    ctx: &Ctx,
    text: &str,
    about: About<'_>,
    replaces: Option<i64>,
    keeps: Option<i64>,
    subject_key: Option<&str>,
) -> Result<Value, ToolErr> {
    // A replaced line is locked before its page and its source. A forget takes them in other orders.
    forget::hold_off(tx).await?;
    let (subject, own) = match about {
        About::Person => ("person:owner".to_owned(), false),
        About::Us => ("person:owner".to_owned(), true),
        About::Agent(id) => {
            if id == ctx.agent.as_str() {
                let served = goals::agents(tx)
                    .await?
                    .into_iter()
                    .filter_map(|a| a.model.map(|_| a.id))
                    .collect::<Vec<_>>()
                    .join(", ");
                return refuse(format!(
                    "about {id:?} names you, not another agent; use person, us, or another served agent ({served})."
                ));
            }
            let target = AgentId::new(id);
            if !goals::agent_served(tx, &target).await? {
                return refuse_unserved(tx, &target).await;
            }
            (format!("agent:{id}"), false)
        }
    };
    let tz = agent::turn_zone(tx, &ctx.agent).await?;
    let source = crate::talk::queries::remember_source_message(tx, ctx.turn, &tz)
        .await?
        .ok_or_else(|| err(NO_MESSAGE))?;
    if let Some(reason) = admission::screen(text) {
        return Ok(reason);
    }
    let mut outside = crate::talk::records::outside_texts(tx, ctx.turn).await?;
    // What the agent wrote before the person's words, first what the message answers: a card's question, or its last reply.
    let mut replies: Vec<String> = source.said.asked.into_iter().collect();
    replies.extend(crate::talk::records::prev_reply(tx, source.message_id).await?);
    outside.push(source.said.attached);
    outside.extend(source.earlier.iter().map(|said| said.attached.clone()));
    let earlier: Vec<(&str, &str)> = source
        .earlier
        .iter()
        .map(|said| (&*said.words, said.asked.as_deref().unwrap_or_default()))
        .collect();
    if let Some(reason) = admission::ground(
        text,
        &source.said.words,
        &refs(&outside),
        &refs(&replies),
        &earlier,
    ) {
        return Ok(reason);
    }
    tx.batch_execute("SAVEPOINT candidate").await?;
    let page: String = tx.query_one(PAGE, &[&subject, &own]).await?.get(0);
    if let Some(reason) =
        admission::review(tx, &page, &source.date, text, &source.content, subject_key).await?
    {
        tx.batch_execute("ROLLBACK TO candidate").await?;
        return Ok(reason);
    }
    let row = tx
        .query_one(
            REMEMBER,
            &[
                &page,
                &source.date,
                &text,
                &source.message_id,
                &replaces,
                &keeps,
                &subject_key,
            ],
        )
        .await?;
    let outcome: String = row.get(0);
    if outcome == "excluded" {
        return refuse(exclusion::REFUSED);
    }
    let line: i64 = row.get(1);
    match outcome.as_str() {
        "added" => {
            let mut result = json!({"kept":format!("line:{line}")});
            if let Some(old) = replaces {
                result["replaced"] = json!(format!("line:{old}"));
            }
            Ok(result)
        }
        "repeated" if subject_key.is_some() => {
            let mut result = json!({"kept": format!("line:{line}")});
            if let Some(old) = replaces
                && old != line
            {
                result["replaced"] = json!(format!("line:{old}"));
            }
            Ok(result)
        }
        "repeated" => {
            tx.batch_execute("ROLLBACK TO candidate").await?;
            Ok(admission::duplicate(line))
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
        "closed" => {
            let old = replaces.unwrap_or(line);
            // The line that took its place can be another agent's own.
            if old != line && trust::readable(tx, line).await? {
                return refuse(format!(
                    "line:{old} was already replaced by line:{line}. Nothing was written. Call again with replaces set to line:{line} if the new text supersedes it."
                ));
            }
            refuse(format!(
                "line:{old} is already ended or replaced. Nothing was written."
            ))
        }
        "refused" => refuse(format!(
            "line:{line} is the person's own line: it is changed only by what the person says. Nothing was written."
        )),
        other => refuse(format!(
            "the store answered {other:?}, which remember does not know"
        )),
    }
}
