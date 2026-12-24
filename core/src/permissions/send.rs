//! The destination decision for a send a node's gate did not find listed (lina#619). The gate
//! holds the request until this answers, and reads no answer as refuse. It decides where a run
//! may send, never whether the act itself is approved: an act on the approval floor asks on its
//! own card (`crate::permissions::outward`).

use serde_json::json;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::nodes::outbound::Answer;
use crate::store::{AgentId, StoreError, Transaction};

const REFUSED: &str =
    "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence)
    VALUES ($1, NULL, 'refused', $2, $3, $4)";
const REASON: &str = "The kit does not authorize this operation at this destination. \
    The write was blocked. An answer here cannot authorize delivery.";

/// Decides a send of `size` bytes (unknown when the gate cannot count them) from `run` to the
/// origin `host`. Unlisted destinations are refused and recorded as a `refused` decision row. For a `page`, which
/// chose the host itself, only the evidence names it.
pub async fn decide(
    tx: &Transaction<'_>,
    agent: &AgentId,
    run: Uuid,
    host: &str,
    size: Option<u64>,
    page: bool,
) -> Result<(Answer, &'static str), StoreError> {
    let mut evidence = json!({"run": run, "host": host, "size": size});
    let what = if page {
        evidence["page"] = json!(true);
        format!("a send from the browser of run {run}")
    } else {
        format!("a send from run {run} to {host}")
    };
    tx.execute(REFUSED, &[&agent.as_str(), &what, &REASON, &Json(evidence)])
        .await?;
    Ok((Answer::Refuse, REASON))
}
