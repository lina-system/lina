//! The devices to push to and what each was last shown (lina#1107). These functions are the only writers of
//! `work.push_subscriptions` and `work.pushes`. They append no event and take no lock: a push changes nothing the app
//! reads, and the sender compares whole states, so a write that races a sweep is caught by the next one.

use std::time::SystemTime;

use tokio_postgres::types::ToSql;

use crate::store::{StoreError, Transaction};

/// The messages a device should show now: one `show` of the contract's `ShowMessage` for each open to-do on the
/// person, as JSON text built whole by the SELECT, so there is one model. Title and body are cut to 300 characters.
macro_rules! wanted {
    () => {
        "WITH asked AS (
            SELECT 'todo:' || i.item_id AS tag, i.item_id::text AS target,
                   floor(extract(epoch FROM i.since))::bigint AS at, i.title,
                   coalesce(a.name, i.owner) || coalesce(' · ' || g.title, '') AS body
            FROM work.items i
            LEFT JOIN work.agents a ON a.id = i.owner
            LEFT JOIN work.goals g ON g.goal_id = i.goal_id
            WHERE i.on_person),
        wanted AS (
            SELECT tag, json_build_object('v', 1, 'type', 'show', 'tag', tag, 'kind', 'ask', 'target', target,
                'at', at,
                'title', CASE WHEN length(title) <= 300 THEN title ELSE left(title, 299) || '…' END,
                'body', CASE WHEN length(body) <= 300 THEN body ELSE left(body, 299) || '…' END)::text AS message
            FROM asked) "
    };
}

const SUBSCRIBE: &str =
    "INSERT INTO work.push_subscriptions (subscription_id, endpoint, p256dh, auth, expires_at)
    VALUES (left(encode(sha256(convert_to($1, 'UTF8')), 'hex'), 32), $1, $2, $3, $4)
    ON CONFLICT (endpoint) DO NOTHING
    RETURNING subscription_id";

const REFRESH: &str =
    "UPDATE work.push_subscriptions SET p256dh = $2, auth = $3, expires_at = $4, updated_at = now()
    WHERE endpoint = $1
    RETURNING subscription_id";

/// A new device is shown what is open already, so it hears of changes from now on and gets no burst.
const SEED: &str = concat!(
    wanted!(),
    "INSERT INTO work.pushes (subscription_id, tag, message) SELECT $1, tag, message FROM wanted"
);

const UNSUBSCRIBE: &str = "DELETE FROM work.push_subscriptions WHERE endpoint = $1";

const EXPIRE: &str = "DELETE FROM work.push_subscriptions WHERE expires_at <= now()";

/// For each device, a `show` for each wanted tag whose shown message differs or is missing, and a `close` for each
/// shown tag no longer wanted: in subscription order, then tag order.
const OWED: &str = concat!(
    wanted!(),
    "SELECT s.subscription_id, s.endpoint, s.p256dh, s.auth, w.tag, w.message, false AS close
    FROM work.push_subscriptions s CROSS JOIN wanted w
    LEFT JOIN work.pushes p ON p.subscription_id = s.subscription_id AND p.tag = w.tag
    WHERE p.message IS DISTINCT FROM w.message
    UNION ALL
    SELECT s.subscription_id, s.endpoint, s.p256dh, s.auth, p.tag,
           json_build_object('v', 1, 'type', 'close', 'tag', p.tag)::text, true
    FROM work.pushes p JOIN work.push_subscriptions s USING (subscription_id)
    WHERE NOT EXISTS (SELECT FROM wanted w WHERE w.tag = p.tag)
    ORDER BY subscription_id, tag"
);

const SHOWN: &str = "INSERT INTO work.pushes (subscription_id, tag, message) VALUES ($1, $2, $3)
    ON CONFLICT (subscription_id, tag) DO UPDATE SET message = EXCLUDED.message";

const CLOSED: &str = "DELETE FROM work.pushes WHERE subscription_id = $1 AND tag = $2";

const GONE: &str = "DELETE FROM work.push_subscriptions WHERE subscription_id = $1";

/// A device to push to.
#[derive(Clone)]
pub struct Subscription {
    pub id: String,
    pub endpoint: String,
    /// The device's P-256 public key, 65 bytes uncompressed.
    pub p256dh: Vec<u8>,
    /// Its 16-byte auth secret.
    pub auth: Vec<u8>,
}

/// One message a device is owed.
pub struct Owed {
    pub subscription: Subscription,
    pub tag: String,
    /// A `show` or a `close` of the contract's `PushMessage`, as JSON text.
    pub message: String,
    /// True for a `close`: once it is sent, the device shows nothing for the tag.
    pub close: bool,
}

/// Adds the device with this endpoint, or refreshes its keys and expiry: its id, and whether it is new.
pub async fn push_subscribe(
    transaction: &Transaction<'_>,
    endpoint: &str,
    p256dh: &[u8],
    auth: &[u8],
    expires: Option<SystemTime>,
) -> Result<(String, bool), StoreError> {
    let values: [&(dyn ToSql + Sync); 4] = [&endpoint, &p256dh, &auth, &expires];
    if let Some(row) = transaction.query_opt(SUBSCRIBE, &values).await? {
        let id: String = row.get(0);
        transaction.execute(SEED, &[&id]).await?;
        return Ok((id, true));
    }
    let id = transaction.query_one(REFRESH, &values).await?.get(0);
    Ok((id, false))
}

/// Removes the device with this endpoint; false when there was none.
pub async fn push_unsubscribe(
    transaction: &Transaction<'_>,
    endpoint: &str,
) -> Result<bool, StoreError> {
    Ok(transaction.execute(UNSUBSCRIBE, &[&endpoint]).await? > 0)
}

/// Forgets the devices past their expiry, then returns what each other device is owed.
pub async fn push_owed(transaction: &Transaction<'_>) -> Result<Vec<Owed>, StoreError> {
    transaction.execute(EXPIRE, &[]).await?;
    let rows = transaction.query(OWED, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| Owed {
            subscription: Subscription {
                id: row.get(0),
                endpoint: row.get(1),
                p256dh: row.get(2),
                auth: row.get(3),
            },
            tag: row.get(4),
            message: row.get(5),
            close: row.get(6),
        })
        .collect())
}

/// Records what the device's push service accepted for `tag`: the `show` message it shows now, or None for a close.
pub async fn push_shown(
    transaction: &Transaction<'_>,
    subscription: &str,
    tag: &str,
    message: Option<&str>,
) -> Result<(), StoreError> {
    match message {
        Some(message) => {
            transaction
                .execute(SHOWN, &[&subscription, &tag, &message])
                .await?
        }
        None => transaction.execute(CLOSED, &[&subscription, &tag]).await?,
    };
    Ok(())
}

/// Removes a device whose push service said it is gone.
pub async fn push_gone(
    transaction: &Transaction<'_>,
    subscription: &str,
) -> Result<(), StoreError> {
    transaction.execute(GONE, &[&subscription]).await?;
    Ok(())
}
