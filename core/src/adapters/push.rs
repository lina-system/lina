//! Web push subscriptions and owed push messages. Takes no lock and appends no event because the sender compares whole states.
//! What a message says stays in the core (lina#2146): the push services carry only [`Owed::wake_up`], and the device
//! reads the message with [`push_message`] over its own session.

use std::collections::BTreeMap;
use std::time::SystemTime;

use serde_json::{Value, json};
use tokio_postgres::types::{Json, ToSql};

use crate::outgoing::{
    self, DigestEntry, InterruptionLevel, Kind, OutgoingRow, Released, State, interruption_level,
};
use crate::permissions::{PairingId, words};
use crate::store::{StoreError, Transaction};

/// The open rows the dispatcher has released, and those a silence took back after they were sent: a notice of these may
/// still be on a device, so it stays wanted until its item is seen or over, but it is never shown anew.
const OUTGOING_RELEASED: &str = "SELECT o.id, o.agent, o.kind, o.purpose, o.item_kind, o.item_id,
        o.class, o.state, o.title, o.body, o.attention, o.due_at, o.deliver_after, o.sent_at,
        o.once_key, o.created_at, o.updated_at, o.delivery_kind, o.delivery_tag, w.approval,
        coalesce(nullif(btrim(a.name), ''), o.agent)
    FROM public.outgoing o
    LEFT JOIN goals.todos w ON o.item_kind = 'todo' AND o.item_id = w.todo_id::text
    LEFT JOIN world.agent_list a ON a.id = o.agent
    WHERE o.resolved_at IS NULL AND o.seen_at IS NULL AND o.class <> 'listed'
      AND (o.state = 'sent' OR (o.state = 'dropped' AND o.sent_at IS NOT NULL))
    ORDER BY o.sent_at, o.created_at, o.id";
const MOST: usize = 300;
/// The list of what waits on the person, at its first row: where a push with no item of its own opens.
const WAITING: &str = "#/todos?at=first";

/// Where the app opens what a push is about (lina#33): a to-do's or a goal's card in its agent's chat, a report beside
/// that chat, and the list of what waits on the person for anything else. It names the chat, so the app opens it
/// without first loading the item. The address is relative to the app's scope, which only the device knows: the
/// device resolves it against the scope it subscribed from.
fn address(item_kind: Option<&str>, item_id: Option<&str>, agent: &str) -> String {
    let part = |text: &str| {
        url::form_urlencoded::byte_serialize(text.as_bytes())
            .collect::<String>()
            .replace('+', "%20")
    };
    match (item_kind, item_id) {
        (Some("todo" | "goal"), Some(id)) => format!("#/talk/{}?card={}", part(agent), part(id)),
        (Some("report"), Some(id)) => format!("#/talk/{}/reports/{}", part(agent), part(id)),
        _ => WAITING.to_owned(),
    }
}

const SUBSCRIBE: &str =
    "INSERT INTO public.push_subscriptions (subscription_id, endpoint, p256dh, auth, expires_at, pairing_id)
    VALUES (left(encode(sha256(convert_to($1, 'UTF8')), 'hex'), 32), $1, $2, $3, $4, $5)
    ON CONFLICT (endpoint) DO NOTHING RETURNING subscription_id";
const REFRESH: &str =
    "UPDATE public.push_subscriptions SET p256dh = $2, auth = $3, expires_at = $4, pairing_id = $5, updated_at = now()
    WHERE endpoint = $1 RETURNING subscription_id";
/// Seed a new device with already-open items so it only gets changes from now on.
const SEED: &str = "INSERT INTO public.pushes (subscription_id, tag, message)
    SELECT $1, tag, message FROM unnest($2::text[], $3::text[]) AS w(tag, message)";
const UNSUBSCRIBE: &str = "DELETE FROM public.push_subscriptions WHERE endpoint = $1";
const REMOVE_PAIRING: &str = "DELETE FROM public.push_subscriptions WHERE pairing_id = $1";
const EXPIRE: &str = "DELETE FROM public.push_subscriptions WHERE expires_at <= now()";
/// A device is not shown a wait again when only its badge or its address changed, so a core that starts sending
/// addresses does not ring every open wait once more. Nor is it when it holds the message as an `earlier` core wrote it.
const OWED: &str = "WITH wanted AS (
        SELECT * FROM unnest($1::text[], $2::text[], $3::text[], $4::boolean[]) AS w(tag, message, earlier, released))
    SELECT s.subscription_id, s.endpoint, s.p256dh, s.auth, s.pairing_id, w.tag, w.message, false AS close, p.wake_id
    FROM public.push_subscriptions s CROSS JOIN wanted w
    JOIN public.pushes p ON p.subscription_id = s.subscription_id AND p.tag = w.tag
    WHERE w.released
      AND (p.message IS NULL
           OR (p.message::jsonb - 'badge' - 'navigate') NOT IN (
               w.message::jsonb - 'badge' - 'navigate', w.earlier::jsonb - 'badge' - 'navigate'))
    UNION ALL
    SELECT s.subscription_id, s.endpoint, s.p256dh, s.auth, s.pairing_id, p.tag,
           json_build_object('v', 1, 'type', 'close', 'tag', p.tag)::text, true, p.wake_id
    FROM public.pushes p JOIN public.push_subscriptions s USING (subscription_id)
    WHERE NOT EXISTS (SELECT FROM wanted w WHERE w.tag = p.tag)
    ORDER BY subscription_id, tag";
/// Gives each push about to be sent its `wake_id` first, because a device may read it before its push service answers
/// the core. The row has no message until then.
const RESERVE: &str = "INSERT INTO public.pushes (subscription_id, tag)
    SELECT s.subscription_id, w.tag
    FROM public.push_subscriptions s CROSS JOIN unnest($1::text[], $2::boolean[]) AS w(tag, released)
    WHERE w.released
    ON CONFLICT DO NOTHING";
/// A push no service accepted leaves nothing on the device to close.
const UNSENT: &str =
    "DELETE FROM public.pushes WHERE message IS NULL AND NOT (tag = ANY ($1::text[]))";
const WOKEN: &str =
    "SELECT p.tag FROM public.pushes p JOIN public.push_subscriptions s USING (subscription_id)
    WHERE p.wake_id = $1 AND s.pairing_id IS NOT DISTINCT FROM $2 LIMIT 1";
const SHOWN: &str = "INSERT INTO public.pushes (subscription_id, tag, message) VALUES ($1, $2, $3)
    ON CONFLICT (subscription_id, tag) DO UPDATE SET message = EXCLUDED.message";
const CLOSED: &str = "DELETE FROM public.pushes WHERE subscription_id = $1 AND tag = $2";
const GONE: &str = "DELETE FROM public.push_subscriptions WHERE subscription_id = $1";

#[derive(Clone)]
pub struct Subscription {
    pub id: String,
    pub endpoint: String,
    pub p256dh: Vec<u8>,
    pub auth: Vec<u8>,
    pub pairing: Option<PairingId>,
}

pub struct Owed {
    pub subscription: Subscription,
    pub tag: String,
    pub message: String,
    pub close: bool,
    /// Names this push to the device: random, so it tells a push service nothing of the item.
    pub wake: String,
}

impl Owed {
    /// All that leaves the core. A worker installed before lina#2146 drops any `v` but 1, so the wake-up keeps the
    /// shape that worker shows, with one fixed `kind`, and `wake` carries the version of the wake-up itself.
    pub fn wake_up(&self) -> String {
        if self.close {
            json!({"v": 1, "type": "close", "tag": self.wake})
        } else {
            json!({"v": 1, "type": "show", "kind": "ask", "tag": self.wake, "wake": 2})
        }
        .to_string()
    }
}

fn cut(text: &str) -> String {
    match text.char_indices().nth(MOST) {
        Some(_) => text.chars().take(MOST - 1).chain(['\u{2026}']).collect(),
        None => text.to_owned(),
    }
}

/// The notices of the open released items, as columns: tag, message, the same message as a core before the one
/// notification switch wrote it, and whether the dispatcher still releases it.
#[derive(Default)]
struct Wanted {
    tags: Vec<String>,
    messages: Vec<String>,
    earlier: Vec<String>,
    released: Vec<bool>,
}

impl Wanted {
    fn add(&mut self, message: &Value, earlier: &Value, released: bool) {
        self.tags.push(
            message["tag"]
                .as_str()
                .expect("a push has a tag")
                .to_owned(),
        );
        self.messages.push(message.to_string());
        self.earlier.push(earlier.to_string());
        self.released.push(released);
    }
}

/// An approval's title is its words (lina#323), which the device shows as written (`worded`). An item with no text of its
/// own names its agent.
async fn wanted(tx: &Transaction<'_>) -> Result<Wanted, StoreError> {
    let mut wanted = Wanted::default();
    let badge = outgoing::open_now_badge_count(tx).await?;
    let mut digests: BTreeMap<String, Vec<(OutgoingRow, String)>> = BTreeMap::new();
    for pg_row in &tx.query(OUTGOING_RELEASED, &[]).await? {
        let row = outgoing::row_from_pg(pg_row);
        if let Some(tag) = &row.delivery_tag {
            digests
                .entry(tag.clone())
                .or_default()
                .push((row, pg_row.get(20)));
            continue;
        }
        let released = row.state == State::Sent;
        let interruption = interruption_level(row.kind, row.class);
        let mut message = payload_for_released(
            &Released::Single {
                row: Box::new(row),
                interruption,
            },
            badge,
        );
        let approval: Option<Json<Value>> = pg_row.get(19);
        if let Some(words) = approval.and_then(|Json(a)| words::of_approval(&a)) {
            message["title"] = json!(cut(&words.text));
            message["worded"] = json!(true);
            if let Some(fields) = message.as_object_mut() {
                fields.remove("recommend");
            }
        }
        // An earlier core left the body of an item with no text empty.
        let earlier = message.clone();
        if message["body"] == "" {
            message["body"] = json!(cut(pg_row.get(20)));
        }
        wanted.add(&message, &earlier, released);
    }
    for (tag, mut rows) in digests {
        // What a silence took back keeps the notice that names it from being closed, but a new one leaves it out.
        let released = rows.iter().any(|(row, _)| row.state == State::Sent);
        if released {
            rows.retain(|(row, _)| row.state == State::Sent);
        }
        let message = digest_message(&tag, &rows, badge);
        // An earlier core listed what it sent at one time by id.
        rows.sort_by_key(|(row, _)| (row.sent_at, row.id.0));
        let earlier = digest_message(&tag, &rows, badge);
        wanted.add(&message, &earlier, released);
    }
    Ok(wanted)
}

/// The notice of one digest over its `rows`, each with its agent's name.
fn digest_message(tag: &str, rows: &[(OutgoingRow, String)], badge: i64) -> Value {
    let (first, _) = &rows[0];
    payload_for_released(
        &Released::LaterDigest {
            tag: tag.to_owned(),
            at: first.sent_at.unwrap_or(first.created_at).timestamp(),
            interruption: InterruptionLevel::Passive,
            entries: rows
                .iter()
                .map(|(row, agent)| DigestEntry {
                    id: row.id.0,
                    agent: agent.clone(),
                    title: row.title.clone(),
                })
                .collect(),
        },
        badge,
    )
}

pub async fn push_subscribe(
    tx: &Transaction<'_>,
    endpoint: &str,
    p256dh: &[u8],
    auth: &[u8],
    expires: Option<SystemTime>,
    pairing: Option<PairingId>,
) -> Result<(String, bool), StoreError> {
    let pairing_id = pairing.map(|p| p.0);
    let values: [&(dyn ToSql + Sync); 5] = [&endpoint, &p256dh, &auth, &expires, &pairing_id];
    if let Some(row) = tx.query_opt(SUBSCRIBE, &values).await? {
        let id: String = row.get(0);
        let wanted = wanted(tx).await?;
        tx.execute(SEED, &[&id, &wanted.tags, &wanted.messages])
            .await?;
        return Ok((id, true));
    }
    Ok((tx.query_one(REFRESH, &values).await?.get(0), false))
}

pub async fn push_unsubscribe(tx: &Transaction<'_>, endpoint: &str) -> Result<bool, StoreError> {
    Ok(tx.execute(UNSUBSCRIBE, &[&endpoint]).await? > 0)
}

pub async fn push_remove_pairing(
    tx: &Transaction<'_>,
    pairing: PairingId,
) -> Result<u64, StoreError> {
    Ok(tx.execute(REMOVE_PAIRING, &[&pairing.0]).await?)
}

pub async fn push_owed(tx: &Transaction<'_>) -> Result<Vec<Owed>, StoreError> {
    tx.execute(EXPIRE, &[]).await?;
    let wanted = wanted(tx).await?;
    tx.execute(UNSENT, &[&wanted.tags]).await?;
    tx.execute(RESERVE, &[&wanted.tags, &wanted.released])
        .await?;
    owed_among(tx, &wanted).await
}

async fn owed_among(tx: &Transaction<'_>, wanted: &Wanted) -> Result<Vec<Owed>, StoreError> {
    Ok(tx
        .query(
            OWED,
            &[
                &wanted.tags,
                &wanted.messages,
                &wanted.earlier,
                &wanted.released,
            ],
        )
        .await?
        .iter()
        .map(|row| Owed {
            subscription: Subscription {
                id: row.get(0),
                endpoint: row.get(1),
                p256dh: row.get(2),
                auth: row.get(3),
                pairing: row.get::<_, Option<uuid::Uuid>>(4).map(PairingId),
            },
            tag: row.get(5),
            message: row.get(6),
            close: row.get(7),
            wake: row.get(8),
        })
        .collect())
}

/// The message `listed`'s device is owed for its tag right now, or `None` when it is owed none. The list was read before
/// the sends ahead of it. Since then the person may have turned notifications off, or off and on, or opened or answered
/// an item, and the text may have changed, back to what the device shows included.
pub async fn push_still_owed(
    tx: &Transaction<'_>,
    listed: &Owed,
) -> Result<Option<String>, StoreError> {
    if !outgoing::read_notifications_enabled(tx).await? {
        return Ok(None);
    }
    Ok(owed_among(tx, &wanted(tx).await?)
        .await?
        .into_iter()
        .find(|now| {
            !now.close && now.subscription.id == listed.subscription.id && now.tag == listed.tag
        })
        .map(|now| now.message))
}

/// What the push named `wake` says now, for the pairing whose device it was sent to. None once its item no longer
/// waits, or when the push went to another pairing's device.
pub async fn push_message(
    tx: &Transaction<'_>,
    wake: &str,
    pairing: Option<PairingId>,
) -> Result<Option<String>, StoreError> {
    // PostgreSQL refuses a NUL in a text value, so no push has one in its name.
    if wake.contains('\0') {
        return Ok(None);
    }
    let Some(row) = tx.query_opt(WOKEN, &[&wake, &pairing.map(|p| p.0)]).await? else {
        return Ok(None);
    };
    let tag: String = row.get(0);
    let wanted = wanted(tx).await?;
    Ok(wanted
        .tags
        .iter()
        .zip(wanted.messages)
        .find_map(|(t, message)| (*t == tag).then_some(message)))
}

pub async fn push_shown(
    tx: &Transaction<'_>,
    subscription: &str,
    tag: &str,
    message: Option<&str>,
) -> Result<(), StoreError> {
    match message {
        Some(msg) => tx.execute(SHOWN, &[&subscription, &tag, &msg]).await?,
        None => tx.execute(CLOSED, &[&subscription, &tag]).await?,
    };
    Ok(())
}

pub async fn push_gone(tx: &Transaction<'_>, subscription: &str) -> Result<(), StoreError> {
    tx.execute(GONE, &[&subscription]).await?;
    Ok(())
}

/// Builds the Web Push `ShowMessage` JSON payload for a dispatcher-released notification.
///
/// `interruptionLevel` is `time-sensitive` for `now`, `active` for `reach_out` and `passive` for a digest. `badge` is
/// always there, zero too, so a device whose app is closed can take the number off its icon.
pub fn payload_for_released(released: &Released, badge_count: i64) -> Value {
    let mut msg = match released {
        Released::Single { row, interruption } => {
            let tag = match (&row.item_kind, &row.item_id) {
                (Some(kind), Some(id)) => format!("{kind}:{id}"),
                _ => format!("outgoing:{}", row.id.0),
            };
            let push_kind = match row.kind {
                Kind::Approval => "blocked",
                Kind::Question | Kind::HandOver => "question",
                _ => "ask",
            };
            let target = row.item_id.clone().unwrap_or_else(|| row.id.0.to_string());
            let mut value = json!({
                "v": 1,
                "type": "show",
                "tag": tag,
                "kind": push_kind,
                "target": target,
                "at": row.sent_at.unwrap_or(row.created_at).timestamp(),
                "title": cut(&row.title),
                "body": cut(&row.body),
                "navigate": address(row.item_kind.as_deref(), row.item_id.as_deref(), &row.agent),
                "interruptionLevel": interruption.as_str(),
            });
            if let Some(att) = &row.attention {
                value["recommend"] = json!(cut(&att.recommended));
            }
            value
        }
        Released::LaterDigest {
            tag,
            entries,
            interruption,
            at,
        } => {
            let body = entries
                .iter()
                .map(|e| format!("{} - {}", e.agent, e.title))
                .collect::<Vec<_>>()
                .join("\n");
            json!({
                "v": 1,
                "type": "show",
                "tag": tag,
                "kind": "ask",
                "target": "",
                "at": at,
                "title": "Waiting items",
                "worded": true,
                "body": cut(&body),
                "navigate": WAITING,
                "interruptionLevel": interruption.as_str(),
            })
        }
    };
    msg["badge"] = json!(badge_count);
    msg
}
