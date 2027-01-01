// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::time::SystemTime;

use super::exclusion::{ChannelExclusionPolicy, Exclusion};
use super::message::{ChannelMessage, ChannelOriginalRef, MessageUid, RoomKey, SourceId};
use super::pass::{PassCode, PluginBatch};

/// Keeps channel messages of one holder and answers reads over them.
///
/// The store owns the exclusion policy so that no read can go around it. An
/// excluded message is as absent as one that was never collected: no list,
/// count, page or context shows it, from the moment `exclude` returns. It stays
/// stored, so taking the exclusion back shows it again.
///
/// Messages are ordered by time, then by native id with a shorter id first,
/// which puts numeric ids in numeric order.
pub trait ChannelStore {
    type Error;

    fn exclusions(&self) -> Result<ChannelExclusionPolicy, Self::Error>;

    /// Returns whether this changed the policy.
    fn exclude(&mut self, exclusion: Exclusion) -> Result<bool, Self::Error>;

    fn include(&mut self, exclusion: &Exclusion) -> Result<bool, Self::Error>;

    /// Stores each message once. A later edit replaces the text and a late
    /// copy of an earlier version changes nothing.
    fn ingest(
        &mut self,
        messages: Vec<ChannelMessage>,
        received_at: SystemTime,
    ) -> Result<IngestReport, Self::Error>;

    /// Where the next pass over a source goes on. `None` before the first one.
    /// Opaque: only the plugin that gave it can read it.
    fn cursor(&self, source: &SourceId) -> Result<Option<String>, Self::Error>;

    /// Stores the messages of a pass, how it went and its cursor, all or nothing.
    /// A cursor without its messages would skip them for good.
    ///
    /// A batch without a cursor keeps the stored one. So does a batch of an excluded
    /// source, whose messages are dropped and can be read once it is allowed again.
    fn store_batch(
        &mut self,
        batch: PluginBatch,
        received_at: SystemTime,
    ) -> Result<IngestReport, Self::Error>;

    /// The sources whose last stored pass was not complete, without the excluded ones.
    /// It outlives a restart like the messages, or a stopped collector would then look
    /// like a room where nobody writes.
    fn incomplete(&self) -> Result<Vec<(SourceId, PassCode)>, Self::Error>;

    /// Rooms with a message, the most recently active first.
    fn list_rooms(&self) -> Result<Vec<RoomSummary>, Self::Error>;

    /// Newest first.
    fn search(&self, query: &SearchQuery) -> Result<Page, Self::Error>;

    /// The messages around one message in its own room. `None` when the
    /// message is unknown or excluded.
    fn room_context(
        &self,
        uid: &MessageUid,
        before: usize,
        after: usize,
    ) -> Result<Option<RoomContext>, Self::Error>;

    /// Newest first, from one room or from all of them.
    fn recent_messages(&self, room: Option<&RoomKey>, limit: usize) -> Result<Page, Self::Error> {
        self.search(&SearchQuery {
            room: room.cloned(),
            limit,
            ..SearchQuery::default()
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IngestReport {
    pub stored: u64,
    pub revised: u64,
    pub duplicate: u64,
    pub excluded: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomSummary {
    pub key: RoomKey,
    /// The name its newest named message gives.
    pub name: Option<String>,
    pub messages: u64,
    pub latest_us: i64,
}

/// Every filter that is set must match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    /// Words that must all occur in the text or an attachment name, in any
    /// order and letter case. Blank matches every message.
    pub text: String,
    pub source: Option<SourceId>,
    pub room: Option<RoomKey>,
    /// The sender's exact id, or a part of their name in any letter case.
    pub author: Option<String>,
    pub since_us: Option<i64>,
    /// Not included.
    pub until_us: Option<i64>,
    pub limit: usize,
}

impl Default for SearchQuery {
    fn default() -> Self {
        Self {
            text: String::new(),
            source: None,
            room: None,
            author: None,
            since_us: None,
            until_us: None,
            limit: 20,
        }
    }
}

/// A stored message and the original it answers for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredMessage {
    pub message: ChannelMessage,
    pub original: ChannelOriginalRef,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub messages: Vec<StoredMessage>,
    /// Whether the limit cut off further matches.
    pub more: bool,
}

/// Both sides run from older to newer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomContext {
    pub before: Vec<StoredMessage>,
    pub message: StoredMessage,
    pub after: Vec<StoredMessage>,
}
