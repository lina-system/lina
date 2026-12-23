//! Read-only mail channel reader (Gmail REST API with read-only grant).
//!
//! Only four HTTP GET calls exist in this module:
//! - `GET /gmail/v1/users/me/profile`
//! - `GET /gmail/v1/users/me/messages` (for INBOX and SENT, with `pageToken`)
//! - `GET /gmail/v1/users/me/messages/{id}?format=metadata` (thread, labels, date and the address headers)
//! - `GET /gmail/v1/users/me/messages/{id}?format=full` (only once the message may be read)
//!
//! No send, draft, modify, mark-read, trash, delete, or attachment download call exists.
//! Mailboxes marked as shared by a group are left out. Attachments keep only name and kind.

pub(crate) mod period;

use std::collections::{HashSet, VecDeque};

use base64::Engine as _;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use reqwest::header::AUTHORIZATION;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::form_urlencoded::Serializer;

use crate::memory::keep::channels::{ChannelAttachment, ChannelMessage};
use crate::memory::readers::{ReadError, http_client, left_out, load_cursor};

pub const DEFAULT_API: &str = "https://gmail.googleapis.com";
const LABELS: [&str; 2] = ["INBOX", "SENT"];
const MAX_RESULTS: usize = 50;
/// The headers that can name a shared mailbox.
const ADDRESS_HEADERS: [&str; 5] = ["Delivered-To", "To", "Cc", "From", "List-Id"];

/// Continuation state for a mail drain cycle so partial fetches never advance past unfetched IDs.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MailState {
    #[serde(default)]
    account: Option<MailAccount>,
    #[serde(default)]
    pub watermark: Option<i64>,
    #[serde(default)]
    pub drain: Option<MailDrain>,
    #[serde(default)]
    pub last_gap: Option<MailGap>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MailGap {
    pub after: Option<i64>,
    pub before: i64,
    pub unavailable: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MailDrain {
    pub after: Option<i64>,
    pub before: i64,
    pub label_index: usize,
    pub page_token: Option<String>,
    pub pending_ids: VecDeque<PendingMail>,
    #[serde(default)]
    pub unavailable: usize,
}

/// A listed message whose body is still to be read. Older state files hold the bare id.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "StoredMail")]
pub struct PendingMail {
    pub id: String,
    /// The room. Unknown until a metadata call names it.
    pub thread: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredMail {
    Id(String),
    Mail { id: String, thread: Option<String> },
}

impl From<StoredMail> for PendingMail {
    fn from(stored: StoredMail) -> Self {
        match stored {
            StoredMail::Id(id) => Self { id, thread: None },
            StoredMail::Mail { id, thread } => Self { id, thread },
        }
    }
}

enum Call {
    Profile,
    Probe,
    ListMessages {
        label: &'static str,
        after: Option<i64>,
        before: i64,
        page_token: Option<String>,
    },
    /// What tells whether a message may be read, without its subject, snippet or body.
    GetMetadata(String),
    GetMessage(String),
}

impl Call {
    fn url(&self, base: &str) -> String {
        let base = base.trim_end_matches('/');
        match self {
            Self::Profile => format!("{base}/gmail/v1/users/me/profile"),
            Self::Probe => format!("{base}/gmail/v1/users/me/messages?labelIds=INBOX&maxResults=1"),
            Self::ListMessages {
                label,
                after,
                before,
                page_token,
            } => {
                let mut qs = Serializer::new(String::new());
                qs.append_pair("labelIds", label);
                qs.append_pair("maxResults", &MAX_RESULTS.to_string());
                let upper = before.saturating_add(1);
                let q = match after {
                    Some(ts) => format!("after:{} before:{upper}", ts.saturating_sub(1)),
                    None => format!("before:{upper}"),
                };
                qs.append_pair("q", &q);
                if let Some(token) = page_token {
                    qs.append_pair("pageToken", token);
                }
                format!("{base}/gmail/v1/users/me/messages?{}", qs.finish())
            }
            Self::GetMetadata(id) => {
                let mut qs = Serializer::new(String::new());
                qs.append_pair("format", "metadata");
                qs.append_pair(
                    "fields",
                    "id,threadId,labelIds,internalDate,payload/headers",
                );
                for name in ADDRESS_HEADERS {
                    qs.append_pair("metadataHeaders", name);
                }
                format!("{base}/gmail/v1/users/me/messages/{id}?{}", qs.finish())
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

enum MessageFetch {
    BudgetExhausted,
    NotFound,
    Found(Box<FullMessage>),
}

impl<'a> Reader<'a> {
    async fn send(&mut self, call: Call) -> Result<Option<reqwest::Response>, ReadError> {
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
        Ok(Some(response))
    }

    async fn get<T: DeserializeOwned>(&mut self, call: Call) -> Result<Option<T>, ReadError> {
        let Some(response) = self.send(call).await? else {
            return Ok(None);
        };
        if !response.status().is_success() {
            return Err(ReadError::from_status(response.status()));
        }
        response
            .json::<T>()
            .await
            .map(Some)
            .map_err(|e| ReadError::decode(e.to_string()))
    }

    async fn get_message(&mut self, call: Call) -> Result<MessageFetch, ReadError> {
        let Some(response) = self.send(call).await? else {
            return Ok(MessageFetch::BudgetExhausted);
        };
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(MessageFetch::NotFound);
        }
        if !response.status().is_success() {
            return Err(ReadError::from_status(response.status()));
        }
        response
            .json::<FullMessage>()
            .await
            .map(|msg| MessageFetch::Found(Box::new(msg)))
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
    messages: Option<Vec<MessageRef>>,
    #[serde(rename = "resultSizeEstimate")]
    estimate: Option<u64>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

impl MessageList {
    fn page(self) -> Result<(Vec<MessageRef>, Option<String>), ReadError> {
        let next = self.next_page_token.filter(|token| !token.is_empty());
        let messages = match self.messages {
            Some(messages) => messages,
            None if self.estimate == Some(0) || next.is_some() => Vec::new(),
            None => return Err(ReadError::decode("missing mail list")),
        };
        Ok((messages, next))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailAccount([u8; 32]);

impl MailAccount {
    pub(crate) fn of(normalized: &str) -> Self {
        Self(Sha256::digest(normalized.as_bytes()).into())
    }
}

impl std::fmt::Debug for MailAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MailAccount")
    }
}

pub(crate) async fn recheck(
    base: &str,
    token: &crate::permissions::secrets::Secret,
    expected: MailAccount,
) -> Result<(), ReadError> {
    let mut reader = Reader {
        client: http_client()?,
        base,
        token,
        calls: 0,
        max_calls: 2,
    };
    let profile = reader
        .get::<Profile>(Call::Profile)
        .await?
        .ok_or_else(|| ReadError::decode("missing profile"))?;
    let account = profile.email_address.trim().to_ascii_lowercase();
    if account.is_empty() || MailAccount::of(&account) != expected {
        return Err(ReadError::decode("mail account changed"));
    }
    reader
        .get::<MessageList>(Call::Probe)
        .await?
        .ok_or_else(|| ReadError::decode("missing mail list"))?
        .page()?;
    Ok(())
}

#[derive(Deserialize)]
struct MessageRef {
    id: String,
    #[serde(rename = "threadId")]
    thread_id: Option<String>,
}

impl MessageRef {
    fn thread(&self) -> Option<&str> {
        self.thread_id.as_deref().filter(|t| !t.is_empty())
    }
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
/// Bounds each drain cycle by a shared `(after, before]` window across `INBOX` and `SENT` and
/// advances `state.watermark` to `drain.before` only when both labels and all pending IDs finish.
pub async fn read_pass(
    base_url: &str,
    token: &crate::permissions::secrets::Secret,
    shared_mailboxes: &[String],
    owner: &tokio_postgres::Client,
    state: &mut MailState,
    max_calls: usize,
    now: DateTime<Utc>,
) -> Result<Vec<ChannelMessage>, ReadError> {
    let mut reader = Reader {
        client: http_client()?,
        base: base_url,
        token,
        calls: 0,
        max_calls,
    };

    let profile = reader
        .get::<Profile>(Call::Profile)
        .await?
        .ok_or_else(|| ReadError::decode("missing profile"))?;
    let account = profile.email_address.trim().to_ascii_lowercase();
    let identity = MailAccount::of(&account);
    if account.is_empty() || state.account.is_some_and(|bound| bound != identity) {
        return Err(ReadError::decode("mail account missing or changed"));
    }
    let shared: Vec<String> = shared_mailboxes
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if shared.iter().any(|s| s == &account) {
        return Err(ReadError::decode("shared mail account"));
    }

    let cursor = load_cursor(owner, "mail", Some(&account)).await?;
    // Older files cannot prove which account owned pending IDs, so rescan from the start.
    let lower = if state.account.is_none() && *state != MailState::default() {
        *state = MailState::default();
        None
    } else {
        state.watermark.or(cursor.latest_ts_secs)
    };
    state.account = Some(identity);
    let upper = now.timestamp().max(lower.unwrap_or(i64::MIN));
    let drain = state.drain.get_or_insert_with(|| MailDrain {
        after: lower,
        before: upper,
        label_index: 0,
        page_token: None,
        pending_ids: VecDeque::new(),
        unavailable: 0,
    });

    let mut seen_pending: HashSet<String> = drain
        .pending_ids
        .iter()
        .map(|mail| mail.id.clone())
        .collect();
    while drain.label_index < LABELS.len() {
        let label = LABELS[drain.label_index];
        let Some(list) = reader
            .get::<MessageList>(Call::ListMessages {
                label,
                after: drain.after,
                before: drain.before,
                page_token: drain.page_token.clone(),
            })
            .await
            .map_err(|error| match error {
                ReadError::Refused {
                    code: code @ ("sign_in_refused" | "grant_refused"),
                } => ReadError::MailRefused {
                    code,
                    account: identity,
                },
                other => other,
            })?
        else {
            return Ok(Vec::new());
        };
        let (messages, next_page) = list.page()?;
        for item in messages {
            if !cursor.known_keys.contains(&item.id) && seen_pending.insert(item.id.clone()) {
                let thread = item.thread().map(str::to_owned);
                drain.pending_ids.push_back(PendingMail {
                    id: item.id,
                    thread,
                });
            }
        }
        match next_page {
            Some(next) => drain.page_token = Some(next),
            None => {
                drain.page_token = None;
                drain.label_index += 1;
            }
        }
    }

    let mut out = Vec::new();
    while let Some(PendingMail { id, thread }) = drain.pending_ids.front().cloned() {
        if cursor.known_keys.contains(&id) {
            drain.pending_ids.pop_front();
            continue;
        }
        let mut room = thread;
        // The list names no address, so a shared mailbox shows only in the metadata.
        if room.is_none() || !shared.is_empty() {
            if let Some(thread) = &room
                && left_out(owner, "mail", Some(&account), thread).await?
            {
                drain.pending_ids.pop_front();
                continue;
            }
            match reader.get_message(Call::GetMetadata(id.clone())).await? {
                MessageFetch::BudgetExhausted => break,
                MessageFetch::NotFound => {
                    drain.unavailable += 1;
                    drain.pending_ids.pop_front();
                    continue;
                }
                MessageFetch::Found(msg) if msg.is_shared(&shared) == Some(true) => {
                    drain.pending_ids.pop_front();
                    continue;
                }
                MessageFetch::Found(msg) => {
                    let known = msg.is_shared(&shared).is_some();
                    room = msg.thread_id.filter(|t| known && !t.is_empty());
                }
            }
        }
        // Without a room or the address headers nobody can say whether the message may be read.
        let Some(room) = room else {
            drain.unavailable += 1;
            drain.pending_ids.pop_front();
            continue;
        };
        if left_out(owner, "mail", Some(&account), &room).await? {
            drain.pending_ids.pop_front();
            continue;
        }
        match reader.get_message(Call::GetMessage(id)).await? {
            MessageFetch::BudgetExhausted => break,
            MessageFetch::NotFound => {
                drain.unavailable += 1;
                drain.pending_ids.pop_front();
            }
            MessageFetch::Found(msg) => {
                drain.pending_ids.pop_front();
                if let Some(converted) = convert_message(*msg, &account, room) {
                    out.push(converted);
                }
            }
        }
    }

    if drain.label_index >= LABELS.len() && drain.pending_ids.is_empty() {
        if drain.unavailable > 0 {
            state.last_gap = Some(MailGap {
                after: drain.after,
                before: drain.before,
                unavailable: drain.unavailable,
            });
        }
        state.watermark = Some(drain.before);
        state.drain = None;
    }

    out.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

fn convert_message(msg: FullMessage, account: &str, room: String) -> Option<ChannelMessage> {
    let headers = msg
        .payload
        .as_ref()
        .map(|p| p.headers.as_slice())
        .unwrap_or(&[]);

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

impl FullMessage {
    /// Whether a group shares the mailbox the message is in. `None` when its headers are missing.
    fn is_shared(&self, shared: &[String]) -> Option<bool> {
        let labelled = self
            .label_ids
            .iter()
            .any(|label| shared.iter().any(|s| label.eq_ignore_ascii_case(s)));
        if labelled || shared.is_empty() {
            return Some(labelled);
        }
        let headers = &self.payload.as_ref()?.headers;
        Some(names_shared(headers, shared))
    }
}

fn names_shared(headers: &[Header], shared: &[String]) -> bool {
    for name in ADDRESS_HEADERS {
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
