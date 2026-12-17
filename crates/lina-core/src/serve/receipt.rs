use std::collections::BTreeMap;

use serde_json::Value;
use uuid::Uuid;

use crate::goals::{GoalId, Item, session};
use crate::store::{AgentId, Store, StoreError};

async fn receipts(
    store: &Store,
    agent: &AgentId,
    ids: &[Uuid],
) -> Result<BTreeMap<Uuid, Value>, StoreError> {
    store
        .scoped(agent, async |tx| {
            Ok(tx
                .query(
                    "SELECT goal_id, receipt FROM goals.goal_receipts($1)",
                    &[&ids],
                )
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
