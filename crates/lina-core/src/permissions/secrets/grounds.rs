//! Whether a goal's task may take the vault items it names, decided before its run is queued (lina#572).
//!
//! The ground is the person's own words on that goal: a decision of the person whose message names the item. An
//! earlier use of the item, by this goal or any other, is not one. Archiving or deleting the item after those words
//! withdraws them. Without a ground only that task waits: nothing is read from the vault, no card opens, and the goal's
//! other tasks go on. Each verdict is a decision row of the goal that names the task, the item and a fixed reason.

use serde_json::{Value, json};
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::Entry;
use crate::goals::{self, Content, GoalId, Origin, TaskId};
use crate::store::{self, AgentId, StoreError, Transaction};

/// A task that would be queued now and names vault items.
const TASK: &str = "SELECT t.n, t.secrets, g.goal_id, g.agent FROM goals.tasks t JOIN goals.goals g USING (goal_id)
    WHERE t.task_id = $1 AND t.state = 'planned' AND t.doer IS NULL AND g.state = 'open'
      AND jsonb_array_length(t.secrets) > 0
      AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id
                      AND r.state IN ('queued', 'running', 'checking', 'unverified'))";
/// The person's latest words on the goal that name the item, read in the goal agent's scope, and whether the item was
/// archived or deleted since.
const WORDS: &str = "SELECT d.decision_id, EXISTS (SELECT FROM permissions.secret_uses u
        WHERE u.title = $2 AND u.action IN ('archive', 'delete') AND u.at > d.at)
    FROM goals.decisions d JOIN talk.messages m ON m.message_id = d.message_id
    WHERE d.goal_id = $1 AND d.origin = 'person' AND m.role = 'user' AND m.speaker = 'owner'
      AND strpos(lower(m.content), lower($2)) > 0
    ORDER BY d.decision_id DESC LIMIT 1";
const LAST: &str = "SELECT data -> 'secret_grounds' FROM goals.decisions
    WHERE goal_id = $1 AND data #>> '{secret_grounds,task}' = $2::int::text AND data #>> '{secret_grounds,item}' = $3
    ORDER BY decision_id DESC LIMIT 1";

pub const ALLOWED: &str = "the person's words on this goal name this vault item";
pub const NO_WORDS: &str =
    "held before it runs: no words of the person on this goal name this vault item";
pub const WITHDRAWN: &str = "held before it runs: this vault item was archived or deleted after the person's words named it";

/// Whether the task's run may be queued now. A task with no vault item, or that would not be queued anyway, is clear.
pub(crate) async fn clear(tx: &Transaction<'_>, task: TaskId) -> Result<bool, StoreError> {
    let Some(row) = tx.query_opt(TASK, &[&task.0]).await? else {
        return Ok(true);
    };
    let (n, entries, goal, agent): (i32, Json<Vec<Entry>>, Uuid, String) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    let (goal, agent) = (GoalId(goal), AgentId::new(agent));
    let mut items: Vec<&str> = entries.0.iter().map(|e| e.item.as_str()).collect();
    items.sort_unstable();
    items.dedup();
    let mut clear = true;
    for item in items {
        let words = store::within(tx, &agent, async || {
            Ok::<_, StoreError>(tx.query_opt(WORDS, &[&goal.0, &item]).await?)
        })
        .await?;
        let verdict = match words.map(|w| (w.get::<_, i64>(0), w.get::<_, bool>(1))) {
            Some((id, false)) => {
                json!({"task": n, "item": item, "verdict": "allowed", "why": ALLOWED, "words": id})
            }
            Some((id, true)) => {
                json!({"task": n, "item": item, "verdict": "held", "why": WITHDRAWN, "words": id})
            }
            None => json!({"task": n, "item": item, "verdict": "held", "why": NO_WORDS}),
        };
        clear &= verdict["verdict"] == "allowed";
        record(tx, goal, n, item, verdict).await?;
    }
    Ok(clear)
}

/// Writes the verdict unless it is the one already standing for this task and item.
async fn record(
    tx: &Transaction<'_>,
    goal: GoalId,
    n: i32,
    item: &str,
    verdict: Value,
) -> Result<(), StoreError> {
    let last: Option<Value> = tx
        .query_opt(LAST, &[&goal.0, &n, &item])
        .await?
        .map(|r| r.get(0));
    if last.as_ref() == Some(&verdict) {
        return Ok(());
    }
    let data = json!({"secret_grounds": verdict});
    let row = crate::tools::decision(Content::Data(&data), Origin::Agent, None, None, None);
    goals::decision_add(tx, goal, row).await
}
