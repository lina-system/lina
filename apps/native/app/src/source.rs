// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the screens read. The shared client library plugs in by implementing
//! [`ConversationSource`]; the screens never see a request, a socket or a cache.

use futures::{StreamExt, stream::LocalBoxStream};
use gpui::{Context, SharedString, Task};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConversationId(pub SharedString);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MessageId(pub SharedString);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversation {
    pub id: ConversationId,
    pub agent: SharedString,
    pub preview: SharedString,
    pub time: SharedString,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Author {
    Owner,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: MessageId,
    pub author: Author,
    pub text: SharedString,
    pub time: SharedString,
}

pub trait ConversationSource {
    /// The conversations in the order the list shows them.
    fn conversations(&self) -> Vec<Conversation>;

    /// The messages held for a conversation, oldest first.
    fn messages(&self, conversation: &ConversationId) -> Vec<Message>;

    fn send(&mut self, conversation: &ConversationId, text: String);

    /// Yields each time something above changed. The screens take it once and then read again.
    fn changes(&mut self) -> LocalBoxStream<'static, ()>;
}

/// The source as an entity: its observers run after every change.
pub struct Feed {
    source: Box<dyn ConversationSource>,
    _changes: Task<()>,
}

impl Feed {
    pub fn new(mut source: Box<dyn ConversationSource>, cx: &mut Context<Self>) -> Self {
        let mut changes = source.changes();
        let _changes = cx.spawn(async move |this, cx| {
            while changes.next().await.is_some() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self { source, _changes }
    }

    pub fn conversations(&self) -> Vec<Conversation> {
        self.source.conversations()
    }

    pub fn messages(&self, conversation: &ConversationId) -> Vec<Message> {
        self.source.messages(conversation)
    }

    pub fn send(&mut self, conversation: &ConversationId, text: String) {
        self.source.send(conversation, text);
    }
}
