// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! The sentence an agent wrote from its own relationship memory with the person (lina#179). A change to that memory
//! erases it in the store, in the same transaction (migration 0417).

use crate::store::{StoreError, Transaction};

/// The agent's stored sentence with the digest of the memory it was written from.
pub async fn line(tx: &Transaction<'_>) -> Result<Option<(String, String)>, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT line, digest FROM memory.relationship_lines
             WHERE agent_id = public.lina_current_agent() AND holder = public.lina_current_person()",
            &[],
        )
        .await?
        .map(|row| (row.get(0), row.get(1))))
}

/// Keeps the relationship memory as it is until this transaction ends, so what is read next still holds when a sentence
/// is stored. False when another transaction is changing it now.
pub async fn hold(tx: &Transaction<'_>) -> Result<bool, StoreError> {
    Ok(tx
        .query_one("SELECT memory.hold_relationship_memory()", &[])
        .await?
        .get(0))
}

pub async fn set_line(tx: &Transaction<'_>, line: &str, digest: &str) -> Result<(), StoreError> {
    tx.execute(
        "SELECT memory.set_relationship_line($1, $2)",
        &[&line, &digest],
    )
    .await?;
    Ok(())
}
