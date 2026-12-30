// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::SystemTime;

use crate::exclusion::{ChannelExclusionPolicy, Exclusion};
use crate::message::{ChannelMessage, ChannelOriginalRef, MessageUid, RoomKey, SourceId};
use crate::plugin::{PassCode, PassStatus, PluginBatch};
use crate::sdk::Holder;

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

impl SearchQuery {
    fn matches(&self, message: &ChannelMessage) -> bool {
        let contains = |text: &str, word: &str| text.to_lowercase().contains(word);
        self.source
            .as_ref()
            .is_none_or(|source| *source == message.room.source)
            && self.room.as_ref().is_none_or(|room| *room == message.room)
            && self.since_us.is_none_or(|at| message.timestamp_us >= at)
            && self.until_us.is_none_or(|at| message.timestamp_us < at)
            && self.author.as_ref().is_none_or(|author| {
                let name = message.author.name.as_deref().unwrap_or_default();
                message.author.id.as_str() == author
                    || (!author.trim().is_empty()
                        && contains(name, author.trim().to_lowercase().as_str()))
            })
            && self.text.to_lowercase().split_whitespace().all(|word| {
                contains(&message.body, word)
                    || message
                        .attachments
                        .iter()
                        .any(|attachment| contains(&attachment.name, word))
            })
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

/// Loses everything on exit. A store that keeps the messages reads them back into one of these.
#[derive(Clone, Debug)]
pub struct MemoryChannelStore {
    holder: Holder,
    policy: ChannelExclusionPolicy,
    messages: BTreeMap<MessageUid, StoredMessage>,
    incomplete: BTreeMap<SourceId, PassCode>,
    cursors: BTreeMap<SourceId, String>,
}

impl MemoryChannelStore {
    pub fn new(holder: Holder) -> Self {
        Self {
            holder,
            policy: ChannelExclusionPolicy::default(),
            messages: BTreeMap::new(),
            incomplete: BTreeMap::new(),
            cursors: BTreeMap::new(),
        }
    }

    /// What storing `messages` would change: the latest version of each message that is new or
    /// edited, once. For a store that has to write it down before it shows it.
    pub fn changes(&self, messages: Vec<ChannelMessage>) -> (Vec<ChannelMessage>, IngestReport) {
        let mut report = IngestReport::default();
        let mut changes = BTreeMap::<MessageUid, ChannelMessage>::new();
        for message in messages {
            // The owner may have excluded the room since the pass began.
            if !self.policy.allows(&message.room) {
                report.excluded += 1;
                continue;
            }
            let uid = message.uid();
            let stored = || self.messages.get(&uid).map(|stored| &stored.message);
            match changes.get(&uid).or_else(stored) {
                Some(kept) if kept.edited_us >= message.edited_us => {
                    report.duplicate += 1;
                    continue;
                }
                Some(_) => report.revised += 1,
                None => report.stored += 1,
            }
            changes.insert(uid, message);
        }
        (changes.into_values().collect(), report)
    }

    /// Whether the message is stored, also when the owner excluded it.
    pub fn contains(&self, uid: &MessageUid) -> bool {
        self.messages.contains_key(uid)
    }

    /// The only way to the messages for a read. Oldest first.
    fn visible(&self) -> Vec<&StoredMessage> {
        let mut messages: Vec<_> = self
            .messages
            .values()
            .filter(|stored| self.policy.allows(&stored.message.room))
            .collect();
        messages.sort_by_key(|stored| {
            let id = stored.message.native_id.as_str();
            (
                stored.message.timestamp_us,
                id.len(),
                id,
                &stored.message.room,
            )
        });
        messages
    }
}

impl ChannelStore for MemoryChannelStore {
    type Error = Infallible;

    fn exclusions(&self) -> Result<ChannelExclusionPolicy, Infallible> {
        Ok(self.policy.clone())
    }

    fn exclude(&mut self, exclusion: Exclusion) -> Result<bool, Infallible> {
        Ok(self.policy.exclude(exclusion))
    }

    fn include(&mut self, exclusion: &Exclusion) -> Result<bool, Infallible> {
        Ok(self.policy.include(exclusion))
    }

    fn ingest(
        &mut self,
        messages: Vec<ChannelMessage>,
        received_at: SystemTime,
    ) -> Result<IngestReport, Infallible> {
        let (changes, report) = self.changes(messages);
        for message in changes {
            let original = message.original(self.holder.clone(), received_at);
            let stored = StoredMessage { message, original };
            self.messages.insert(stored.message.uid(), stored);
        }
        Ok(report)
    }

    fn cursor(&self, source: &SourceId) -> Result<Option<String>, Infallible> {
        Ok(self.cursors.get(source).cloned())
    }

    fn store_batch(
        &mut self,
        batch: PluginBatch,
        received_at: SystemTime,
    ) -> Result<IngestReport, Infallible> {
        if let Some(cursor) = batch.cursor
            && self.policy.allows_source(&batch.source)
        {
            self.cursors.insert(batch.source.clone(), cursor);
        }
        match batch.status {
            PassStatus::Complete => self.incomplete.remove(&batch.source),
            PassStatus::Partial(code) | PassStatus::Failed(code) => {
                self.incomplete.insert(batch.source, code)
            }
        };
        self.ingest(batch.messages, received_at)
    }

    fn incomplete(&self) -> Result<Vec<(SourceId, PassCode)>, Infallible> {
        let known = self.incomplete.iter();
        Ok(known
            .filter(|(source, _)| self.policy.allows_source(source))
            .map(|(source, code)| (source.clone(), *code))
            .collect())
    }

    fn list_rooms(&self) -> Result<Vec<RoomSummary>, Infallible> {
        let mut rooms = BTreeMap::<&RoomKey, RoomSummary>::new();
        for StoredMessage { message, .. } in self.visible() {
            let room = rooms.entry(&message.room).or_insert_with(|| RoomSummary {
                key: message.room.clone(),
                name: None,
                messages: 0,
                latest_us: message.timestamp_us,
            });
            room.messages += 1;
            room.latest_us = message.timestamp_us;
            if message.room_name.is_some() {
                room.name.clone_from(&message.room_name);
            }
        }
        let mut rooms: Vec<_> = rooms.into_values().collect();
        rooms.sort_by_key(|room| Reverse(room.latest_us));
        Ok(rooms)
    }

    fn search(&self, query: &SearchQuery) -> Result<Page, Infallible> {
        let visible = self.visible();
        let mut matches = visible
            .into_iter()
            .rev()
            .filter(|stored| query.matches(&stored.message));
        let messages = matches.by_ref().take(query.limit).cloned().collect();
        Ok(Page {
            messages,
            more: matches.next().is_some(),
        })
    }

    fn room_context(
        &self,
        uid: &MessageUid,
        before: usize,
        after: usize,
    ) -> Result<Option<RoomContext>, Infallible> {
        let mut room = self.visible();
        room.retain(|stored| stored.message.room == uid.room);
        let Some(at) = room
            .iter()
            .position(|stored| stored.message.native_id == uid.native_id)
        else {
            return Ok(None);
        };
        let copy = |part: &[&StoredMessage]| part.iter().copied().cloned().collect();
        Ok(Some(RoomContext {
            before: copy(&room[at.saturating_sub(before)..at]),
            message: room[at].clone(),
            after: copy(&room[at + 1..][..after.min(room.len() - at - 1)]),
        }))
    }
}
