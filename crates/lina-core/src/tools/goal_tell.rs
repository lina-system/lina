//! goal_tell: points the person's latest message of this turn at an agent's goal.

use serde_json::json;
use uuid::Uuid;

use super::{Ctx, Needs, Step, Tools, arg_str, refuse};

const BUDGET: usize = 4_000;
const GOAL: &str =
    "SELECT title FROM work.goals WHERE goal_id = $1 AND agent = $2 AND state <> 'done'";
const GOALS: &str = "SELECT goal_id::text || ' ' || title FROM work.goals
    WHERE agent = $1 AND state <> 'done'
    ORDER BY created_at, goal_id";
const POINT: &str = "UPDATE memory.messages
    SET native = (coalesce(native, '{}') - 'told')
        || jsonb_build_object('ref', jsonb_build_object('kind', 'item', 'id', $2::text))
    WHERE message_id = (SELECT message_id FROM memory.messages
                        WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
                        ORDER BY message_id DESC LIMIT 1)";

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "goal_tell",
        "Pass what the person just said to one of your open or stopped goals. Use it when their message is about a goal you already have (a change of direction, an answer, a new wish): the goal's own session reads their words at its next step. When they have already answered what the goal needs, pass that decision as decided, so the session records it and opens no to-do for it. Nothing is written to the chat.",
        obj!({"goal": {"type": "string", "description": "The goal's id, as goal_open returned it or your goals' note names it"}}, "goal"),
        Step::Goal,
        Some(BUDGET),
        |args| arg_str(args, "goal").to_owned(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let goal = args["goal"].as_str().and_then(|g| Uuid::parse_str(g.trim()).ok());
            Ok(ctx.tx(async |tx| {
                let title = match goal {
                    Some(g) => tx.query_opt(GOAL, &[&g, &ctx.agent.as_str()]).await?.map(|r| r.get::<_, String>(0)),
                    None => None,
                };
                let (Some(goal), Some(title)) = (goal, title) else {
                    let rows = tx.query(GOALS, &[&ctx.agent.as_str()]).await?;
                    let goals: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
                    let msg = if goals.is_empty() {
                        "You have no open or stopped goal. Open one with goal_open.".to_owned()
                    } else {
                        format!("No open or stopped goal of yours has that id. Your goals:\n{}", goals.join("\n"))
                    };
                    return refuse(msg);
                };
                if tx.execute(POINT, &[&ctx.turn, &goal.to_string()]).await? == 0 {
                    return refuse("This turn holds no message of the person's to pass on.");
                }
                Ok(json!({"told": title}))
            }).await)
        },
    );
}
