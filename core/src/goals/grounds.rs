//! The record of whether a goal's task may take the vault items it names, before its run is queued (lina#572).
//! Permissions says what the person's words come to (crate::permissions::secrets::ground); this reads them and keeps
//! each verdict as a decision row of the goal that names the task, the item and a fixed reason.

use serde_json::{Value, json};
use tokio_postgres::types::Json;

use super::{Content, Decision, GoalId, Origin, TaskId, decision_add, session};
use crate::permissions::secrets::{self, Entry, Ground, Words};
use crate::store::{self, AgentId, StoreError, Transaction};

/// A task that would be queued now and names vault items, or with `$2` one whose queued run would be given out.
const TASK: &str = "SELECT t.n, t.secrets, g.goal_id, g.agent FROM goals.tasks t JOIN goals.goals g USING (goal_id)
    WHERE t.task_id = $1 AND t.state = 'planned' AND t.doer IS NULL AND g.state = 'open'
      AND jsonb_array_length(t.secrets) > 0
      AND ($2 OR NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id
                      AND r.state IN ('queued', 'running', 'checking', 'unverified')))";
const QUEUED: &str = "SELECT t.task_id FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE t.goal_id = $1 AND r.state = 'queued' AND jsonb_array_length(t.secrets) > 0";
const LAST: &str = "SELECT data -> 'secret_grounds' FROM goals.decisions
    WHERE goal_id = $1 AND data #>> '{secret_grounds,task}' = $2::int::text AND data #>> '{secret_grounds,item}' = $3
    ORDER BY decision_id DESC LIMIT 1";

/// Whether the task's run may be queued now, or with `queued` given to a node. A task with no vault item, or that would
/// not be queued anyway, is clear.
pub(super) async fn clear(
    tx: &Transaction<'_>,
    task: TaskId,
    queued: bool,
) -> Result<bool, StoreError> {
    let Some(row) = tx.query_opt(TASK, &[&task.0, &queued]).await? else {
        return Ok(true);
    };
    let (n, entries, goal, agent): (i32, Json<Vec<Entry>>, uuid::Uuid, String) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    let (goal, agent) = (GoalId(goal), AgentId::new(agent));
    let mut items: Vec<&str> = entries.0.iter().map(|e| e.item.as_str()).collect();
    items.sort_unstable();
    items.dedup();
    let mut clear = true;
    for item in items {
        let said = store::within(tx, &agent, async || {
            session::words_holding(tx, goal, item).await
        })
        .await?;
        let words = said.iter().map(|(decision, said, at)| Words {
            decision: *decision,
            text: &said.words,
            asked: said.asked.as_deref(),
            at: *at,
        });
        let withdrawn = secrets::withdrawn_at(tx, item).await?;
        let verdict = match secrets::ground(item, words, withdrawn) {
            Ground::Allowed { words } => {
                json!({"task": n, "item": item, "verdict": "allowed", "why": secrets::ALLOWED, "words": words})
            }
            Ground::Held { why, words: None } => {
                json!({"task": n, "item": item, "verdict": "held", "why": why})
            }
            Ground::Held {
                why,
                words: Some(words),
            } => json!({"task": n, "item": item, "verdict": "held", "why": why, "words": words}),
        };
        clear &= verdict["verdict"] == "allowed";
        record(tx, goal, n, item, verdict).await?;
    }
    Ok(clear)
}

/// Brings the verdicts on the goal's queued runs up to date, which `goals.run_blocks` reads.
pub(super) async fn refresh(tx: &Transaction<'_>, goal: GoalId) -> Result<(), StoreError> {
    for row in tx.query(QUEUED, &[&goal.0]).await? {
        clear(tx, TaskId(row.get(0)), true).await?;
    }
    Ok(())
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
    let row = Decision {
        content: Content::Data(&data),
        origin: Origin::Agent,
        tier: None,
        todo: None,
        message: None,
        why: None,
        turn: None,
    };
    decision_add(tx, goal, row).await
}
