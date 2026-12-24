//! area_page: appends the person's own message verbatim to their goal's area page in the Brain repository
//! and records the correction in `memory.corrections`. Takes no sentence from the agent.

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Ctx, Needs, Step, Tools, arg_str, conv_goal, err, parse_args};
use crate::goals::{self, GoalId};
use crate::memory::pages::{self, AreaPageError};
use crate::memory::{corrections, exclusion};
use crate::permissions::redact;
use crate::talk::{Kind, records};
use crate::world::agent as world_agent;

const BUDGET: usize = 2_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    goal: Option<Uuid>,
}

struct Found {
    uid: String,
    conversation: Uuid,
    words: String,
    date: String,
    goal: GoalId,
    area: String,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let forge = needs.services.forge.clone();
    let kind = needs.kind;
    tools.add(
        "area_page",
        "When the person corrects what an area is or why in their current message, append their exact message to that goal's area page in the Brain repository now and open no to-do. The core copies the person's words directly from their message; pass no sentence. In an app conversation, pass goal (optional when the message already points to the goal). In a goal conversation, goal is optional.",
        json!({
            "type": "object",
            "properties": {
                "goal": {"type": "string", "description": "The goal's id (required in an app conversation unless the message already points to the goal; optional in a goal conversation)"}
            },
            "additionalProperties": false
        }),
        Step::Memory,
        Some(BUDGET),
        |args| arg_str(args, "goal").to_owned(),
        (Ctx::new(needs), forge, kind),
        |(ctx, forge, kind), args, _| async move {
            let args = parse_args::<Args>("area_page", args)?;
            let Some(forge) = forge else {
                return Ok(err("No Brain repository is configured on this core."));
            };
            let found = match lookup(&ctx, kind, args.goal).await {
                Ok(found) => found,
                Err(v) => return Ok(v),
            };
            let write = match pages::append_area_line(
                &ctx.store,
                &forge,
                &found.area,
                &found.date,
                &found.uid,
                &found.words,
            )
            .await
            {
                Ok(write) => write,
                Err(AreaPageError::Mismatch(msg)) => return Ok(err(msg)),
                Err(AreaPageError::Stale) => return Ok(err(AreaPageError::Stale.to_string())),
                Err(AreaPageError::NotUtf8) => return Ok(err(AreaPageError::NotUtf8.to_string())),
                Err(AreaPageError::Index(pages::IndexError::Forge(error))) => {
                    return Ok(err(format!("The Brain repository write failed: {error}")));
                }
                Err(AreaPageError::Index(pages::IndexError::Store(error))) => {
                    return Ok(super::store_err(error));
                }
            };
            let detail = json!({
                "area": found.area,
                "goal": found.goal.0.to_string(),
                "path": write.path,
            });
            let recorded = ctx
                .tx(async |tx| {
                    let live = records::message_live(tx, ctx.agent.as_str(), &found.uid).await?;
                    ensure!(live, "The person's message is no longer available.");
                    corrections::add_area(tx, found.conversation, &found.uid, &found.words, &detail)
                        .await?;
                    Ok(json!({
                        "recorded": true,
                        "already_recorded": write.already_recorded,
                        "area": found.area,
                        "path": write.path,
                        "commit": write.commit,
                        "message": found.uid,
                    }))
                })
                .await;
            Ok(recorded)
        },
    );
}

async fn lookup(ctx: &Ctx, kind: Kind, requested: Option<Uuid>) -> Result<Found, Value> {
    let mut found = None;
    let out = ctx
        .tx(async |tx| {
            let (goal_id, told_filter) = match kind {
                Kind::Goal => {
                    let goal = conv_goal(tx, ctx.conv).await?;
                    if let Some(requested) = requested {
                        ensure!(
                            requested == goal.id.0,
                            "That goal does not belong to this goal conversation."
                        );
                    }
                    (Some(goal.id), Some(goal.id.0.to_string()))
                }
                Kind::App => (requested.map(GoalId), None),
            };
            let missing = || err("This turn has no message from the person.");
            let tz = world_agent::settings_view(tx, &ctx.agent)
                .await?
                .and_then(|v| v["timezone"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "UTC".to_owned());
            let source = records::turn_owner_message(
                tx,
                ctx.turn,
                ctx.agent.as_str(),
                told_filter.as_deref(),
                &tz,
            )
            .await?
            .ok_or_else(missing)?;
            let words = source
                .words
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(missing)?;
            let msg_goal = source
                .ref_item
                .and_then(|id| Uuid::parse_str(&id).ok())
                .map(GoalId);
            ensure!(
                !redact::would_mask(&words)
                    && !words.contains("«redacted")
                    && !words.contains(redact::KEY_MASK),
                "This message holds what looks like a secret, so nothing was written to the shared area page."
            );
            ensure!(
                !exclusion::withholds(tx, ctx.turn, &words).await?
                    && exclusion::without(tx, &words, None).await? == words,
                exclusion::REFUSED
            );
            let goal = goal_id.or(msg_goal).ok_or_else(|| {
                err("Name the goal whose area page should record this message.")
            })?;
            let area = goals::goal_area_kept(tx, goal, ctx.agent.as_str())
                .await?
                .ok_or_else(|| err("No goal with that id is kept by you."))?;
            let area = area
                .filter(|a| goals::valid_area(a))
                .ok_or_else(|| err("This goal has no area."))?;
            let conversation = Uuid::parse_str(&source.conversation_id)
                .map_err(|_| err("This conversation has no valid id."))?;
            found = Some(Found {
                uid: source.uid,
                conversation,
                words,
                date: source.date,
                goal,
                area,
            });
            Ok(Value::Null)
        })
        .await;
    match found {
        Some(found) => Ok(found),
        None => Err(out),
    }
}
