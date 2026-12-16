use std::collections::BTreeMap;

use serde_json::Value;
use uuid::Uuid;

use crate::goals::{GoalId, Item, session};
use crate::store::{AgentId, Store, StoreError};

const RECEIPTS: &str = "WITH selected AS (
        SELECT goal_id, conversation_id FROM goals.goals
        WHERE goal_id = ANY($1) AND agent = public.lina_current_agent()
    ), calls AS (
        SELECT g.goal_id, r.run_id AS session_id, c.call_id, c.usage, c.failed
        FROM selected g JOIN goals.tasks t USING (goal_id) JOIN goals.runs r USING (task_id)
        LEFT JOIN public.model_calls c USING (run_id)
        UNION ALL
        SELECT g.goal_id, t.turn_id, c.call_id, c.usage, c.failed
        FROM selected g JOIN talk.turns t USING (conversation_id)
        LEFT JOIN public.model_calls c USING (turn_id)
    ), counts AS (
        SELECT goal_id, session_id, call_id, failed, usage -> 'missing_tokens' -> 0 AS missing,
            CASE WHEN jsonb_typeof(usage -> 'cost') = 'number' THEN (usage ->> 'cost')::numeric END AS cost,
            CASE WHEN jsonb_typeof(usage -> 'total_tokens') = 'number' THEN (usage ->> 'total_tokens')::numeric END AS total,
            CASE WHEN jsonb_typeof(usage -> 'prompt_tokens') = 'number' THEN (usage ->> 'prompt_tokens')::numeric END AS prompt,
            CASE WHEN jsonb_typeof(usage -> 'input_tokens') = 'number' THEN (usage ->> 'input_tokens')::numeric END AS input,
            CASE WHEN jsonb_typeof(usage -> 'completion_tokens') = 'number' THEN (usage ->> 'completion_tokens')::numeric
                 WHEN jsonb_typeof(usage -> 'output_tokens') = 'number' THEN (usage ->> 'output_tokens')::numeric END AS output,
            CASE WHEN jsonb_typeof(usage -> 'prompt_cache_hit_tokens') = 'number' THEN (usage ->> 'prompt_cache_hit_tokens')::numeric
                 WHEN jsonb_typeof(usage #> '{prompt_tokens_details,cached_tokens}') = 'number'
                     THEN (usage #>> '{prompt_tokens_details,cached_tokens}')::numeric END AS cache_read,
            CASE WHEN jsonb_typeof(usage #> '{prompt_tokens_details,cache_write_tokens}') = 'number'
                THEN (usage #>> '{prompt_tokens_details,cache_write_tokens}')::numeric END AS cache_write
        FROM calls
    ), measured AS (
        SELECT goal_id, session_id, call_id, failed, cost,
            missing IS NULL AND (total IS NOT NULL OR (coalesce(prompt, input) IS NOT NULL AND output IS NOT NULL)) AS complete,
            coalesce(total, (SELECT sum(n) FROM (VALUES
                (coalesce(prompt, input)), (output),
                (CASE WHEN prompt IS NULL THEN cache_read END),
                (CASE WHEN prompt IS NULL THEN cache_write END)
            ) AS parts(n))) AS tokens
        FROM counts
    )
    SELECT goal_id, json_build_object(
        'tokens', sum(tokens), 'cost', sum(cost), 'failed_calls', count(*) FILTER (WHERE failed),
        'at_least', count(cost) > 0 AND count(cost) < count(session_id),
        'missing_price', coalesce(array_agg(DISTINCT session_id ORDER BY session_id)
            FILTER (WHERE call_id IS NOT NULL AND cost IS NULL), '{}'),
        'missing_tokens', coalesce(array_agg(DISTINCT session_id ORDER BY session_id)
            FILTER (WHERE NOT failed AND complete IS NOT TRUE), '{}'),
        'missing_sessions', coalesce(array_agg(session_id ORDER BY session_id)
            FILTER (WHERE session_id IS NOT NULL AND call_id IS NULL), '{}'))
    FROM selected LEFT JOIN measured USING (goal_id) GROUP BY goal_id";

async fn receipts(
    store: &Store,
    agent: &AgentId,
    ids: &[Uuid],
) -> Result<BTreeMap<Uuid, Value>, StoreError> {
    store
        .scoped(agent, async |tx| {
            Ok(tx
                .query(RECEIPTS, &[&ids])
                .await?
                .into_iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect())
        })
        .await
}

pub async fn goal_receipt(store: &Store, id: GoalId) -> Result<Option<Value>, StoreError> {
    let Some(goal) = store
        .shared(async |tx| session::of_goal(tx, id).await)
        .await?
    else {
        return Ok(None);
    };
    Ok(receipts(store, &goal.agent, &[id.0]).await?.remove(&id.0))
}

pub(super) async fn attach(store: &Store, items: &mut [Item]) -> Result<(), StoreError> {
    let mut groups = BTreeMap::new();
    for (agent, id, goal) in items.iter_mut().filter_map(Item::goal_mut) {
        groups
            .entry(agent)
            .or_insert_with(Vec::new)
            .push((id, goal));
    }
    for (agent, goals) in groups {
        let ids: Vec<_> = goals.iter().map(|(id, _)| *id).collect();
        let mut totals = receipts(store, &AgentId::new(agent), &ids).await?;
        for (id, goal) in goals {
            // A goal can change hands between the list and this agent's scoped read.
            if let Some(receipt) = totals.remove(&id) {
                goal["receipt"] = receipt;
            }
        }
    }
    Ok(())
}
