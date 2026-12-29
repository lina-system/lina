// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::num::NonZeroU64;
use std::time::SystemTime;

pub use crate::discord::read_discord_jsonl;
pub use crate::exclusion::{ChannelExclusionPolicy, Exclusion};
pub use crate::imessage::read_imessage_jsonl;
pub use crate::message::{
    Attachment, Author, AuthorId, ChannelMessage, ChannelOriginalRef, InvalidId, MessageDraft,
    MessageError, MessageUid, NativeId, RoomId, RoomKey, SourceId,
};
pub use crate::plugin::{
    MAX_BATCH_BYTES, MAX_LINE_BYTES, MAX_MESSAGES, PassCode, PassStatus, PluginBatch,
    PluginRequest, read_plugin_batch,
};
pub use crate::process::PluginCommand;
pub use crate::redact::redact;
pub use crate::store::{
    ChannelStore, IngestReport, MemoryChannelStore, Page, RoomContext, RoomSummary, SearchQuery,
    StoredMessage,
};

/// Which domain keeps an original (`docs/core/capture.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceOwner {
    Channels,
}

/// Whose data an original is, as in the store's holder scopes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Holder {
    Owner,
    Person(String),
    Group(String),
}

/// The part of a channels original that names it. Times are not identity:
/// a retry of one event is the same original, while another revision,
/// holder, instance or native event is a different one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OriginalIdentity<'a> {
    pub source_owner: SourceOwner,
    pub instance: &'a str,
    pub native_event_id: &'a str,
    pub revision: &'a str,
    pub holder: &'a Holder,
}

/// One channels-owned original.
///
/// The source owner is always `channels`, including a messenger message the
/// owner wrote. The two times describe the original and are not identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalRef {
    /// The one account it came from.
    pub instance: String,
    /// The id the messenger gives the event.
    pub native_event_id: String,
    /// Which version of that event this is.
    pub revision: String,
    /// When it happened or was seen at the source.
    pub observed_at: SystemTime,
    /// When the core first kept it.
    pub received_at: SystemTime,
    /// Whose data it is.
    pub holder: Holder,
}

impl OriginalRef {
    pub const SOURCE_OWNER: SourceOwner = SourceOwner::Channels;

    pub fn new(
        instance: impl Into<String>,
        native_event_id: impl Into<String>,
        revision: impl Into<String>,
        observed_at: SystemTime,
        received_at: SystemTime,
        holder: Holder,
    ) -> Self {
        Self {
            instance: instance.into(),
            native_event_id: native_event_id.into(),
            revision: revision.into(),
            observed_at,
            received_at,
            holder,
        }
    }

    pub fn source_owner(&self) -> SourceOwner {
        Self::SOURCE_OWNER
    }

    pub fn identity(&self) -> OriginalIdentity<'_> {
        OriginalIdentity {
            source_owner: self.source_owner(),
            instance: &self.instance,
            native_event_id: &self.native_event_id,
            revision: &self.revision,
            holder: &self.holder,
        }
    }

    /// Retries retain the original receipt time. An edit is a distinct original.
    pub fn keep_first(kept: &Self, arriving: Self) -> Self {
        if kept.identity() == arriving.identity() {
            kept.clone()
        } else {
            arriving
        }
    }

    /// Hands this original to a conversation by reference only.
    pub fn handoff(&self) -> ConversationHandoff {
        ConversationHandoff {
            original: self.clone(),
        }
    }
}

/// A messenger message handed to a conversation. It carries only the
/// reference; the original stays channels-owned, also when the owner wrote
/// the messenger message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationHandoff {
    original: OriginalRef,
}

impl ConversationHandoff {
    pub fn original(&self) -> &OriginalRef {
        &self.original
    }

    pub fn into_original(self) -> OriginalRef {
        self.original
    }
}

/// How many items a successful pass reported. Zero is a known empty pass;
/// unknown is a pass that did not report a count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemCount {
    Count(u64),
    Unknown,
}

/// The latest successful pass for one channel on one machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoodPass {
    pub at: SystemTime,
    pub items: ItemCount,
}

/// The latest failed pass for one channel on one machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedPass {
    pub at: SystemTime,
    pub code: String,
}

/// The latest good and failed passes of one channel on one machine.
///
/// Both are retained independently. A report older than the stored report
/// of its kind is ignored, so out-of-order delivery cannot replace a newer
/// pass with an older one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelPass {
    pub channel: String,
    pub machine: String,
    latest_good: Option<GoodPass>,
    latest_failed: Option<FailedPass>,
    latest_gap: Option<ChannelGap>,
}

impl ChannelPass {
    pub fn new(channel: impl Into<String>, machine: impl Into<String>) -> Self {
        Self {
            channel: channel.into(),
            machine: machine.into(),
            latest_good: None,
            latest_failed: None,
            latest_gap: None,
        }
    }

    /// Records a successful pass. Returns whether it became the latest.
    pub fn record_good(&mut self, at: SystemTime, items: ItemCount) -> bool {
        if self.latest_good.as_ref().is_some_and(|pass| at <= pass.at) {
            return false;
        }
        self.latest_good = Some(GoodPass { at, items });
        true
    }

    /// Records a failed pass. Returns whether it became the latest.
    pub fn record_failed(&mut self, at: SystemTime, code: impl Into<String>) -> bool {
        if self
            .latest_failed
            .as_ref()
            .is_some_and(|pass| at <= pass.at)
        {
            return false;
        }
        self.latest_failed = Some(FailedPass {
            at,
            code: code.into(),
        });
        true
    }

    /// A reader can report a gap even on a successful pass. Only the last
    /// reported interval is available, just like the provider cursor.
    pub fn record_gap(&mut self, gap: ChannelGap) -> bool {
        if gap.after.is_some_and(|start| start >= gap.before)
            || self
                .latest_gap
                .as_ref()
                .is_some_and(|old| old.before >= gap.before)
        {
            return false;
        }
        self.latest_gap = Some(gap);
        true
    }

    pub fn latest_gap(&self) -> Option<&ChannelGap> {
        self.latest_gap.as_ref()
    }

    /// An initial scan with no lower bound cannot locate a gap at a specific
    /// time. Neither a failure nor an empty result establishes one on its own.
    pub fn silence_at(&self, at: SystemTime) -> Silence<'_> {
        match self.latest_gap() {
            Some(gap)
                if gap
                    .after
                    .is_some_and(|start| start <= at && at < gap.before) =>
            {
                Silence::Gap(gap)
            }
            _ => Silence::NotKnown,
        }
    }

    pub fn latest_good(&self) -> Option<&GoodPass> {
        self.latest_good.as_ref()
    }

    pub fn latest_failed(&self) -> Option<&FailedPass> {
        self.latest_failed.as_ref()
    }
}

/// What kind of logged gap bounds a span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GapKind {
    /// Listed items the reader could not fetch; the count is known and positive.
    Unavailable { count: NonZeroU64 },
    /// Provider history the reader can no longer establish; the count is unknown.
    UnknownHistory,
}

/// An incomplete scan. When known, the scan interval is [after, before).
///
/// `after` is absent when the reader had no lower bound. A gap says that
/// items or coverage were not established, not that messages are missing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelGap {
    pub after: Option<SystemTime>,
    pub before: SystemTime,
    pub kind: GapKind,
}

impl ChannelGap {
    pub fn unavailable(after: Option<SystemTime>, before: SystemTime, count: NonZeroU64) -> Self {
        Self {
            after,
            before,
            kind: GapKind::Unavailable { count },
        }
    }

    pub fn unknown_history(after: SystemTime, before: SystemTime) -> Self {
        Self {
            after: Some(after),
            before,
            kind: GapKind::UnknownHistory,
        }
    }
}

/// Evidence for an interval of silence, independent of pass item counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Silence<'a> {
    Gap(&'a ChannelGap),
    NotKnown,
}
