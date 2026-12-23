use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::client::{Client, refusal, split};
use crate::error::Error;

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
    pos: CursorPos,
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
                if let Ok(pos) = serde_json::from_slice::<CursorPos>(&bytes)
                    && !pos.after.is_empty()
                {
                    return Ok(Self { path, pos });
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let cursor = Self {
            path,
            pos: CursorPos {
                after: DateTime::<chrono::Utc>::from(SystemTime::now())
                    .to_rfc3339_opts(SecondsFormat::Micros, true),
                after_id: None,
            },
        };
        cursor.save()?;
        Ok(cursor)
    }

    fn save(&self) -> Result<(), Error> {
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec(&self.pos).unwrap_or_default())?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    fn advance(&mut self, after: String, after_id: Option<String>) -> Result<(), Error> {
        self.pos = CursorPos { after, after_id };
        self.save()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OutgoingDelivery {
    text: String,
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
    /// so Telegram obeys the same do-not-disturb and pacing state as every other channel.
    /// Tracks and persists `(sent_at_rfc3339, id)` at microsecond precision after each delivery.
    pub(crate) async fn deliver_released(
        &self,
        cursor: &mut ReleasedCursor,
    ) -> Result<usize, Error> {
        let mut req = self.core_get("outgoing/released").query(&[
            ("agent", self.config.agent.as_str()),
            ("after", cursor.pos.after.as_str()),
        ]);
        if let Some(id) = cursor.pos.after_id.as_deref() {
            req = req.query(&[("after_id", id)]);
        }
        let resp = req.send().await.map_err(Error::http)?;
        if !resp.status().is_success() {
            return Err(refusal(resp).await);
        }
        let payload: Value = resp.json().await.map_err(Error::http)?;
        let Some(rows) = payload["released"].as_array() else {
            return Ok(0);
        };
        let mut delivered = 0;
        for item in build_outgoing_deliveries(rows) {
            if !item.text.is_empty() {
                for part in split(&item.text) {
                    let mut msg = json!({"chat_id": self.config.owner, "text": part});
                    if item.silent {
                        msg["disable_notification"] = json!(true);
                    }
                    self.bot_api("sendMessage", msg, Duration::from_secs(30))
                        .await?;
                }
                delivered += 1;
            }
            if let Some(pos) = item.cursor {
                cursor.advance(pos.after, pos.after_id)?;
            }
        }
        Ok(delivered)
    }
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::*;

    #[test]
    fn released_cursor_persists_across_restarts() {
        let dir = env::temp_dir().join(format!("lina-tg-cursor-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let receipts = dir.join("receipts.json");
        let cursor_file = ReleasedCursor::path_for(&receipts);
        let _ = fs::remove_file(&cursor_file);

        let mut c1 = ReleasedCursor::load_or_init(&receipts).unwrap();
        c1.advance(
            "2026-12-14T10:00:00.123456Z".to_owned(),
            Some("11111111-1111-1111-1111-111111111111".to_owned()),
        )
        .unwrap();

        let c2 = ReleasedCursor::load_or_init(&receipts).unwrap();
        assert_eq!(c2.pos.after, "2026-12-14T10:00:00.123456Z");
        assert_eq!(
            c2.pos.after_id.as_deref(),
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
