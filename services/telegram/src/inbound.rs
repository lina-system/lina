use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, SecondsFormat};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::files::Spool;

#[derive(Deserialize)]
struct Message {
    message_id: i64,
    chat: Chat,
    text: Option<String>,
    caption: Option<String>,
    #[serde(default)]
    photo: Vec<PhotoSize>,
    document: Option<Document>,
    /// Kept as it came: a kind of origin this bridge does not know still marks the text as forwarded.
    forward_origin: Option<Value>,
}

#[derive(Deserialize)]
struct Chat {
    id: i64,
}

#[derive(Deserialize)]
struct PhotoSize {
    file_id: String,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
}

#[derive(Deserialize)]
struct Document {
    file_id: String,
    file_name: Option<String>,
    mime_type: Option<String>,
}

pub(crate) struct Inbound {
    pub(crate) message: i64,
    pub(crate) chat: i64,
    pub(crate) words: Option<String>,
    pub(crate) forwarded: Option<Origin>,
    pub(crate) attachment: Option<Attachment>,
}

impl Inbound {
    /// The owner's own message with these words and nothing else.
    pub(crate) fn is_only(&self, words: &str) -> bool {
        self.forwarded.is_none()
            && self.attachment.is_none()
            && self.words.as_deref().map(str::trim) == Some(words)
    }
}

/// Where a forwarded message was first written, in plain words, and when.
pub(crate) struct Origin {
    pub(crate) from: String,
    pub(crate) date: Option<String>,
}

impl Origin {
    /// Bot API `MessageOrigin`: `user` and `hidden_user` name a person, `chat` and `channel` a place.
    fn of(origin: &Value) -> Self {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let named = |names: &[String], handle: &Value| {
            let mut name = names
                .iter()
                .filter(|n| !n.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            if let Some(handle) = handle.as_str() {
                name = format!("{name} (@{handle})");
            }
            name
        };
        let who = match origin["type"].as_str() {
            Some("user") => {
                let user = &origin["sender_user"];
                let names = [text(&user["first_name"]), text(&user["last_name"])];
                format!("user {}", named(&names, &user["username"]))
            }
            Some("hidden_user") => format!("user {}", text(&origin["sender_user_name"])),
            Some("chat") => {
                let chat = &origin["sender_chat"];
                format!("chat {}", named(&[text(&chat["title"])], &chat["username"]))
            }
            Some("channel") => {
                let chat = &origin["chat"];
                format!(
                    "channel {}",
                    named(&[text(&chat["title"])], &chat["username"])
                )
            }
            _ => String::new(),
        };
        Self {
            from: format!("telegram {who}").trim().to_owned(),
            date: origin["date"]
                .as_i64()
                .and_then(|at| DateTime::from_timestamp(at, 0))
                .map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true)),
        }
    }
}

pub(crate) struct Attachment {
    pub(crate) file_id: String,
    shape: Shape,
}

enum Shape {
    Photo,
    Document { name: String, media_type: String },
}

impl Inbound {
    pub(crate) fn from_message(message: &Value) -> Option<Self> {
        let Message {
            message_id,
            chat,
            text,
            caption,
            photo,
            document,
            forward_origin,
        } = serde_json::from_value(message.clone()).ok()?;
        let largest = photo
            .into_iter()
            .max_by_key(|p| u64::from(p.width) * u64::from(p.height))
            .map(|p| Attachment {
                file_id: p.file_id,
                shape: Shape::Photo,
            });
        let attachment = largest.or_else(|| {
            document.map(|d| Attachment {
                file_id: d.file_id,
                shape: Shape::Document {
                    name: d.file_name.unwrap_or_else(|| "file".to_owned()),
                    media_type: d
                        .mime_type
                        .unwrap_or_else(|| "application/octet-stream".to_owned()),
                },
            })
        });
        let words = text.or(caption);
        (words.is_some() || attachment.is_some()).then_some(Self {
            message: message_id,
            chat: chat.id,
            words,
            forwarded: forward_origin.as_ref().map(Origin::of),
            attachment,
        })
    }
}

impl Attachment {
    pub(crate) fn inline_part(&self, path: &str, bytes: &[u8]) -> Value {
        let data = STANDARD.encode(bytes);
        let image = |media_type: &str| json!({"type": "image", "url": format!("data:{media_type};base64,{data}")});
        match &self.shape {
            Shape::Photo => image(picture_type(path)),
            Shape::Document { media_type, .. } if media_type.starts_with("image/") => {
                image(media_type)
            }
            Shape::Document { name, media_type } => {
                json!({"type": "file", "name": name, "media_type": media_type, "data": data})
            }
        }
    }

    pub(crate) fn stored_part(&self, path: &str, spool: &Spool) -> Value {
        let (name, media_type) = match &self.shape {
            Shape::Photo => (path.rsplit('/').next().unwrap_or(path), picture_type(path)),
            Shape::Document { name, media_type } => (name.as_str(), media_type.as_str()),
        };
        json!({
            "type": "file", "name": name, "media_type": media_type,
            "sha256": spool.sha256(), "size": spool.size,
        })
    }
}

/// Telegram sends pictures as JPEG, and says so in the extension of the path it gives.
fn picture_type(path: &str) -> &'static str {
    match path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => "image/jpeg",
    }
}
