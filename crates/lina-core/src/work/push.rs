//! Web push subscriptions and owed push messages. Takes no lock and appends no event because the sender compares whole states.

use std::time::SystemTime;

use tokio_postgres::types::ToSql;

use super::{exec, exec_hit, query_col, query_map, query_opt_col};
use crate::store::{StoreError, Transaction};

macro_rules! wanted {
    () => {
        "WITH asked AS (
            SELECT 'todo:' || i.item_id AS tag, i.item_id::text AS target,
                   floor(extract(epoch FROM i.since))::bigint AS at, i.title,
                   coalesce(a.name, i.agent) || coalesce(' · ' || g.title, '') AS body
            FROM work.items i
            LEFT JOIN work.agents a ON a.id = i.agent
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
    ON CONFLICT (endpoint) DO NOTHING RETURNING subscription_id";
const REFRESH: &str =
    "UPDATE work.push_subscriptions SET p256dh = $2, auth = $3, expires_at = $4, updated_at = now()
    WHERE endpoint = $1 RETURNING subscription_id";
/// Seed a new device with already-open items so it only gets changes from now on.
const SEED: &str = concat!(
    wanted!(),
    "INSERT INTO work.pushes (subscription_id, tag, message) SELECT $1, tag, message FROM wanted"
);
const UNSUBSCRIBE: &str = "DELETE FROM work.push_subscriptions WHERE endpoint = $1";
const EXPIRE: &str = "DELETE FROM work.push_subscriptions WHERE expires_at <= now()";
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

#[derive(Clone)]
pub struct Subscription {
    pub id: String,
    pub endpoint: String,
    pub p256dh: Vec<u8>,
    pub auth: Vec<u8>,
}

pub struct Owed {
    pub subscription: Subscription,
    pub tag: String,
    pub message: String,
    pub close: bool,
}

pub async fn push_subscribe(
    transaction: &Transaction<'_>,
    endpoint: &str,
    p256dh: &[u8],
    auth: &[u8],
    expires: Option<SystemTime>,
) -> Result<(String, bool), StoreError> {
    let values: [&(dyn ToSql + Sync); 4] = [&endpoint, &p256dh, &auth, &expires];
    if let Some(id) = query_opt_col::<String>(transaction, SUBSCRIBE, &values).await? {
        exec(transaction, SEED, &[&id]).await?;
        return Ok((id, true));
    }
    Ok((query_col(transaction, REFRESH, &values).await?, false))
}

pub async fn push_unsubscribe(
    transaction: &Transaction<'_>,
    endpoint: &str,
) -> Result<bool, StoreError> {
    exec_hit(transaction, UNSUBSCRIBE, &[&endpoint]).await
}

pub async fn push_owed(transaction: &Transaction<'_>) -> Result<Vec<Owed>, StoreError> {
    exec(transaction, EXPIRE, &[]).await?;
    query_map(transaction, OWED, &[], |row| Owed {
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
    .await
}

pub async fn push_shown(
    transaction: &Transaction<'_>,
    subscription: &str,
    tag: &str,
    message: Option<&str>,
) -> Result<(), StoreError> {
    match message {
        Some(msg) => exec(transaction, SHOWN, &[&subscription, &tag, &msg]).await,
        None => exec(transaction, CLOSED, &[&subscription, &tag]).await,
    }
}

pub async fn push_gone(
    transaction: &Transaction<'_>,
    subscription: &str,
) -> Result<(), StoreError> {
    exec(transaction, GONE, &[&subscription]).await
}
