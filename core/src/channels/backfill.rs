//! The one-time import of an account's messages from before it was connected (lina#1911): where it stands and what it
//! writes. The collector's stored messages are read by `memory::keep`.

use std::cmp::Reverse;
use std::time::SystemTime;

use tokio_postgres::Client;

use crate::permissions::redact;
use crate::store::{StoreError, Transaction};

use super::IntakeError;
use super::intake::{self, Earlier, Intake};

/// Most messages one transaction takes in, which bounds the time it holds the intake lock.
pub(crate) const BATCH: i64 = 500;

/// Every name the collector may store for the connected account `a`: its key, for KakaoTalk also the SHA-256 of its key,
/// and the names the owner gave it. A given name that is another connected account's key or hash is that account's.
macro_rules! names {
    () => {
        "ARRAY(SELECT a.key
            UNION SELECT encode(sha256(convert_to(a.key, 'UTF8')), 'hex') WHERE a.channel = 'kakao'
            UNION SELECT n.name FROM channels.collector_names AS n WHERE n.account_id = a.account_id
                AND NOT EXISTS (SELECT FROM channels.accounts AS other
                    WHERE other.channel = a.channel AND other.account_id <> a.account_id
                        AND other.read_since IS NOT NULL AND (other.key = n.name OR other.channel = 'kakao'
                            AND encode(sha256(convert_to(other.key, 'UTF8')), 'hex') = n.name)))"
    };
}

/// The accounts whose import is not finished.
const UNFINISHED: &str = concat!(
    "SELECT a.account_id, a.channel, a.key, a.read_since, coalesce(b.through, 0),
        coalesce(b.upto, $1), b.at, b.id, ",
    names!(),
    " FROM channels.accounts AS a LEFT JOIN channels.backfills AS b USING (account_id)
    WHERE a.read_since IS NOT NULL AND (b.upto IS NOT NULL OR $1 > coalesce(b.through, 0))
    ORDER BY a.account_id"
);
const REACHED: &str = "INSERT INTO channels.backfills (account_id, through, upto, at, id) VALUES ($1, $2, $3, $4, $5)
    ON CONFLICT (account_id) DO UPDATE SET through = EXCLUDED.through, upto = EXCLUDED.upto, at = EXCLUDED.at,
        id = EXCLUDED.id";
const CONNECTED: &str = concat!(
    "SELECT a.channel, unnest(",
    names!(),
    ") FROM channels.accounts AS a WHERE a.read_since IS NOT NULL"
);
const NAME: &str = "INSERT INTO channels.collector_names (channel, name, account_id)
    SELECT a.channel, $3, a.account_id FROM channels.accounts AS a
    WHERE a.channel = $1 AND a.key = $2 AND a.read_since IS NOT NULL AND NOT EXISTS (
        SELECT FROM channels.accounts AS other
        WHERE other.channel = $1 AND other.account_id <> a.account_id AND other.read_since IS NOT NULL
            AND (other.key = $3
                OR other.channel = 'kakao' AND encode(sha256(convert_to(other.key, 'UTF8')), 'hex') = $3))
    ON CONFLICT (channel, name) DO UPDATE SET name = EXCLUDED.name
        WHERE collector_names.account_id = EXCLUDED.account_id
    RETURNING account_id";
/// The next import scans the account's stored messages from the start; a key a room holds is not stored again.
const AGAIN: &str = "DELETE FROM channels.backfills WHERE account_id = $1";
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
    pub key: String,
    /// The names the collector may store for the account.
    pub names: Vec<String>,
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

/// The unfinished scans when the collector's newest stored message is `newest`. The caller holds the intake lock.
pub(crate) async fn unfinished(tx: &Transaction<'_>, newest: i64) -> Result<Vec<Scan>, StoreError> {
    let rows = tx.query(UNFINISHED, &[&newest]).await?;
    Ok(rows
        .iter()
        .map(|r| Scan {
            account_id: r.get(0),
            channel: r.get(1),
            key: r.get(2),
            names: r.get(8),
            read_since: r.get(3),
            through: r.get(4),
            upto: r.get(5),
            place: r.get::<_, Option<SystemTime>>(6).zip(r.get(7)),
        })
        .collect())
}

/// The channel of each connected account with each name the collector may store for it.
pub(crate) async fn connected(tx: &Transaction<'_>) -> Result<Vec<(String, String)>, StoreError> {
    let rows = tx.query(CONNECTED, &[]).await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

/// Says that the collector's `name` is the connected account `account`, for the next import.
pub async fn name(
    client: &mut Client,
    channel: &str,
    account: &str,
    name: &str,
) -> Result<(), IntakeError> {
    let [channel, account, name] = [channel, account, name].map(redact::stored);
    let tx = client.transaction().await?;
    tx.execute(intake::LOCK, &[]).await?;
    let Some(row) = tx.query_opt(NAME, &[&channel, &account, &name]).await? else {
        return Err(IntakeError::Name { channel, account });
    };
    tx.execute(AGAIN, &[&row.get::<_, i64>(0)]).await?;
    tx.commit().await?;
    println!(
        "lina-core: {name} is the {channel} account {account}; the next import scans its messages again"
    );
    Ok(())
}

/// Discord ids are numbers. The collector writes another room name when a record lacks its channel, and such a message
/// would land in a room of its own beside the one a reader keeps.
fn has_room(channel: &str, message: &Earlier) -> bool {
    channel != "discord"
        || message
            .room
            .as_ref()
            .is_some_and(|room| room.bytes().all(|b| b.is_ascii_digit()))
}

/// How many earlier messages wait for the extract refiner, counted up to `most`.
pub(crate) async fn waiting(tx: &Transaction<'_>, most: i64) -> Result<i64, StoreError> {
    Ok(tx.query_one(WAITING, &[&most]).await?.get(0))
}

/// Stores the newest [`BATCH`] messages of all scans together, until `room` messages are written, and the place each scan
/// reached. Each scan comes with its next messages, newest first: [`BATCH`] of them, or all it has left.
pub(crate) async fn store(
    tx: &Transaction<'_>,
    scans: Vec<(Scan, Vec<Earlier>)>,
    room: i64,
) -> Result<Wrote, IntakeError> {
    let most = usize::try_from(BATCH).unwrap_or(usize::MAX);
    let mut next = Vec::new();
    // Each scan with the number of messages it came with and of those not taken yet.
    let mut scans: Vec<_> = scans
        .into_iter()
        .enumerate()
        .map(|(n, (scan, batch))| {
            let found = batch.len();
            next.extend(batch.into_iter().map(|message| (n, message)));
            (scan, found, found)
        })
        .collect();
    next.sort_by_key(|(_, message)| Reverse((message.at, message.id)));
    next.truncate(most);
    let room = u64::try_from(room).unwrap_or(0);
    let mut intake = Intake::history(tx).await?;
    let mut wrote = Wrote::default();
    for (n, mut message) in next {
        if wrote.messages >= room {
            break;
        }
        let (scan, _, left) = &mut scans[n];
        *left -= 1;
        scan.place = Some((message.at, message.id));
        // For Messages the collector writes "me" as the owner's id and name; a reader hands in the account's key.
        if scan.channel == "messages" && message.sender.as_deref() == Some("me") {
            message.sender = Some(scan.key.clone());
            message.sender_name = None;
        }
        if !has_room(&scan.channel, &message) {
            wrote.refused += 1;
            continue;
        }
        match intake
            .earlier(scan.account_id, &scan.channel, message)
            .await?
        {
            Some(rows) => wrote.messages += rows,
            None => wrote.refused += 1,
        }
    }
    for (scan, found, left) in scans {
        let (through, upto, place) = if left == 0 && found < most {
            (scan.upto, None, None)
        } else if left < found {
            (scan.through, Some(scan.upto), scan.place)
        } else {
            continue;
        };
        let (at, id) = place.unzip();
        tx.execute(REACHED, &[&scan.account_id, &through, &upto, &at, &id])
            .await?;
    }
    Ok(wrote)
}
