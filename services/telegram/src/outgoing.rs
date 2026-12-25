use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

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

    fn sent(&mut self, delivery: &Delivery) -> Result<(), Error> {
        self.kept.sending = None;
        if delivery.is_uncertain() {
            self.kept.unknown.push(self.kept.pos.clone());
        }
        self.save()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OutgoingDelivery {
    text: String,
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
    /// with that message and never starts it over.
    pub(crate) async fn deliver_released(&self, cursor: &mut ReleasedCursor) -> Result<(), Error> {
        self.deliver_notification(cursor).await?;
        while let Some(item) = self.next_released(cursor).await? {
            let Some(pos) = item.cursor else { break };
            if item.text.is_empty() {
                cursor.advance(pos)?;
                continue;
            }
            cursor.kept.pos = pos;
            cursor.kept.sending = Some(Delivery::new(self.owner, &[item.text], item.silent));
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

    /// Runs one delivery against a core and a Bot API that both answer at one address, and returns the texts sent. The
    /// core releases two notifications; with `turned_off`, the person turns notifications off during the first message.
    async fn delivered(name: &str, turned_off: bool) -> Vec<String> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let taken = std::sync::Arc::clone(&sent);
        let server = tokio::spawn(async move {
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
                    let message: Value = serde_json::from_str(&body).unwrap();
                    let text = message["text"].as_str().unwrap().to_owned();
                    taken.lock().unwrap().push(text);
                    json!({"ok": true, "result": {"message_id": 1}})
                } else {
                    let row = |n: u8| {
                        json!({"id": format!("id-{n}"), "title": format!("Alert {n}"), "body": "",
                            "delivery_kind": "single", "sent_at_rfc3339": "2026-12-14T12:00:00.000000Z"})
                    };
                    let off = turned_off && !taken.lock().unwrap().is_empty();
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
            owner: 1,
        };
        let mut cursor = ReleasedCursor::load_or_init(&dir.join("receipts.json")).unwrap();
        client.deliver_released(&mut cursor).await.unwrap();
        server.abort();
        fs::remove_dir_all(&dir).unwrap();
        sent.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn notifications_turned_off_between_two_messages_stop_the_second() {
        assert_eq!(delivered("on", false).await, ["Alert 1", "Alert 2"]);
        assert_eq!(delivered("off", true).await, ["Alert 1"]);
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
