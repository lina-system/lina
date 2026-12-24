// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The state a native app draws from.

mod snapshot;

use std::collections::HashMap;

pub use snapshot::Snapshot;

use crate::change::ChangeQueue;
use crate::freshness::Freshness;
use crate::resource::Resource;
use crate::{
    Agent, AgentId, Change, ChangeEvent, ChangeMessage, Conversation, ConversationKey, Cursor, EventSource, Item,
    LoadStatus, Payload, Read, ReadFailure, ReadId, ReadRequest, TalkPage, Todo,
};

/// Kinds of `goals` events that change no item. A kind this build does not know counts as one that does.
const NOT_ITEMS: [&str; 4] = ["preview", "notice", "routine", "pairing"];

/// Whether the core can be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    /// The first connection is being made.
    Connecting,
    /// Changes arrive as they happen.
    Online,
    /// The core does not answer. What is shown may be old, and the client keeps trying.
    Offline,
    /// The core refused this device's token. Nothing more is tried: the device must be paired again. The state holds
    /// nothing then, since a device that was removed keeps nothing of the owner's.
    Refused,
}

/// Everything a conversation list and one open conversation draw from.
///
/// Changes come in through `ingest_change` and `ingest`, and the UI takes what to draw again with `drain_changes`. Of
/// each part at most one read is under way, and an answer counts only if the state still waits for that read. So late
/// answers, from before a resync or for a conversation that was closed, change nothing.
#[derive(Debug)]
pub struct ClientState {
    connection: Connection,
    cursor: Option<Cursor>,
    agents: Resource<Vec<Agent>>,
    items: Resource<Vec<Item>>,
    conversation: Option<Conversation>,
    /// Every conversation that was read, and whether a resync came after its last read.
    outdated: HashMap<ConversationKey, bool>,
    changes: ChangeQueue,
    last_read: u64,
    revision: u64,
}

impl Default for ClientState {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientState {
    /// A state that knows nothing yet and wants to read everything.
    pub fn new() -> Self {
        Self {
            connection: Connection::Connecting,
            cursor: None,
            agents: Resource::due(),
            items: Resource::due(),
            conversation: None,
            outdated: HashMap::new(),
            changes: ChangeQueue::default(),
            last_read: 0,
            revision: 0,
        }
    }

    /// Whether everything shown matches the core as of the cursor: no read is due, under way or failed.
    pub fn is_settled(&self) -> bool {
        self.cursor.is_some()
            && self.agents.freshness.is_fresh()
            && self.items.freshness.is_fresh()
            && self.conversation.as_ref().is_none_or(|open| open.latest.is_fresh())
    }

    /// Goes up whenever [`snapshot`](Self::snapshot) may have changed.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether the core can be reached.
    pub fn connection(&self) -> Connection {
        self.connection
    }

    /// Where to go on in the change stream after a reconnect.
    pub fn cursor(&self) -> Option<&Cursor> {
        self.cursor.as_ref()
    }

    /// The agents, in the core's order.
    pub fn agents(&self) -> &[Agent] {
        self.agents.data.as_deref().unwrap_or_default()
    }

    /// How the last read of the agents went.
    pub fn agents_status(&self) -> LoadStatus {
        self.agents.status()
    }

    /// The goals, tasks and to-dos that are not finished, in the core's order.
    pub fn items(&self) -> &[Item] {
        self.items.data.as_deref().unwrap_or_default()
    }

    /// How the last read of the items went.
    pub fn items_status(&self) -> LoadStatus {
        self.items.status()
    }

    /// The to-dos that wait on the owner.
    pub fn waiting(&self) -> impl Iterator<Item = (&Item, &Todo)> {
        self.items()
            .iter()
            .filter_map(|item| Some((item, item.waiting_todo()?)))
    }

    /// The open conversation.
    pub fn conversation(&self) -> Option<&Conversation> {
        self.conversation.as_ref()
    }

    /// Opens a conversation in place of the one that is open. Opening the same one again changes nothing.
    pub fn open_conversation(&mut self, key: ConversationKey) {
        if self.conversation.as_ref().is_some_and(|open| *open.key() == key) {
            return;
        }
        let outdated = self.outdated.get(&key).copied().unwrap_or_default();
        self.switch(Some(if outdated {
            Conversation::open_outdated(key)
        } else {
            Conversation::open(key)
        }));
    }

    /// Closes the open conversation.
    pub fn close_conversation(&mut self) {
        if self.conversation.is_some() {
            self.switch(None);
        }
    }

    /// Asks for the page before the first message held. Does nothing when there is none or it is being read.
    pub fn request_older(&mut self) {
        if let Some(open) = &mut self.conversation
            && open.has_older()
            && !open.is_loading_older()
        {
            open.older.mark_due();
        }
    }

    /// Asks for the newest messages of a conversation, if it is the open one.
    pub fn refresh_conversation(&mut self, key: &ConversationKey) {
        if let Some(open) = self.conversation.as_mut().filter(|open| open.key() == key) {
            open.latest.mark_due();
        }
    }

    /// Asks again for what could not be read.
    pub fn retry_failed(&mut self) {
        self.agents.freshness.retry();
        self.items.freshness.retry();
        if let Some(open) = &mut self.conversation {
            open.latest.retry();
            open.older.retry();
        }
    }

    /// Records whether the core can be reached. [`Connection::Refused`] also forgets everything held.
    pub fn set_connection(&mut self, connection: Connection) {
        if self.connection == connection {
            return;
        }
        if connection == Connection::Refused {
            *self = Self {
                last_read: self.last_read,
                revision: self.revision,
                ..Self::new()
            };
            self.note_all();
        }
        self.connection = connection;
        self.changes.push(Change::Connection);
    }

    /// Takes a message of the events socket and marks what it makes old.
    pub fn ingest_change(&mut self, message: ChangeMessage) {
        let first = self.cursor.is_none();
        match message {
            ChangeMessage::Resync { cursor, .. } => {
                self.move_to(cursor);
                self.agents.freshness.restart();
                self.items.freshness.restart();
                if let Some(open) = &mut self.conversation {
                    open.resync();
                }
                self.outdated.values_mut().for_each(|outdated| *outdated = true);
                self.note_all();
            }
            ChangeMessage::Batch { cursor, events } => {
                self.move_to(cursor);
                if first {
                    // The stream starts here, and what was read before it may have changed in between.
                    self.agents.freshness.mark_due();
                    self.items.freshness.mark_due();
                    if let Some(open) = &mut self.conversation {
                        open.latest.mark_due();
                    }
                }
                for event in &events {
                    self.mark_changed(event);
                }
            }
        }
    }

    /// The reads that are due. Each is now under way and is given out once.
    pub fn begin_reads(&mut self) -> Vec<Read> {
        let mut reads = Vec::new();
        let last = &mut self.last_read;
        let mut begin = |freshness: &mut Freshness, request: ReadRequest| {
            let id = ReadId(last.wrapping_add(1));
            let begun = freshness.begin(id);
            if begun {
                *last = id.0;
                reads.push(Read { id, request });
            }
            begun
        };
        begin(&mut self.agents.freshness, ReadRequest::Agents);
        begin(&mut self.items.freshness, ReadRequest::Items);
        if let Some(open) = &mut self.conversation {
            let conversation = open.key().clone();
            let latest = ReadRequest::Talk {
                conversation: conversation.clone(),
                before: None,
                limit: open.latest_limit(),
            };
            if begin(&mut open.latest, latest) && open.older.is_reading() {
                // It may bring what the newest page no longer has. It is asked for again after that page.
                open.older = Freshness::due();
            }
            if !open.latest.is_reading() {
                let before = open.next_before().cloned();
                let limit = Conversation::older_limit();
                begin(
                    &mut open.older,
                    ReadRequest::Talk {
                        conversation,
                        before,
                        limit,
                    },
                );
            }
        }
        reads
    }

    /// Takes the answer to a read. One the state no longer waits for is dropped.
    pub fn ingest(&mut self, read: ReadId, payload: Payload) {
        // Even an answer that brings nothing new can complete the snapshot.
        self.revision = self.revision.wrapping_add(1);
        match payload {
            Payload::Agents(list) => {
                if self.agents.settle(read, Ok(list.agents)) {
                    self.note(Change::Agents);
                }
            }
            Payload::Items(list) => {
                if self.items.settle(read, Ok(list.items)) {
                    self.note(Change::Items);
                }
            }
            Payload::Talk(page) => self.ingest_page(read, page),
        }
    }

    /// Records that a read brought nothing. What an earlier read brought stays.
    pub fn fail(&mut self, read: ReadId, failure: ReadFailure) {
        if self.agents.settle(read, Err(failure)) {
            self.note(Change::Agents);
        }
        if self.items.settle(read, Err(failure)) {
            self.note(Change::Items);
        }
        let failed = self
            .conversation
            .as_mut()
            .is_some_and(|open| open.latest.settle(read, Err(failure)) || open.older.settle(read, Err(failure)));
        if failed {
            self.note(Change::Conversation);
        }
    }

    /// Whether the UI has changes to take.
    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }

    /// Takes up to `max` changes, oldest first. The rest stay for the next call.
    pub fn drain_changes(&mut self, max: usize) -> Vec<Change> {
        self.changes.drain(max)
    }

    fn ingest_page(&mut self, read: ReadId, page: TalkPage) {
        let Some(open) = &mut self.conversation else {
            return;
        };
        let was = open.status();
        let mut changes = Vec::new();
        if open.latest.settle(read, Ok(())) {
            self.outdated.insert(open.key().clone(), false);
            changes = open.commit_latest(page);
            if open.status() != was {
                changes.push(Change::Conversation);
            }
        } else if open.older.settle(read, Ok(())) {
            open.commit_older(page);
            changes.push(Change::Conversation);
        }
        for change in changes {
            self.note(change);
        }
    }

    fn mark_changed(&mut self, event: &ChangeEvent) {
        match event.source {
            EventSource::Goals if NOT_ITEMS.contains(&event.kind.as_str()) => {}
            EventSource::Goals => self.items.freshness.mark_due(),
            EventSource::Agents => self.agents.freshness.mark_due(),
            EventSource::Talk => {
                // The list shows when each agent last had a message.
                self.agents.freshness.mark_due();
                let agent = AgentId::new(event.id.as_str());
                if let Some(open) = &mut self.conversation
                    && open.agent().is_none_or(|with| *with == agent)
                {
                    open.latest.mark_due();
                }
            }
            EventSource::Other => {}
        }
    }

    fn switch(&mut self, to: Option<Conversation>) {
        self.conversation = to;
        self.changes.forget_messages();
        self.note(Change::Conversation);
    }

    fn move_to(&mut self, cursor: Cursor) {
        if self.cursor.as_ref() != Some(&cursor) {
            self.cursor = Some(cursor);
            self.revision = self.revision.wrapping_add(1);
        }
    }

    fn note_all(&mut self) {
        for change in [Change::Agents, Change::Items, Change::Conversation] {
            self.note(change);
        }
    }

    fn note(&mut self, change: Change) {
        self.changes.push(change);
        self.revision = self.revision.wrapping_add(1);
    }
}
