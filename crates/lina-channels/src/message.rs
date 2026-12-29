// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::fmt;
use std::ops::Deref;
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use crate::redact::redact;
use crate::sdk::{Holder, OriginalRef};

const MAX_ID_BYTES: usize = 512;
/// How far a source's clock may run ahead of ours.
const CLOCK_TOLERANCE_US: i64 = 5 * 60 * 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidId;

impl fmt::Display for InvalidId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("identifier is blank, too long or has control characters")
    }
}

impl std::error::Error for InvalidId {}

macro_rules! ids {
    ($($(#[$doc:meta])* $name:ident),+ $(,)?) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            /// Keeps the id byte for byte. Trimming could merge two distinct ids.
            pub fn new(value: impl Into<String>) -> Result<Self, InvalidId> {
                let value = value.into();
                if value.trim().is_empty()
                    || value.len() > MAX_ID_BYTES
                    || value.chars().any(char::is_control)
                {
                    return Err(InvalidId);
                }
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
    )+};
}

ids!(
    /// One connected account of one messenger, such as `discord/1234`.
    /// It is the `instance` of an [`OriginalRef`].
    SourceId,
    /// A room as its source names it. Unique only within that source.
    RoomId,
    /// A message as its source names it. Unique only within its room.
    NativeId,
    /// A sender as the source names them.
    AuthorId,
);

/// A room together with the source that gives its id a meaning.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoomKey {
    pub source: SourceId,
    pub room: RoomId,
}

impl RoomKey {
    pub fn new(source: SourceId, room: RoomId) -> Self {
        Self { source, room }
    }
}

/// Names one message across every source. Collecting a message again gives the
/// same UID, and so does an edit of it.
///
/// The text form prefixes the source and room with their byte lengths, so no
/// two messages share one.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MessageUid {
    pub room: RoomKey,
    pub native_id: NativeId,
}

impl fmt::Display for MessageUid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let source = self.room.source.as_str();
        let room = self.room.room.as_str();
        let native_id = self.native_id.as_str();
        write!(
            f,
            "{}:{source}{}:{room}{native_id}",
            source.len(),
            room.len()
        )
    }
}

impl FromStr for MessageUid {
    type Err = InvalidId;

    fn from_str(text: &str) -> Result<Self, InvalidId> {
        fn part(text: &str) -> Option<(&str, &str)> {
            let (length, rest) = text.split_once(':')?;
            rest.split_at_checked(length.parse().ok()?)
        }
        let (source, rest) = part(text).ok_or(InvalidId)?;
        let (room, native_id) = part(rest).ok_or(InvalidId)?;
        let uid = Self {
            room: RoomKey::new(SourceId::new(source)?, RoomId::new(room)?),
            native_id: NativeId::new(native_id)?,
        };
        // A length such as `+1` or `01` would give one message a second name.
        if uid.to_string() == text {
            Ok(uid)
        } else {
            Err(InvalidId)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Author {
    pub id: AuthorId,
    pub name: Option<String>,
}

/// What a message says about a file. The file itself and its address stay at the source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    pub kind: Option<String>,
    pub size: Option<u64>,
}

/// What a collector reports, before the checks of [`ChannelMessage::new`].
#[derive(Clone, PartialEq, Eq)]
pub struct MessageDraft {
    pub room: RoomKey,
    pub room_name: Option<String>,
    pub native_id: NativeId,
    pub author: Author,
    /// Microseconds since the Unix epoch.
    pub timestamp_us: i64,
    /// When the author last edited it. Orders the versions of one message.
    pub edited_us: Option<i64>,
    pub body: String,
    pub attachments: Vec<Attachment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageError {
    /// A time at or before the Unix epoch.
    InvalidTime,
    /// A time further ahead than clocks usually disagree. Kept, it would stay
    /// the newest message, or the newest edit, for as long as the clock was wrong.
    FutureTime,
}

/// A checked message with known secrets masked. Its fields can be read and not changed.
#[derive(Clone, PartialEq, Eq)]
pub struct ChannelMessage(MessageDraft);

impl ChannelMessage {
    pub fn new(mut draft: MessageDraft, now_us: i64) -> Result<Self, MessageError> {
        for time in [Some(draft.timestamp_us), draft.edited_us]
            .into_iter()
            .flatten()
        {
            if time <= 0 {
                return Err(MessageError::InvalidTime);
            }
            if time > now_us.saturating_add(CLOCK_TOLERANCE_US) {
                return Err(MessageError::FutureTime);
            }
        }
        // PostgreSQL text cannot hold a NUL, and one could split a secret's label.
        let clean = |text: &str| redact(&text.replace('\0', ""));
        draft.body = clean(&draft.body);
        for name in [&mut draft.room_name, &mut draft.author.name]
            .into_iter()
            .flatten()
        {
            *name = clean(name);
        }
        for attachment in &mut draft.attachments {
            attachment.name = clean(&attachment.name);
            attachment.kind = attachment.kind.as_deref().map(clean);
        }
        Ok(Self(draft))
    }

    pub fn uid(&self) -> MessageUid {
        MessageUid {
            room: self.room.clone(),
            native_id: self.native_id.clone(),
        }
    }

    /// The version of the message, as in [`OriginalRef::revision`].
    pub fn revision(&self) -> String {
        match self.edited_us {
            Some(at) => format!("edited:{at}"),
            None => "original".to_owned(),
        }
    }

    pub fn original(&self, holder: Holder, received_at: SystemTime) -> ChannelOriginalRef {
        // Checked positive in `new`.
        let sent = Duration::from_micros(self.timestamp_us.unsigned_abs());
        ChannelOriginalRef {
            room: self.room.room.clone(),
            original: OriginalRef::new(
                self.room.source.as_str(),
                self.native_id.as_str(),
                self.revision(),
                SystemTime::UNIX_EPOCH + sent,
                received_at,
                holder,
            ),
        }
    }
}

impl Deref for ChannelMessage {
    type Target = MessageDraft;

    fn deref(&self) -> &MessageDraft {
        &self.0
    }
}

// Message text stays out of logs.
impl fmt::Debug for ChannelMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelMessage")
            .field("uid", &self.uid().to_string())
            .field("revision", &self.revision())
            .finish_non_exhaustive()
    }
}

/// The original behind a message. The room belongs to it because some
/// messengers repeat a message id in another room.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelOriginalRef {
    pub room: RoomId,
    pub original: OriginalRef,
}
