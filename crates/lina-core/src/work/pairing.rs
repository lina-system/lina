//! A device of the app paired with its own token: started with a code, paired when the device trades the code for its
//! token, then removed. The store holds only the sha256 of the code and of the token; a removed row keeps neither, so
//! its token is refused on the next call.

use std::time::Duration;

use uuid::Uuid;

use super::{Kind, PairingId, event, lock};
use crate::store::{StoreError, Transaction};

const START: &str = "INSERT INTO work.pairings (pairing_id, name, code_sha256, code_until)
    VALUES ($1, $2, sha256(convert_to($3, 'UTF8')), now() + make_interval(secs => $4))";

/// A used code was cleared, so it matches no row.
const REDEEM: &str = "UPDATE work.pairings
    SET code_sha256 = NULL, code_until = NULL, token_sha256 = sha256(convert_to($2, 'UTF8')), paired_at = now()
    WHERE code_sha256 = sha256(convert_to($1, 'UTF8')) AND code_until > now() AND removed_at IS NULL
    RETURNING pairing_id, name";

const REMOVE: &str = "UPDATE work.pairings
    SET removed_at = now(), code_sha256 = NULL, code_until = NULL, token_sha256 = NULL
    WHERE pairing_id = $1 AND removed_at IS NULL";

const BY_TOKEN: &str = "SELECT EXISTS (SELECT 1 FROM work.pairings
    WHERE token_sha256 = sha256(convert_to($1, 'UTF8')) AND removed_at IS NULL)";

const PAIRED: &str =
    "SELECT pairing_id, name, extract(epoch FROM paired_at)::bigint FROM work.pairings
    WHERE token_sha256 IS NOT NULL AND removed_at IS NULL ORDER BY paired_at, pairing_id";

/// A paired device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pairing {
    pub id: PairingId,
    pub name: String,
    /// Seconds since the epoch.
    pub paired_at: i64,
}

/// A device named `name` that may pair with `code` for `valid`.
pub async fn pairing_start(
    transaction: &Transaction<'_>,
    name: &str,
    code: &str,
    valid: Duration,
) -> Result<PairingId, StoreError> {
    lock(transaction).await?;
    let pairing = PairingId(Uuid::new_v4());
    transaction
        .execute(START, &[&pairing.0, &name, &code, &valid.as_secs_f64()])
        .await?;
    event(transaction, Kind::Pairing, pairing.0).await?;
    Ok(pairing)
}

/// Trades a code for `token`: the pairing and its name. A code that is unknown, used or past its time pairs nothing.
pub async fn pairing_redeem(
    transaction: &Transaction<'_>,
    code: &str,
    token: &str,
) -> Result<Option<(PairingId, String)>, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction.query_opt(REDEEM, &[&code, &token]).await? else {
        return Ok(None);
    };
    let pairing = PairingId(row.get(0));
    event(transaction, Kind::Pairing, pairing.0).await?;
    Ok(Some((pairing, row.get(1))))
}

/// Removes a pairing; its code and token stop working. False when it names no row or one removed already.
pub async fn pairing_remove(
    transaction: &Transaction<'_>,
    pairing: PairingId,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction.execute(REMOVE, &[&pairing.0]).await? == 0 {
        return Ok(false);
    }
    event(transaction, Kind::Pairing, pairing.0).await?;
    Ok(true)
}

/// Whether a paired device holds `token`; a removed one's token was cleared, so it matches none.
pub async fn pairing_by_token(
    transaction: &Transaction<'_>,
    token: &str,
) -> Result<bool, StoreError> {
    Ok(transaction.query_one(BY_TOKEN, &[&token]).await?.get(0))
}

/// The paired devices, oldest paired first.
pub async fn pairings(transaction: &Transaction<'_>) -> Result<Vec<Pairing>, StoreError> {
    let rows = transaction.query(PAIRED, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| Pairing {
            id: PairingId(row.get(0)),
            name: row.get(1),
            paired_at: row.get(2),
        })
        .collect())
}
