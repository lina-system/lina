// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::time::SystemTime;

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
