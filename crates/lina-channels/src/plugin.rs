// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The contract an outside collector speaks. `README.md` describes the lines.

use std::io::{self, BufRead, Read};
use std::time::SystemTime;

use crate::exclusion::ChannelExclusionPolicy;
use crate::message::{
    Attachment, Author, AuthorId, ChannelMessage, MessageDraft, NativeId, RoomId, RoomKey, SourceId,
};
use crate::sdk::{ChannelPass, ItemCount};
use lina_contract::json::Json;

pub const MAX_LINE_BYTES: usize = 1024 * 1024;
pub const MAX_BATCH_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_MESSAGES: usize = 10_000;

const VERSION: i64 = 1;

/// Why a pass is incomplete. A fixed set, so no text of a plugin or provider,
/// which may quote a credential, reaches a log or a store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassCode {
    // A plugin reports these.
    AuthExpired,
    CredentialMissing,
    GrantRefused,
    RateLimited,
    Unavailable,
    /// The plugin gave another code or none.
    Other,
    // The host finds these.
    NotStarted,
    TimedOut,
    /// The output ended before its status line.
    Truncated,
    /// Lines that do not follow the contract, or messages with impossible times.
    Malformed,
    TooLarge,
    UnsupportedVersion,
    WrongSource,
}

impl PassCode {
    fn from_plugin(code: Option<&str>) -> Self {
        [
            Self::AuthExpired,
            Self::CredentialMissing,
            Self::GrantRefused,
            Self::RateLimited,
            Self::Unavailable,
        ]
        .into_iter()
        .find(|known| Some(known.as_str()) == code)
        .unwrap_or(Self::Other)
    }

    /// The code whose [`as_str`](Self::as_str) this is, for a store that reads it back.
    pub fn parse(code: &str) -> Option<Self> {
        [
            Self::AuthExpired,
            Self::CredentialMissing,
            Self::GrantRefused,
            Self::RateLimited,
            Self::Unavailable,
            Self::Other,
            Self::NotStarted,
            Self::TimedOut,
            Self::Truncated,
            Self::Malformed,
            Self::TooLarge,
            Self::UnsupportedVersion,
            Self::WrongSource,
        ]
        .into_iter()
        .find(|known| known.as_str() == code)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AuthExpired => "auth_expired",
            Self::CredentialMissing => "credential_missing",
            Self::GrantRefused => "grant_refused",
            Self::RateLimited => "rate_limited",
            Self::Unavailable => "unavailable",
            Self::Other => "other",
            Self::NotStarted => "not_started",
            Self::TimedOut => "timed_out",
            Self::Truncated => "truncated",
            Self::Malformed => "malformed",
            Self::TooLarge => "too_large",
            Self::UnsupportedVersion => "unsupported_version",
            Self::WrongSource => "wrong_source",
        }
    }

    /// Whether only the owner can repair it, by signing in again.
    pub fn needs_sign_in(self) -> bool {
        matches!(self, Self::AuthExpired | Self::CredentialMissing)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassStatus {
    Complete,
    /// Something is missing. A plugin may report it without a message to show,
    /// when the part it could read held none.
    Partial(PassCode),
    /// Nothing was read. This never means that there are no messages.
    Failed(PassCode),
}

/// What one pass over one source brought in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginBatch {
    pub source: SourceId,
    pub messages: Vec<ChannelMessage>,
    pub status: PassStatus,
    /// Where the plugin wants to go on. Store it only together with the messages.
    pub cursor: Option<String>,
    /// Whether the plugin has more to read from `cursor` on. `None` when it does not say.
    pub has_more: Option<bool>,
    /// Items refused as malformed or with an impossible time.
    pub rejected: u64,
    /// Items dropped unread because the owner excluded their room or source.
    pub excluded: u64,
}

impl PluginBatch {
    pub(crate) fn failed(source: SourceId, code: PassCode) -> Self {
        Self {
            source,
            messages: vec![],
            status: PassStatus::Failed(code),
            cursor: None,
            has_more: None,
            rejected: 0,
            excluded: 0,
        }
    }

    /// Records the pass. Only a complete one counts as good.
    pub fn record_in(&self, pass: &mut ChannelPass, at: SystemTime) -> bool {
        match self.status {
            PassStatus::Complete => {
                pass.record_good(at, ItemCount::Count(self.messages.len() as u64))
            }
            PassStatus::Partial(code) | PassStatus::Failed(code) => {
                pass.record_failed(at, code.as_str())
            }
        }
    }
}

/// What the host asks of a plugin, as one line on its standard input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginRequest {
    source: SourceId,
    cursor: Option<String>,
    excluded_rooms: Vec<RoomId>,
}

impl PluginRequest {
    /// `None` when the owner excluded the source, so nothing runs for it.
    pub fn new(
        source: SourceId,
        cursor: Option<String>,
        policy: &ChannelExclusionPolicy,
    ) -> Option<Self> {
        policy.allows_source(&source).then(|| Self {
            excluded_rooms: policy.rooms_of(&source).cloned().collect(),
            source,
            cursor,
        })
    }

    pub fn source(&self) -> &SourceId {
        &self.source
    }

    pub fn to_line(&self) -> String {
        let rooms: Vec<Json> = self
            .excluded_rooms
            .iter()
            .map(|room| room.as_str().into())
            .collect();
        let request = Json::object([
            ("type", "read".into()),
            ("version", Json::Int(VERSION)),
            ("source", self.source.as_str().into()),
            ("cursor", self.cursor.clone().into()),
            ("excluded_rooms", rooms.into()),
        ]);
        format!("{request}\n")
    }
}

/// Reads one batch up to its status line. The host names the source it
/// connected, so a plugin cannot hand in messages for another one.
pub fn read_plugin_batch(
    input: impl BufRead,
    source: &SourceId,
    policy: &ChannelExclusionPolicy,
    now_us: i64,
) -> PluginBatch {
    let mut lines = Lines::new(input);
    let header = match lines.next() {
        Ok(Some(Line::Text(text))) => Json::parse(&text),
        Ok(Some(Line::Refused)) => None,
        Ok(None) => return PluginBatch::failed(source.clone(), PassCode::Truncated),
        Err(code) => return PluginBatch::failed(source.clone(), code),
    };
    let refused = match &header {
        Some(header) if text(header, "type") == Some("batch") => {
            if header.get("version") != Some(&Json::Int(VERSION)) {
                Some(PassCode::UnsupportedVersion)
            } else if text(header, "source") != Some(source.as_str()) {
                Some(PassCode::WrongSource)
            } else {
                None
            }
        }
        _ => Some(PassCode::Malformed),
    };
    if let Some(code) = refused {
        return PluginBatch::failed(source.clone(), code);
    }

    let mut collected = Collected::new(source, policy, now_us);
    loop {
        let line = match lines.next() {
            Ok(Some(Line::Text(text))) => Json::parse(&text),
            Ok(Some(Line::Refused)) => None,
            Ok(None) => return collected.finish(PassStatus::Partial(PassCode::Truncated), None),
            Err(code) => return collected.finish(PassStatus::Partial(code), None),
        };
        match line.as_ref().and_then(|line| text(line, "type")) {
            Some("message") => {
                let draft = line.as_ref().and_then(|line| message(line, source));
                if let Err(code) = collected.add(draft) {
                    return collected.finish(PassStatus::Partial(code), None);
                }
            }
            Some("status") => {
                let field = |name| line.as_ref().and_then(|line| text(line, name));
                let code = PassCode::from_plugin(field("code"));
                let status = match field("status") {
                    Some("ok") => PassStatus::Complete,
                    Some("partial") => PassStatus::Partial(code),
                    Some("failed") => PassStatus::Failed(code),
                    _ => PassStatus::Partial(PassCode::Malformed),
                };
                let mut batch = collected.finish(status, field("cursor").map(str::to_owned));
                batch.has_more = match line.as_ref().and_then(|line| line.get("has_more")) {
                    Some(Json::Bool(more)) => Some(*more),
                    _ => None,
                };
                return batch;
            }
            _ => collected.rejected += 1,
        }
    }
}

fn message(line: &Json, source: &SourceId) -> Option<MessageDraft> {
    let author = line.get("author")?;
    let attachments = match present(line, "attachments") {
        None => vec![],
        Some(Json::List(items)) => items
            .iter()
            .map(|item| attachment(item, "name", "kind"))
            .collect::<Option<_>>()?,
        Some(_) => return None,
    };
    Some(MessageDraft {
        room: RoomKey::new(source.clone(), RoomId::new(text(line, "room")?).ok()?),
        room_name: optional_text(line, "room_name")?,
        native_id: NativeId::new(text(line, "native_id")?).ok()?,
        author: Author {
            id: AuthorId::new(text(author, "id")?).ok()?,
            name: optional_text(author, "name")?,
        },
        timestamp_us: match line.get("timestamp_us")? {
            Json::Int(at) => *at,
            _ => return None,
        },
        edited_us: match present(line, "edited_us") {
            None => None,
            Some(Json::Int(at)) => Some(*at),
            Some(_) => return None,
        },
        body: text(line, "body")?.to_owned(),
        attachments,
    })
}

pub(crate) fn text<'a>(value: &'a Json, name: &str) -> Option<&'a str> {
    value.get(name)?.text()
}

/// A field that is there and not `null`.
pub(crate) fn present<'a>(value: &'a Json, name: &str) -> Option<&'a Json> {
    value.get(name).filter(|value| **value != Json::Null)
}

/// The outer `None` is a field of the wrong type.
pub(crate) fn optional_text(value: &Json, name: &str) -> Option<Option<String>> {
    match present(value, name) {
        None => Some(None),
        Some(Json::Text(text)) => Some(Some(text.clone())),
        Some(_) => None,
    }
}

pub(crate) fn attachment(item: &Json, name: &str, kind: &str) -> Option<Attachment> {
    Some(Attachment {
        name: text(item, name)?.to_owned(),
        kind: optional_text(item, kind)?,
        size: match present(item, "size") {
            None => None,
            Some(Json::Int(size)) => Some(u64::try_from(*size).ok()?),
            Some(_) => return None,
        },
    })
}

/// Applies the same exclusion, checks and limits to every collector.
pub(crate) struct Collected<'a> {
    source: &'a SourceId,
    policy: &'a ChannelExclusionPolicy,
    now_us: i64,
    messages: Vec<ChannelMessage>,
    pub(crate) rejected: u64,
    excluded: u64,
}

impl<'a> Collected<'a> {
    pub(crate) fn new(
        source: &'a SourceId,
        policy: &'a ChannelExclusionPolicy,
        now_us: i64,
    ) -> Self {
        Self {
            source,
            policy,
            now_us,
            messages: vec![],
            rejected: 0,
            excluded: 0,
        }
    }

    /// `None` is an item that could not be read. Fails when the batch is full.
    pub(crate) fn add(&mut self, draft: Option<MessageDraft>) -> Result<(), PassCode> {
        let Some(draft) = draft else {
            self.rejected += 1;
            return Ok(());
        };
        if !self.policy.allows(&draft.room) {
            self.excluded += 1;
            return Ok(());
        }
        if self.messages.len() == MAX_MESSAGES {
            return Err(PassCode::TooLarge);
        }
        match ChannelMessage::new(draft, self.now_us) {
            Ok(message) => self.messages.push(message),
            Err(_) => self.rejected += 1,
        }
        Ok(())
    }

    /// Settles the status by what arrived, whatever the plugin claims.
    pub(crate) fn finish(self, status: PassStatus, cursor: Option<String>) -> PluginBatch {
        // A plugin that gave up gives no place to go on from.
        let cursor = cursor.filter(|_| !matches!(status, PassStatus::Failed(_)));
        let nothing_read = self.messages.is_empty() && self.excluded == 0;
        let status = match status {
            PassStatus::Complete if self.rejected > 0 => PassStatus::Partial(PassCode::Malformed),
            status => status,
        };
        let status = match status {
            PassStatus::Failed(code) if !nothing_read => PassStatus::Partial(code),
            PassStatus::Partial(
                code @ (PassCode::Truncated
                | PassCode::TimedOut
                | PassCode::TooLarge
                | PassCode::Malformed),
            ) if nothing_read => PassStatus::Failed(code),
            status => status,
        };
        PluginBatch {
            source: self.source.clone(),
            messages: self.messages,
            cursor,
            has_more: None,
            status,
            rejected: self.rejected,
            excluded: self.excluded,
        }
    }
}

pub(crate) enum Line {
    Text(String),
    /// Too long or not UTF-8.
    Refused,
}

/// Lines within the limits, without the blank ones.
pub(crate) struct Lines<R> {
    input: R,
    left: usize,
}

impl<R: BufRead> Lines<R> {
    pub(crate) fn new(input: R) -> Self {
        Self {
            input,
            left: MAX_BATCH_BYTES,
        }
    }

    pub(crate) fn next(&mut self) -> Result<Option<Line>, PassCode> {
        loop {
            let mut bytes = vec![];
            let mut refused = false;
            loop {
                let limit = MAX_LINE_BYTES + 1 - bytes.len();
                let read = self.read(limit, &mut bytes)?;
                if read == 0 || bytes.ends_with(b"\n") {
                    break;
                }
                if bytes.len() > MAX_LINE_BYTES {
                    // Skip the rest without keeping it.
                    refused = true;
                    bytes.clear();
                }
            }
            if refused {
                return Ok(Some(Line::Refused));
            }
            if bytes.is_empty() {
                return Ok(None);
            }
            let Ok(text) = String::from_utf8(bytes) else {
                return Ok(Some(Line::Refused));
            };
            let text = text.trim_start_matches('\u{feff}').trim();
            if !text.is_empty() {
                return Ok(Some(Line::Text(text.to_owned())));
            }
        }
    }

    fn read(&mut self, limit: usize, bytes: &mut Vec<u8>) -> Result<usize, PassCode> {
        // One byte more than allowed tells a full batch from one that ends here.
        let limit = limit.min(self.left + 1);
        let read = self
            .input
            .by_ref()
            .take(limit as u64)
            .read_until(b'\n', bytes)
            .map_err(|error| match error.kind() {
                io::ErrorKind::TimedOut => PassCode::TimedOut,
                _ => PassCode::Truncated,
            })?;
        self.left = self.left.checked_sub(read).ok_or(PassCode::TooLarge)?;
        Ok(read)
    }
}
