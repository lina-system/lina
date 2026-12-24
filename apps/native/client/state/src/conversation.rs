// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The open conversation: the newest messages, and older pages in front of them.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::freshness::Freshness;
use crate::{AgentId, Change, ItemId, LoadStatus, Message, MessageId, PartialReply, TalkPage};

/// How many of the newest messages are kept for the next start.
const SAVED_MESSAGES: usize = 100;

/// How many messages a page holds, and how many new ones a read has room for beside the ones held.
const PAGE: usize = 50;

/// The most messages the core gives in one page (`contracts/openapi/talk.yaml`).
const LARGEST_PAGE: usize = 500;

/// Which conversation. An agent's chat and each of its goals are separate conversations.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationKey {
    /// The chat with an agent.
    Agent(AgentId),
    /// The thread of a goal, or the replies to a to-do.
    Item(ItemId),
}

/// The part of a conversation that is kept for the next start.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedConversation {
    key: ConversationKey,
    agent: AgentId,
    messages: Vec<Message>,
    next_before: Option<MessageId>,
}

impl SavedConversation {
    pub(crate) fn key(&self) -> &ConversationKey {
        &self.key
    }
}

/// The conversation that is open.
#[derive(Debug)]
pub struct Conversation {
    key: ConversationKey,
    /// Known from the first page on.
    agent: Option<AgentId>,
    messages: Vec<Message>,
    replies: Vec<PartialReply>,
    next_before: Option<MessageId>,
    /// The next page takes the place of every message: nothing says the ones held are still right.
    replace: bool,
    /// An app may still draw messages from an earlier visit, which a resync made old.
    old_on_screen: bool,
    pub(crate) latest: Freshness,
    pub(crate) older: Freshness,
}

impl Conversation {
    pub(crate) fn open(key: ConversationKey) -> Self {
        Self {
            key,
            agent: None,
            messages: Vec::new(),
            replies: Vec::new(),
            next_before: None,
            replace: false,
            old_on_screen: false,
            latest: Freshness::due(),
            older: Freshness::fresh(),
        }
    }

    /// Opens one that was read before a resync and not since.
    pub(crate) fn open_outdated(key: ConversationKey) -> Self {
        let mut conversation = Self::open(key);
        conversation.old_on_screen = true;
        conversation.latest.restart();
        conversation
    }

    pub(crate) fn restore(saved: SavedConversation) -> Self {
        Self {
            agent: Some(saved.agent),
            messages: saved.messages,
            next_before: saved.next_before,
            latest: Freshness::fresh(),
            ..Self::open(saved.key)
        }
    }

    /// None while a read is due, under way or failed: the messages may be behind the cursor then.
    pub(crate) fn save(&self) -> Option<SavedConversation> {
        let agent = self.agent.clone().filter(|_| self.latest.is_fresh())?;
        let cut = self.messages.len().saturating_sub(SAVED_MESSAGES);
        let messages = self.messages.get(cut..).unwrap_or_default().to_vec();
        let next_before = match messages.first() {
            Some(first) if cut > 0 => Some(first.id.clone()),
            Some(_) | None => self.next_before.clone(),
        };
        Some(SavedConversation {
            key: self.key.clone(),
            agent,
            messages,
            next_before,
        })
    }

    /// Which conversation it is.
    pub fn key(&self) -> &ConversationKey {
        &self.key
    }

    /// The agent it is with, once known.
    pub fn agent(&self) -> Option<&AgentId> {
        match &self.key {
            ConversationKey::Agent(agent) => Some(agent),
            ConversationKey::Item(_) => self.agent.as_ref(),
        }
    }

    /// The messages held, oldest first.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// What the agent has written so far of a reply it has not finished.
    pub fn partial_replies(&self) -> &[PartialReply] {
        &self.replies
    }

    /// Whether the core has messages before the first one held.
    pub fn has_older(&self) -> bool {
        self.next_before.is_some()
    }

    /// Whether older messages are being read.
    pub fn is_loading_older(&self) -> bool {
        self.older.is_wanted()
    }

    /// How the last read of the newest messages went.
    pub fn status(&self) -> LoadStatus {
        self.latest.status(self.agent.is_some() || self.old_on_screen)
    }

    pub(crate) fn next_before(&self) -> Option<&MessageId> {
        self.next_before.as_ref()
    }

    /// How many of the newest messages to read. The core does not say which message changed or was forgotten, so the
    /// page covers every message held.
    pub(crate) fn latest_limit(&self) -> usize {
        let held = if self.replace { 0 } else { self.messages.len() };
        (held + PAGE).min(LARGEST_PAGE)
    }

    /// How many messages to read before the first one held.
    pub(crate) fn older_limit() -> usize {
        PAGE
    }

    /// Everything is read again. The messages stay visible until the new page is here.
    pub(crate) fn resync(&mut self) {
        self.replace = true;
        self.latest.restart();
        self.older = Freshness::fresh();
    }

    /// Takes the newest page. A message held that is not in it was forgotten, or is too far back to be read again with
    /// the rest, and goes. What the page has before the first one held stays out until it is asked for.
    pub(crate) fn commit_latest(&mut self, page: TalkPage) -> Vec<Change> {
        let before = std::mem::take(&mut self.messages);
        let (mut messages, mut next_before) = (page.messages, page.next_before);
        if !self.replace && self.next_before.is_some() {
            let held: HashSet<_> = before.iter().map(|m| &m.id).collect();
            if let Some(at) = messages.iter().position(|m| held.contains(&m.id)).filter(|at| *at > 0) {
                messages.drain(..at);
                next_before = messages.first().map(|first| first.id.clone());
            }
        }
        // An older page that is due is read from the first message held now, if there is anything before it.
        let same_start = before.first().map(|m| &m.id) == messages.first().map(|m| &m.id);
        if next_before.is_none() || !(same_start || self.older.is_wanted()) {
            self.older = Freshness::fresh();
        }

        let same_order = before.iter().map(|m| &m.id).eq(messages.iter().map(|m| &m.id));
        let same_rest = self.agent.as_ref() == Some(&page.agent) && self.replies == page.reply;
        let mut changes = Vec::new();
        if !(same_order && same_rest) {
            changes.push(Change::Conversation);
        }
        let held: HashMap<_, _> = before.iter().map(|m| (&m.id, m)).collect();
        let edited = messages
            .iter()
            .filter(|m| held.get(&m.id).is_some_and(|old| *old != *m));
        changes.extend(edited.map(|m| Change::Message(m.id.clone())));

        self.agent = Some(page.agent);
        self.messages = messages;
        self.replies = page.reply;
        self.next_before = next_before;
        self.replace = false;
        changes
    }

    /// Puts an older page in front.
    pub(crate) fn commit_older(&mut self, page: TalkPage) {
        if page.messages.is_empty() {
            // The core answers so only when it no longer has the message the page was asked for with.
            self.replace = true;
            self.latest.mark_due();
            return;
        }
        self.messages.splice(..0, page.messages);
        self.next_before = page.next_before;
    }
}
