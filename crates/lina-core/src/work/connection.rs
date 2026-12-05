//! What the last real read of each vault item found: one row for each item, replaced by its next read. A row holds
//! the title, the time and the read's error line, never a value or anything taken from one.

use super::secrets::SecretsError;
use crate::store::{StoreError, Transaction};

/// An item named twice in one read is one row. A read that arrives out of order does not replace the newer row of its item.
const PUT: &str = "INSERT INTO work.connections (vault, title, read_at, error)
    SELECT DISTINCT $1::text, title, now(), $3::text FROM unnest($2::text[]) AS title
    ON CONFLICT (vault, title) DO UPDATE SET read_at = excluded.read_at, error = excluded.error
    WHERE work.connections.read_at <= excluded.read_at";

/// Records one read the backend was asked for, of the items `titles`. A read that worked marks every title as
/// worked. A failure that names one item marks only that one with the error, since the backend read no other; any
/// other failure marks every title, since none was read.
pub async fn connection_read(
    transaction: &Transaction<'_>,
    vault: &str,
    titles: &[&str],
    outcome: Result<(), &SecretsError>,
) -> Result<(), StoreError> {
    let (named, error) = match outcome {
        Ok(()) => (None, None),
        Err(error) => (error.names_item(), Some(error.to_string())),
    };
    let titles: Vec<&str> = match named {
        Some(title) => vec![title],
        None => titles.to_vec(),
    };
    transaction.execute(PUT, &[&vault, &titles, &error]).await?;
    Ok(())
}
