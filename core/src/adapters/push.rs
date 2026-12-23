//! Web push subscriptions and owed push messages. Takes no lock and appends no event because the sender compares whole states.
//! What a message says stays in the core (lina#2146): the push services carry only [`Owed::wake_up`], and the device
//! reads the message with [`push_message`] over its own session.

use std::collections::BTreeMap;
use std::time::SystemTime;

use serde_json::{Value, json};
use tokio_postgres::types::{Json, ToSql};

use crate::outgoing::{
    self, Class, DigestEntry, InterruptionLevel, Kind, OutgoingRow, Released, interruption_level,
};
use crate::permissions::{PairingId, words};
use crate::store::{StoreError, Transaction};

/// What waits on the owner, one push for each: its tag, its item, since when, and what the message says of it.
/// Todos already handled by the outgoing dispatcher (`held`, `sent`, `dropped`) or pending during active DND ($1)
/// are excluded here and delivered through `OUTGOING_RELEASED`.
const ASKED: &str = "SELECT 'todo:' || i.item_id, i.item_id::text, floor(extract(epoch FROM i.since))::bigint, i.title,
        coalesce(a.name, i.agent) || coalesce(' · ' || g.title, ''), w.approval, w.recommend, i.agent
    FROM goals.items i
    LEFT JOIN world.agent_list a ON a.id = i.agent
    LEFT JOIN goals.goals g ON g.goal_id = i.goal_id
    LEFT JOIN goals.todos w ON w.todo_id = i.item_id
    WHERE i.on_person
      AND NOT EXISTS (
          SELECT 1 FROM public.outgoing o
          WHERE o.item_kind = 'todo'
            AND o.item_id = i.item_id::text
            AND (o.state IN ('held', 'sent', 'dropped') OR $1)
      )
    ORDER BY 1";

/// Unresolved outgoing rows already released by the single dispatcher (`state = 'sent'`).
const OUTGOING_RELEASED: &str = "SELECT o.id, o.agent, o.kind, o.purpose, o.item_kind, o.item_id,
        o.class, o.state, o.title, o.body, o.attention, o.due_at, o.deliver_after, o.sent_at,
        o.once_key, o.created_at, o.updated_at, o.delivery_kind, o.delivery_tag, w.approval,
        coalesce(nullif(btrim(a.name), ''), o.agent)
    FROM public.outgoing o
    LEFT JOIN goals.todos w ON o.item_kind = 'todo' AND o.item_id = w.todo_id::text
    LEFT JOIN world.agent_list a ON a.id = o.agent
    WHERE o.state = 'sent' AND o.resolved_at IS NULL AND o.class <> 'listed'
    ORDER BY o.sent_at, o.id";
/// The messages owed now, as `wanted(tag, message)` from the arrays `$1` and `$2`.
macro_rules! wanted {
    ($tags:literal, $messages:literal) => {
        concat!(
            "WITH wanted AS (SELECT * FROM unnest(",
            $tags,
            "::text[], ",
            $messages,
            "::text[]) AS w(tag, message)) "
        )
    };
}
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
const SEED: &str = concat!(
    wanted!("$2", "$3"),
    "INSERT INTO public.pushes (subscription_id, tag, message) SELECT $1, tag, message FROM wanted"
);
const UNSUBSCRIBE: &str = "DELETE FROM public.push_subscriptions WHERE endpoint = $1";
const REMOVE_PAIRING: &str = "DELETE FROM public.push_subscriptions WHERE pairing_id = $1";
const EXPIRE: &str = "DELETE FROM public.push_subscriptions WHERE expires_at <= now()";
/// A device is not shown a wait again when only its badge or its address changed, so a core that starts sending
/// addresses does not ring every open wait once more.
const OWED: &str = concat!(
    wanted!("$1", "$2"),
    "SELECT s.subscription_id, s.endpoint, s.p256dh, s.auth, s.pairing_id, w.tag, w.message, false AS close, p.wake_id
    FROM public.push_subscriptions s CROSS JOIN wanted w
    JOIN public.pushes p ON p.subscription_id = s.subscription_id AND p.tag = w.tag
    WHERE p.message IS NULL
       OR (p.message::jsonb - 'badge' - 'navigate') IS DISTINCT FROM (w.message::jsonb - 'badge' - 'navigate')
    UNION ALL
    SELECT s.subscription_id, s.endpoint, s.p256dh, s.auth, s.pairing_id, p.tag,
           json_build_object('v', 1, 'type', 'close', 'tag', p.tag)::text, true, p.wake_id
    FROM public.pushes p JOIN public.push_subscriptions s USING (subscription_id)
    WHERE NOT EXISTS (SELECT FROM wanted w WHERE w.tag = p.tag)
    ORDER BY subscription_id, tag"
);
/// Gives each push about to be sent its `wake_id` first, because a device may read it before its push service answers
/// the core. The row has no message until then.
const RESERVE: &str = concat!(
    wanted!("$1", "$2"),
    "INSERT INTO public.pushes (subscription_id, tag)
    SELECT s.subscription_id, w.tag FROM public.push_subscriptions s CROSS JOIN wanted w
    ON CONFLICT DO NOTHING"
);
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

/// The push each open item owes, by tag. An approval's title is its words (lina#323), which the device shows as
/// written (`worded`); a question's title is the question, and its recommended option comes with it.
async fn wanted(tx: &Transaction<'_>) -> Result<(Vec<String>, Vec<String>), StoreError> {
    let cut = |text: String| match text.char_indices().nth(MOST) {
        Some(_) => text.chars().take(MOST - 1).chain(['\u{2026}']).collect(),
        None => text,
    };
    let dnd_active = crate::settings::settings_revision(tx, None)
        .await?
        .map(|r| outgoing::DndState::from_settings(&r.settings))
        .is_some_and(|dnd| dnd.is_active(outgoing::now_utc(), "UTC"));
    let mut wanted = (Vec::new(), Vec::new());
    for row in tx.query(ASKED, &[&dnd_active]).await? {
        let (tag, target, at, title, body): (String, String, i64, String, String) =
            (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4));
        let navigate = address(Some("todo"), Some(&target), row.get::<_, &str>(7));
        let words = row
            .get::<_, Option<Json<Value>>>(5)
            .and_then(|Json(a)| words::of_approval(&a));
        let recommend = row
            .get::<_, Option<String>>(6)
            .filter(|r| !r.is_empty() && words.is_none());
        let mut message = json!({"v": 1, "type": "show", "tag": tag, "kind": "ask", "target": target, "at": at,
            "title": cut(words.as_ref().map_or(title, |w| w.text.clone())), "body": cut(body), "navigate": navigate});
        if words.is_some() {
            message["worded"] = json!(true);
        }
        if let Some(recommend) = recommend {
            message["recommend"] = json!(cut(recommend));
        }
        wanted.0.push(tag);
        wanted.1.push(message.to_string());
    }

    // Add every unresolved notification released by the single outgoing dispatcher, using
    // `payload_for_released` so DND holding, summaries, digests, interruption levels, and badge
    // counts are the same in Web Push as in every other delivery.
    let released_rows = tx.query(OUTGOING_RELEASED, &[]).await?;
    if !released_rows.is_empty() {
        let badge_count = outgoing::open_now_badge_count(tx).await?;
        let mut dnd_groups: BTreeMap<String, Vec<(OutgoingRow, String)>> = BTreeMap::new();
        let mut digest_groups: BTreeMap<String, Vec<(OutgoingRow, String)>> = BTreeMap::new();
        let mut singles: Vec<(OutgoingRow, Option<Value>)> = Vec::new();

        for pg_row in &released_rows {
            let row = outgoing::row_from_pg(pg_row);
            let delivery_kind: &str = pg_row.get(17);
            let delivery_tag: Option<String> = pg_row.get(18);
            let approval: Option<Value> = pg_row.get::<_, Option<Json<Value>>>(19).map(|Json(a)| a);
            let agent_name: String = pg_row.get(20);
            match delivery_kind {
                "dnd_summary" => {
                    let key = delivery_tag.unwrap_or_else(|| {
                        format!(
                            "dnd-summary:{}",
                            row.sent_at.unwrap_or(row.created_at).timestamp()
                        )
                    });
                    dnd_groups.entry(key).or_default().push((row, agent_name));
                }
                "later_digest" => {
                    let key = delivery_tag.unwrap_or_else(|| {
                        format!(
                            "later-digest:{}",
                            row.sent_at.unwrap_or(row.created_at).timestamp()
                        )
                    });
                    digest_groups
                        .entry(key)
                        .or_default()
                        .push((row, agent_name));
                }
                _ => singles.push((row, approval)),
            }
        }

        for (row, approval) in singles {
            let level = interruption_level(row.kind, row.class);
            let rel = Released::Single {
                row: Box::new(row),
                interruption: level,
            };
            if let Some(mut msg) = payload_for_released(&rel, badge_count) {
                if let Some(worded) = approval.as_ref().and_then(words::of_approval) {
                    msg["title"] = json!(cut(worded.text));
                    msg["worded"] = json!(true);
                    if let Some(obj) = msg.as_object_mut() {
                        obj.remove("recommend");
                    }
                }
                if let Some(tag) = msg["tag"].as_str() {
                    wanted.0.push(tag.to_owned());
                    wanted.1.push(msg.to_string());
                }
            }
        }

        for rows in dnd_groups.into_values() {
            let at = rows
                .first()
                .map(|(r, _)| r.sent_at.unwrap_or(r.created_at).timestamp())
                .unwrap_or(0);
            let mut ids = Vec::with_capacity(rows.len());
            let mut titles = Vec::with_capacity(rows.len());
            let mut agents = Vec::with_capacity(rows.len());
            for (row, agent_name) in rows {
                ids.push(row.id.0);
                titles.push(row.title);
                if !agents.contains(&agent_name) {
                    agents.push(agent_name);
                }
            }
            let rel = Released::DndSummary {
                ids,
                titles,
                agents,
                interruption: InterruptionLevel::Passive,
                at,
            };
            if let Some(msg) = payload_for_released(&rel, badge_count)
                && let Some(tag) = msg["tag"].as_str()
            {
                wanted.0.push(tag.to_owned());
                wanted.1.push(msg.to_string());
            }
        }

        for rows in digest_groups.into_values() {
            let at = rows
                .first()
                .map(|(r, _)| r.sent_at.unwrap_or(r.created_at).timestamp())
                .unwrap_or(0);
            let mut ids = Vec::with_capacity(rows.len());
            let mut entries = Vec::with_capacity(rows.len());
            for (row, agent_name) in rows {
                ids.push(row.id.0);
                entries.push(DigestEntry {
                    id: row.id.0,
                    agent: agent_name,
                    title: row.title,
                });
            }
            let rel = Released::LaterDigest {
                ids,
                entries,
                interruption: InterruptionLevel::Passive,
                at,
            };
            if let Some(msg) = payload_for_released(&rel, badge_count)
                && let Some(tag) = msg["tag"].as_str()
            {
                wanted.0.push(tag.to_owned());
                wanted.1.push(msg.to_string());
            }
        }
    }
    Ok(wanted)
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
        let (tags, messages) = wanted(tx).await?;
        tx.execute(SEED, &[&id, &tags, &messages]).await?;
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
    let (tags, messages) = wanted(tx).await?;
    tx.execute(UNSENT, &[&tags]).await?;
    tx.execute(RESERVE, &[&tags, &messages]).await?;
    Ok(tx
        .query(OWED, &[&tags, &messages])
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
    let (tags, messages) = wanted(tx).await?;
    Ok(tags
        .iter()
        .zip(messages)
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
/// Includes `interruptionLevel` (`time-sensitive` for `now`, `active` for `reach_out`, `passive`
/// for `later` digests and DND summaries) and `badge` only when `badge_count > 0`.
pub fn payload_for_released(released: &Released, badge_count: i64) -> Option<Value> {
    let cut = |text: &str| match text.char_indices().nth(MOST) {
        Some(_) => text.chars().take(MOST - 1).chain(['\u{2026}']).collect(),
        None => text.to_owned(),
    };
    let mut msg = match released {
        Released::Single { row, interruption } => {
            if row.class == Class::Listed || *interruption == InterruptionLevel::None {
                return None;
            }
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
        Released::DndSummary {
            ids,
            titles,
            interruption,
            at,
            ..
        } => {
            if ids.is_empty() {
                return None;
            }
            let body = titles.join("\n");
            json!({
                "v": 1,
                "type": "show",
                "tag": format!("dnd-summary:{at}"),
                "kind": "ask",
                "target": "",
                "at": at,
                "title": "While quiet",
                "worded": true,
                "body": cut(&body),
                "navigate": WAITING,
                "interruptionLevel": interruption.as_str(),
            })
        }
        Released::LaterDigest {
            ids,
            entries,
            interruption,
            at,
        } => {
            if ids.is_empty() {
                return None;
            }
            let body = entries
                .iter()
                .map(|e| format!("{} - {}", e.agent, e.title))
                .collect::<Vec<_>>()
                .join("\n");
            json!({
                "v": 1,
                "type": "show",
                "tag": format!("later-digest:{at}"),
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
    if badge_count > 0 {
        msg["badge"] = json!(badge_count);
    }
    Some(msg)
}
