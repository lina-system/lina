use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use std::{fs, mem};

use chrono::{DateTime, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// The to-do a message in the chat shows.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Card {
    pub(crate) item: String,
    /// The core takes its answer only from the card itself.
    pub(crate) app_only: bool,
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
    /// Where `pos` was before the message on its way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<CursorPos>,
    /// The card the message on its way shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    card: Option<Card>,
    /// The cards the messages in the chat show, by the number of the message.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    cards: BTreeMap<i64, Card>,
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
                before: None,
                card: None,
                cards: BTreeMap::new(),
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
        self.save()
    }

    /// Goes back to before a notification of which nothing was sent, so the core is asked for it again.
    fn take_back_unsent(&mut self) {
        if self.kept.sending.as_ref().is_some_and(Delivery::is_unsent)
            && let Some(before) = self.kept.before.take()
        {
            self.kept.pos = before;
            self.kept.sending = None;
            self.kept.card = None;
        }
    }

    fn sent(&mut self, delivery: &Delivery) -> Result<(), Error> {
        self.kept.sending = None;
        self.kept.before = None;
        if delivery.is_uncertain() {
            self.kept.unknown.push(self.kept.pos.clone());
        }
        if let Some(card) = self.kept.card.take() {
            let shown = delivery.sent.iter().map(|&id| (id, card.clone()));
            self.kept.cards.extend(shown);
        }
        while self.kept.cards.len() > CARDS {
            self.kept.cards.pop_first();
        }
        self.save()
    }

    /// The card that `message`, words the owner typed in the chat with the bot, is a reply to.
    pub(crate) fn replied(&self, owner: i64, message: &Value) -> Option<Card> {
        let typed = message["text"].is_string() || message["caption"].is_string();
        if !typed
            || !message["forward_origin"].is_null()
            || message["chat"]["id"].as_i64() != Some(owner)
        {
            return None;
        }
        let shown = message["reply_to_message"]["message_id"].as_i64()?;
        self.kept.cards.get(&shown).cloned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OutgoingDelivery {
    text: String,
    /// The to-do it is about.
    todo: Option<String>,
    silent: bool,
    cursor: Option<CursorPos>,
}

/// Groups contiguous `later_digest` rows by `delivery_tag` into one silent title list
/// (`disable_notification: true`) while keeping `single` rows individual.
fn build_outgoing_deliveries(rows: &[Value]) -> Vec<OutgoingDelivery> {
    let mut out = Vec::new();
    let mut idx = 0;
    while idx < rows.len() {
        let row = &rows[idx];
        let kind = row["delivery_kind"].as_str().unwrap_or("single");
        if kind == "later_digest" {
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
                    let agent = cur["agent"].as_str().unwrap_or_default().trim();
                    if agent.is_empty() {
                        lines.push(format!("- {title}"));
                    } else {
                        lines.push(format!("- {agent} - {title}"));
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
            let text = if lines.is_empty() {
                String::new()
            } else {
                format!("Waiting items\n{}", lines.join("\n"))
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
    /// so Telegram obeys the same notification switch and pacing as every other outside channel.
    /// Asks the core again before every message, because the person may have turned notifications off, or seen or
    /// answered the item, while the one before it was on its way.
    /// The cursor moves past a notification in the same write that says its message is on its way, so a restart goes on
    /// with that message and never starts it over. One of which nothing was sent is asked for again first.
    pub(crate) async fn deliver_released(&self, cursor: &mut ReleasedCursor) -> Result<(), Error> {
        cursor.take_back_unsent();
        self.deliver_notification(cursor).await?;
        while let Some(item) = self.next_released(cursor).await? {
            let Some(pos) = item.cursor else { break };
            if item.text.is_empty() {
                cursor.advance(pos)?;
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
            cursor.kept.before = Some(mem::replace(&mut cursor.kept.pos, pos));
            cursor.kept.card = card;
            cursor.kept.sending = Some(Delivery::new(self.owner, &[text], item.silent));
            self.deliver_notification(cursor).await?;
        }
        Ok(())
    }

    async fn next_released(
        &self,
        cursor: &ReleasedCursor,
    ) -> Result<Option<OutgoingDelivery>, Error> {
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
        Ok(payload["released"]
            .as_array()
            .and_then(|rows| build_outgoing_deliveries(rows).into_iter().next()))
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
            "Reply to this message with your answer."
        } else {
            "Reply to this message with a number or in your own words."
        });
        Ok((false, how))
    }

    /// Tells the owner where the card `item` can be answered.
    pub(crate) fn in_app(&self, item: &str) -> String {
        self.with_link("Only its card in the app can answer this", item)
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
    use std::time::Duration;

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

    /// Runs one delivery against a core and a Bot API that both answer at one address, and returns the texts sent. The
    /// core releases two notifications; with `turned_off`, the person turns notifications off during the first message,
    /// which the Bot API refuses with `refused`. The bridge then looks for notifications once more.
    async fn delivered(name: &str, turned_off: bool, refused: bool) -> Vec<String> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let taken = std::sync::Arc::clone(&sent);
        let server = tokio::spawn(async move {
            let mut tried = 0;
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let (head, body) = loop {
                    let mut chunk = [0; 4096];
                    let read = socket.read(&mut chunk).await.unwrap();
                    assert!(read > 0, "the request ended early");
                    request.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8(request.clone()).unwrap();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .map_or(0, |n| n.parse().unwrap());
                    if body.len() == length {
                        break (head.to_owned(), body.to_owned());
                    }
                };
                let reply = if head.starts_with("POST /bottest/sendMessage") {
                    tried += 1;
                    if refused && tried == 1 {
                        json!({"ok": false, "error_code": 400, "description": "refused"})
                    } else {
                        let message: Value = serde_json::from_str(&body).unwrap();
                        let text = message["text"].as_str().unwrap().to_owned();
                        taken.lock().unwrap().push(text);
                        json!({"ok": true, "result": {"message_id": 1}})
                    }
                } else {
                    let row = |n: u8| {
                        json!({"id": format!("id-{n}"), "title": format!("Alert {n}"), "body": "",
                            "delivery_kind": "single", "sent_at_rfc3339": "2026-12-14T12:00:00.000000Z"})
                    };
                    let off = turned_off && tried > 0;
                    let rows = match (off, head.lines().next().unwrap()) {
                        (true, _) => vec![],
                        (_, line) if line.contains("after_id=id-2") => vec![],
                        (_, line) if line.contains("after_id=id-1") => vec![row(2)],
                        _ => vec![row(1), row(2)],
                    };
                    json!({ "released": rows })
                }
                .to_string();
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                socket.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        let dir = env::temp_dir().join(format!("lina-tg-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let client = Client {
            http: lina_core::http_client::new(),
            bot: format!("{origin}/bottest"),
            files: String::new(),
            app_token: "test".to_owned(),
            bot_id: 1,
            core: origin,
            agent: "alpha".to_owned(),
            app: None,
            owner: 1,
            preview_after: Duration::from_secs(45),
        };
        let mut cursor = ReleasedCursor::load_or_init(&dir.join("receipts.json")).unwrap();
        assert_eq!(client.deliver_released(&mut cursor).await.is_err(), refused);
        client.deliver_released(&mut cursor).await.unwrap();
        server.abort();
        fs::remove_dir_all(&dir).unwrap();
        sent.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn notifications_turned_off_between_two_messages_stop_the_second() {
        assert_eq!(delivered("on", false, false).await, ["Alert 1", "Alert 2"]);
        assert_eq!(delivered("off", true, false).await, ["Alert 1"]);
    }

    #[tokio::test]
    async fn a_refused_notification_is_asked_for_again() {
        assert_eq!(
            delivered("again", false, true).await,
            ["Alert 1", "Alert 2"]
        );
        assert_eq!(delivered("gone", true, true).await, [""; 0]);
    }

    #[test]
    fn build_outgoing_deliveries_groups_each_digest_silently() {
        let rows = vec![
            json!({
                "id": "id-1",
                "agent": "alpha",
                "title": "Earlier item 1",
                "body": "Long body that must not be bombed",
                "delivery_kind": "later_digest",
                "delivery_tag": "later-digest:100",
                "sent_at_rfc3339": "2026-12-14T11:00:00.000000Z"
            }),
            json!({
                "id": "id-2",
                "agent": "beta",
                "title": "Earlier item 2",
                "body": "Another body",
                "delivery_kind": "later_digest",
                "delivery_tag": "later-digest:100",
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
            "Waiting items\n- alpha - Earlier item 1\n- beta - Earlier item 2"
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
