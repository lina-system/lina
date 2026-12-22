//! Paired app devices: hashed pairing codes, bearer tokens, and pairing lifecycle.

use std::time::Duration;

use uuid::Uuid;

use crate::events;
use crate::store::{StoreError, Transaction};

const PAIRING_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const EVENT: &str = "INSERT INTO public.events (source, kind, id) VALUES ('goals', 'pairing', $1)";
const PAIRING_START: &str =
    "INSERT INTO permissions.pairings (pairing_id, name, code_sha256, code_until)
    VALUES ($1, $2, sha256(convert_to($3, 'UTF8')), now() + make_interval(secs => $4))";
const PAIRING_PENDING: &str = "SELECT EXISTS (SELECT 1 FROM permissions.pairings
    WHERE code_sha256 = sha256(convert_to($1, 'UTF8')) AND code_until > now() AND removed_at IS NULL)";
const PAIRING_REDEEM: &str = "UPDATE permissions.pairings
    SET code_sha256 = NULL, code_until = NULL, token_sha256 = sha256(convert_to($2, 'UTF8')), paired_at = now()
    WHERE code_sha256 = sha256(convert_to($1, 'UTF8')) AND code_until > now() AND removed_at IS NULL
    RETURNING pairing_id, name";
const PAIRING_REMOVE: &str = "UPDATE permissions.pairings
    SET removed_at = now(), code_sha256 = NULL, code_until = NULL, token_sha256 = NULL
    WHERE pairing_id = $1 AND removed_at IS NULL";
const PAIRING_BY_TOKEN: &str = "SELECT pairing_id FROM permissions.pairings
    WHERE token_sha256 = sha256(convert_to($1, 'UTF8')) AND removed_at IS NULL";
const PAIRING_ACTIVE: &str = "SELECT 1 FROM permissions.pairings
    WHERE pairing_id = $1 AND removed_at IS NULL FOR SHARE";
// No FOR SHARE so revocation checks never block behind an in-flight removal.
const PAIRING_STILL_ACTIVE: &str = "SELECT 1 FROM permissions.pairings
    WHERE pairing_id = $1 AND removed_at IS NULL";
const PAIRED: &str =
    "SELECT pairing_id, name, extract(epoch FROM paired_at)::bigint FROM permissions.pairings
    WHERE token_sha256 IS NOT NULL AND removed_at IS NULL ORDER BY paired_at, pairing_id";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PairingId(pub Uuid);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pairing {
    pub id: PairingId,
    pub name: String,
    pub paired_at: i64,
}

async fn lock(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    Ok(())
}

async fn event(tx: &Transaction<'_>, id: Uuid) -> Result<(), StoreError> {
    tx.execute(EVENT, &[&id.to_string()]).await?;
    Ok(())
}

pub async fn pairing_start(
    tx: &Transaction<'_>,
    name: &str,
    code: &str,
    valid: Duration,
) -> Result<PairingId, StoreError> {
    let pairing = PairingId(Uuid::new_v4());
    lock(tx).await?;
    tx.execute(
        PAIRING_START,
        &[&pairing.0, &name, &code, &valid.as_secs_f64()],
    )
    .await?;
    event(tx, pairing.0).await?;
    Ok(pairing)
}

fn valid_pairing_code(code: &str) -> bool {
    code.len() == 10 && code.bytes().all(|b| PAIRING_ALPHABET.contains(&b))
}

pub async fn pairing_redeem(
    tx: &Transaction<'_>,
    code: &str,
    token: &str,
) -> Result<Option<(PairingId, String)>, StoreError> {
    if !valid_pairing_code(code)
        || !tx
            .query_one(PAIRING_PENDING, &[&code])
            .await?
            .get::<_, bool>(0)
    {
        return Ok(None);
    }
    lock(tx).await?;
    let Some(row) = tx.query_opt(PAIRING_REDEEM, &[&code, &token]).await? else {
        return Ok(None);
    };
    let id = row.get(0);
    event(tx, id).await?;
    Ok(Some((PairingId(id), row.get(1))))
}

pub async fn pairing_remove(tx: &Transaction<'_>, pairing: PairingId) -> Result<bool, StoreError> {
    lock(tx).await?;
    if tx.execute(PAIRING_REMOVE, &[&pairing.0]).await? == 0 {
        return Ok(false);
    }
    event(tx, pairing.0).await?;
    Ok(true)
}

pub async fn pairing_by_token(
    tx: &Transaction<'_>,
    token: &str,
) -> Result<Option<PairingId>, StoreError> {
    Ok(tx
        .query_opt(PAIRING_BY_TOKEN, &[&token])
        .await?
        .map(|row| PairingId(row.get(0))))
}

pub async fn pairing_active(tx: &Transaction<'_>, pairing: PairingId) -> Result<bool, StoreError> {
    Ok(tx.query_opt(PAIRING_ACTIVE, &[&pairing.0]).await?.is_some())
}

pub async fn pairing_still_active(
    tx: &Transaction<'_>,
    pairing: PairingId,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_opt(PAIRING_STILL_ACTIVE, &[&pairing.0])
        .await?
        .is_some())
}

pub async fn pairings(tx: &Transaction<'_>) -> Result<Vec<Pairing>, StoreError> {
    Ok(tx
        .query(PAIRED, &[])
        .await?
        .iter()
        .map(|row| Pairing {
            id: PairingId(row.get(0)),
            name: row.get(1),
            paired_at: row.get(2),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::valid_pairing_code;

    #[test]
    fn pairing_code_validator_rejects_malformed_codes() {
        for (code, ok) in [
            ("ABCDEFGHJK", true),
            ("23456789AB", true),
            ("", false),
            ("ABCDE", false),
            ("ABCDEFGHJKL", false),
            ("abcdefghjk", false),
            ("ABCDE-FGHJ", false),
            ("ABCDEFGH01", false),
            ("ABCDEFGHIO", false),
        ] {
            assert_eq!(valid_pairing_code(code), ok, "{code:?}");
        }
    }
}
