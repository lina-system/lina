//! What an agent last saw of an MCP server: the tools it listed and a read it was allowed to make. A sign-in alone
//! proves neither, so each check names the sign-in it was made under.

use serde_json::Value;
use uuid::Uuid;

use crate::store::{AgentId, StoreError, Transaction};

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Tools,
    Read,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Tools => "tools",
            Self::Read => "read",
        }
    }
}

/// The last checks of every agent and server, each with `agent`, `route`, `kind`, `sign_in`, `ok`, `detail` and times.
pub(crate) async fn all(tx: &Transaction<'_>) -> Result<Vec<Value>, StoreError> {
    let sql = "SELECT jsonb_build_object('agent', agent_id, 'route', route, 'kind', kind, 'sign_in', sign_in, 'ok', ok,
            'detail', detail, 'at', extract(epoch FROM at)::bigint, 'ok_at', extract(epoch FROM ok_at)::bigint)
        FROM permissions.mcp_checks";
    Ok(tx
        .query(sql, &[])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

/// Replaces the last check of this kind. The time of the last success stays while the sign-in is the same.
pub(crate) async fn record(
    tx: &Transaction<'_>,
    agent: &AgentId,
    route: &str,
    kind: Kind,
    sign_in: Option<Uuid>,
    ok: bool,
    detail: &Value,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO permissions.mcp_checks AS c (agent_id, route, kind, sign_in, ok, detail, ok_at)
         VALUES ($1, $2, $3, $4, $5, $6, CASE WHEN $5 THEN clock_timestamp() END)
         ON CONFLICT (agent_id, route, kind) DO UPDATE SET
            sign_in = EXCLUDED.sign_in, ok = EXCLUDED.ok, detail = EXCLUDED.detail, at = EXCLUDED.at,
            ok_at = CASE WHEN c.sign_in IS NOT DISTINCT FROM EXCLUDED.sign_in
                THEN coalesce(EXCLUDED.ok_at, c.ok_at) ELSE EXCLUDED.ok_at END",
        &[&agent.as_str(), &route, &kind.as_str(), &sign_in, &ok, detail],
    )
    .await?;
    Ok(())
}
