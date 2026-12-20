//! The other agents the core serves, as a stored system prompt names them (docs/core/pages.md).

use crate::store::{AgentId, StoreError, Transaction};

/// The view, not `world.agents`: that table's row-level security shows an agent-scoped read only its own row.
const OTHERS: &str = "SELECT id, name, specialty FROM world.agent_list WHERE model IS NOT NULL AND id <> $1 ORDER BY id";

pub struct Other {
    pub id: String,
    pub name: String,
    pub domain: String,
}

pub async fn others(tx: &Transaction<'_>, agent: &AgentId) -> Result<Vec<Other>, StoreError> {
    Ok(tx
        .query(OTHERS, &[&agent.as_str()])
        .await?
        .iter()
        .map(|r| Other {
            id: r.get(0),
            name: one_line(r.get(1)),
            domain: one_line(r.get(2)),
        })
        .collect())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
