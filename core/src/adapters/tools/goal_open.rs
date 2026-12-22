//! goal_open: opens a goal with its own session, card, and opened-message link.

use serde_json::{Value, json};
use uuid::Uuid;

use super::{Ctx, Needs, Step, Tools, arg_str, ensure_no_internal_refs, err, refuse};
use crate::goals;
use crate::goals::handoff::{self, Handed};
use crate::goals::session;
use crate::playbook;
use crate::talk;
use crate::talk::kinds;
use crate::talk::point::{self, Pointer, PointerKind};
use crate::talk::tools::kind::pair;

const BUDGET: usize = 1_000;

const AREAS_SHOWN: usize = 20;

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
    let table = playbook::table();
    let how: Vec<&str> = table.how.iter().map(|how| how.key.as_str()).collect();
    let what: Vec<&str> = table.what.iter().map(|what| what.key.as_str()).collect();
    tools.add(
        "goal_open",
        "Open a goal for work that requires continuing responsibility beyond this conversation: several steps, a change to a repository, ongoing research, or anything that needs workers. Do not open a goal for a simple research or comparison request you can delegate as a detached subagent with task, nor for a question you can answer now, nor while a choice the person said is theirs is unanswered: ask it first. The goal gets a session of its own that plans it into tasks, hands them out and checks the results, and its card in this conversation shows where it stands. Do not open a second goal for work an open goal already holds: point the person's words at it with goal_tell. Purpose is why the person wants it, in their terms, kept apart from the direction you write for its session. One of the person's areas, by its exact name. Leave it out when you do not know one: the goal stays in the inbox.",
        obj!({
            "title": {"type": "string", "description": "A short title of the goal, as the person would name it"},
            "purpose": {"type": "string", "description": "Why the person wants the goal, in their terms, apart from the direction"},
            "direction": {"type": "string", "description": "The working direction for the goal's session: every requirement, preference and limit the person gave"},
            "expected": {"type": "string", "description": "One concrete example of what done looks like, with real figures or names from the request"},
            "how": {"type": "string", "enum": how, "description": "The method of the request, by its key, as the kind tool lists them"},
            "what": {"type": "string", "enum": what, "description": "The target of the request, by its key. Leave it out when there is none."},
            "area": {"type": "string", "description": "One of the person's areas, by its exact name. Leave it out when you do not know one: the goal stays in the inbox."},
            "follows": {"type": "string", "description": "The id of your done goal whose result this goal is to set right; work_list with done_days lists them. Leave it out otherwise."}
        }, "title", "purpose", "direction", "how", "expected"),
        Step::Goal,
        Some(BUDGET),
        |args| arg_str(args, "title").to_owned(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let purpose = arg_str(&args, "purpose").trim();
            ensure!(!purpose.is_empty(), "goal_open needs a purpose: why the person wants it");
            let title = arg_str(&args, "title").trim();
            let direction = args["direction"].as_str().ok_or_else(|| err("goal_open needs a direction: what the person wants"))?;
            let expected = arg_str(&args, "expected").trim();
            ensure!(!expected.is_empty(), "goal_open needs an expected: one concrete example of what done looks like");
            ensure!(!title.is_empty(), "goal_open needs a title");
            let named = goals::GoalTitle::parse(title).map_err(|bucket| err(bucket.to_string()))?;
            let pair = pair(arg_str(&args, "how"), args["what"].as_str())?;
            let area = args["area"].as_str().map(str::trim).filter(|a| !a.is_empty());
            let follows = args["follows"].as_str().map(str::trim).filter(|id| !id.is_empty());
            let mut res = ctx.tx(async |tx| {
                let Some(taker) = handoff::taker(tx, &ctx.agent).await? else { return refuse(session::UNSERVED); };
                let closed = match follows {
                    Some(old) => {
                        let closed = match Uuid::parse_str(old) {
                            Ok(id) => goals::goal_closed(tx, &ctx.agent, goals::GoalId(id)).await?,
                            Err(_) => None,
                        };
                        let Some(closed) = closed else { return refuse(format!("'{old}' is not a done goal of yours: follows takes the id of one")); };
                        Some(closed)
                    }
                    None => None,
                };
                if let Some(area) = area {
                    let known = goals::area_repos(tx).await?;
                    ensure!(known.iter().any(|one| one == area), unknown_area(area, &known));
                }
                ensure_no_internal_refs(tx, &ctx.agent, ctx.conv, None, &[("title", title)]).await?;
                let item = Handed { title: named, direction, purpose: Some(purpose), area };
                let id = handoff::hand_with_expected(tx, &taker, item, expected).await?;
                goals::record_from_expected(tx, id, expected, goals::CheckOrigin::Agent, None).await?;
                goals::goal_playbook(tx, id, &pair, &[]).await?;
                if let Some(closed) = closed {
                    goals::goal_follow(tx, id, closed).await?;
                }
                let ledger_id = if let Some(ledger_id) =
                    goals::ledger::link_goal_for_turn(tx, ctx.turn, id).await?
                {
                    ledger_id
                } else {
                    let next = format!("follow goal {}", id.0);
                    let entry = goals::ledger::record_owner_request(
                        tx,
                        goals::NewOwnerRequest {
                            request_key: &format!("turn:{}:goal:{}", ctx.turn, id.0),
                            agent: &ctx.agent,
                            intake_decision_id: None,
                            conversation_id: Some(ctx.conv),
                            turn_id: Some(ctx.turn),
                            owner_message_id: None,
                            summary: title,
                            next_action: &next,
                        },
                    )
                    .await?;
                    goals::ledger::link_goal(tx, entry.ledger_id, id, Some(&next)).await?;
                    entry.ledger_id
                };
                goals::ledger::register_initial_goal_request(tx, id, Some(ledger_id), direction)
                    .await?;
                let label = pair.label(kinds::spoken(tx, ctx.turn).await?);
                talk::queries::append_opened_goal(tx, ctx.turn, &id.0.to_string()).await?;
                let card = point::card(tx, ctx.conv, id.0, Some(&label)).await?;
                let next = "The goal's own session plans it now; its card in this conversation shows where it stands.";
                Ok(json!({"goal": id.0, "title": title, "next": next, "card": card, "label": label}))
            }).await;
            let label = res.as_object_mut().and_then(|m| m.remove("label"));
            if let Some(Value::String(card)) = res.as_object_mut().and_then(|m| m.remove("card")) {
                let id = res["goal"].as_str().unwrap_or_default().to_owned();
                let label = label.as_ref().and_then(Value::as_str);
                talk::pointed(&ctx.frames, card, Pointer::to(PointerKind::Item, id), "", None, label);
            }
            Ok(res)
        },
    );
}
