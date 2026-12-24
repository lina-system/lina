// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the state asks the layer around it to read, and the answers it takes.

use crate::{AgentList, ConversationKey, ItemList, MessageId, ReadId, TalkPage};

/// One read the state needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Read {
    /// What to give back with the answer.
    pub id: ReadId,
    /// What to read.
    pub request: ReadRequest,
}

/// What to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadRequest {
    /// The agents.
    Agents,
    /// The items that are not finished.
    Items,
    /// A page of a conversation.
    Talk {
        /// Which conversation.
        conversation: ConversationKey,
        /// The page before this message, or the newest page.
        before: Option<MessageId>,
        /// How many messages the page may hold.
        limit: usize,
    },
}

/// The answer to a read.
#[derive(Clone, Debug, PartialEq)]
pub enum Payload {
    /// To [`ReadRequest::Agents`].
    Agents(AgentList),
    /// To [`ReadRequest::Items`].
    Items(ItemList),
    /// To [`ReadRequest::Talk`].
    Talk(TalkPage),
}
