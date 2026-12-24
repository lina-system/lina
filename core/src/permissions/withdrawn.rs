//! Access taken back after a backup was made (lina#1584): kept beside the backups by id, and taken back again in a
//! restored store before anyone reads it.

use std::io;
use std::path::Path;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::mcp_oauth::GrantStore;
pub use super::mcp_oauth::store::SignedOut;
use crate::store::{StoreError, Transaction};

/// Paired devices and passkeys that were removed, allowances on Desk files and tool servers that were revoked, and approvals of one
/// act or of one write that were taken back or used: a used one must not allow the same a second time.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct Revoked {
    pub pairings: Vec<Uuid>,
    /// The credential IDs in hexadecimal.
    #[serde(default)]
    pub passkeys: Vec<String>,
    pub desk_grants: Vec<DeskGrant>,
    pub mcp_registrations: Vec<Uuid>,
    /// Each with its conversation, the digest of the call it approved and when it ended. The person can
    /// approve the same call again later, and that approval stays.
    pub approvals: Vec<Value>,
    /// The cards whose write is not allowed any more or not yet, each with the store's clock at that look. The person can
    /// approve the same card again later, and that approval stays.
    #[serde(default)]
    pub writes: Vec<Value>,
    /// The sign-ins to tool servers that were ended. The store does not know them: they are files of `LINA_HOME`.
    #[serde(default)]
    pub signed_out: Vec<SignedOut>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct DeskGrant {
    pub id: i64,
    pub by: Value,
}

const PAIRINGS: &str =
    "SELECT pairing_id FROM permissions.pairings WHERE removed_at IS NOT NULL ORDER BY 1";
const PASSKEYS: &str = "SELECT encode(credential_id, 'hex') FROM permissions.passkeys
    WHERE removed_at IS NOT NULL ORDER BY 1";
const DESK_GRANTS: &str = "SELECT grant_id, revoked_by FROM permissions.desk_grants
    WHERE revoked_at IS NOT NULL ORDER BY 1";
const MCP: &str = "SELECT registration_id FROM permissions.mcp_registrations
    WHERE revoked_at IS NOT NULL ORDER BY 1";
const REMOVE_PAIRINGS: &str = "UPDATE permissions.pairings
    SET removed_at = now(), code_sha256 = NULL, code_until = NULL, token_sha256 = NULL
    WHERE pairing_id = ANY ($1) AND removed_at IS NULL";
const REMOVE_PASSKEYS: &str = "UPDATE permissions.passkeys SET removed_at = now()
    WHERE encode(credential_id, 'hex') = ANY ($1) AND removed_at IS NULL";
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
/// A card that is reopened keeps no time, so the time of the look stands for it.
const WRITES: &str =
    "SELECT jsonb_build_object('card', todo_id, 'through', now()) FROM permissions.write_grants
    WHERE granted_at IS NULL OR run_id IS NOT NULL ORDER BY todo_id";
/// Of an earlier list, the cards [`WRITES`] does not name although no later approval allows them again: a store restored
/// by hand has the approval of before.
const WRITES_KEPT: &str =
    "SELECT to_jsonb(w) FROM jsonb_to_recordset($1) AS w(card uuid, through timestamptz)
    WHERE NOT EXISTS (SELECT FROM permissions.write_grants AS g WHERE g.todo_id = w.card
        AND (g.granted_at IS NULL OR g.run_id IS NOT NULL OR g.granted_at > w.through))";
const REVOKE_WRITES: &str = "UPDATE permissions.write_grants AS g SET granted_at = NULL
    FROM jsonb_to_recordset($1) AS w(card uuid, through timestamptz)
    WHERE g.todo_id = w.card AND g.run_id IS NULL AND g.granted_at <= w.through";
/// Every kind of row above changes one of these when it is revoked or used. A write that is allowed and reopened between
/// two looks leaves its row as it was, so the version of each row counts.
const MARK: &str = "SELECT concat_ws(' ',
    (SELECT count(*) FROM permissions.pairings WHERE removed_at IS NOT NULL),
    (SELECT count(*) FROM permissions.passkeys WHERE removed_at IS NOT NULL),
    (SELECT count(*) FROM permissions.desk_grants WHERE revoked_at IS NOT NULL),
    (SELECT count(*) FROM permissions.mcp_registrations WHERE revoked_at IS NOT NULL),
    (SELECT count(*) || ':' || max(coalesce(revoked_at, used_at)) FROM permissions.call_grants
        WHERE coalesce(revoked_at, used_at) IS NOT NULL),
    (SELECT md5(string_agg(xmin::text, ' ' ORDER BY todo_id)) FROM permissions.write_grants))";

/// A value that differs whenever something was revoked or an approval was used.
pub(crate) async fn mark(tx: &Transaction<'_>) -> Result<String, StoreError> {
    Ok(tx.query_one(MARK, &[]).await?.get(0))
}

/// What is revoked, approvals only since `since`: most of them end by themselves, turn after turn.
pub(crate) async fn revoked(
    tx: &Transaction<'_>,
    since: SystemTime,
    signed_out: Vec<SignedOut>,
) -> Result<Revoked, StoreError> {
    let ids = async |sql| -> Result<Vec<Uuid>, StoreError> {
        Ok(tx.query(sql, &[]).await?.iter().map(|r| r.get(0)).collect())
    };
    Ok(Revoked {
        pairings: ids(PAIRINGS).await?,
        passkeys: tx
            .query(PASSKEYS, &[])
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect(),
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
        approvals: values(tx.query(APPROVALS, &[&since]).await?),
        writes: values(tx.query(WRITES, &[]).await?),
        signed_out,
    })
}

/// The sign-ins that `home` says were ended, and which of its files could not be read.
pub(crate) fn signed_out(home: &Path) -> (Vec<SignedOut>, Vec<String>) {
    GrantStore::new(home.to_owned()).signed_out()
}

/// Adds what an earlier list knows: a file can be lost, damaged or from before the end.
pub(crate) fn keep_signed_out(now: &mut Vec<SignedOut>, kept: Vec<SignedOut>) {
    for one in kept {
        match now.iter_mut().find(|n| n.grant == one.grant) {
            Some(known) => known.generation = known.generation.max(one.generation),
            None => now.push(one),
        }
    }
}

/// Ends the sign-ins again in the restored files of `home`. Answers how many were in force.
pub(crate) fn sign_out_again(home: &Path, revoked: &Revoked) -> io::Result<u64> {
    GrantStore::new(home.to_owned()).sign_out_again(&revoked.signed_out)
}

fn values(rows: Vec<tokio_postgres::Row>) -> Vec<Value> {
    rows.iter().map(|r| r.get(0)).collect()
}

pub(crate) async fn writes_kept(
    tx: &Transaction<'_>,
    earlier: Vec<Value>,
) -> Result<Vec<Value>, StoreError> {
    Ok(values(tx.query(WRITES_KEPT, &[&Json(earlier)]).await?))
}

/// Closes the approved connections that were not saved yet at the backup. The first start would save them, also one the
/// person removed since, and no list says which.
pub async fn close_mcp_installs(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let sql = "UPDATE permissions.mcp_installs SET pending = false WHERE pending";
    tx.execute(sql, &[]).await?;
    Ok(())
}

/// Answers how many were still in force.
pub(crate) async fn revoke_again(
    tx: &Transaction<'_>,
    revoked: &Revoked,
) -> Result<u64, StoreError> {
    let mut applied = tx.execute(REMOVE_PAIRINGS, &[&revoked.pairings]).await?
        + tx.execute(REMOVE_PASSKEYS, &[&revoked.passkeys]).await?
        + tx.execute(REVOKE_MCP, &[&revoked.mcp_registrations])
            .await?
        + tx.execute(REVOKE_APPROVALS, &[&Json(&revoked.approvals)])
            .await?
        + tx.execute(REVOKE_WRITES, &[&Json(&revoked.writes)]).await?;
    for grant in &revoked.desk_grants {
        applied += tx
            .execute(REVOKE_DESK_GRANT, &[&grant.id, &grant.by])
            .await?;
    }
    Ok(applied)
}
