//! The one-time import of an account's messages from before it was connected (lina#1911): where it stands and what it
//! writes. The collector's stored messages are read by `memory::keep`.

use std::time::SystemTime;

use crate::store::{StoreError, Transaction};

use super::IntakeError;
use super::intake::{Earlier, Intake};

/// Most messages one transaction takes in, which bounds the time it holds the intake lock.
pub(crate) const BATCH: i64 = 500;

/// The unfinished account whose place is latest, so all accounts advance newest first together.
const NEXT: &str = "SELECT a.account_id, a.channel, a.key, a.read_since, coalesce(b.through, 0),
        coalesce(b.upto, $1), b.at, b.id
    FROM channels.accounts AS a LEFT JOIN channels.backfills AS b USING (account_id)
    WHERE a.read_since IS NOT NULL AND (b.upto IS NOT NULL OR $1 > coalesce(b.through, 0))
    ORDER BY b.at DESC NULLS FIRST, a.account_id LIMIT 1";
const REACHED: &str = "INSERT INTO channels.backfills (account_id, through, upto, at, id) VALUES ($1, $2, $3, $4, $5)
    ON CONFLICT (account_id) DO UPDATE SET through = EXCLUDED.through, upto = EXCLUDED.upto, at = EXCLUDED.at,
        id = EXCLUDED.id";
const CONNECTED: &str = "SELECT coalesce(array_agg(channel), '{}'), coalesce(array_agg(key), '{}')
    FROM channels.accounts WHERE read_since IS NOT NULL";
/// Starts from the rooms, like `channels.extract_history_next`: messages of rooms the owner never wrote in stay unread.
const WAITING: &str = "SELECT count(*) FROM (SELECT FROM channels.rooms AS r
    CROSS JOIN LATERAL (SELECT FROM channels.messages AS m
        WHERE m.room_id = r.room_id AND NOT m.live AND NOT m.history_read LIMIT $1) AS unread
    WHERE NOT r.left_out
        AND EXISTS (SELECT FROM channels.messages AS mine WHERE mine.room_id = r.room_id AND mine.sender = r.account_id)
    LIMIT $1) AS waiting";

/// One account's scan of the messages the collector stored with ids above `through` and up to `upto`.
pub(crate) struct Scan {
    pub account_id: i64,
    pub channel: String,
    pub account: String,
    pub read_since: SystemTime,
    pub through: i64,
    pub upto: i64,
    /// The time and stored id of the last message taken; the next batch is older.
    pub place: Option<(SystemTime, i64)>,
}

#[derive(Default)]
pub struct Wrote {
    pub messages: u64,
    /// Messages without a room, id, sender or text field the store requires.
    pub refused: usize,
}

/// The next scan when the collector's newest stored message is `newest`. The caller holds the intake lock.
pub(crate) async fn next(tx: &Transaction<'_>, newest: i64) -> Result<Option<Scan>, StoreError> {
    Ok(tx.query_opt(NEXT, &[&newest]).await?.map(|r| Scan {
        account_id: r.get(0),
        channel: r.get(1),
        account: r.get(2),
        read_since: r.get(3),
        through: r.get(4),
        upto: r.get(5),
        place: r.get::<_, Option<SystemTime>>(6).zip(r.get(7)),
    }))
}

/// The connected accounts, as their channels and their keys in the same order.
pub(crate) async fn connected(
    tx: &Transaction<'_>,
) -> Result<(Vec<String>, Vec<String>), StoreError> {
    let row = tx.query_one(CONNECTED, &[]).await?;
    Ok((row.get(0), row.get(1)))
}

/// How many earlier messages wait for the extract refiner, counted up to `most`.
pub(crate) async fn waiting(tx: &Transaction<'_>, most: i64) -> Result<i64, StoreError> {
    Ok(tx.query_one(WAITING, &[&most]).await?.get(0))
}

/// Stores a batch and the place it reached. `last` says the scan found nothing older.
pub(crate) async fn store(
    tx: &Transaction<'_>,
    scan: &Scan,
    batch: Vec<Earlier>,
    last: bool,
) -> Result<Wrote, IntakeError> {
    let place = batch.last().map(|m| (m.at, m.id));
    let mut intake = Intake::history(tx).await?;
    let mut wrote = Wrote::default();
    for message in batch {
        match intake
            .earlier(scan.account_id, &scan.channel, message)
            .await?
        {
            Some(rows) => wrote.messages += rows,
            None => wrote.refused += 1,
        }
    }
    let (through, upto, place) = if last {
        (scan.upto, None, None)
    } else {
        (scan.through, Some(scan.upto), place)
    };
    let (at, id) = place.unzip();
    tx.execute(REACHED, &[&scan.account_id, &through, &upto, &at, &id])
        .await?;
    Ok(wrote)
}
