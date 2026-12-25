//! Nodes that lost their access after a backup was made (lina#2225): kept beside the backups by id and by the digest of
//! the token, and shut out again in a restored store before anyone reads it.

use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use super::{MachineId, roster};
use crate::goals;
use crate::store::{StoreError, Transaction};

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Nodes {
    /// A node of the same name that joined after the removal has another id.
    pub removed: Vec<Uuid>,
    /// The digests of the tokens a renewal replaced. The node's token of now is never among them.
    pub tokens_sha256: Vec<String>,
}

const REMOVED: &str =
    "SELECT node_id FROM public.nodes WHERE removed_at IS NOT NULL ORDER BY node_id";
const TOKENS: &str =
    "SELECT encode(token, 'hex') FROM public.nodes, unnest(withdrawn_tokens) AS token
    WHERE removed_at IS NULL ORDER BY 1";
/// Both only ever grow.
const MARK: &str = "SELECT concat_ws(' ', count(*) FILTER (WHERE removed_at IS NOT NULL),
    sum(cardinality(withdrawn_tokens))) FROM public.nodes";
const AGAIN: &str = "UPDATE public.nodes
    SET withdrawn_tokens = array_remove(array_append(withdrawn_tokens, token_sha256), NULL),
        token_sha256 = NULL, seen_current = false, last_live = NULL, contact_at = NULL,
        join_code_sha256 = NULL, join_until = NULL,
        removed_at = CASE WHEN node_id = ANY ($1) THEN now() END
    WHERE removed_at IS NULL AND (node_id = ANY ($1) OR encode(token_sha256, 'hex') = ANY ($2))
    RETURNING node_id, name, removed_at IS NULL, seen_at";

/// A value that differs whenever a node was removed or a token replaced.
pub(crate) async fn mark(tx: &Transaction<'_>) -> Result<String, StoreError> {
    Ok(tx.query_one(MARK, &[]).await?.get(0))
}

pub(crate) async fn withdrawn(tx: &Transaction<'_>) -> Result<Nodes, StoreError> {
    let (removed, tokens) = (tx.query(REMOVED, &[]).await?, tx.query(TOKENS, &[]).await?);
    Ok(Nodes {
        removed: removed.iter().map(|r| r.get(0)).collect(),
        tokens_sha256: tokens.iter().map(|r| r.get(0)).collect(),
    })
}

/// Shuts out again what is still let in. As [`super::machine_remove`] does, it ends the alert of a silent node, queues
/// the runs anew, because no other rule ends the run of a node without a token, and lets the roster entry follow.
/// Answers how many nodes that were.
pub(crate) async fn withdraw_again(tx: &Transaction<'_>, nodes: &Nodes) -> Result<u64, StoreError> {
    super::lock(tx).await?;
    let shut = tx
        .query(AGAIN, &[&nodes.removed, &nodes.tokens_sha256])
        .await?;
    for node in &shut {
        let id = MachineId(node.get(0));
        super::heard_again(tx, id, node.get(3)).await?;
        goals::runs_recover_revoked(tx, id).await?;
        roster::left(tx, node.get(1), node.get(2), &json!({"kind": "core"})).await?;
    }
    Ok(shut.len() as u64)
}
