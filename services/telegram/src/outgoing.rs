use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::client::{Client, refusal};
use crate::delivery::Delivery;
use crate::error::Error;
use crate::receipts::replace;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CursorPos {
    after: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after_id: Option<String>,
}

/// How many messages the bridge remembers the card of.
const CARDS: usize = 500;

/// How the message of a card ends. A reply to one the bridge no longer knows is told by it.
const IN_OWN_WORDS: &str = "Reply to this message with your answer.";
const BY_NUMBER: &str = "Reply to this message with a number or in your own words.";
const ONLY_IN_APP: &str = "Only its card in the app can answer this";

/// The to-do a message in the chat shows.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Card {
    pub(crate) item: String,
    /// The core takes its answer only from the card itself.
    pub(crate) app_only: bool,
}

/// A card's message whose number never came back.
#[derive(Serialize, Deserialize)]
struct Unnumbered {
    /// The digest of its words.
    words: String,
    card: Card,
}

/// What a message of the owner is about.
pub(crate) enum About {
    Chat,
    Card(Card),
    /// It replies to the message of a card, and the bridge cannot tell which.
    UnknownCard,
}

/// Persisted `(after, after_id)` cursor for `/outgoing/released` stored alongside `--receipts`.
/// Restored on restart so notifications released while the bridge was down are not lost and
/// already-delivered notifications are not replayed; initialized to `now` only on first start.
pub(crate) struct ReleasedCursor {
    path: PathBuf,
    kept: Kept,
}

#[derive(Serialize, Deserialize)]
struct Kept {
    #[serde(flatten)]
    pos: CursorPos,
    /// The notification at `pos` while its message is on its way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sending: Option<Delivery>,
    /// The card the message on its way shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    card: Option<Card>,
    /// The cards the messages in the chat show, by the number of the message.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    cards: BTreeMap<i64, Card>,
    /// The cards of the messages that may be in the chat under a number the bridge never got.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unnumbered: Vec<Unnumbered>,
    /// The notifications that may or may not have reached the chat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unknown: Vec<CursorPos>,
}

impl ReleasedCursor {
    fn path_for(receipts_path: &Path) -> PathBuf {
        let mut name = receipts_path.file_name().unwrap_or_default().to_os_string();
        name.push(".outgoing-cursor.json");
        receipts_path.with_file_name(name)
    }

    pub(crate) fn load_or_init(receipts_path: &Path) -> Result<Self, Error> {
        let path = Self::path_for(receipts_path);
        match fs::read(&path) {
            Ok(bytes) => {
                if let Ok(kept) = serde_json::from_slice::<Kept>(&bytes)
                    && !kept.pos.after.is_empty()
                {
                    return Ok(Self { path, kept });
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let cursor = Self {
            path,
            kept: Kept {
                pos: CursorPos {
                    after: DateTime::<chrono::Utc>::from(SystemTime::now())
                        .to_rfc3339_opts(SecondsFormat::Micros, true),
                    after_id: None,
                },
                sending: None,
                card: None,
                cards: BTreeMap::new(),
                unnumbered: Vec::new(),
                unknown: Vec::new(),
            },
        };
        cursor.save()?;
        Ok(cursor)
    }

    fn save(&self) -> Result<(), Error> {
        replace(
            &self.path,
            &serde_json::to_vec(&self.kept).unwrap_or_default(),
        )?;
        Ok(())
    }

    fn advance(&mut self, pos: CursorPos) -> Result<(), Error> {
        self.kept.pos = pos;
        self.save()
    }

    fn sending(&mut self, delivery: &Delivery) -> Result<(), Error> {
        self.kept.sending = Some(delivery.clone());
        if let Some(card) = &self.kept.card {
            let shown = delivery.sent.iter().map(|&id| (id, card.clone()));
            self.kept.cards.extend(shown);
        }
        while self.kept.cards.len() > CARDS {
            self.kept.cards.pop_first();
        }
        self.save()
    }

    fn sent(&mut self, delivery: &Delivery) -> Result<(), Error> {
        self.kept.sending = None;
        if delivery.is_uncertain() {
            self.kept.unknown.push(self.kept.pos.clone());
        }
        if let Some(card) = self.kept.card.take() {
            let unnumbered = delivery.unknown_parts().map(|part| Unnumbered {
                words: digest(part),
                card: card.clone(),
            });
            self.kept.unnumbered.extend(unnumbered);
        }
        let over = self.kept.unnumbered.len().saturating_sub(CARDS);
        self.kept.unnumbered.drain(..over);
        self.save()
    }

    /// What `message` is about: a card when it is words the owner typed as a reply to the card's message from `bot`.
    pub(crate) fn about(&self, owner: i64, bot: i64, message: &Value) -> About {
        let typed = message["text"].is_string() || message["caption"].is_string();
        if !typed
            || !message["forward_origin"].is_null()
            || message["chat"]["id"].as_i64() != Some(owner)
        {
            return About::Chat;
        }
        let shown = &message["reply_to_message"];
        let number = shown["message_id"].as_i64();
        if let Some(card) = number.and_then(|number| self.kept.cards.get(&number)) {
            return About::Card(card.clone());
        }
        let Some(text) = shown["text"].as_str() else {
            return About::Chat;
        };
        if shown["from"]["id"].as_i64() != Some(bot) {
            return About::Chat;
        }
        let words = digest(text);
        let mut alike = self.kept.unnumbered.iter().filter(|u| u.words == words);
        match (alike.next(), alike.next()) {
            (Some(one), None) => About::Card(one.card.clone()),
            (None, _) if !shows_card(text) => About::Chat,
            _ => About::UnknownCard,
        }
    }
}

/// Telegram drops the space around a text.
fn digest(text: &str) -> String {
    base16ct::lower::encode_string(&Sha256::digest(text.trim()))
}

fn shows_card(text: &str) -> bool {
    let last = text.lines().last().unwrap_or_default();
    last == IN_OWN_WORDS || last == BY_NUMBER || last.starts_with(ONLY_IN_APP)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OutgoingDelivery {
    text: String,
    /// The to-do it is about.
    todo: Option<String>,
    silent: bool,
    cursor: Option<CursorPos>,
}

/// Groups contiguous `dnd_summary` and `later_digest` rows by `(delivery_kind, delivery_tag)`
/// into one title-summary message (`disable_notification: true` for passive summaries/digests)
/// while keeping `single` rows individual.
fn build_outgoing_deliveries(rows: &[Value]) -> Vec<OutgoingDelivery> {
    let mut out = Vec::new();
    let mut idx = 0;
    while idx < rows.len() {
        let row = &rows[idx];
        let kind = row["delivery_kind"].as_str().unwrap_or("single");
        if kind == "dnd_summary" || kind == "later_digest" {
            let group_tag = row["delivery_tag"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!(
                        "{kind}:{}",
                        row["sent_at_rfc3339"].as_str().unwrap_or_default()
                    )
                });
            let mut lines = Vec::new();
            let mut last_cursor = None;
            while idx < rows.len() {
                let cur = &rows[idx];
                let cur_kind = cur["delivery_kind"].as_str().unwrap_or("single");
                let cur_tag = cur["delivery_tag"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        format!(
                            "{cur_kind}:{}",
                            cur["sent_at_rfc3339"].as_str().unwrap_or_default()
                        )
                    });
                if cur_kind != kind || cur_tag != group_tag {
                    break;
                }
                let title = cur["title"].as_str().unwrap_or_default().trim();
                if !title.is_empty() {
                    if kind == "later_digest" {
                        let agent = cur["agent"].as_str().unwrap_or_default().trim();
                        if agent.is_empty() {
                            lines.push(format!("- {title}"));
                        } else {
                            lines.push(format!("- {agent} - {title}"));
                        }
                    } else {
                        lines.push(format!("- {title}"));
                    }
                }
                if let Some(sent_at) = cur["sent_at_rfc3339"].as_str() {
                    last_cursor = Some(CursorPos {
                        after: sent_at.to_owned(),
                        after_id: cur["id"].as_str().map(str::to_owned),
                    });
                }
                idx += 1;
            }
            let header = if kind == "dnd_summary" {
                "While quiet"
            } else {
                "Waiting items"
            };
            let text = if lines.is_empty() {
                String::new()
            } else {
                format!("{header}\n{}", lines.join("\n"))
            };
            out.push(OutgoingDelivery {
                text,
                todo: None,
                silent: true,
                cursor: last_cursor,
            });
        } else {
            let title = row["title"].as_str().unwrap_or_default().trim();
            let body = row["body"].as_str().unwrap_or_default().trim();
            let text = if body.is_empty() {
                title.to_owned()
            } else {
                format!("{title}\n{body}")
            };
            let cursor = row["sent_at_rfc3339"].as_str().map(|sent_at| CursorPos {
                after: sent_at.to_owned(),
                after_id: row["id"].as_str().map(str::to_owned),
            });
            out.push(OutgoingDelivery {
                text,
                todo: (row["item_kind"] == "todo")
                    .then(|| row["item_id"].as_str().map(str::to_owned))
                    .flatten(),
                silent: false,
                cursor,
            });
            idx += 1;
        }
    }
    out
}

impl Client {
    /// Reads only rows already released by the core's single outgoing dispatcher (`state = 'sent'`),
    /// so Telegram obeys the same do-not-disturb and pacing state as every other outside channel.
    /// The cursor moves past a notification in the same write that says its message is on its way, so a restart goes on
    /// with that message and never starts it over.
    pub(crate) async fn deliver_released(&self, cursor: &mut ReleasedCursor) -> Result<(), Error> {
        self.deliver_notification(cursor).await?;
        let mut req = self.core_get("outgoing/released").query(&[
            ("agent", self.agent.as_str()),
            ("after", cursor.kept.pos.after.as_str()),
        ]);
        if let Some(id) = cursor.kept.pos.after_id.as_deref() {
            req = req.query(&[("after_id", id)]);
        }
        let resp = req.send().await.map_err(Error::http)?;
        if !resp.status().is_success() {
            return Err(refusal(resp).await);
        }
        let payload: Value = resp.json().await.map_err(Error::http)?;
        let Some(rows) = payload["released"].as_array() else {
            return Ok(());
        };
        for item in build_outgoing_deliveries(rows) {
            if item.text.is_empty() {
                if let Some(pos) = item.cursor {
                    cursor.advance(pos)?;
                }
                continue;
            }
            let (mut text, mut card) = (item.text, None);
            if let Some(todo) = item.todo {
                let (app_only, how) = self.how_to_answer(&todo).await?;
                text.push_str(&how);
                card = Some(Card {
                    item: todo,
                    app_only,
                });
            }
            if let Some(pos) = item.cursor {
                cursor.kept.pos = pos;
            }
            cursor.kept.card = card;
            cursor.kept.sending = Some(Delivery::new(self.owner, &[text], item.silent));
            self.deliver_notification(cursor).await?;
        }
        Ok(())
    }

    /// Whether only the app can answer the to-do `id`, and what its message says about answering. Read from the list,
    /// because reading the item itself tells the core that the owner has seen it.
    async fn how_to_answer(&self, id: &str) -> Result<(bool, String), Error> {
        let resp = self
            .core_get("goals/items")
            .query(&[("on_person", "true"), ("kind", "todo")])
            .send()
            .await
            .map_err(Error::http)?;
        if !resp.status().is_success() {
            return Err(refusal(resp).await);
        }
        let list: Value = resp.json().await.map_err(Error::http)?;
        let mut items = list["items"].as_array().into_iter().flatten();
        let Some(item) = items.find(|item| item["id"] == id) else {
            return Ok((false, String::new()));
        };
        let todo = &item["todo"];
        let mut options: Vec<&str> = todo["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if todo["clarification"] != true {
            let app_only = !options.is_empty() || todo["judgement"] == true;
            let place = app_only.then(|| format!("\n\n{}", self.in_app(id)));
            return Ok((app_only, place.unwrap_or_default()));
        }
        // The core counts the options in this order.
        let recommend = todo["recommend"].as_str().unwrap_or_default();
        options.sort_by_key(|option| *option != recommend);
        let mut how = "\n\n".to_owned();
        for (at, option) in options.iter().enumerate() {
            let mark = if *option == recommend {
                " (recommended)"
            } else {
                ""
            };
            how.push_str(&format!("{}. {option}{mark}\n", at + 1));
        }
        how.push_str(if options.is_empty() {
            IN_OWN_WORDS
        } else {
            BY_NUMBER
        });
        Ok((false, how))
    }

    /// Tells the owner where the card `item` can be answered.
    pub(crate) fn in_app(&self, item: &str) -> String {
        self.with_link(ONLY_IN_APP, item)
    }

    /// Tells the owner where to see what became of the question `item`. The app still takes an answer to one that went
    /// ahead on its recommendation.
    pub(crate) fn outcome_in_app(&self, item: &str) -> String {
        let words = "Its card in the app shows what became of it, and still takes your answer if the work went ahead \
                     without one";
        self.with_link(words, item)
    }

    fn with_link(&self, words: &str, item: &str) -> String {
        match self.app.clone() {
            Some(mut card) => {
                card.set_fragment(Some(&format!("/talk/{}?card={item}", self.agent)));
                format!("{words}: {card}")
            }
            None => format!("{words}."),
        }
    }

    async fn deliver_notification(&self, cursor: &mut ReleasedCursor) -> Result<(), Error> {
        let Some(mut delivery) = cursor.kept.sending.clone() else {
            return Ok(());
        };
        self.send(&mut delivery, |now| cursor.sending(now)).await?;
        cursor.sent(&delivery)
    }
}

#[cfg(test)]
mod tests {
    use std::env;

    use serde_json::json;

    use super::*;

    #[test]
    fn released_cursor_persists_across_restarts() {
        let dir = env::temp_dir().join(format!("lina-tg-cursor-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let receipts = dir.join("receipts.json");
        let cursor_file = ReleasedCursor::path_for(&receipts);
        let _ = fs::remove_file(&cursor_file);

        let mut c1 = ReleasedCursor::load_or_init(&receipts).unwrap();
        c1.advance(CursorPos {
            after: "2026-12-14T10:00:00.123456Z".to_owned(),
            after_id: Some("11111111-1111-1111-1111-111111111111".to_owned()),
        })
        .unwrap();

        let c2 = ReleasedCursor::load_or_init(&receipts).unwrap();
        assert_eq!(c2.kept.pos.after, "2026-12-14T10:00:00.123456Z");
        assert_eq!(
            c2.kept.pos.after_id.as_deref(),
            Some("11111111-1111-1111-1111-111111111111")
        );

        let _ = fs::remove_file(&cursor_file);
        let _ = fs::remove_dir(&dir);
    }

    #[test]
    fn build_outgoing_deliveries_groups_summaries_and_digests_silently() {
        let rows = vec![
            json!({
                "id": "id-1",
                "agent": "alpha",
                "title": "Held item 1",
                "body": "Long body that must not be bombed",
                "delivery_kind": "dnd_summary",
                "delivery_tag": "dnd-summary:100",
                "sent_at_rfc3339": "2026-12-14T11:00:00.000000Z"
            }),
            json!({
                "id": "id-2",
                "agent": "beta",
                "title": "Held item 2",
                "body": "Another body",
                "delivery_kind": "dnd_summary",
                "delivery_tag": "dnd-summary:100",
                "sent_at_rfc3339": "2026-12-14T11:00:00.000000Z"
            }),
            json!({
                "id": "id-3",
                "agent": "alpha",
                "title": "Daily digest 1",
                "body": "Detailed report body",
                "delivery_kind": "later_digest",
                "delivery_tag": "later-digest:200",
                "sent_at_rfc3339": "2026-12-14T12:00:00.000000Z"
            }),
            json!({
                "id": "id-4",
                "agent": "beta",
                "title": "Daily digest 2",
                "body": "Detailed report body 2",
                "delivery_kind": "later_digest",
                "delivery_tag": "later-digest:200",
                "sent_at_rfc3339": "2026-12-14T12:00:00.000000Z"
            }),
            json!({
                "id": "id-5",
                "agent": "alpha",
                "title": "Disk full",
                "body": "95 percent used",
                "delivery_kind": "single",
                "sent_at_rfc3339": "2026-12-14T12:05:00.000000Z"
            }),
        ];

        let deliveries = build_outgoing_deliveries(&rows);
        assert_eq!(deliveries.len(), 3);

        assert_eq!(
            deliveries[0].text,
            "While quiet\n- Held item 1\n- Held item 2"
        );
        assert!(deliveries[0].silent);
        assert_eq!(
            deliveries[0]
                .cursor
                .as_ref()
                .and_then(|c| c.after_id.as_deref()),
            Some("id-2")
        );

        assert_eq!(
            deliveries[1].text,
            "Waiting items\n- alpha - Daily digest 1\n- beta - Daily digest 2"
        );
        assert!(deliveries[1].silent);
        assert_eq!(
            deliveries[1]
                .cursor
                .as_ref()
                .and_then(|c| c.after_id.as_deref()),
            Some("id-4")
        );

        assert_eq!(deliveries[2].text, "Disk full\n95 percent used");
        assert!(!deliveries[2].silent);
        assert_eq!(
            deliveries[2]
                .cursor
                .as_ref()
                .and_then(|c| c.after_id.as_deref()),
            Some("id-5")
        );
    }
}
