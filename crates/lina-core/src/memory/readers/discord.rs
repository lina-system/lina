//! Read-only Discord channel reader.
//!
//! Only four HTTP GET calls exist in this module:
//! - `GET /users/@me`
//! - `GET /users/@me/guilds`
//! - `GET /guilds/{guild_id}/channels`
//! - `GET /channels/{channel_id}/messages`
//!
//! No direct-message endpoint, member list, search, send, react, mark-read, or delete call exists.

use reqwest::header::AUTHORIZATION;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::memory::keep::channels::{ChannelAttachment, ChannelMessage};
use crate::memory::readers::{ChannelCursor, ReadError, http_client};

pub const DEFAULT_API: &str = "https://discord.com/api/v10";
const PAGE_LIMIT: usize = 100;
const CHANNEL_GUILD_TEXT: u8 = 0;
const CHANNEL_GUILD_ANNOUNCEMENT: u8 = 5;

enum Call {
    Me,
    Guilds,
    GuildChannels(String),
    ChannelMessages {
        channel_id: String,
        after: Option<String>,
    },
}

impl Call {
    fn url(&self, base: &str) -> String {
        let base = base.trim_end_matches('/');
        match self {
            Self::Me => format!("{base}/users/@me"),
            Self::Guilds => format!("{base}/users/@me/guilds"),
            Self::GuildChannels(guild_id) => format!("{base}/guilds/{guild_id}/channels"),
            Self::ChannelMessages { channel_id, after } => match after {
                Some(last) => {
                    format!("{base}/channels/{channel_id}/messages?limit={PAGE_LIMIT}&after={last}")
                }
                None => format!("{base}/channels/{channel_id}/messages?limit={PAGE_LIMIT}"),
            },
        }
    }
}

struct Reader<'a> {
    client: reqwest::Client,
    base: &'a str,
    token: &'a crate::permissions::secrets::Secret,
    calls: usize,
    max_calls: usize,
}

impl<'a> Reader<'a> {
    async fn get<T: DeserializeOwned>(&mut self, call: Call) -> Result<Option<T>, ReadError> {
        if self.calls >= self.max_calls {
            return Ok(None);
        }
        self.calls += 1;
        let response = self
            .client
            .get(call.url(self.base))
            .header(AUTHORIZATION, format!("Bot {}", self.token.open()))
            .send()
            .await
            .map_err(ReadError::transport)?;
        if !response.status().is_success() {
            return Err(ReadError::from_status(response.status()));
        }
        response
            .json::<T>()
            .await
            .map(Some)
            .map_err(|e| ReadError::decode(e.to_string()))
    }
}

#[derive(Deserialize)]
struct Me {
    id: String,
}

#[derive(Deserialize)]
struct Guild {
    id: String,
    name: String,
}

#[derive(Deserialize)]
struct GuildChannel {
    id: String,
    #[serde(rename = "type")]
    kind: u8,
    name: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    id: String,
    author: Author,
    content: String,
    timestamp: String,
    #[serde(default)]
    attachments: Vec<Attachment>,
}

#[derive(Deserialize)]
struct Author {
    id: String,
    username: String,
    global_name: Option<String>,
}

#[derive(Deserialize)]
struct Attachment {
    filename: String,
    content_type: Option<String>,
}

/// Reads new messages from all server text channels the bot was added to. Never reads DMs.
pub async fn read_pass(
    base_url: &str,
    token: &crate::permissions::secrets::Secret,
    cursor: &ChannelCursor,
    max_calls: usize,
) -> Result<Vec<ChannelMessage>, ReadError> {
    let mut reader = Reader {
        client: http_client()?,
        base: base_url,
        token,
        calls: 0,
        max_calls,
    };

    let Some(me) = reader.get::<Me>(Call::Me).await? else {
        return Ok(Vec::new());
    };
    let Some(guilds) = reader.get::<Vec<Guild>>(Call::Guilds).await? else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    for guild in guilds {
        let Some(channels) = reader
            .get::<Vec<GuildChannel>>(Call::GuildChannels(guild.id))
            .await?
        else {
            break;
        };
        for ch in channels {
            if !matches!(ch.kind, CHANNEL_GUILD_TEXT | CHANNEL_GUILD_ANNOUNCEMENT) {
                continue;
            }
            if cursor.left_out_rooms.contains(&ch.id) {
                continue;
            }
            let after = cursor.room_last_key.get(&ch.id).cloned();
            let Some(mut messages) = reader
                .get::<Vec<Message>>(Call::ChannelMessages {
                    channel_id: ch.id.clone(),
                    after,
                })
                .await?
            else {
                return Ok(out);
            };
            // Discord returns newest-first when `after` is omitted; sort oldest-first for intake.
            messages.sort_by(|a, b| a.timestamp.cmp(&b.timestamp).then_with(|| a.id.cmp(&b.id)));
            let room_name = ch
                .name
                .as_deref()
                .map(|name| format!("{} / #{name}", guild.name))
                .or_else(|| Some(guild.name.clone()));
            for msg in messages {
                let sender_name = msg
                    .author
                    .global_name
                    .filter(|s| !s.is_empty())
                    .or(Some(msg.author.username));
                let attachments = msg
                    .attachments
                    .into_iter()
                    .map(|a| ChannelAttachment {
                        name: a.filename,
                        kind: a.content_type.unwrap_or_else(|| "file".to_owned()),
                    })
                    .collect();
                out.push(ChannelMessage {
                    channel: "discord".to_owned(),
                    account: me.id.clone(),
                    room: ch.id.clone(),
                    room_name: room_name.clone(),
                    id: msg.id,
                    sender: msg.author.id,
                    sender_name,
                    sender_phone: None,
                    sender_mail: None,
                    ts: msg.timestamp,
                    text: msg.content,
                    attachments,
                });
            }
        }
    }
    Ok(out)
}
