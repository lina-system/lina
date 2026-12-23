//! Access taken back after a backup was made (lina#1584): kept beside the backups by id, and taken back again in a
//! restored store before anyone reads it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::store::{StoreError, Transaction};

/// Paired devices that were removed, allowances on Desk files and tool servers that were revoked.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct Revoked {
    pub pairings: Vec<Uuid>,
    pub desk_grants: Vec<DeskGrant>,
    pub mcp_registrations: Vec<Uuid>,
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

pub(crate) async fn revoked(tx: &Transaction<'_>) -> Result<Revoked, StoreError> {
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
    })
}

/// Answers how many were still in force.
pub(crate) async fn revoke_again(
    tx: &Transaction<'_>,
    revoked: &Revoked,
) -> Result<u64, StoreError> {
    let mut applied = tx.execute(REMOVE_PAIRINGS, &[&revoked.pairings]).await?
        + tx.execute(REVOKE_MCP, &[&revoked.mcp_registrations])
            .await?;
    for grant in &revoked.desk_grants {
        applied += tx
            .execute(REVOKE_DESK_GRANT, &[&grant.id, &grant.by])
            .await?;
    }
    Ok(applied)
}
