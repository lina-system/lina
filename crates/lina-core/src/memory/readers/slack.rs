//! Read-only Slack channel reader (user token with read grants).
//!
//! Only three HTTP GET calls exist in this module:
//! - `GET /auth.test`
//! - `GET /users.conversations`
//! - `GET /conversations.history`
//!
//! No message send, react, mark-read, delete, search, or workspace member-list call exists.

use chrono::{DateTime, Utc};
use reqwest::header::AUTHORIZATION;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use url::form_urlencoded::Serializer;

use crate::memory::keep::channels::{ChannelAttachment, ChannelMessage};
use crate::memory::readers::{ChannelCursor, ReadError, http_client};

pub const DEFAULT_API: &str = "https://slack.com/api";
const CONVERSATION_TYPES: &str = "public_channel,private_channel,mpim,im";
const CONVERSATIONS_LIMIT: usize = 200;
const HISTORY_LIMIT: usize = 100;

enum Call {
    AuthTest,
    UsersConversations,
    ConversationsHistory {
        channel_id: String,
        oldest: Option<String>,
    },
}

impl Call {
    fn url(&self, base: &str) -> String {
        let base = base.trim_end_matches('/');
        match self {
            Self::AuthTest => format!("{base}/auth.test"),
            Self::UsersConversations => {
                let mut qs = Serializer::new(String::new());
                qs.append_pair("types", CONVERSATION_TYPES);
                qs.append_pair("exclude_archived", "true");
                qs.append_pair("limit", &CONVERSATIONS_LIMIT.to_string());
                format!("{base}/users.conversations?{}", qs.finish())
            }
            Self::ConversationsHistory { channel_id, oldest } => {
                let mut qs = Serializer::new(String::new());
                qs.append_pair("channel", channel_id);
                qs.append_pair("limit", &HISTORY_LIMIT.to_string());
                if let Some(ts) = oldest {
                    qs.append_pair("oldest", ts);
                    qs.append_pair("inclusive", "false");
                }
                format!("{base}/conversations.history?{}", qs.finish())
            }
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

#[derive(Deserialize)]
struct Envelope<T> {
    ok: bool,
    error: Option<String>,
    #[serde(flatten)]
    body: T,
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
            .header(AUTHORIZATION, format!("Bearer {}", self.token.open()))
            .send()
            .await
            .map_err(ReadError::transport)?;
        if !response.status().is_success() {
            return Err(ReadError::from_status(response.status()));
        }
        let env: Envelope<T> = response
            .json()
            .await
            .map_err(|e| ReadError::decode(e.to_string()))?;
        if !env.ok {
            return Err(slack_error(env.error.as_deref().unwrap_or("unknown_error")));
        }
        Ok(Some(env.body))
    }
}

fn slack_error(code: &str) -> ReadError {
    match code {
        "invalid_auth" | "token_revoked" | "token_expired" | "account_inactive" | "not_authed" => {
            ReadError::Refused {
                code: "sign_in_refused",
            }
        }
        "missing_scope" | "not_allowed_token_type" => ReadError::Refused {
            code: "grant_refused",
        },
        "ratelimited" => ReadError::Refused {
            code: "rate_limited",
        },
        other => ReadError::Failed {
            code: "api_error",
            detail: other.to_owned(),
        },
    }
}

#[derive(Deserialize)]
struct AuthTest {
    #[serde(default)]
    user_id: String,
}

#[derive(Deserialize)]
struct ConversationsList {
    #[serde(default)]
    channels: Vec<Conversation>,
}

#[derive(Deserialize)]
struct Conversation {
    id: String,
    name: Option<String>,
    user: Option<String>,
    #[serde(default)]
    is_im: bool,
}

#[derive(Deserialize)]
struct History {
    #[serde(default)]
    messages: Vec<Message>,
}

#[derive(Deserialize)]
struct Message {
    ts: String,
    user: Option<String>,
    bot_id: Option<String>,
    username: Option<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    files: Vec<FileInfo>,
}

#[derive(Deserialize)]
struct FileInfo {
    name: Option<String>,
    title: Option<String>,
    mimetype: Option<String>,
    filetype: Option<String>,
}

/// Reads new messages from the channels the person is in and their direct messages.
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

    let Some(auth) = reader.get::<AuthTest>(Call::AuthTest).await? else {
        return Ok(Vec::new());
    };
    if auth.user_id.is_empty() {
        return Err(ReadError::decode("auth.test returned no user_id"));
    }

    let Some(list) = reader
        .get::<ConversationsList>(Call::UsersConversations)
        .await?
    else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    for ch in list.channels {
        if cursor.left_out_rooms.contains(&ch.id) {
            continue;
        }
        let oldest = cursor.room_last_key.get(&ch.id).cloned();
        let Some(mut history) = reader
            .get::<History>(Call::ConversationsHistory {
                channel_id: ch.id.clone(),
                oldest,
            })
            .await?
        else {
            return Ok(out);
        };
        history.messages.sort_by(|a, b| a.ts.cmp(&b.ts));
        let room_name = ch.name.filter(|s| !s.is_empty()).or_else(|| {
            ch.is_im
                .then(|| ch.user.map(|u| format!("dm:{u}")))
                .flatten()
        });

        for msg in history.messages {
            let Some(sender) = msg
                .user
                .filter(|s| !s.is_empty())
                .or_else(|| msg.bot_id.filter(|s| !s.is_empty()))
            else {
                continue;
            };
            let Some(ts) = slack_ts_to_rfc3339(&msg.ts) else {
                continue;
            };
            let attachments = msg
                .files
                .into_iter()
                .filter_map(|f| {
                    let name = f
                        .name
                        .filter(|s| !s.is_empty())
                        .or_else(|| f.title.filter(|s| !s.is_empty()))?;
                    let kind = f
                        .mimetype
                        .filter(|s| !s.is_empty())
                        .or_else(|| f.filetype.filter(|s| !s.is_empty()))
                        .unwrap_or_else(|| "file".to_owned());
                    Some(ChannelAttachment { name, kind })
                })
                .collect();
            out.push(ChannelMessage {
                channel: "slack".to_owned(),
                account: auth.user_id.clone(),
                room: ch.id.clone(),
                room_name: room_name.clone(),
                id: msg.ts,
                sender,
                sender_name: msg.username.filter(|s| !s.is_empty()),
                sender_phone: None,
                sender_mail: None,
                ts,
                text: msg.text,
                attachments,
            });
        }
    }
    Ok(out)
}

fn slack_ts_to_rfc3339(ts: &str) -> Option<String> {
    let (secs_str, frac_str) = ts.split_once('.').unwrap_or((ts, "0"));
    let secs: i64 = secs_str.parse().ok()?;
    let micros: u32 = frac_str
        .get(..6)
        .unwrap_or(frac_str)
        .parse()
        .ok()
        .unwrap_or(0);
    let scale = 10_u32.pow(6_u32.saturating_sub(frac_str.len().min(6) as u32));
    let nanos = micros.saturating_mul(scale).saturating_mul(1_000);
    DateTime::<Utc>::from_timestamp(secs, nanos).map(|dt| dt.to_rfc3339())
}
