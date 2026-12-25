//! What an agent last saw of an MCP server: the tools it listed and a read it was allowed to make. A sign-in alone
//! proves neither, so each check names the server entry and the sign-in it was made with.

use serde_json::Value;
use sha2::{Digest, Sha256};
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

pub(crate) struct Check<'a> {
    pub kind: Kind,
    /// The [`fingerprint`] of the server's entry.
    pub entry: &'a str,
    pub sign_in: Option<Uuid>,
    pub ok: bool,
    pub detail: &'a Value,
}

/// A connection as it is now. A check made with another entry or sign-in says nothing about it.
#[derive(Clone)]
pub struct Version {
    /// The `fingerprint` of the server's entry.
    pub entry: String,
    pub sign_in: Option<Uuid>,
}

/// Tells a changed server entry from the one a check was made with. A hash, since an entry can hold keys.
pub(crate) fn fingerprint(entry: &Value) -> String {
    base16ct::lower::encode_string(&Sha256::digest(entry.to_string()))
}

/// The last checks of every agent and server, each with `agent`, `route`, `kind`, `entry`, `sign_in`, `ok`, `detail`
/// and times.
pub(crate) async fn all(tx: &Transaction<'_>) -> Result<Vec<Value>, StoreError> {
    let sql =
        "SELECT jsonb_build_object('agent', agent_id, 'route', route, 'kind', kind, 'entry', entry,
            'sign_in', sign_in, 'ok', ok, 'detail', detail,
            'at', extract(epoch FROM at)::bigint, 'ok_at', extract(epoch FROM ok_at)::bigint)
        FROM permissions.mcp_checks";
    Ok(tx
        .query(sql, &[])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

/// Whether the last read of `agent` through `route` worked, made with the connection as it is `now`.
pub(crate) async fn read_works(
    tx: &Transaction<'_>,
    agent: &AgentId,
    route: &str,
    now: &Version,
) -> Result<bool, StoreError> {
    let sql = "SELECT EXISTS (SELECT FROM permissions.mcp_checks
        WHERE agent_id = $1 AND route = $2 AND kind = 'read' AND ok
            AND entry = $3 AND sign_in IS NOT DISTINCT FROM $4)";
    let row = tx
        .query_one(sql, &[&agent.as_str(), &route, &now.entry, &now.sign_in])
        .await?;
    Ok(row.get(0))
}

/// Replaces the last check of this kind. The time of the last success stays while the entry and the sign-in are the
/// same.
pub(crate) async fn record(
    tx: &Transaction<'_>,
    agent: &AgentId,
    route: &str,
    check: &Check<'_>,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO permissions.mcp_checks AS c (agent_id, route, kind, entry, sign_in, ok, detail, ok_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, CASE WHEN $6 THEN clock_timestamp() END)
         ON CONFLICT (agent_id, route, kind) DO UPDATE SET
            entry = EXCLUDED.entry, sign_in = EXCLUDED.sign_in, ok = EXCLUDED.ok, detail = EXCLUDED.detail,
            at = EXCLUDED.at, ok_at = CASE WHEN c.entry = EXCLUDED.entry AND c.sign_in IS NOT DISTINCT FROM EXCLUDED.sign_in
                THEN coalesce(EXCLUDED.ok_at, c.ok_at) ELSE EXCLUDED.ok_at END",
        &[
            &agent.as_str(),
            &route,
            &check.kind.as_str(),
            &check.entry,
            &check.sign_in,
            &check.ok,
            check.detail,
        ],
    )
    .await?;
    Ok(())
}
