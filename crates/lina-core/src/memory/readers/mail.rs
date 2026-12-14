//! Read-only mail channel reader (Gmail REST API with read-only grant).
//!
//! Only three HTTP GET calls exist in this module:
//! - `GET /gmail/v1/users/me/profile`
//! - `GET /gmail/v1/users/me/messages` (for INBOX and SENT)
//! - `GET /gmail/v1/users/me/messages/{id}?format=full`
//!
//! No send, draft, modify, mark-read, trash, delete, or attachment download call exists.
//! Mailboxes marked as shared by a group are left out. Attachments keep only name and kind.

use std::collections::HashSet;

use base64::Engine as _;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use reqwest::header::AUTHORIZATION;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use url::form_urlencoded::Serializer;

use crate::memory::keep::channels::{ChannelAttachment, ChannelMessage};
use crate::memory::readers::{ChannelCursor, ReadError, http_client};

pub const DEFAULT_API: &str = "https://gmail.googleapis.com";
const LABELS: [&str; 2] = ["INBOX", "SENT"];
const MAX_RESULTS: usize = 50;

enum Call {
    Profile,
    ListMessages {
        label: &'static str,
        after: Option<i64>,
    },
    GetMessage(String),
}

impl Call {
    fn url(&self, base: &str) -> String {
        let base = base.trim_end_matches('/');
        match self {
            Self::Profile => format!("{base}/gmail/v1/users/me/profile"),
            Self::ListMessages { label, after } => {
                let mut qs = Serializer::new(String::new());
                qs.append_pair("labelIds", label);
                qs.append_pair("maxResults", &MAX_RESULTS.to_string());
                if let Some(ts) = after {
                    qs.append_pair("q", &format!("after:{ts}"));
                }
                format!("{base}/gmail/v1/users/me/messages?{}", qs.finish())
            }
            Self::GetMessage(id) => format!("{base}/gmail/v1/users/me/messages/{id}?format=full"),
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
            .header(AUTHORIZATION, format!("Bearer {}", self.token.open()))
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
struct Profile {
    #[serde(rename = "emailAddress")]
    email_address: String,
}

#[derive(Deserialize)]
struct MessageList {
    #[serde(default)]
    messages: Vec<MessageRef>,
}

#[derive(Deserialize)]
struct MessageRef {
    id: String,
}

#[derive(Deserialize)]
struct FullMessage {
    id: String,
    #[serde(rename = "threadId")]
    thread_id: Option<String>,
    #[serde(rename = "labelIds", default)]
    label_ids: Vec<String>,
    #[serde(rename = "internalDate")]
    internal_date: Option<String>,
    snippet: Option<String>,
    payload: Option<Part>,
}

#[derive(Deserialize)]
struct Header {
    name: String,
    value: String,
}

#[derive(Deserialize)]
struct Part {
    #[serde(rename = "mimeType")]
    mime_type: Option<String>,
    filename: Option<String>,
    #[serde(default)]
    headers: Vec<Header>,
    body: Option<PartBody>,
    #[serde(default)]
    parts: Vec<Part>,
}

#[derive(Deserialize)]
struct PartBody {
    data: Option<String>,
}

/// Reads new inbox and sent messages from the account's mail API, skipping shared mailboxes.
pub async fn read_pass(
    base_url: &str,
    token: &crate::permissions::secrets::Secret,
    shared_mailboxes: &[String],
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

    let Some(profile) = reader.get::<Profile>(Call::Profile).await? else {
        return Ok(Vec::new());
    };
    let account = profile.email_address.trim().to_ascii_lowercase();
    let shared: Vec<String> = shared_mailboxes
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if shared.iter().any(|s| s == &account) {
        return Ok(Vec::new());
    }

    let mut seen_ids = HashSet::new();
    let mut to_fetch = Vec::new();
    for label in LABELS {
        let Some(list) = reader
            .get::<MessageList>(Call::ListMessages {
                label,
                after: cursor.latest_ts_secs,
            })
            .await?
        else {
            break;
        };
        for item in list.messages {
            if !cursor.known_keys.contains(&item.id) && seen_ids.insert(item.id.clone()) {
                to_fetch.push(item.id);
            }
        }
    }

    let mut out = Vec::new();
    for id in to_fetch {
        let Some(msg) = reader.get::<FullMessage>(Call::GetMessage(id)).await? else {
            break;
        };
        if let Some(converted) = convert_message(msg, &account, &shared, &cursor.left_out_rooms) {
            out.push(converted);
        }
    }
    out.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

fn convert_message(
    msg: FullMessage,
    account: &str,
    shared: &[String],
    left_out_rooms: &HashSet<String>,
) -> Option<ChannelMessage> {
    let room = msg
        .thread_id
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| msg.id.clone());
    if left_out_rooms.contains(&room) {
        return None;
    }

    if msg
        .label_ids
        .iter()
        .any(|label| shared.iter().any(|s| label.eq_ignore_ascii_case(s)))
    {
        return None;
    }

    let headers = msg
        .payload
        .as_ref()
        .map(|p| p.headers.as_slice())
        .unwrap_or(&[]);

    if is_shared_message(headers, shared) {
        return None;
    }

    let from = header_value(headers, "From").unwrap_or("");
    let (sender, sender_name) = parse_address(from);
    if sender.is_empty() {
        return None;
    }

    let ts = message_timestamp(msg.internal_date.as_deref(), header_value(headers, "Date"))?;
    let room_name = header_value(headers, "Subject")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut plain_text = None;
    let mut attachments = Vec::new();
    if let Some(payload) = &msg.payload {
        walk_parts(payload, &mut plain_text, &mut attachments);
    }
    let text = plain_text
        .or(msg.snippet)
        .unwrap_or_default()
        .trim()
        .to_owned();

    Some(ChannelMessage {
        channel: "mail".to_owned(),
        account: account.to_owned(),
        room,
        room_name,
        id: msg.id,
        sender_mail: Some(sender.clone()),
        sender,
        sender_name,
        sender_phone: None,
        ts,
        text,
        attachments,
    })
}

fn is_shared_message(headers: &[Header], shared: &[String]) -> bool {
    if shared.is_empty() {
        return false;
    }
    for name in ["Delivered-To", "To", "Cc", "From", "List-Id"] {
        for header in headers.iter().filter(|h| h.name.eq_ignore_ascii_case(name)) {
            let lower = header.value.to_ascii_lowercase();
            if shared.iter().any(|s| lower.contains(s.as_str())) {
                return true;
            }
        }
    }
    false
}

fn header_value<'a>(headers: &'a [Header], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

fn parse_address(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if let (Some(start), Some(end)) = (trimmed.rfind('<'), trimmed.rfind('>'))
        && start < end
    {
        let addr = trimmed[start + 1..end].trim().to_ascii_lowercase();
        let name = trimmed[..start].trim().trim_matches('"').trim();
        let name = (!name.is_empty()).then(|| name.to_owned());
        return (addr, name);
    }
    (trimmed.to_ascii_lowercase(), None)
}

fn message_timestamp(internal_ms: Option<&str>, date_header: Option<&str>) -> Option<String> {
    if let Some(ms) = internal_ms.and_then(|s| s.parse::<i64>().ok())
        && let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ms)
    {
        return Some(dt.to_rfc3339());
    }
    date_header
        .and_then(|d| DateTime::parse_from_rfc2822(d.trim()).ok())
        .map(|dt| dt.to_rfc3339())
}

fn walk_parts(
    part: &Part,
    plain_text: &mut Option<String>,
    attachments: &mut Vec<ChannelAttachment>,
) {
    if let Some(name) = part
        .filename
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let kind = part
            .mime_type
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("application/octet-stream")
            .to_owned();
        attachments.push(ChannelAttachment {
            name: name.to_owned(),
            kind,
        });
    } else if plain_text.is_none()
        && part
            .mime_type
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("text/plain"))
        && let Some(data) = part.body.as_ref().and_then(|b| b.data.as_deref())
        && let Some(decoded) = decode_base64url(data)
    {
        *plain_text = Some(decoded);
    }
    for child in &part.parts {
        walk_parts(child, plain_text, attachments);
    }
}

fn decode_base64url(input: &str) -> Option<String> {
    let cleaned: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = URL_SAFE_NO_PAD
        .decode(&cleaned)
        .or_else(|_| URL_SAFE.decode(&cleaned))
        .ok()?;
    String::from_utf8(bytes).ok()
}
