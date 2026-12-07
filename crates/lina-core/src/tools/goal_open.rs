//! goal_open: a goal the person asked for in the conversation. It gets a conversation and a session of its own, which
//! plans it and hands out its tasks, and one card in this conversation, written with the goal and streamed with the
//! turn: the goal's only card, which shows where it stands. The person's latest message of the turn is marked as one
//! that opened it, so the session can cite what they decided there.

use serde_json::json;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::goal;
use crate::point::{self, Pointer, PointerKind};
use crate::store;
use crate::talk;
use crate::work;

/// Every result is a goal id or one short refusal.
const BUDGET: usize = 1_000;

/// Adds goal `$2` to the goals the person's latest message of turn `$1`, its opening one or its last steer, opened: one
/// message may ask for several.
const OPENED: &str = "UPDATE memory.messages SET native = coalesce(native, '{}')
        || jsonb_build_object('opened', coalesce(native -> 'opened', '[]') || to_jsonb($2::text))
    WHERE message_id = (SELECT message_id FROM memory.messages
                        WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
                        ORDER BY message_id DESC LIMIT 1)";

/// How many area names a refusal lists before it counts the rest.
const AREAS_SHOWN: usize = 20;

/// The refusal when `name` is not one of the person's areas. `known` is those names.
pub(super) fn unknown_area(name: &str, known: &[String]) -> String {
    if known.is_empty() {
        return "there is no area yet; leave area out".to_owned();
    }
    let mut names: Vec<&str> = known.iter().map(String::as_str).collect();
    names.sort_unstable();
    let rest = names.len().saturating_sub(AREAS_SHOWN);
    let shown = &names[..names.len().min(AREAS_SHOWN)];
    let mut line = format!(
        "no area is named '{name}'; the areas are: {}",
        shown.join(", ")
    );
    if rest > 0 {
        line.push_str(&format!(", and {rest} more"));
    }
    line
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, conversation, turn, frames) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.conversation,
        needs.turn.id,
        needs.frames.clone(),
    );
    tools.register(
        "goal_open",
        Entry {
            description: "Open a goal for work the person asks for that takes more than this conversation can do now: \
                several steps, a change to a repository, research, anything that needs workers. The goal gets a \
                session of its own that plans it into tasks, hands them out and checks the results, and its card in \
                this conversation shows where it stands. Do not open a goal for a question you can answer now, nor \
                while a choice the person said is theirs is unanswered: ask it first. Do not open a second goal for work an open goal already holds: point the person's words at it with \
                goal_tell. Purpose is why the person wants it, in their terms, kept apart from the direction you write for its session. \
                One of the person's areas, by its exact name. Leave it out when you do not know one: the goal stays in the inbox."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string", "description": "A short title of the goal, as the person would name it"},
                    "purpose": {"type": "string", "description": "Why the person wants the goal, in their terms, apart from the direction"},
                    "direction": {"type": "string", "description": "The working direction for the goal's session: every requirement, preference and limit the person gave"},
                    "area": {"type": "string", "description": "One of the person's areas, by its exact name. Leave it out when you do not know one: the goal stays in the inbox."}
                },
                "required": ["title", "purpose", "direction"]
            }),
            step: Step::Goal,
            preview: Box::new(|args| args["title"].as_str().unwrap_or_default().to_owned()),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, _| {
                let (store, agent, frames) = (store.clone(), agent.clone(), frames.clone());
                Box::pin(async move {
                    let purpose = args["purpose"].as_str().unwrap_or_default().trim();
                    if purpose.is_empty() {
                        return json!({"error": "goal_open needs a purpose: why the person wants it"});
                    }
                    let title = args["title"].as_str().unwrap_or_default().trim();
                    let Some(direction) = args["direction"].as_str() else {
                        return json!({"error": "goal_open needs a direction: what the person wants"});
                    };
                    if title.is_empty() {
                        return json!({"error": "goal_open needs a title"});
                    }
                    let area = args["area"]
                        .as_str()
                        .map(str::trim)
                        .filter(|area| !area.is_empty())
                        .map(str::to_owned);
                    let opened = store
                        .scoped(&agent, async |transaction| {
                            let Some(row) = talk::agent(transaction, &agent).await? else {
                                return Ok(Err(goal::UNSERVED.to_owned()));
                            };
                            if let Some(area) = area.as_deref() {
                                let known = work::area_repos(transaction).await?;
                                if !known.iter().any(|one| one == area) {
                                    return Ok(Err(unknown_area(area, &known)));
                                }
                            }
                            let id = goal::open(
                                transaction,
                                &agent,
                                &row,
                                title,
                                direction,
                                None,
                                Some(purpose),
                                area.as_deref(),
                            )
                            .await?;
                            transaction
                                .execute(OPENED, &[&turn, &id.0.to_string()])
                                .await?;
                            let card = point::card(transaction, conversation, id.0).await?;
                            Ok(Ok((id, card)))
                        })
                        .await;
                    let (id, card) = match opened {
                        Ok(Ok(opened)) => opened,
                        Ok(Err(error)) => return json!({"error": error}),
                        Err(error) => return json!({"error": store::stored(error)}),
                    };
                    if let Some(card) = card {
                        let pointer = Pointer {
                            kind: PointerKind::Item,
                            id: id.0.to_string(),
                        };
                        talk::pointed(&frames, card, pointer, "", None);
                    }
                    json!({
                        "goal": id.0,
                        "title": title,
                        "next": "The goal's own session plans it now; its card in this conversation shows where it stands."
                    })
                })
            }),
        },
    );
}
