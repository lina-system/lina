// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Changes in both directions: what the core says changed, and what the UI must draw again.

use std::collections::VecDeque;

use serde::Deserialize;

use crate::{Cursor, MessageId};

/// One message of the events socket (`ChangeMessage` in `contracts/openapi/platform.yaml`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum ChangeMessage {
    /// The core cannot say what this client missed, so everything shown is read again.
    Resync {
        /// Where the stream goes on from.
        cursor: Cursor,
        /// Always true on the wire. It is what tells a resync from a batch.
        resync: bool,
    },
    /// What changed since the last message. An idle socket gets an empty one every few seconds.
    Batch {
        /// Where the stream goes on from.
        cursor: Cursor,
        /// The changes, oldest first.
        events: Vec<ChangeEvent>,
    },
}

/// One change: what kind of record changed and its id, never its content.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ChangeEvent {
    /// The part of the core that changed.
    pub source: EventSource,
    /// The kind of record within the source.
    pub kind: String,
    /// The id of the record. For `talk` it is the agent's id.
    pub id: String,
}

/// The part of the core a change comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventSource {
    /// Goals, tasks and to-dos, with some records of other kinds.
    Goals,
    /// A conversation of an agent.
    Talk,
    /// The agents themselves.
    Agents,
    /// A source nothing in this state shows.
    #[serde(other)]
    Other,
}

/// A part of the state that differs from what the UI last drew. It names the part; the state holds the new value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// [`ClientState::connection`](crate::ClientState::connection).
    Connection,
    /// The agents, or whether they could be read.
    Agents,
    /// The items, and so the ones that wait on the owner, or whether they could be read.
    Items,
    /// The open conversation: which one it is, which messages it holds and in what order, or whether it could be read.
    Conversation,
    /// The content of one message that stays where it is in the open conversation.
    Message(MessageId),
}

/// The changes the UI has not taken yet. A part that changes twice before the UI looks is one change.
#[derive(Debug, Default)]
pub(crate) struct ChangeQueue(VecDeque<Change>);

impl ChangeQueue {
    pub(crate) fn push(&mut self, change: Change) {
        if !self.0.contains(&change) {
            self.0.push_back(change);
        }
    }

    pub(crate) fn forget_messages(&mut self) {
        self.0.retain(|change| !matches!(change, Change::Message(_)));
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn drain(&mut self, max: usize) -> Vec<Change> {
        self.0.drain(..max.min(self.0.len())).collect()
    }
}
