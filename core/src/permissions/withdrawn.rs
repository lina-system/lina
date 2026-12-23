//! Access taken back after a backup was made (lina#1584): kept beside the backups by id, and taken back again in a
//! restored store before anyone reads it.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::store::{StoreError, Transaction};

/// Paired devices that were removed, allowances on Desk files and tool servers that were revoked, and approvals of one
/// act that were revoked or used: a used one must not allow the same act a second time.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct Revoked {
    pub pairings: Vec<Uuid>,
    pub desk_grants: Vec<DeskGrant>,
    pub mcp_registrations: Vec<Uuid>,
    /// Each with its conversation, the digest of the call it approved and when it ended. The person can
    /// approve the same call again later, and that approval stays.
    pub approvals: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct DeskGrant {
    pub id: i64,
    pub by: Value,
}

const PAIRINGS: &str =
    "SELECT pairing_id FROM permissions.pairings WHERE removed_at IS NOT NULL ORDER BY 1";
const DESK_GRANTS: &str = "SELECT grant_id, revoked_by FROM permissions.desk_grants
    WHERE revoked_at IS NOT NULL ORDER BY 1";
const MCP: &str = "SELECT registration_id FROM permissions.mcp_registrations
    WHERE revoked_at IS NOT NULL ORDER BY 1";
const REMOVE_PAIRINGS: &str = "UPDATE permissions.pairings
    SET removed_at = now(), code_sha256 = NULL, code_until = NULL, token_sha256 = NULL
    WHERE pairing_id = ANY ($1) AND removed_at IS NULL";
const REVOKE_DESK_GRANT: &str =
    "UPDATE permissions.desk_grants SET revoked_at = now(), revoked_by = $2
    WHERE grant_id = $1 AND revoked_at IS NULL";
const REVOKE_MCP: &str = "UPDATE permissions.mcp_registrations SET revoked_at = clock_timestamp()
    WHERE registration_id = ANY ($1) AND revoked_at IS NULL";

const APPROVALS: &str = "SELECT jsonb_build_object('conversation', conversation_id,
        'call_sha256', encode(sha256(convert_to(content_version, 'UTF8')), 'hex'), 'ended_at', coalesce(revoked_at, used_at))
    FROM permissions.call_grants WHERE coalesce(revoked_at, used_at) >= $1
    ORDER BY coalesce(revoked_at, used_at), conversation_id";
const REVOKE_APPROVALS: &str = "UPDATE permissions.call_grants AS g SET revoked_at = w.ended_at
    FROM jsonb_to_recordset($1) AS w(conversation uuid, call_sha256 text, ended_at timestamptz)
    WHERE g.conversation_id = w.conversation
        AND encode(sha256(convert_to(g.content_version, 'UTF8')), 'hex') = w.call_sha256
        AND g.granted_at <= w.ended_at AND g.used_at IS NULL AND g.revoked_at IS NULL";
/// Every kind of row above changes one of these when it is revoked or used.
const MARK: &str = "SELECT concat_ws(' ',
    (SELECT count(*) FROM permissions.pairings WHERE removed_at IS NOT NULL),
    (SELECT count(*) FROM permissions.desk_grants WHERE revoked_at IS NOT NULL),
    (SELECT count(*) FROM permissions.mcp_registrations WHERE revoked_at IS NOT NULL),
    (SELECT count(*) || ':' || max(coalesce(revoked_at, used_at)) FROM permissions.call_grants
        WHERE coalesce(revoked_at, used_at) IS NOT NULL))";

/// A value that differs whenever something was revoked or an approval was used.
pub(crate) async fn mark(tx: &Transaction<'_>) -> Result<String, StoreError> {
    Ok(tx.query_one(MARK, &[]).await?.get(0))
}

/// What is revoked, approvals only since `since`: most of them end by themselves, turn after turn.
pub(crate) async fn revoked(
    tx: &Transaction<'_>,
    since: SystemTime,
) -> Result<Revoked, StoreError> {
    let ids = async |sql| -> Result<Vec<Uuid>, StoreError> {
        Ok(tx.query(sql, &[]).await?.iter().map(|r| r.get(0)).collect())
    };
    Ok(Revoked {
        pairings: ids(PAIRINGS).await?,
        desk_grants: tx
            .query(DESK_GRANTS, &[])
            .await?
            .iter()
            .map(|r| DeskGrant {
                id: r.get(0),
                by: r.get(1),
            })
            .collect(),
        mcp_registrations: ids(MCP).await?,
        approvals: tx
            .query(APPROVALS, &[&since])
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect(),
    })
}

/// Answers how many were still in force.
pub(crate) async fn revoke_again(
    tx: &Transaction<'_>,
    revoked: &Revoked,
) -> Result<u64, StoreError> {
    let mut applied = tx.execute(REMOVE_PAIRINGS, &[&revoked.pairings]).await?
        + tx.execute(REVOKE_MCP, &[&revoked.mcp_registrations])
            .await?
        + tx.execute(REVOKE_APPROVALS, &[&Json(&revoked.approvals)])
            .await?;
    for grant in &revoked.desk_grants {
        applied += tx
            .execute(REVOKE_DESK_GRANT, &[&grant.id, &grant.by])
            .await?;
    }
    Ok(applied)
}
