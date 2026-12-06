//! remember: one line about the person on a brain page, written from the person's latest message of the turn. The core
//! picks the page and the source: the model gives the text, which of the two person pages it is for, and the line it
//! supersedes or keeps beside a similar one. The store checks the rest ([`brain.remember_line`]). A similar line that
//! came from outside never has its text in a result.

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::redact;
use crate::store::{AgentId, StoreError, Transaction};
use crate::turn;

/// Every result is a line ref, or a similar line with one short instruction.
const BUDGET: usize = 2_000;

/// The longest text a line takes, in characters.
const MAX_CHARS: usize = 300;

/// The person's latest message of the turn, as goal_tell chooses it, with its date in the agent's zone.
const SOURCE: &str = "SELECT m.message_id,
        to_char(coalesce(m.ts, m.observed_at) AT TIME ZONE a.timezone, 'YYYY-MM-DD')
    FROM memory.messages AS m, memory.agents AS a
    WHERE m.turn_id = $1 AND m.role = 'user' AND m.speaker = 'owner' AND m.forgotten_at IS NULL
        AND a.agent_id = $2
    ORDER BY m.message_id DESC LIMIT 1";

/// The person page is the shared one, or the agent's own when `$1`.
const PAGE: &str = "SELECT brain.person_page('owner', $1)";

const REMEMBER: &str =
    "SELECT outcome, line_id FROM brain.remember_line($1, $2::text::date, $3, $4, $5, $6)";

const LINE: &str =
    "SELECT l.at::text, l.grade, l.text, l.replaced_by FROM brain.lines AS l WHERE l.line_id = $1";

#[derive(Deserialize)]
struct Arguments {
    text: String,
    about: Option<String>,
    replaces: Option<String>,
    keeps: Option<String>,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, turn_id) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.turn.id,
    );
    tools.register(
        "remember",
        Entry {
            description: "Keep one line of what the person told you about themselves or their world, where a search in \
                any later conversation finds it. It keeps what they said, never something they asked you to make, \
                build or write: that is work for a goal or the tool that does it. The text is one plain declarative sentence of at most 300 characters, in the person's language; about: us is \
                for what holds only between you and the person. Set replaces to the line: ref of a line a search or \
                open showed that the new text supersedes. A line close to one already kept comes back unwritten: \
                call again with replaces set to it if the new text supersedes it, or with keeps set to it if both \
                hold. Nothing is shown to the person."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string", "description": "The sentence to keep"},
                    "about": {"type": "string", "enum": ["person", "us"], "description": "person (default) or us"},
                    "replaces": {"type": "string", "description": "A line: ref"},
                    "keeps": {"type": "string", "description": "A line: ref"}
                },
                "required": ["text"]
            }),
            step: Step::Memory,
            preview: Box::new(|args| args["text"].as_str().unwrap_or_default().to_owned()),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, _| {
                let (store, agent) = (store.clone(), agent.clone());
                Box::pin(async move {
                    let arguments = match serde_json::from_value::<Arguments>(args) {
                        Ok(arguments) => arguments,
                        Err(error) => return json!({"error": format!("remember arguments: {error}")}),
                    };
                    let checked = match checked(&arguments) {
                        Ok(checked) => checked,
                        Err(refusal) => return json!({"error": refusal}),
                    };
                    store
                        .scoped(&agent, async |transaction| {
                            remember(transaction, &agent, turn_id, &checked).await
                        })
                        .await
                        .unwrap_or_else(|error| json!({"error": turn::stored(error)}))
                })
            }),
        },
    );
}

/// The arguments the store takes: the refusals are made before any write.
struct Checked<'a> {
    text: &'a str,
    own: bool,
    replaces: Option<i64>,
    keeps: Option<i64>,
}

fn checked(arguments: &Arguments) -> Result<Checked<'_>, String> {
    let text = arguments.text.trim();
    if text.is_empty() {
        return Err("text is empty: give the sentence to keep".to_owned());
    }
    if text.chars().count() > MAX_CHARS {
        return Err(format!(
            "text is longer than {MAX_CHARS} characters: keep one shorter sentence"
        ));
    }
    if redact::would_mask(text) {
        return Err("text holds what looks like a secret, and a line reaches every agent's prompt, so nothing was \
                    kept. A secret goes in the vault: use the secrets tool."
            .to_owned());
    }
    let own = match arguments.about.as_deref() {
        None | Some("person") => false,
        Some("us") => true,
        Some(other) => {
            return Err(format!(
                "about {other:?} is not a page that exists: pages about agents do not exist yet. Use person, or us for \
                 what holds only between you and the person."
            ));
        }
    };
    Ok(Checked {
        text,
        own,
        replaces: line_ref("replaces", arguments.replaces.as_deref())?,
        keeps: line_ref("keeps", arguments.keeps.as_deref())?,
    })
}

fn line_ref(name: &str, reference: Option<&str>) -> Result<Option<i64>, String> {
    reference
        .map(|reference| {
            reference
                .trim()
                .strip_prefix("line:")
                .and_then(|id| id.parse().ok())
                .ok_or_else(|| format!("{name} is not a line: ref such as line:12"))
        })
        .transpose()
}

async fn remember(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    turn_id: Uuid,
    checked: &Checked<'_>,
) -> Result<Value, StoreError> {
    let Some(source) = transaction
        .query_opt(SOURCE, &[&turn_id, &agent.as_str()])
        .await?
    else {
        return Ok(
            json!({"error": "This turn holds no message of the person's to keep a line from."}),
        );
    };
    let (source, date): (i64, String) = (source.get(0), source.get(1));
    let page: String = transaction.query_one(PAGE, &[&checked.own]).await?.get(0);
    let outcome = transaction
        .query_one(
            REMEMBER,
            &[
                &page,
                &date,
                &checked.text,
                &source,
                &checked.replaces,
                &checked.keeps,
            ],
        )
        .await?;
    let (outcome, line): (String, i64) = (outcome.get(0), outcome.get(1));
    Ok(match outcome.as_str() {
        "added" => kept(line, checked.replaces.map(|old| (old, true)), false),
        "repeated" => {
            // The store replaces the old line by the held one; only the old line's successor says so.
            let replaced = match checked.replaces {
                Some(old) => {
                    let replaced = successor(transaction, old).await? == Some(line);
                    Some((old, replaced))
                }
                None => None,
            };
            kept(line, replaced, true)
        }
        "similar" => similar(transaction, line).await?,
        "missing" => json!({"error": format!(
            "line:{line} is not a line of that page that you can read. Nothing was written."
        )}),
        "closed" => closed(checked.replaces, line),
        "refused" => json!({"error": format!(
            "line:{line} is the person's own line: it is changed only by what the person says. Nothing was written."
        )}),
        other => {
            json!({"error": format!("the store answered {other:?}, which remember does not know")})
        }
    })
}

/// The result of a line written or held. `replaced` is the old line and whether it was replaced.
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

async fn successor(transaction: &Transaction<'_>, line: i64) -> Result<Option<i64>, StoreError> {
    Ok(transaction
        .query_opt(LINE, &[&line])
        .await?
        .and_then(|row| row.get::<_, Option<i64>>(3)))
}

/// Nothing was written: the similar line comes back, as todo_open's `held` does, with how to call again. A line from
/// outside shows no text, since its text reaches the model only inside the quoted block that `open` gives.
async fn similar(transaction: &Transaction<'_>, line: i64) -> Result<Value, StoreError> {
    let row = transaction.query_one(LINE, &[&line]).await?;
    let grade: String = row.get(1);
    let mut held = json!({"ref": format!("line:{line}"), "date": row.get::<_, String>(0)});
    if grade == "external" {
        held["grade"] = json!("external");
    } else {
        held["text"] = json!(row.get::<_, String>(2));
    }
    Ok(json!({
        "similar": held,
        "error": format!(
            "Nothing was written: a line this close is already kept. Call again with replaces set to line:{line} if \
             the new text supersedes it, or with keeps set to line:{line} if both hold."
        ),
    }))
}

/// The `replaces` line was no longer shown: `line` is its successor when it has one, else itself.
fn closed(replaces: Option<i64>, line: i64) -> Value {
    match replaces {
        Some(old) if old != line => json!({"error": format!(
            "line:{old} was already replaced by line:{line}. Nothing was written. Call again with replaces set to \
             line:{line} if the new text supersedes it."
        )}),
        _ => {
            json!({"error": format!("line:{line} is already ended or replaced. Nothing was written.")})
        }
    }
}
